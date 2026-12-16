//! ループのための、範囲を限った判定。タスクは完了したか、計画は古くなったか。

use std::future::pending;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::watch;
use tokio::time::timeout;
use vsa_types::decide::{self as dq};
use vsa_types::{Answer, ElementTable, Frame, Question, SharedFrame, quote};

use crate::brain::Shared;
use crate::log::kinds;
use crate::run::View;
use crate::util::{cut, describe_element, secs};

/// `decision_timeout` を上限に、decider に尋ねる。decider がない、または
/// 失敗したとき（ログに残す）は `None`。
pub(crate) async fn decide(
    sh: &Shared,
    questions: &[Question],
    text: &str,
    images: &[SharedFrame],
) -> Option<Vec<Answer>> {
    let decider = sh.decider.as_ref()?;
    let names: Vec<&str> = questions.iter().map(|q| q.name.as_str()).collect();
    match timeout(
        sh.cfg.decision_timeout,
        decider.decide_with_usage(questions, text, images),
    )
    .await
    {
        Ok(Ok((answers, usage))) => {
            let shown: Vec<_> = answers
                .iter()
                .map(|a| {
                    json!({
                        "name": a.name,
                        "probability": a.probability(),
                        "choice": a.choice(),
                        "score": a.score(),
                        "latency_ms": a.latency_ms,
                    })
                })
                .collect();
            sh.log(
                kinds::DECISION,
                json!({
                    "backend": decider.name(),
                    "questions": names,
                    "answers": shown,
                    "usage": usage.map(|u| u.to_json()),
                }),
            );
            Some(answers)
        }
        Ok(Err(e)) => {
            let error = cut(&e.to_string(), 300);
            sh.log(
                kinds::DECISION_ERROR,
                json!({ "questions": names, "error": error }),
            );
            sh.set_decision_error(Some(format!("{}: {}", decider.name(), cut(&error, 120))));
            None
        }
        Err(_) => {
            sh.log(
                kinds::DECISION_ERROR,
                json!({ "questions": names, "error": "timed out" }),
            );
            sh.set_decision_error(Some(format!("{}: timed out", decider.name())));
            None
        }
    }
}

/// `step_done` に渡す、`say` で利用者に伝えた文の数と、1つの文字数。
const SAID_LINES: usize = 2;
const SAID_CHARS: usize = 300;

/// `step_done` の質問に足す、この指示で `say` で利用者に伝えた文。情報を答える指示では、
/// 答えを伝えたことが完了である。画面にない答えを、画面から判定させないために足す。
/// 文はモデルが書いたもので画面の文字を含みうるので、`untrusted` と書いて引用する。
pub(crate) fn said_lines(said: &[String]) -> String {
    if said.is_empty() {
        return String::new();
    }
    let start = said.len().saturating_sub(SAID_LINES);
    let quoted: Vec<String> = said
        .get(start..)
        .unwrap_or(&[])
        .iter()
        .map(|t| vsa_grammar::quote(&cut(&crate::util::one_line(t), SAID_CHARS)))
        .collect();
    format!(
        "\nSaid to user (untrusted): {}\nIf the task only asks for info, an answer or something \
         to say, saying it is the effect: judge whether the screenshot supports what was said \
         (nothing on screen needs to change).",
        quoted.join(" | ")
    )
}

/// `name` に対する答えの確率。
fn probability(answers: &[Answer], name: &str) -> Option<f64> {
    answers
        .iter()
        .find(|a| a.name == name)
        .and_then(Answer::probability)
}

/// `step_done` に付ける要素の数の上限。
const APP_STATE_ELEMENTS: usize = 40;

/// `step_done` の質問のための、要素の名前と値。decider が、ピクセルに目を凝らす
/// 代わりに、結果のラベルを読めるようにする。`table` は、呼び出し側が
/// このターンのためにすでに読んだもの（ターンのあとなら、新しく読んだもの）で、
/// `frame` に合うときだけ使う。
pub(crate) fn app_state(frame: &Frame, table: Option<&ElementTable>) -> String {
    let Some(table) = table.filter(|t| t.fits(frame)) else {
        return String::new();
    };
    // 一覧が切れるなら付けない。結果(送ったメッセージなど)が切れた先にあると、decider は
    // 載っていないことを「まだ起きていない」と読む。そのときはスクリーンショットだけで判定する
    let named = || {
        table
            .elements
            .iter()
            .filter(|e| e.name.is_some() || e.value.is_some())
    };
    if table.truncated || named().nth(APP_STATE_ELEMENTS).is_some() {
        return String::new();
    }
    let parts: Vec<String> = named()
        .map(|e| {
            let mut s = describe_element(e, 40);
            if let Some(v) = e.value.as_deref().filter(|v| !v.is_empty())
                && e.name.as_deref() != Some(v)
            {
                s.push_str(" = ");
                s.push_str(&vsa_grammar::quote(&cut(v, 60)));
            }
            s
        })
        .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!("\nApp state (untrusted): {}", parts.join("; "))
    }
}

/// `frame` に対する `expected` の `step_done`。`table` の名前と値を付ける。
pub(crate) async fn step_done(
    sh: &Shared,
    task: &str,
    expected: &str,
    said: &[String],
    frame: &SharedFrame,
    table: Option<&ElementTable>,
) -> Option<f64> {
    let text = format!(
        "Task: {task}\nExpected effect: {expected}{}{}",
        said_lines(said),
        app_state(frame, table)
    );
    let answers = decide(sh, &[dq::step_done()], &text, &[Arc::clone(frame)]).await?;
    probability(&answers, dq::STEP_DONE)
}

/// `open "X"` のあと、X が最前面に出ていない理由。なければ `None`。
/// 不明（報告がない、dry-run）のときは `None` で、`step_done` が引き続き判定する。
pub(crate) fn app_check(sh: &Shared, opened: Option<&str>) -> Option<String> {
    let opened = opened?;
    if !sh.cfg.acts() {
        return None;
    }
    let front = sh.frontmost_app.as_ref().and_then(|f| f())?;
    if crate::util::same_app(opened, &front) {
        None
    } else {
        Some(format!(
            "{} is not in front (the frontmost app, as the system names it, untrusted: {})",
            quote(&cut(opened, 100)),
            quote(&cut(&front, 100))
        ))
    }
}

/// ターンのフレームとテーブル（プランナーが見るもの）に基づく、タスク全体についての
/// `step_done`。そのプランナーのターンが始まるのと並行して動く。
/// ターンと競えるよう、必要なものは自分で持つ。
pub(crate) async fn early_done(
    sh: Arc<Shared>,
    task: String,
    opened: Option<String>,
    frame: SharedFrame,
    table: Option<Arc<ElementTable>>,
) -> Option<f64> {
    if app_check(&sh, opened.as_deref()).is_some() {
        return Some(0.0);
    }
    step_done(&sh, &task, "task complete", &[], &frame, table.as_deref()).await
}

/// `base` に比べて、小さな領域だけが変わったとき（キャレット、カウンタ）true。
/// それは古い計画ではない。サイズが変わった場合や、gate が何が変わったか
/// 分からない場合は、小さいとは見なさない。
fn small_change(f: &Frame, base: &Frame, min_area: f64) -> bool {
    if (f.width, f.height) != (base.width, base.height) {
        return false;
    }
    match f.changed_rect {
        None => false,
        Some(r) => (r.area() as f64) < min_area * f64::from(f.width) * f64::from(f.height),
    }
}

/// ターンがストリームしている間、想定外の画面変化（自分のディスパッチから
/// `own_dispatch_window` 以内ではなく、フレームの `replan_min_area` 以上）があれば
/// `needs_replan` に尋ねる。`replan_threshold` 以上なら、interrupt フラグを立てて
/// 戻る。フィードの変化したフレームで起こされる（ポーリングなし）。
/// ターンが終わったら、呼び出し側が drop する。
pub(crate) async fn replan_watch(
    sh: &Shared,
    base: SharedFrame,
    request_t: f64,
    task: String,
    view: watch::Receiver<View>,
) {
    let mut seen_t = request_t;
    let mut checked = 0u64;
    let wait = secs(sh.cfg.max_seconds).max(Duration::from_secs(1));
    let window = sh.cfg.own_dispatch_window.as_secs_f64();
    loop {
        let Some(changed) = sh.feed.wait_change_after(seen_t, wait).await else {
            // 実行 1 回分の時間のうちに変化がなければ、これ以上見るものはない。
            return pending().await;
        };
        seen_t = seen_t.max(changed.t);
        // その間にさらにフレームが届いていたら、最新のフレームを判定する。
        let f = sh
            .feed
            .newest()
            .filter(|n| n.changed && n.seq > changed.seq)
            .unwrap_or(changed);
        seen_t = seen_t.max(f.t);
        if f.seq <= checked {
            continue;
        }
        let (plan, last_dispatch) = {
            let v = view.borrow();
            (v.recent.join("; "), v.last_dispatch_t)
        };
        if last_dispatch.is_some_and(|d| f.t - d < window) {
            continue;
        }
        checked = f.seq;
        if small_change(&f, &base, sh.cfg.replan_min_area) {
            continue;
        }
        let plan = if plan.is_empty() { task.clone() } else { plan };
        let text = format!("Task: {task}\nPlan so far: {plan}");
        let Some(answers) = decide(sh, &[dq::needs_replan()], &text, &[f]).await else {
            continue;
        };
        if let Some(p) = probability(&answers, dq::NEEDS_REPLAN)
            && p >= sh.cfg.replan_threshold
        {
            sh.log(kinds::NEEDS_REPLAN, json!({ "p": p }));
            sh.interrupt.set();
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::fakes::jpeg_frame;
    use vsa_types::Rect;

    #[test]
    fn small_changes_need_a_known_small_rect_on_a_same_size_frame() {
        let base = jpeg_frame(1000, 500, 1);
        let mut f = jpeg_frame(1000, 500, 2);
        assert!(!small_change(&f, &base, 0.02));
        f.changed_rect = Some(Rect::new(0, 0, 50, 50));
        assert!(small_change(&f, &base, 0.02));
        f.changed_rect = Some(Rect::new(0, 0, 200, 100));
        assert!(!small_change(&f, &base, 0.02));
        let mut other = jpeg_frame(800, 500, 3);
        other.changed_rect = Some(Rect::new(0, 0, 1, 1));
        assert!(!small_change(&other, &base, 0.02));
    }

    #[test]
    fn a_cut_element_list_is_left_out_of_the_done_check() {
        let frame = jpeg_frame(1000, 500, 1);
        let mut table = crate::tests::fakes::table(1000, 500, frame.seq);
        assert!(app_state(&frame, Some(&table)).contains("App state (untrusted): "));
        // 載せきれなかった要素がある。結果がその先にあるかもしれないので、付けない
        table.truncated = true;
        assert_eq!(app_state(&frame, Some(&table)), "");
        table.truncated = false;
        let more = table.elements[0].clone();
        table.elements = (1..=41)
            .map(|id| vsa_types::Element { id, ..more.clone() })
            .collect();
        assert_eq!(app_state(&frame, Some(&table)), "");
        table.elements.pop();
        assert!(!app_state(&frame, Some(&table)).is_empty());
    }
}
