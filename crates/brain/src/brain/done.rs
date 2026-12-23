//! ターンのあとの判断。答え、質問、`done` で実行を終えるかを決め、`done` を確かめる。

use super::*;

/// ターンのあと、実行ループが行うこと。
pub(super) enum Next {
    /// 実行は、`result` のまま終わる。
    Finish,
    /// すぐにもう一度計画する（フィードバックを追加済み）。
    Continue,
    /// 検証中に stop または割り込みがあった。release してから、ループが
    /// 実行を終わらせるか、再計画する。
    Halted,
    /// 実行を終わらせるものはなかった。画面が落ち着くのを待ってから、もう一度計画する。
    Settle,
}

/// ターンのあと。guide の答え、ユーザーへの質問、`done` のいずれかで実行が
/// 終わる（`done` は、実行が検証できるなら、先に検証する）。
pub(super) async fn conclude(
    sh: &Shared,
    run: &mut Run,
    result: &mut RunResult,
    end: TurnEnd,
    turn: u32,
    deadline: Instant,
) -> Next {
    if sh.cfg.mode == Mode::Guide && end.showed && (end.done_summary.is_some() || !end.inspected) {
        // 答えた。次に動くのはユーザー。画面は何も変わっていないので、
        // 検証するものもない。
        let start = run.said.len().saturating_sub(2);
        let said = run.said.get(start..).unwrap_or(&[]).join(" ");
        let summary = end
            .done_summary
            .or_else(|| (!said.is_empty()).then_some(said))
            .unwrap_or_else(|| "answered".to_owned());
        result.set(RunStatus::Done, summary);
        return Next::Finish;
    }
    let Some(summary) = end.done_summary.clone() else {
        if end.asked {
            let said = run.said.last().cloned().unwrap_or_default();
            sh.log(kinds::ASKED, json!({ "turn": turn, "said": said }));
            result.set(RunStatus::Asked, said);
            return Next::Finish;
        }
        return Next::Settle;
    };
    if !sh.cfg.verify_done {
        result.set(RunStatus::Done, summary);
        return Next::Finish;
    }
    if sh.cfg.acts() && sh.decider.is_some() && !sh.decider_sees_screen() {
        // 画面を見られない decider は、`step_done` に定数で答える。それは
        // 判定ではなく、操作を行った実行が、それを根拠に成功を報告してはならない。
        sh.log(
            kinds::DONE_CHECK,
            json!({ "ok": false, "reason": NO_SEEING_DECIDER }),
        );
        result.set(RunStatus::Unverified, summary);
        result.error = Some(format!("model said done, but {NO_SEEING_DECIDER}"));
        return Next::Finish;
    }
    let verified = unless_halted(
        sh,
        until_deadline(
            &sh.pauses,
            deadline,
            verify_done(sh, run, &summary, &end.observed, turn),
        ),
    )
    .await;
    let p = match verified {
        None => return Next::Halted,
        Some(Err(())) => {
            result.set(RunStatus::Timeout, summary);
            return Next::Finish;
        }
        Some(Ok(p)) => p,
    };
    result.verified_p = p;
    let Some(p) = p else {
        if !sh.cfg.acts() {
            result.set(RunStatus::Done, summary);
            return Next::Finish;
        }
        // 操作は成功していたかもしれない。判定がないことは、繰り返す理由にも、
        // 成功を報告する理由にもならない。
        result.set(RunStatus::Unverified, summary);
        result.error = Some(match sh.decision_error() {
            Some(e) => format!("model said done but step_done returned no verdict ({e})"),
            None => "model said done but step_done returned no verdict".to_owned(),
        });
        return Next::Finish;
    };
    if p < sh.cfg.done_threshold {
        let dry = !sh.cfg.live;
        if run.done_check_reused {
            // 同じ主張を、何も変えずにもう一度書いた。確認は同じ答えを返すので、続けても
            // ターンを使い切るだけである。
            result.set(RunStatus::Unverified, summary);
            result.error = Some(format!(
                "model said done again with nothing changed and step_done p={p:.2} < {:.2} \
                 again; stopped instead of using up the turns",
                sh.cfg.done_threshold
            ));
            return Next::Finish;
        }
        // 操作をせずに `done` を書き直すだけのターンが続いた。画面は小さく動き続けることが
        // あり(時計、入力中の表示)、使い回しの判定には当たらないので、回数で止める。
        let (n, at) = run.done_rejected;
        let n = if n > 0 && at == run.acted_at {
            n + 1
        } else {
            1
        };
        run.done_rejected = (n, run.acted_at);
        if n >= DONE_REJECTIONS {
            result.set(RunStatus::Unverified, summary);
            result.error = Some(format!(
                "model said done {n} times without acting in between and step_done p={p:.2} < {:.2} \
                 each time; stopped instead of using up the turns",
                sh.cfg.done_threshold
            ));
            return Next::Finish;
        }
        if !dry && run.approved_turn.is_some_and(|t| t < turn) {
            // 利用者が承認した取り消せない操作のあと、その結果の画面を見たうえで、モデルは
            // 終わったと言っている。画面で確かめられないだけで、もう済んでいるかもしれない
            // (投稿のあと、一覧の先頭に出ないなど)。続けさせると、同じ投稿や送信をやり直す。
            // ここで終えて、利用者に確かめてもらう。同じ返信の `done` は、結果(確認の
            // ダイアログなど)を見ずに書いたものなので、次のターンで見させる。
            sh.log(kinds::NOT_DONE, json!({ "turn": turn, "p": p }));
            result.set(RunStatus::Unverified, summary);
            result.error = Some(format!(
                "the approved action ran, but the screenshot does not confirm its result \
                 (step_done p={p:.2} < {:.2}); not repeated: check it yourself",
                sh.cfg.done_threshold
            ));
            return Next::Finish;
        }
        if !dry && turn < sh.cfg.max_turns {
            sh.log(kinds::NOT_DONE, json!({ "turn": turn, "p": p }));
            run.feedback(if run.approved_turn.is_some() {
                // 同じ返信で、結果を見ずに `done` を書いた。「続けて」とだけ言うと、やり直す。
                format!(
                    "Result not confirmed yet (p={p:.2}), but the approved action already ran. \
                     Look at the screen: finish a dialog or composer if one is open, otherwise \
                     do not repeat the action and write done."
                )
            } else {
                format!("Not done yet (p={p:.2}). Check screen and continue.")
            });
            return Next::Continue;
        }
        let why = if dry {
            "dry-run: the screen never changes"
        } else {
            "no turns left"
        };
        result.set(RunStatus::Unverified, summary);
        result.error = Some(format!(
            "model said done but step_done p={p:.2} < {:.2} (the latest screenshot does not \
             show the claimed effect; {why})",
            sh.cfg.done_threshold
        ));
        return Next::Finish;
    }
    result.set(RunStatus::Done, summary);
    Next::Finish
}

/// `done` を書いたあと、確かめる前か確かめている間に、利用者が操作を引き継いだ。
/// 実行はここで終える。計画し直さない。利用者が結果を見て、わざと取り消したかも
/// しれないためである(取り消したあとの画面を見たモデルは、投稿や送信をやり直す)。
/// 割り込みを見た時点の、最後の操作のあとのフレームがあれば、それで `done` を確かめる。
/// なければ、または確かめられなければ `Unverified` にする。
pub(super) async fn done_then_takeover(
    sh: &Shared,
    run: &Run,
    result: &mut RunResult,
    summary: String,
) {
    sh.log(
        kinds::INTERRUPT,
        json!({ "source": "user", "after_done": true, "cause": takeover_cause(sh) }),
    );
    // 割り込みはすぐに見える(どの待ちも割り込みと競う)。いま最新のフレームは、利用者が
    // 何かを取り消す前の画面である(取り消すには数秒かかる)。最後の操作のあとの画面で
    // なければ使わない。
    let frame = sh.feed.newest().filter(|f| {
        run.last_dispatch_t
            .is_none_or(|d| shows_screen_after(sh, f, d))
    });
    sh.log(
        kinds::DONE_AFTER_INTERRUPT,
        json!({ "frame_seq": frame.as_ref().map(|f| f.seq) }),
    );
    if !sh.cfg.verify_done {
        result.set(RunStatus::Done, summary);
        return;
    }
    let p = match &frame {
        Some(f) if sh.decider.is_some() && sh.decider_sees_screen() => unless_stopped(
            sh,
            step_done(sh, &run.judged_task(), &summary, &run.said, f, None),
        )
        .await
        .flatten(),
        _ => None,
    };
    result.verified_p = p;
    match p {
        Some(p) if p >= sh.cfg.done_threshold => result.set(RunStatus::Done, summary),
        _ => {
            let why = match (p, &frame) {
                (Some(p), _) => format!("step_done p={p:.2} on the last screen before that"),
                (None, Some(_)) => "no verdict on the last screen before that".to_owned(),
                (None, None) => "no screenshot from before that showed the result".to_owned(),
            };
            result.set(RunStatus::Unverified, summary);
            result.error = Some(format!(
                "the user took over after the agent said done; the agent stopped instead of \
                 acting again ({why})"
            ));
        }
    }
}

/// 操作をはさまずに `done` が確認に断られたら、実行を終える回数。
const DONE_REJECTIONS: u32 = 3;

/// decider が画面を見られないとき、`done` を検証しない理由。
const NO_SEEING_DECIDER: &str = "no model that can see the screen checked it";

/// `summary` が画面の内容かどうかを、`step_done` に尋ねる。
///
/// - `done` のターンが見たフレームが、最後の操作のあとに撮られ、そのあと画面が変化して
///   いないなら、そのフレームと表で、待たずにすぐ尋ねる（そうでなければ、画面が落ち着く
///   のを待ち、新しいフレームと表を読む。ターンは終わっているので、新しい表を読んでよい）
/// - 同じ主張を、変わらない画面で確かめ済みなら、尋ねずにその答えを使い回す
/// - かかった時間は、`Run::done_check_ms` とログ（`done_check_timing`）に別に残す
async fn verify_done(
    sh: &Shared,
    run: &mut Run,
    summary: &str,
    observed: &Observed,
    turn: u32,
) -> Option<f64> {
    let started = Instant::now();
    let started_t = sh.clock.now();
    let reuse = turn_frame_is_current(sh, run, &observed.frame).await;
    if !reuse {
        // done のターンが操作していたかもしれない。その結果が写っているフレームを判定する。
        settle(sh, run.last_dispatch_t).await;
    }
    if let Some(why) = app_check(sh, run.opened.as_deref()) {
        sh.log(kinds::DONE_CHECK, json!({ "ok": false, "reason": why }));
        run.feedback(format!(
            "done rejected: {why}. Check screen and continue, or say what went wrong."
        ));
        return Some(0.0);
    }
    run.done_check_reused = false;
    if let Some(p) = checked_before(sh, run, summary).await {
        run.done_check_reused = true;
        record_done_check(sh, run, turn, started, Some(p), reuse, true);
        return Some(p);
    }
    let (frame, table) = if reuse {
        (Arc::clone(&observed.frame), observed.table.clone())
    } else {
        let frame = sh.feed.newest()?;
        let table = read_table(sh, &frame).await;
        (frame, table)
    };
    let task = run.judged_task();
    let ahead = run
        .ahead
        .take()
        // このターンで操作したり答えを伝えたりしたあとの `done` は、その前の答えでは確かめられない。
        .filter(|a| reuse && a.frame_seq == frame.seq && a.said == run.said.len())
        .map(|a| a.answer);
    let ask = step_done(sh, &task, summary, &run.said, &frame, table.as_deref());
    let p = first_yes(ahead, sh.cfg.early_done_threshold, ask).await;
    if let Some(p) = p {
        run.done_checked = Some(DoneChecked {
            claim: summary.to_owned(),
            frame_t: frame.t,
            started_t,
            p,
            said: run.said.len(),
        });
    }
    record_done_check(sh, run, turn, started, p, reuse, false);
    p
}

/// 計画と並行して尋ねた答え `ahead` が、確かな「終わった」（`sure` 以上）なら、それを使う。
/// 先に答えが出ていれば `ask` は始めない。ほかの答えと失敗は使わず、`done` の要約を添えて
/// 尋ねる `ask` に任せる。
async fn first_yes(
    ahead: Option<crate::util::AbortOnDrop<Option<f64>>>,
    sure: Option<f64>,
    ask: impl Future<Output = Option<f64>>,
) -> Option<f64> {
    let (Some(mut ahead), Some(sure)) = (ahead, sure) else {
        return ask.await;
    };
    tokio::pin!(ask);
    tokio::select! {
        biased;
        early = ahead.wait() => match early.ok().flatten().filter(|p| *p >= sure) {
            Some(p) => Some(p),
            None => ask.await,
        },
        p = &mut ask => p,
    }
}

/// `done` のターンのフレームを、そのまま確認に使ってよいか。そのフレームが最後の操作の
/// あとに撮られ（ターンの前に画面が落ち着くのを待った）、そのあとに画面が変化していない。
async fn turn_frame_is_current(sh: &Shared, run: &Run, frame: &vsa_types::Frame) -> bool {
    run.last_dispatch_t.is_none_or(|d| frame.t > d)
        && sh
            .feed
            .wait_change_after(frame.t, Duration::ZERO)
            .await
            .is_none()
}

/// 同じ主張を、変わらない画面で確かめ済みなら、そのときの答え。確かめを始めたあとに
/// 操作したか、確かめたフレームのあとに画面が変化していれば `None`。
async fn checked_before(sh: &Shared, run: &Run, summary: &str) -> Option<f64> {
    let before = run
        .done_checked
        .as_ref()
        .filter(|c| c.claim == summary && c.said == run.said.len())?;
    if run.last_dispatch_t.is_some_and(|d| d > before.started_t) {
        return None;
    }
    sh.feed
        .wait_change_after(before.frame_t, Duration::ZERO)
        .await
        .is_none()
        .then_some(before.p)
}

fn record_done_check(
    sh: &Shared,
    run: &mut Run,
    turn: u32,
    started: Instant,
    p: Option<f64>,
    reused_frame: bool,
    cached: bool,
) {
    let latency_ms = (started.elapsed().as_secs_f64() * 10_000.0).round() / 10.0;
    run.done_check_ms = Some(run.done_check_ms.unwrap_or(0.0) + latency_ms);
    sh.log(
        kinds::DONE_CHECK_TIMING,
        json!({
            "turn": turn,
            "latency_ms": latency_ms,
            "p": p,
            "reused_frame": reused_frame,
            "cached": cached,
        }),
    );
}
