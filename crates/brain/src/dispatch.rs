//! ディスパッチャ。キューのコマンドを、厳密に順番どおり実行する。
//!
//! ターンの間、シンクと実行の状態を持つ。コマンドごとに次のことを行う。
//! 実行が止まりかけていれば飛ばす。モードが許さなければ拒否する。判定する
//! （モデルが書いている間に始めた評価、または返信の最後の操作のあとのフレームでの
//! 新しい評価）。gate に順番どおり確定させる（必要ならユーザーに尋ねる）。
//! 判定した画面がいまも同じ画面かを確かめる。それから実行する。brain の
//! コマンド（say、note、task、inspect、done）はここで、show コマンドは
//! presenter で、それ以外はシンクを通して実行する。そして結果を記録する。
//!
//! すべての待機（キュー、早期 done の保留、画面の落ち着き待ち、評価、
//! ユーザーの確認、画面の確認、シンク）は、時間で区切るか、stop と
//! interrupt のフラグと競わせる。どちらかを見た瞬間に、押されているキーと
//! ボタンを離す。シンクが実行中のコマンドは途中で打ち切り（その future を
//! drop する。executor が、押したものを離す）、それ以降は何も実行しない。

use std::sync::Arc;

use serde_json::json;
use tokio::sync::{mpsc, watch};
use vsa_types::{
    AgentState, Assessment, Autonomy, Command, CommandSink, ElementTable, ExecError, ExecOutcome,
    FocusedField, Frame, Ink, Mode, ParsedCommand, Point, SharedFrame, Situation, TaskOp, Verdict,
    Via,
};

use crate::brain::Shared;
use crate::chain;
use crate::config::FocusFn;
use crate::inspect;
use crate::log::kinds;
use crate::run::{
    FocusMove, MAX_CONFIRMED, Run, fresh_frame, settle, settle_quiet, shows_screen_after,
};
use crate::tasks::TaskStore;
use crate::timing::ActionTiming;
use crate::turn::{Item, Queued, Turn, assess_context, refused_by_mode, target_name};
use crate::util::{
    Abort, AbortOnDrop, corner, describe_element, halted, point_label, pointer_target, push_capped,
    release, same_app,
};

/// 画面を撮る前に実行するコマンドの、ターンのフレームの番号。フィードの番号は1から始まる。
pub(crate) const UNSEEN_SEQ: u64 = 0;

/// 空だとわかっている1行の欄。本文の欄（`AXTextArea`）は、長い文を読まずに値なしとして表に載るので、
/// 空かどうかがわからない。その場で打つと、選択中の文を置き換えることがある。
fn is_empty_field(e: &vsa_types::Element) -> bool {
    e.role != "AXTextArea" && e.value.as_deref().is_none_or(str::is_empty)
}

const FOCUS_FRAME_WAIT: std::time::Duration = std::time::Duration::from_millis(500);
/// クリックのあと、焦点が移ったかを読み直す間隔。
const FOCUS_POLL: std::time::Duration = std::time::Duration::from_millis(25);
const FOCUS_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(300);
/// 近道（[`Dispatcher::fast_path`]）で、焦点を調べるのにかける時間の上限。判定モデルの答え
/// （ふつう500ミリ秒以上）を裏で待っている間に終わる長さにし、外れても遅くしない。
const FAST_FOCUS_BUDGET: std::time::Duration = std::time::Duration::from_millis(300);
/// 焦点を動かしうる操作からこの秒数がたてば、画面の変化を待たずに焦点を読む（近道だけ）。
/// クリックした点を欄が含むかは、時間がたっても確かめる。
const FOCUS_SETTLED_S: f64 = 1.0;

/// executor に渡したコマンド（dry-run なら渡すはずだったコマンド）がどうなったか。
/// ログ、モデルのコンテキスト、ターミナルが使う言葉で表す。`ok`、
/// `ok, simulated`、`error: ...`、`cut short: stopped`、`cut short: interrupted`。
/// live でない実行が、そのコマンドについて尋ねられなかったときは、
/// さらに `, would ask user` が付く。
pub fn status_text(verdict: &Assessment, outcome: &ExecOutcome) -> String {
    let mut status = match (&outcome.error, outcome.via) {
        (Some(e @ (ExecError::Stopped | ExecError::Interrupted)), _) => format!("cut short: {e}"),
        (Some(e), _) => format!("error: {e}"),
        (None, Via::DryRun) => "ok, simulated".to_owned(),
        (None, _) => "ok".to_owned(),
    };
    if verdict.verdict == Verdict::Confirm {
        status.push_str(", would ask user");
    }
    status
}

pub(crate) struct Dispatcher<'a> {
    sh: &'a Shared,
    sink: &'a mut dyn CommandSink,
    tasks: &'a mut TaskStore,
    run: &'a mut Run,
    turn: &'a mut Turn,
    /// 返信の残りがもう実行されないときに立てる（返信が失敗したときはプロデューサーが、
    /// 画面が動いた、または `open` が実行されたときはここで）。保留中のコマンドは
    /// 捨てられ、プロデューサーは読むのをやめる。
    abort: &'a Abort,
    /// stop または割り込みを見て、押されていた入力を離した。
    halt_seen: bool,
    /// このターンで成功した `open` の行（[`chain::open_needs_look`]）。あるあいだは、
    /// [`chain::may_follow_open`] が許すコマンドだけを続ける。
    after_open: Option<AfterOpen>,
    /// 直前の `open` の落ち着きの待ちが決めた、キー入力を続けてよいか。
    open_keys: Option<Result<(), String>>,
    /// 変化を見ないまま早く返った `wait` の行。あるあいだは、`say`、`note`、`done` だけを続ける。
    idle_wait: Option<String>,
    /// 実行したコマンドのあとで返信の残りを捨てる理由（モデルへのフィードバック）。
    defer: Option<String>,
    /// 直前の `wait` の（求めた、実際に待った）ミリ秒。ログ用。
    waited: Option<(u32, u64)>,
    /// 直前の `open` のあとの自動の待ちのミリ秒。ログ用。
    settled: Option<u64>,
    /// 今の `type #N` は近道で通した。欄にはもう焦点があるので、クリックせずにその場で打つ。
    in_place: bool,
    /// [`Dispatcher::focus_first`] が焦点を移した要素。
    focused_first: Option<u32>,
}

/// このターンで成功した `open` の行と、そのあとにキー入力を続けてよいか。
struct AfterOpen {
    line: String,
    keys: Result<(), String>,
}

fn noop() -> ExecOutcome {
    ExecOutcome::noop(None)
}

fn overlay() -> ExecOutcome {
    ExecOutcome {
        via: Via::Overlay,
        ..noop()
    }
}

enum Refusal {
    Guide,
    Background,
}

impl<'a> Dispatcher<'a> {
    pub(crate) fn new(
        sh: &'a Shared,
        sink: &'a mut dyn CommandSink,
        tasks: &'a mut TaskStore,
        run: &'a mut Run,
        turn: &'a mut Turn,
        abort: &'a Abort,
    ) -> Self {
        Self {
            sh,
            sink,
            tasks,
            run,
            turn,
            abort,
            halt_seen: false,
            after_open: None,
            open_keys: None,
            idle_wait: None,
            defer: None,
            waited: None,
            settled: None,
            in_place: false,
            focused_first: None,
        }
    }

    /// プロデューサーがキューに入れたものを、順にすべてディスパッチする。コマンドは、
    /// 先に `hold` が true になるのを待つ。stop や割り込みを見たら、次の行を
    /// 待っている間でも、押されていた入力をすぐに離す。
    pub(crate) async fn drain(
        mut self,
        mut rx: mpsc::UnboundedReceiver<Item>,
        mut hold: watch::Receiver<bool>,
    ) {
        loop {
            let watching = !self.halt_seen;
            let item = tokio::select! {
                biased;
                () = halted(&self.sh.stop, &self.sh.interrupt), if watching => {
                    self.on_halt();
                    continue;
                }
                item = rx.recv() => item,
            };
            let Some(item) = item else { break };
            match item {
                Item::Rejected(r) => {
                    self.sh.presenter.refused(&r.raw, &r.reason);
                    self.run
                        .feedback(format!("rejected {:?}: {}", r.raw, r.reason));
                }
                Item::Ignored { line, reason } => self.sh.presenter.refused(&line, &reason),
                Item::Command(q) => {
                    let released = *hold.borrow();
                    if !released && !self.sh.halted() {
                        tokio::select! {
                            biased;
                            () = halted(&self.sh.stop, &self.sh.interrupt) => self.on_halt(),
                            // チャネルが閉じていれば、私たちを止めるものはない。
                            _ = hold.wait_for(|released| *released) => {}
                        }
                    }
                    self.dispatch(*q).await;
                }
            }
        }
    }

    /// stop または割り込みを見た。ターンが巻き戻るのを待たず、
    /// 押されていた入力をいま離す。
    fn on_halt(&mut self) {
        self.halt_seen = true;
        release(&mut *self.sink, &self.sh.release_report());
    }

    fn halt_reason(&self) -> &'static str {
        if self.sh.stop.is_stopped() {
            "stopped"
        } else {
            "interrupted"
        }
    }

    /// 実行が止まりかけている。このコマンドは実行しない。
    fn skip(&mut self, cmd: &ParsedCommand, written: &str) {
        self.on_halt();
        let reason = format!("skipped: {}", self.halt_reason());
        self.run.confirm(format!("{written} ({reason})"));
        self.sh.log(
            kinds::SKIPPED,
            json!({ "turn": self.turn.n, "line": cmd.line, "reason": reason }),
        );
        self.sh.presenter.refused(written, &reason);
    }

    fn refusal(&self, cmd: &Command) -> Option<Refusal> {
        match self.sh.cfg.mode {
            Mode::Guide if refused_by_mode(Mode::Guide, cmd) => Some(Refusal::Guide),
            Mode::Background if self.turn.refused || refused_by_mode(Mode::Background, cmd) => {
                Some(Refusal::Background)
            }
            _ => None,
        }
    }

    fn finish(&mut self, timing: ActionTiming) {
        self.run.timings.push(timing);
    }

    /// キューのコマンドを 1 つ実行する。モードが許さなければ拒否する。
    /// 判定を得て（判定、確定、画面の確認）、実行し、結果を記録する。
    pub(crate) async fn dispatch(&mut self, q: Queued) {
        self.dispatch_one(q).await;
        if let Some(why) = self.defer.take() {
            self.abort.set();
            self.run.feedback(why);
        }
    }

    async fn dispatch_one(&mut self, q: Queued) {
        let Queued {
            mut cmd,
            mut timing,
            assess,
        } = q;
        let mut written = cmd.as_written().to_owned();
        if self.abort.is_set() {
            return;
        }
        if self.sh.halted() {
            self.skip(&cmd, &written);
            return;
        }
        self.turn.verbs.push(cmd.command.verb());
        if let Some(wait) = self.idle_wait.clone()
            && !chain::may_follow_idle_wait(&cmd.command)
        {
            drop(assess);
            let feedback = format!(
                "{wait} returned with no screen change (may still be loading); {written} and rest \
                 skipped. Check new screenshot."
            );
            self.skip_for_look(
                &cmd,
                &written,
                "not run: the screen did not change during wait",
                feedback,
                timing,
            );
            return;
        }
        if let Some(open) = &self.after_open {
            let opened = open.line.clone();
            let keys = open.keys.clone();
            if !chain::may_follow_open(&cmd.command) {
                drop(assess);
                let feedback = format!(
                    "{opened} ran; {written} and rest skipped. Check new screenshot before \
                     clicking or #N."
                );
                self.skip_for_look(
                    &cmd,
                    &written,
                    "not run: needs a fresh screenshot after open",
                    feedback,
                    timing,
                );
                return;
            }
            if chain::is_keyboard(&cmd.command) {
                let held_back = if let Err(why) = keys {
                    Some(format!(
                        "{opened} ran; {written} and rest skipped: {why}. Check new screenshot."
                    ))
                } else if chain::is_return_press(&cmd.command) {
                    Some(format!(
                        "{opened} ran; {written} and rest skipped: Return needs a fresh \
                         screenshot first."
                    ))
                } else {
                    None
                };
                if let Some(feedback) = held_back {
                    drop(assess);
                    self.skip_for_look(
                        &cmd,
                        &written,
                        "not run: keyboard input after open needs a fresh look",
                        feedback,
                        timing,
                    );
                    return;
                }
                if let Command::Type { text } = &cmd.command
                    && let Some(head) = chain::before_newline(text)
                {
                    let note = format!(
                        "{opened} ran; Return in {written} and rest skipped: check new screenshot \
                         first, then press return."
                    );
                    if head.is_empty() {
                        drop(assess);
                        self.skip_for_look(
                            &cmd,
                            &written,
                            "not run: Return after open needs a fresh look",
                            note,
                            timing,
                        );
                        return;
                    }
                    let head = Command::Type {
                        text: head.to_owned(),
                    };
                    cmd = ParsedCommand::canonical(head, cmd.index);
                    written = cmd.as_written().to_owned();
                    self.defer = Some(note);
                }
            }
        }
        if let Some(refusal) = self.refusal(&cmd.command) {
            drop(assess);
            self.refuse(refusal, &written, timing);
            return;
        }
        if let Command::Type { text } | Command::TypeElement { text, .. } = &cmd.command
            && self.run.typed_before_takeover.iter().any(|t| t == text)
        {
            drop(assess);
            self.repeat_after_takeover(&cmd, &written, timing);
            return;
        }
        if cmd.command.is_mutating() && self.run.repeats.blocks(cmd.as_written()) {
            drop(assess);
            self.repeated(&cmd, &written, timing);
            return;
        }
        if self.run.retype.blocks(&cmd.command) {
            drop(assess);
            self.already_typed(&cmd, &written, timing);
            return;
        }
        self.turn.showed = true;
        if matches!(cmd.command, Command::Inspect { .. }) {
            self.turn.inspected = true;
        }
        if !self.turn.working {
            self.turn.working = true;
            self.sh
                .presenter
                .state(AgentState::Working, &format!("turn {}", self.turn.n));
        }
        let verdict = match self.verdict(&cmd, assess, &mut timing).await {
            Ok(verdict) => verdict,
            Err(why) => {
                self.not_run(&cmd, &written, why, timing);
                return;
            }
        };
        if verdict.verdict == Verdict::Deny {
            if let Err(why) = self.can_act(&cmd.command) {
                self.blocked(&cmd, &written, &why, timing);
                return;
            }
            self.denied(&cmd, &written, &verdict, timing);
            return;
        }
        if self.auto_pause(&cmd, &verdict).await.is_err() {
            if self.superseded(&cmd.command) {
                self.not_run_superseded(&cmd, &written, timing);
            } else {
                self.skip(&cmd, &written);
            }
            return;
        }
        if let Err(why) = self.can_act(&cmd.command) {
            self.blocked(&cmd, &written, &why, timing);
            return;
        }
        if (verdict.pause || verdict.asked)
            && let Some(denied) = self.denied_after_waiting(&cmd)
        {
            self.denied(&cmd, &written, &denied, timing);
            return;
        }
        if self.superseded(&cmd.command) {
            // 判定や秒読みの間に、次の指示が来た。まだ始めていないので始めない。
            self.not_run_superseded(&cmd, &written, timing);
            return;
        }
        self.run_and_record(&cmd, &written, &verdict, timing).await;
    }

    /// `cmd` を実行するときの判定。正しいフレームで判定し、gate に順番どおり
    /// 確定させ（必要ならユーザーに尋ねる）、画面で判定するコマンドなら、
    /// その画面がまだ同じ画面のときだけ実行する（[`Self::screen_still_as_judged`]）。
    /// 確認なしに画面が変わったときは、新しい画面でもう一度判定する。
    /// 回数は最大 [`MAX_REJUDGE`] 回で、それを超えたら、返信の残りと一緒に捨てる。
    /// `Err` は、実行しない理由。
    async fn verdict(
        &mut self,
        cmd: &ParsedCommand,
        assess: Option<AbortOnDrop<Assessment>>,
        timing: &mut ActionTiming,
    ) -> Result<Assessment, NotRun> {
        self.in_place = false;
        self.focused_first = None;
        self.focus_first(cmd).await?;
        let (assess, fast) = self.fast_or_assessed(cmd, assess).await?;
        if let Some(fast) = fast {
            self.in_place = matches!(cmd.command, Command::TypeElement { .. });
            let (verdict, _) = self.finalize(cmd, fast).await?;
            timing.verdict = Some(verdict.verdict);
            timing.risk_backend = Some(verdict.backend.clone());
            return Ok(verdict);
        }
        // この返信がすでに操作を行ったあとは、画面で判定するコマンドは、
        // その結果が写っているフレームで判定する。モデルが書いている間に
        // （ターンのフレームで）始めた評価は捨てる。
        let (mut pending, mut judged) = if self.judged_after_action(&cmd.command) {
            drop(assess);
            (None, self.frame_after_action().await?)
        } else {
            (assess, Arc::clone(&self.turn.frame))
        };
        let mut rejudged = 0;
        loop {
            let assessment = self.assess_on(cmd, pending.take(), &judged).await?;
            let (verdict, answered_t) = self.finalize(cmd, assessment).await?;
            timing.verdict = Some(verdict.verdict);
            timing.risk = verdict.risk;
            timing.risk_ms = verdict.decision_ms;
            if verdict.risk.is_some() {
                timing.risk_backend = Some(verdict.backend.clone());
            }
            if verdict.verdict != Verdict::Allow || !self.checks_screen(&cmd.command) {
                return Ok(verdict);
            }
            let screen = self
                .screen_still_as_judged(&cmd.command, &judged, verdict.asked, answered_t)
                .await?;
            match screen {
                Screen::AsJudged => return Ok(verdict),
                Screen::Unconfirmed if verdict.asked => {
                    return Err(NotRun::AfterPrompt(Recheck::Unconfirmed));
                }
                Screen::Unconfirmed => return Err(NotRun::DropRest(NO_SCREENSHOT.to_owned())),
                Screen::Changed(_) if verdict.asked => {
                    return Err(NotRun::AfterPrompt(Recheck::Changed));
                }
                Screen::Changed(_) if rejudged >= MAX_REJUDGE => {
                    return Err(NotRun::DropRest(
                        "the screen changed while this was checked: look at the new screenshot"
                            .to_owned(),
                    ));
                }
                Screen::Changed(now) => {
                    self.same_space(&now)?;
                    judged = now;
                    rejudged += 1;
                }
            }
        }
    }

    /// 返信がすでに操作を行ったあとに、コマンドを判定するフレーム。画面が
    /// 落ち着いたあとの最新のフレームで、最後の操作のあとの画面が写っていなければ
    /// ならない（その操作のあとに撮ったか、それ以降変わっていないことを確認済み）。
    /// そして、ターンと同じサイズとディスプレイでなければならない。
    async fn frame_after_action(&mut self) -> Result<SharedFrame, NotRun> {
        let sh = self.sh;
        let last = self.run.last_dispatch_t;
        let newest = tokio::select! {
            biased;
            () = halted(&sh.stop, &sh.interrupt) => return Err(NotRun::Halted),
            () = settle(sh, last) => sh.feed.newest(),
        };
        let fresh = newest
            .filter(|f| last.is_none_or(|t| shows_screen_after(sh, f, t)))
            .ok_or_else(|| NotRun::DropRest(NO_SCREENSHOT.to_owned()))?;
        self.same_space(&fresh)?;
        Ok(fresh)
    }

    /// `frame` が、ターンと別のサイズまたはディスプレイなら `Err`。
    /// 返信の座標は、そのフレームでは意味を持たない。
    fn same_space(&self, frame: &Frame) -> Result<(), NotRun> {
        let turn = &self.turn.frame;
        if frame.width == turn.width && frame.height == turn.height && frame.display == turn.display
        {
            Ok(())
        } else {
            Err(NotRun::DropRest(
                "the screen changed size or moved to another display".to_owned(),
            ))
        }
    }

    /// `cmd` に対する gate のリスク評価。モデルが書いている間に始めたもの、
    /// または `judged` での新しいもの。
    async fn assess_on(
        &mut self,
        cmd: &ParsedCommand,
        pending: Option<AbortOnDrop<Assessment>>,
        judged: &SharedFrame,
    ) -> Result<Assessment, NotRun> {
        let sh = self.sh;
        let assessing = async {
            match pending {
                Some(handle) => handle
                    .join()
                    .await
                    .unwrap_or_else(|e| Assessment::deny(format!("the safety check failed: {e}"))),
                None => {
                    let recent = Run::recent(&self.run.view.borrow(), 4);
                    let task = self.run.judged_task();
                    let current = judged.seq == self.turn.frame.seq;
                    let ctx =
                        assess_context(cmd, self.turn.table.as_deref(), current, &task, &recent);
                    sh.gate.assess(cmd, Some(Arc::clone(judged)), &ctx).await
                }
            }
        };
        tokio::select! {
            biased;
            () = halted(&sh.stop, &sh.interrupt) => Err(NotRun::Halted),
            a = assessing => Ok(a),
        }
    }

    /// gate に `assessment` を順番どおり確定させる（ユーザーに尋ねることがある）。
    /// 最終的な判定と、それが分かったセッション時刻を返す。保留中の質問は、
    /// 実行が stop されるか、ユーザーが操作を取り戻すと、放棄される（「いいえ」として）。
    /// live の実行は、誰も答えなかった `Confirm` を実行しない。
    async fn finalize(
        &mut self,
        cmd: &ParsedCommand,
        assessment: Assessment,
    ) -> Result<(Assessment, f64), NotRun> {
        let sh = self.sh;
        let acts = sh.cfg.acts();
        // 尋ねられるのは、操作する実行だけ。dry-run は「尋ねることになる」と報告する。
        // `finalize` の中のルールが尋ねることもある。そのときは、あとで
        // `Assessment::asked` が示す。
        let prompting =
            acts && assessment.verdict == Verdict::Confirm && sh.cfg.autonomy != Autonomy::Auto;
        if prompting {
            sh.presenter
                .state(AgentState::Paused, &format!("confirm: {}", cmd.line));
        }
        let held = self.sink.held();
        // この入力が、いま誰に届くか。gate は、エージェントを動かしている
        // ターミナルへの入力を拒否する。
        let receiver = sh.receiver.as_ref().and_then(|f| f());
        let keyboard = sh.keyboard.as_ref().and_then(|f| f());
        let focus = Self::focus_for(sh, self.run.focus_move, cmd, &assessment).await?;
        let now = Situation {
            held: &held,
            receiver: receiver.as_ref(),
            keyboard: keyboard.as_ref(),
            focus: focus.as_ref(),
        };
        let mut assessment = assessment;
        if assessment.verdict == Verdict::Confirm
            && assessment.irreversible
            && !self.run.approved.is_empty()
        {
            // 確認の窓に出る。利用者が、二重の投稿や送信に気づけるようにする。窓は長い理由の
            // 途中を省くので、先頭に書く。
            let start = self.run.approved.len().saturating_sub(3);
            let done = self.run.approved.get(start..).unwrap_or(&[]).join("、");
            assessment.reason = format!("この指示で実行済み：{done}／{}", assessment.reason);
        }
        // プロンプトで過ごした時間は、実行の時間に数えない。操作する実行の
        // `finalize` はすべて尋ねることがある。操作しない実行は、すぐに返る。
        let pause = acts.then(|| sh.pauses.begin());
        let finalized = tokio::select! {
            biased;
            () = halted(&sh.stop, &sh.interrupt) => None,
            v = sh.gate.finalize(cmd, assessment, &now) => Some(v),
        };
        drop(pause);
        let answered_t = sh.clock.now();
        let mut verdict = finalized.ok_or(NotRun::Halted)?;
        if verdict.verdict == Verdict::Confirm && acts {
            // gate が尋ねられなかった。live の実行は、確認されていない
            // コマンドを実行しない。
            verdict.verdict = Verdict::Deny;
            verdict.reason.push_str(" (not confirmed: could not ask)");
        }
        if prompting || verdict.asked {
            sh.presenter
                .state(AgentState::Working, &format!("turn {}", self.turn.n));
        }
        // コマンドを判定または確認している間に、フラグが立っているかもしれない。
        // いま開始してはならない。
        if sh.halted() {
            return Err(NotRun::Halted);
        }
        Ok((verdict, answered_t))
    }

    /// 近道と、裏で進んでいる判定を競わせる。判定が先に（またはすでに）終わっていれば、
    /// 必ずそれを使う。出ている「危険」を近道で捨てず、答えがあるのに焦点を待つこともない。
    async fn fast_or_assessed(
        &mut self,
        cmd: &ParsedCommand,
        assess: Option<AbortOnDrop<Assessment>>,
    ) -> Result<(Option<AbortOnDrop<Assessment>>, Option<Assessment>), NotRun> {
        let Some(mut handle) = assess else {
            return Ok((None, self.fast_path(cmd).await?));
        };
        let judged = tokio::select! {
            biased;
            a = handle.wait() => a,
            fast = self.fast_path(cmd) => {
                // 通せたら、判定モデルの答えは要らない。ハンドルを捨てて問い合わせをやめる。
                return Ok(match fast? {
                    Some(fast) => (None, Some(fast)),
                    None => (Some(handle), None),
                });
            }
        };
        let judged =
            judged.unwrap_or_else(|e| Assessment::deny(format!("the safety check failed: {e}")));
        Ok((Some(AbortOnDrop::spawn(std::future::ready(judged))), None))
    }

    /// 判定モデルの答えを待たずに通せるなら、その判定。焦点の入力欄を読み、gate が決める。
    /// 読めない、間に合わない、gate が通さないときは `None`（通常の判定に回す）。
    async fn fast_path(&mut self, cmd: &ParsedCommand) -> Result<Option<Assessment>, NotRun> {
        let sh = self.sh;
        let (true, true, Some(read)) = (
            sh.cfg.acts(),
            sh.gate.may_take_fast_path(cmd),
            sh.focus.clone(),
        ) else {
            return Ok(None);
        };
        let now = sh.clock.now();
        let moved = self.run.focus_move;
        let settled = moved.is_none_or(|m| now - m.t >= FOCUS_SETTLED_S);
        let field = tokio::select! {
            biased;
            () = halted(&sh.stop, &sh.interrupt) => return Err(NotRun::Halted),
            f = tokio::time::timeout(FAST_FOCUS_BUDGET, Self::read_focus(sh, moved, !settled, read)) => {
                f.ok().flatten()
            }
        };
        let Some(field) = field.filter(|f| self.types_into(&cmd.command, f)) else {
            return Ok(None);
        };
        if moved.is_some_and(|m| m.click.is_some()) {
            // 焦点がクリックした欄にあると確かめた。このあと欄の位置がずれても、もう比べない。
            self.run.focus_move = None;
        }
        let held = self.sink.held();
        let receiver = sh.receiver.as_ref().and_then(|f| f());
        let keyboard = sh.keyboard.as_ref().and_then(|f| f());
        Ok(sh.gate.fast_path(
            cmd,
            &self.run.judged_task(),
            &Situation {
                held: &held,
                receiver: receiver.as_ref(),
                keyboard: keyboard.as_ref(),
                focus: Some(&field),
            },
        ))
    }

    /// `cmd` の文が、クリックしなくても、焦点のある欄 `field` に入るか。`type` はいつも焦点に
    /// 打つ。`type #N` は、ターンの表で #N が空で、焦点があるかいま移し、いま読んだ欄が、
    /// 名前も位置も #N と合うときだけ。
    fn types_into(&self, cmd: &Command, field: &FocusedField) -> bool {
        let Command::TypeElement { id, .. } = cmd else {
            return true;
        };
        let moved = self.focused_first == Some(*id);
        let Some(table) = self
            .turn
            .table
            .as_deref()
            .filter(|t| moved || t.focused == Some(*id))
        else {
            return false;
        };
        // 文の入っている欄は、クリックで選択を解いて位置を決めてから打つ。その場で打つと、
        // 選択中の文を置き換えてしまう。
        let Some(el) = table.get(*id).filter(|e| e.enabled && is_empty_field(e)) else {
            return false;
        };
        let center = self.turn.mapping.to_global(el.rect.center());
        let same_name = crate::util::element_name(el)
            .is_some_and(|n| field.label.as_deref().is_some_and(|l| l.contains(n)));
        same_name && field.role == el.role && field.frame.is_some_and(|f| f.contains(center))
    }

    /// 一時停止を省いてよいかの判断に使う、焦点の入力欄。`type`（要素の指定なし）だけが読む。
    async fn focus_for(
        sh: &Shared,
        moved: Option<FocusMove>,
        cmd: &ParsedCommand,
        assessment: &Assessment,
    ) -> Result<Option<FocusedField>, NotRun> {
        let (true, Command::Type { .. }, Some(read)) =
            (assessment.pause, &cmd.command, sh.focus.clone())
        else {
            return Ok(None);
        };
        tokio::select! {
            biased;
            () = halted(&sh.stop, &sh.interrupt) => Err(NotRun::Halted),
            f = Self::read_focus(sh, moved, true, read) => Ok(f),
        }
    }

    /// 焦点の入力欄を読む。直前に焦点を動かしうるコマンドがあれば、そのあとに変化したフレームを
    /// [`FOCUS_FRAME_WAIT`] まで待つ。来なければ不明。クリックなら、画面ではなく、その点を含む1行の
    /// 欄に焦点が移るのを待つ（本文の欄なら、画面の変化も待つ）。読み取りは別のスレッドで、[`FOCUS_READ_TIMEOUT`] で打ち切る。
    async fn read_focus(
        sh: &Shared,
        moved: Option<FocusMove>,
        wait_frame: bool,
        read: FocusFn,
    ) -> Option<FocusedField> {
        let read_once = |read: FocusFn| async move {
            let read = tokio::task::spawn_blocking(move || read());
            tokio::time::timeout(FOCUS_READ_TIMEOUT, read)
                .await
                .ok()?
                .ok()?
        };
        let click = moved.and_then(|m| m.click);
        let under_click =
            |f: &FocusedField| click.is_none_or(|p| f.frame.is_some_and(|f| f.contains(p)));
        if click.is_some() {
            // クリックした点を含む1行の欄に焦点があれば、クリックは届いている。画面の変化は待たない。
            // 本文の欄は広く、前から焦点のあった本文の上に、別の欄が重なっていることがある。
            let moved_in = tokio::time::timeout(FOCUS_FRAME_WAIT, async {
                loop {
                    if let Some(f) = read_once(Arc::clone(&read)).await.filter(under_click) {
                        return f;
                    }
                    tokio::time::sleep(FOCUS_POLL).await;
                }
            })
            .await
            .ok()?;
            if moved_in.role != "AXTextArea" {
                return Some(moved_in);
            }
        }
        if let Some(m) = moved.filter(|m| wait_frame || m.click.is_some()) {
            // 外の動き(隣の動画など)は、焦点が移ったしるしにならない。
            tokio::time::timeout(FOCUS_FRAME_WAIT, async {
                let mut since = m.t;
                loop {
                    let f = sh.feed.wait_change_after(since, FOCUS_FRAME_WAIT).await?;
                    if f.changed_in_focus {
                        return Some(());
                    }
                    since = f.t;
                }
            })
            .await
            .ok()??;
        }
        read_once(read).await.filter(under_click)
    }

    /// `type #N` の #N が空で焦点がなければ、先に焦点だけを移す（`Auto` だけ）。移った欄を読めれば、
    /// 判定モデルを待たずに打てる。表の役割と名前で、近道に通りそうな欄だけにする。焦点を移すだけ
    /// なので判定は要らない（届き先の決まりは見る）。移せなければ何もしない。そのあとの判定と実行が、
    /// 理由を伝える。
    async fn focus_first(&mut self, cmd: &ParsedCommand) -> Result<(), NotRun> {
        let sh = self.sh;
        let Command::TypeElement { id, .. } = &cmd.command else {
            return Ok(());
        };
        let ready = sh.cfg.acts()
            && sh.focus.is_some()
            && sh.gate.may_take_fast_path(cmd)
            && self.can_act(&cmd.command).is_ok();
        let table = self.turn.table.clone();
        let Some(el) = table
            .as_deref()
            .filter(|t| ready && t.focused != Some(*id))
            .and_then(|t| t.get(*id))
            .filter(|e| e.enabled && is_empty_field(e) && crate::util::element_name(e).is_some())
        else {
            return Ok(());
        };
        let center = self.turn.mapping.to_global(el.rect.center());
        let held = self.sink.held();
        let receiver = sh.receiver.as_ref().and_then(|f| f());
        let keyboard = sh.keyboard.as_ref().and_then(|f| f());
        // 検索欄かどうか（`AXSubrole`）は表に載らない。ここでは検索欄だとみなして見込みを立て、
        // 打つ前に、読んだ欄で確かめる。
        let expected = FocusedField {
            role: el.role.clone(),
            subrole: (el.role == "AXTextField").then(|| "AXSearchField".to_owned()),
            label: crate::util::element_name(el).map(str::to_owned),
            named: true,
            keyboard_pid: receiver.as_ref().map(|r| r.pid),
            ..FocusedField::default()
        };
        let likely = sh.gate.fast_path(
            cmd,
            &self.run.judged_task(),
            &Situation {
                held: &held,
                receiver: receiver.as_ref(),
                keyboard: keyboard.as_ref(),
                focus: Some(&expected),
            },
        );
        if likely.is_none() {
            return Ok(());
        }
        let focus = ParsedCommand::canonical(Command::FocusElement { id: *id }, cmd.index);
        let (verdict, _) = self.finalize(&focus, Assessment::allow()).await?;
        if verdict.verdict != Verdict::Allow || self.superseded(&cmd.command) {
            return Ok(());
        }
        let frame = Arc::clone(&self.turn.frame);
        let mark = |run: &mut Run, t: f64| {
            run.last_dispatch_t = Some(t);
            run.focus_move = Some(FocusMove {
                t,
                click: Some(center),
            });
            run.publish();
        };
        let outcome = tokio::select! {
            biased;
            () = halted(&sh.stop, &sh.interrupt) => {
                mark(self.run, sh.clock.now());
                return Err(NotRun::Halted);
            }
            o = self.sink.execute(&focus, Some(&frame)) => o,
        };
        if outcome.ok() || outcome.injected {
            mark(self.run, outcome.posted_t.unwrap_or_else(|| sh.clock.now()));
        }
        if outcome.ok() {
            self.focused_first = Some(*id);
        }
        Ok(())
    }

    /// 利用者が承認した取り消せない操作を実行したら、繰り返さないように覚える。`ran` は入力が
    /// 送られたか、`cut_short` は途中で止められて、送られたかわからないか。
    fn note_approval(
        &mut self,
        cmd: &ParsedCommand,
        written: &str,
        verdict: &Assessment,
        ran: bool,
        cut_short: bool,
    ) {
        if !self.sh.cfg.acts() || !(ran || cut_short) {
            return;
        }
        if !(verdict.asked && verdict.irreversible) {
            // 新しい文を打ったら、次の送信や投稿の準備とみなす。結果を探すためのクリックや
            // スクロールでは、守りを外さない。
            if ran && cmd.command.typed_text().is_some() {
                self.run.approved_turn = None;
            }
            return;
        }
        // この返信で先に何か操作していたら、ターンの表は古いかもしれない。番号で指す要素は
        // 実行の直前に照合しているので、名前を信じてよい。
        let current = cmd.command.element_id().is_some() || self.turn.acts.len() <= 1;
        let name = target_name(&cmd.command, self.turn.table.as_deref())
            .filter(|_| current)
            .map(|n| format!(" [untrusted: {}]", vsa_grammar::quote(&n)))
            .unwrap_or_default();
        let what = if cmd.command.typed_text().is_some() {
            format!("{} (text hidden)", cmd.command.verb())
        } else {
            crate::util::cut(written, 80)
        };
        let unsure = if ran {
            ""
        } else {
            " (interrupted: may have run)"
        };
        push_capped(
            &mut self.run.approved,
            format!("{what}{name}{unsure}"),
            MAX_CONFIRMED,
        );
        self.run.approved_turn = Some(self.turn.n);
    }

    /// 一時停止か確認の質問で待つ間に、届き先が変わって（認証の画面が出た、別のアプリが前に
    /// 来た）、送ってはいけなくなったか。
    fn denied_after_waiting(&self, cmd: &ParsedCommand) -> Option<Assessment> {
        let sh = self.sh;
        if !sh.cfg.acts() {
            return None;
        }
        let held = self.sink.held();
        let receiver = sh.receiver.as_ref().and_then(|f| f());
        let keyboard = sh.keyboard.as_ref().and_then(|f| f());
        sh.gate.denied_now(
            cmd,
            &Situation {
                held: &held,
                receiver: receiver.as_ref(),
                keyboard: keyboard.as_ref(),
                focus: None,
            },
        )
    }

    /// `Autonomy::Auto`: 固定のルールなら尋ねるはずのコマンド
    /// （`Assessment::pause`）の前で、それを表示して `auto_pause` だけ待つ。
    /// その間にユーザーが止めるか、操作を取り戻せるようにする。`Err` は、
    /// その間に実行が止まったことを表し、コマンドを実行してはならない。
    /// 操作する実行でだけ行う。
    async fn auto_pause(&mut self, cmd: &ParsedCommand, verdict: &Assessment) -> Result<(), ()> {
        let sh = self.sh;
        let wait = sh.cfg.auto_pause;
        if !verdict.pause || verdict.verdict != Verdict::Allow || !sh.cfg.acts() || wait.is_zero() {
            return Ok(());
        }
        let reason = verdict
            .reason
            .split(" (autonomy auto")
            .next()
            .unwrap_or(&verdict.reason)
            .to_owned();
        sh.presenter.pausing(cmd, &reason, wait.as_secs_f64());
        sh.log(
            kinds::AUTO_PAUSE,
            json!({ "turn": self.turn.n, "line": cmd.line, "reason": reason, "seconds": wait.as_secs_f64() }),
        );
        tokio::select! {
            biased;
            () = halted(&sh.stop, &sh.interrupt) => Err(()),
            () = sh.wrap_up.wait_set() => Err(()),
            () = tokio::time::sleep(wait) => if sh.halted() { Err(()) } else { Ok(()) },
        }
    }

    /// コマンドを判定した画面が、いまも同じ画面かどうか。
    ///
    /// 不変条件: リスクが画面で決まるコマンド
    /// （[`Command::judged_on_screen`]）は、そのために判定した画面でしか
    /// 実行しない。これは、判定のあと、実行の前に、操作する実行で呼ばれる
    /// （dry-run は画面を変えない）。
    ///
    /// - 「いま」の画面は、gate が尋ねたときは、ユーザーが答えたあとの画面が写って
    ///   いると分かっている最初のフレーム（`answered_t`）、そうでなければ最新のフレーム。
    ///   そのようなフレームがなければ [`Screen::Unconfirmed`]。
    /// - `judged` と同じフレームなら [`Screen::AsJudged`]。
    /// - それ以外は、コマンドの対象の点（drag なら両端）の周りの画面を比べる。
    ///   点のないコマンド（キーの press）は、フレーム全体を `replan_min_area` と比べる。
    ///
    /// 待つ時間は、アプリの応答のタイムアウトを超えず、プロンプトのあとに限る。
    async fn screen_still_as_judged(
        &mut self,
        cmd: &Command,
        judged: &SharedFrame,
        asked: bool,
        answered_t: f64,
    ) -> Result<Screen, NotRun> {
        let sh = self.sh;
        let now = if asked {
            tokio::select! {
                biased;
                () = halted(&sh.stop, &sh.interrupt) => return Err(NotRun::Halted),
                f = fresh_frame(sh, answered_t) => f,
            }
        } else {
            sh.feed.newest()
        };
        let Some(now) = now else {
            return Ok(Screen::Unconfirmed);
        };
        if now.seq == judged.seq {
            return Ok(Screen::AsJudged);
        }
        let points = screen_points(cmd);
        let min_area = sh.cfg.replan_min_area;
        let (before, after) = (Arc::clone(judged), Arc::clone(&now));
        let compare = tokio::task::spawn_blocking(move || {
            if points.is_empty() {
                inspect::changed_area(&before, &after) >= min_area
            } else {
                inspect::region_changed(&before, &after, &points)
            }
        });
        let changed = tokio::select! {
            biased;
            () = halted(&sh.stop, &sh.interrupt) => return Err(NotRun::Halted),
            r = compare => r.unwrap_or(true),
        };
        Ok(if changed {
            Screen::Changed(now)
        } else {
            Screen::AsJudged
        })
    }

    /// 許可されたコマンドを実行する（または、何をするはずかを見せる）。そして
    /// タイミング、モデルのコンテキスト、ログ、presenter に記録する。
    async fn run_and_record(
        &mut self,
        cmd: &ParsedCommand,
        written: &str,
        verdict: &Assessment,
        mut timing: ActionTiming,
    ) {
        let sh = self.sh;
        let performed = self.perform(cmd).await;
        let cut_short = performed.is_none();
        let outcome = performed.unwrap_or_else(|| {
            ExecOutcome::failed(if sh.stop.is_stopped() {
                ExecError::Stopped
            } else {
                ExecError::Interrupted
            })
        });
        if cut_short {
            self.on_halt();
        }
        let dispatched = outcome
            .posted_t
            .unwrap_or_else(|| sh.clock.now())
            .max(timing.line_done_t);
        timing.dispatched_t = Some(dispatched);
        timing.via = Some(outcome.via);
        // その場で打った文は、Tab も Return も含まないので、焦点を動かさない。
        if cmd.command.may_move_focus() && !self.in_place {
            let click = match &cmd.command {
                Command::Click { at, .. } | Command::Double { at } => Some(*at),
                Command::Drag { to, .. } => Some(*to),
                _ => None,
            };
            self.run.focus_move = Some(FocusMove {
                t: dispatched,
                click: click.map(|p| self.turn.mapping.to_global(p)),
            });
        }
        if cmd.command.is_mutating() {
            self.run.last_dispatch_t = Some(dispatched);
            self.run.last_was_plain_type = cmd
                .command
                .typed_text()
                .is_some_and(|t| !vsa_types::text_presses_keys(t));
            self.turn.mutated = true;
            self.turn.acts.push(cmd.as_written().to_owned());
        }
        let finished = outcome.error.is_none() && !cut_short;
        if finished
            && matches!(cmd.command, Command::Open { .. })
            && sh.cfg.acts()
            && outcome.via != Via::DryRun
        {
            let mut since = outcome.posted_t.unwrap_or(dispatched);
            if self.turn.frame.seq == UNSEEN_SEQ {
                // 画面を見ずに開いた。最初の1枚が開いたあとに撮ったものなら、それは比べる
                // 元であって、アプリの反応ではない。
                let first = tokio::select! {
                    biased;
                    () = halted(&sh.stop, &sh.interrupt) => None,
                    f = sh.feed.wait_first(chain::OPEN_SETTLE_MAX) => f,
                };
                since = first.map_or(since, |f| f.t.max(since));
            }
            let already_front = matches!(&cmd.command, Command::Open { name }
                if !vsa_types::url::is_web_url(name)
                    && sh.frontmost_app.as_ref().and_then(|f| f()).is_some_and(|f| same_app(name, &f)));
            let first = if already_front {
                chain::FRONT_FIRST_WINDOW
            } else {
                chain::OPEN_SETTLE_MAX
            };
            let settled = tokio::select! {
                biased;
                () = halted(&sh.stop, &sh.interrupt) => {
                    self.on_halt();
                    None
                }
                d = settle_quiet(sh, since, chain::OPEN_SETTLE_MAX, Some(first)) => Some(d),
            };
            self.settled = settled.map(|d| u64::try_from(d.spent.as_millis()).unwrap_or(u64::MAX));
            if let (Some(d), Command::Open { name }) = (settled, &cmd.command) {
                let front = sh.frontmost_app.as_ref().and_then(|f| f());
                let receiver = sh.receiver.as_ref().and_then(|f| f());
                self.open_keys = Some(chain::keys_after_open(
                    name,
                    d.saw_change,
                    front.as_deref(),
                    receiver.as_ref(),
                ));
            }
        }
        self.run.retype.ran(&cmd.command, finished);
        let acted = finished && cmd.command.is_mutating() && outcome.via != Via::DryRun;
        if acted {
            push_capped(&mut self.run.acted, written.to_owned(), MAX_CONFIRMED);
        }
        let status = status_text(verdict, &outcome);
        if verdict.verdict == Verdict::Confirm {
            // gate が尋ねられなかった（live でない）。status は、live の
            // 実行が何をするかを表す。
            sh.log(
                kinds::WOULD_ASK,
                json!({ "turn": self.turn.n, "line": cmd.line, "reason": verdict.reason }),
            );
        }
        self.run.confirm(format!(
            "{written}{} ({status})",
            target_label(&cmd.command, self.turn.table.as_deref())
        ));
        if acted {
            self.run.acted_at = self.run.confirmed_total;
        }
        self.note_approval(cmd, written, verdict, acted || outcome.injected, cut_short);
        let events: Vec<String> = outcome
            .events
            .iter()
            .filter(|e| !e.is_sleep())
            .map(ToString::to_string)
            .collect();
        let mut record = json!({
            "turn": self.turn.n,
            "index": timing.index,
            "line": cmd.line,
            "written": written,
            "verdict": verdict.verdict.name(),
            "risk": verdict.risk,
            "status": status,
            "via": outcome.via.name(),
            "injected": outcome.injected,
            "events": events,
            "clocks": timing.format(),
        });
        if let Some((requested, actual)) = self.waited.take() {
            record["wait_requested_ms"] = json!(requested);
            record["wait_actual_ms"] = json!(actual);
        }
        if let Some(ms) = self.settled.take() {
            record["settle_ms"] = json!(ms);
        }
        sh.log(kinds::COMMAND, record);
        if cut_short {
            sh.log(
                kinds::SKIPPED,
                json!({ "turn": self.turn.n, "line": cmd.line, "reason": status }),
            );
        }
        // `say` の行は、`Presenter::say` ですでに表示済み。
        if !matches!(cmd.command, Command::Say { .. }) {
            sh.presenter.command(cmd, verdict, &outcome);
        }
        if outcome.error.is_none() {
            match &cmd.command {
                Command::Open { name } => {
                    // URL はブラウザで開く。`done` のときに最前面で
                    // 探すべき、その名前のアプリはない。
                    self.run.opened = (!vsa_types::url::is_web_url(name)).then(|| name.clone());
                    if chain::open_needs_look(
                        &cmd.command,
                        sh.cfg.mode == Mode::Drive,
                        sh.cfg.acts(),
                    ) {
                        self.after_open = Some(AfterOpen {
                            line: written.to_owned(),
                            keys: self
                                .open_keys
                                .take()
                                .unwrap_or_else(|| Err("the screen was not checked".to_owned())),
                        });
                    }
                }
                Command::Scroll { dx, dy, .. } => self.run.scrolled = Some((dispatched, *dx, *dy)),
                _ => {}
            }
        }
        if let Some(e) = &outcome.error {
            timing.error = Some(e.to_string());
            if !cut_short {
                self.abort.set();
                self.run.feedback(format!(
                    "{written} failed: {e}. The rest of that reply was not run."
                ));
            }
        }
        let typed = matches!(
            cmd.command,
            Command::Type { .. } | Command::TypeElement { .. }
        );
        if typed && finished && sh.cfg.acts() && outcome.via != Via::DryRun {
            self.run.typed_checks.push(self.run.timings.len());
            if let Some(text) = cmd.command.typed_text() {
                push_capped(&mut self.run.typed, text.to_owned(), MAX_CONFIRMED);
            }
        }
        self.finish(timing);
    }

    /// 画面を見直さないと続けられないコマンド。実行せず、返信の残りも実行しない。
    fn skip_for_look(
        &mut self,
        cmd: &ParsedCommand,
        written: &str,
        reason: &str,
        feedback: String,
        mut timing: ActionTiming,
    ) {
        self.abort.set();
        timing.dispatched_t = Some(self.sh.clock.now().max(timing.line_done_t));
        self.run.confirm(format!("{written} ({reason})"));
        self.run.feedback(feedback);
        self.sh.log(
            kinds::SKIPPED,
            json!({ "turn": self.turn.n, "line": cmd.line, "reason": reason }),
        );
        self.sh.presenter.refused(written, reason);
        self.finish(timing);
    }

    /// 次の指示が来ていて、`cmd` を始めてはいけない。`done` と `release` は入力を送らず、
    /// 結末を記録するか押したものを離すだけなので、続けてよい。
    fn superseded(&self, cmd: &Command) -> bool {
        self.sh.wrap_up.is_set() && !matches!(cmd, Command::Done { .. } | Command::Release(_))
    }

    /// 次の指示が来たので始めなかったコマンド。返信の残りも実行しない。
    fn not_run_superseded(&mut self, cmd: &ParsedCommand, written: &str, mut timing: ActionTiming) {
        self.abort.set();
        self.run.superseded = true;
        timing.dispatched_t = Some(self.sh.clock.now().max(timing.line_done_t));
        self.run.confirm(format!("{written} (not run: superseded)"));
        self.sh.log(
            kinds::SKIPPED,
            json!({ "turn": self.turn.n, "line": cmd.line, "reason": "superseded" }),
        );
        self.sh.presenter.refused(written, "not run: superseded");
        self.finish(timing);
    }

    /// 利用者が操作を引き継いだあと、それまでに打ち終えたテキストをもう一度打とうとした。
    /// 実行せず、返信の残りも実行しない。実行は利用者に尋ねて終える(ループが見る)。
    /// 利用者が投稿や送信を取り消したのかもしれず、作り直してはいけないためである。
    fn repeat_after_takeover(
        &mut self,
        cmd: &ParsedCommand,
        written: &str,
        mut timing: ActionTiming,
    ) {
        self.abort.set();
        timing.dispatched_t = Some(self.sh.clock.now().max(timing.line_done_t));
        let reason = "not run: already typed before the user took over";
        self.run.confirm(format!("{written} ({reason})"));
        self.run.repeat_refused = Some(written.to_owned());
        self.run.refused = true;
        self.sh.log(
            kinds::SKIPPED,
            json!({ "turn": self.turn.n, "line": cmd.line, "reason": reason }),
        );
        self.sh.presenter.refused(written, reason);
        self.finish(timing);
    }

    /// 直前に打ったのと同じテキストを、その間に欄を変えずにまた打とうとした
    /// ([`crate::retype`])。実行せず、欄を見るよう返す。返信の残りも実行しない。
    /// 次に同じ行が来れば実行する。
    fn already_typed(&mut self, cmd: &ParsedCommand, written: &str, mut timing: ActionTiming) {
        self.abort.set();
        timing.dispatched_t = Some(self.sh.clock.now().max(timing.line_done_t));
        let reason = "not run: the same text was just typed";
        self.run.confirm(format!("{written} ({reason})"));
        self.run.feedback(format!(
            "{written} and rest skipped: same text was just typed in this field. Check it first; \
             if present, press return/submit (or cmd+a to replace). Repeat line only if intended."
        ));
        self.sh.log(
            kinds::SKIPPED,
            json!({ "turn": self.turn.n, "line": cmd.line, "reason": reason }),
        );
        self.sh.presenter.refused(written, reason);
        self.finish(timing);
    }

    /// 直前の2ターンで、画面を変えずに同じ操作が走った([`crate::repeat`])。
    /// この行も、返信の残りも実行しない。
    fn repeated(&mut self, cmd: &ParsedCommand, written: &str, mut timing: ActionTiming) {
        self.run.refused = true;
        // 返信の残りは、この行が実行された前提で書かれている。
        self.abort.set();
        timing.dispatched_t = Some(self.sh.clock.now().max(timing.line_done_t));
        self.turn.repeat_skipped += 1;
        let reason = crate::repeat::SKIPPED;
        self.run.confirm(format!("{written} ({reason})"));
        self.sh.log(
            kinds::SKIPPED,
            json!({ "turn": self.turn.n, "line": cmd.line, "reason": reason }),
        );
        self.sh.presenter.refused(written, reason);
        self.finish(timing);
    }

    /// gate がコマンドを拒否した。
    fn denied(
        &mut self,
        cmd: &ParsedCommand,
        written: &str,
        verdict: &Assessment,
        mut timing: ActionTiming,
    ) {
        self.run.refused = true;
        timing.dispatched_t = Some(self.sh.clock.now().max(timing.line_done_t));
        if verdict.asked {
            // 利用者が許可しなかった。返信の残りは、この行が実行された前提で書かれて
            // いるので実行せず、実行も終える(Freefall の `stops_on_refused_line`)。
            self.abort.set();
            self.run.declined = Some(written.to_owned());
        }
        self.run
            .confirm(format!("{written} (denied: {})", verdict.reason));
        self.sh.log(
            kinds::DENIED,
            json!({ "turn": self.turn.n, "line": cmd.line, "reason": verdict.reason }),
        );
        self.sh.presenter.command(cmd, verdict, &noop());
        self.finish(timing);
    }

    /// `cmd` を、この返信の前の操作が反映されたあとに撮ったフレームで
    /// 判定しなければならないか（[`Command::judged_on_screen`] を参照）。
    /// 操作する実行でだけ。そうでなければ、画面は変わらない。
    fn judged_after_action(&self, cmd: &Command) -> bool {
        self.checks_screen(cmd) && self.turn.mutated
    }

    /// `cmd` を、判定した画面でしか実行してはならないか
    /// （[`Self::screen_still_as_judged`]）。画面で判定するコマンドで、操作する実行のとき。
    /// `Auto` も同じにする。返信の前の画面で判定すると、1つ目のクリックが開いた削除の
    /// ダイアログの「削除」を、2つ目のクリックが確認なしで押しうるためである。
    /// ただし `Auto` では、改行のない文字の入力は待たずに実行する（ふつうの欄への入力は
    /// 取り消せない操作ではない。改行は固定のルールが一時停止にする）。
    fn checks_screen(&self, cmd: &Command) -> bool {
        // 画面を見ずに実行してよいと決めたコマンドには、比べる画面がない。
        let unseen = self.turn.frame.seq == UNSEEN_SEQ;
        if !self.sh.cfg.acts() || !cmd.judged_on_screen() || unseen {
            return false;
        }
        if self.sh.cfg.asks() {
            return true;
        }
        !matches!(cmd, Command::Type { text } | Command::TypeElement { text, .. }
            if !text.contains(['\n', '\r']))
    }

    /// 実行しないコマンドと、その理由を記録する。
    fn not_run(&mut self, cmd: &ParsedCommand, written: &str, why: NotRun, timing: ActionTiming) {
        match why {
            NotRun::Halted => self.skip(cmd, written),
            NotRun::DropRest(why) => self.drop_rest(cmd, written, &why, timing),
            NotRun::AfterPrompt(why) => self.not_run_after_prompt(cmd, written, why, timing),
        }
    }

    /// 承認されたが実行されなかったコマンド。ユーザーに尋ねている間に画面が
    /// 変わった、または画面が写ったフレームがなかった。返信の残りも
    /// 実行しない。承認は残さない。もう一度書かれたら、判定し直して
    /// 尋ね直す。
    fn not_run_after_prompt(
        &mut self,
        cmd: &ParsedCommand,
        written: &str,
        why: Recheck,
        mut timing: ActionTiming,
    ) {
        let around = if screen_points(&cmd.command).is_empty() {
            ""
        } else {
            " around it"
        };
        let (short, long) = match why {
            Recheck::Unconfirmed => (
                "skipped: no new screenshot confirmed the screen after you were asked".to_owned(),
                "no new screenshot confirmed the screen after the user was asked".to_owned(),
            ),
            Recheck::Changed => (
                format!("skipped: the screen{around} changed while you were asked"),
                format!("the screen{around} changed while the user was asked"),
            ),
        };
        self.abort.set();
        timing.dispatched_t = Some(self.sh.clock.now().max(timing.line_done_t));
        self.run.confirm(format!("{written} ({short})"));
        self.run.feedback(format!(
            "{written} approved but skipped ({long}); rest skipped. Re-emit if still right on new \
             screenshot (user will be asked again)."
        ));
        self.sh.log(
            kinds::SKIPPED,
            json!({ "turn": self.turn.n, "line": cmd.line, "reason": short }),
        );
        self.sh.presenter.refused(written, &short);
        self.finish(timing);
    }

    /// このコマンドと返信の残りは実行しない（返信の座標が指す画面が
    /// 動いた）。
    fn drop_rest(
        &mut self,
        cmd: &ParsedCommand,
        written: &str,
        why: &str,
        mut timing: ActionTiming,
    ) {
        self.abort.set();
        timing.dispatched_t = Some(self.sh.clock.now().max(timing.line_done_t));
        let reason = format!("skipped: {why}");
        self.run.confirm(format!("{written} ({reason})"));
        self.run.feedback(format!(
            "{written} and the rest of that reply were not run: {why}."
        ));
        self.sh.log(
            kinds::SKIPPED,
            json!({ "turn": self.turn.n, "line": cmd.line, "reason": reason }),
        );
        self.sh.presenter.refused(written, &reason);
        self.finish(timing);
    }

    /// コマンドが入力を投稿するはずで、フロントエンドがエージェントはいま
    /// 操作してはならないと言っているときは `Err`（Secure Input はキーを
    /// kill switch から隠す）。操作する実行でだけ検査する。`wait` は何も
    /// 投稿せず、`release` はエージェントが押しているものを離すだけ。
    fn can_act(&self, cmd: &Command) -> Result<(), String> {
        let posts = !matches!(
            cmd,
            Command::Say { .. }
                | Command::Note { .. }
                | Command::Task(_)
                | Command::Done { .. }
                | Command::Inspect { .. }
                | Command::Wait { .. }
                | Command::Release(_)
        ) && !cmd.is_show();
        match &self.sh.can_act {
            Some(check) if posts && self.sh.cfg.acts() => check(),
            _ => Ok(()),
        }
    }

    /// エージェントはいま操作してはならない。押されている入力を離し、
    /// このコマンドを飛ばして、ターンを終わらせる。
    fn blocked(&mut self, cmd: &ParsedCommand, written: &str, why: &str, timing: ActionTiming) {
        release(&mut *self.sink, &self.sh.release_report());
        self.drop_rest(cmd, written, why, timing);
    }

    fn refuse(&mut self, refusal: Refusal, written: &str, mut timing: ActionTiming) {
        timing.dispatched_t = Some(self.sh.clock.now().max(timing.line_done_t));
        timing.verdict = Some(Verdict::Deny);
        match refusal {
            Refusal::Guide => {
                self.run
                    .confirm(format!("{written} (refused: guide mode never acts)"));
                self.run.feedback(format!(
                    "{written} refused: Guide mode never acts. Use point/circle/arrow instead."
                ));
                self.sh.log(
                    kinds::GUIDE_REFUSED,
                    json!({ "turn": self.turn.n, "line": written }),
                );
                self.sh.presenter.refused(written, "guide mode never acts");
            }
            Refusal::Background if self.turn.refused => {
                self.run
                    .confirm(format!("{written} (skipped: an earlier line was refused)"));
                self.sh
                    .presenter
                    .refused(written, "skipped: an earlier line was refused");
            }
            Refusal::Background => {
                self.turn.refused = true;
                self.run
                    .confirm(format!("{written} (refused: background mode)"));
                self.run.feedback(format!(
                    "{written} refused: Background mode refuses system shortcuts. Use open \"App \
                     Name\". Rest of turn skipped."
                ));
                self.sh.log(
                    kinds::BACKGROUND_REFUSED,
                    json!({ "turn": self.turn.n, "line": written }),
                );
                self.sh
                    .presenter
                    .refused(written, "background mode: system shortcuts do nothing");
            }
        }
        self.finish(timing);
    }

    /// 許可されたコマンドを実行する。`None` は、stop や割り込みがシンクの
    /// コマンドを途中で打ち切ったこと（その future は drop された）。
    async fn perform(&mut self, cmd: &ParsedCommand) -> Option<ExecOutcome> {
        let outcome = match &cmd.command {
            Command::Say { text } => {
                self.sh.presenter.say(text);
                self.run.said(text);
                noop()
            }
            Command::Note { text } => {
                self.tasks.note(text);
                noop()
            }
            Command::Task(op) => {
                self.task_op(op);
                noop()
            }
            Command::Done { summary } => {
                let summary = summary.trim();
                self.turn.done_summary = Some(if summary.is_empty() {
                    "done".to_owned()
                } else {
                    summary.to_owned()
                });
                noop()
            }
            Command::Inspect { rect } => {
                self.inspect(*rect).await;
                noop()
            }
            c if c.is_show() => self.show(c),
            Command::Wait { ms } if self.sh.cfg.acts() => return self.wait_stable(cmd, *ms).await,
            c => {
                self.sh.presenter.acting(cmd);
                if let Some(p) = pointer_target(c) {
                    self.sh
                        .presenter
                        .target(self.turn.mapping.to_global(p), c.verb());
                }
                let sh = self.sh;
                let frame = Arc::clone(&self.turn.frame);
                let mut cmd = cmd.clone();
                if self.in_place
                    && let Command::TypeElement { text, .. } = cmd.command
                {
                    cmd.command = Command::Type { text };
                }
                return tokio::select! {
                    biased;
                    () = halted(&sh.stop, &sh.interrupt) => None,
                    o = self.sink.execute(&cmd, Some(&frame)) => Some(o),
                };
            }
        };
        Some(outcome)
    }

    /// `wait N`: 画面が落ち着くまで、最大 N ミリ秒待つ。待った実際の時間は
    /// 記録に残す。シンクには、待ち終えた `wait 0` として渡す。
    async fn wait_stable(&mut self, cmd: &ParsedCommand, ms: u32) -> Option<ExecOutcome> {
        let sh = self.sh;
        let since = self.run.last_dispatch_t.unwrap_or_else(|| sh.clock.now());
        let max = std::time::Duration::from_millis(u64::from(ms));
        let spent = tokio::select! {
            biased;
            () = halted(&sh.stop, &sh.interrupt) => return None,
            d = settle_quiet(sh, since, max, None) => d,
        };
        let actual = u64::try_from(spent.spent.as_millis()).unwrap_or(u64::MAX);
        if spent.spent < max && !spent.saw_change {
            self.idle_wait = Some(cmd.as_written().to_owned());
        }
        self.waited = Some((ms, actual));
        let mut forwarded = cmd.clone();
        forwarded.command = Command::Wait { ms: 0 };
        let frame = Arc::clone(&self.turn.frame);
        let mut outcome = tokio::select! {
            biased;
            () = halted(&sh.stop, &sh.interrupt) => return None,
            o = self.sink.execute(&forwarded, Some(&frame)) => o,
        };
        for e in &mut outcome.events {
            if let vsa_types::OsEvent::Sleep { ms } = e {
                *ms = u32::try_from(actual).unwrap_or(u32::MAX);
            }
        }
        Some(outcome)
    }

    fn task_op(&mut self, op: &TaskOp) {
        let note = match op {
            TaskOp::Add { text } => {
                let t = self.tasks.add(text, false);
                format!("task #{} added ({})", t.id, t.status)
            }
            TaskOp::Activate { id } => match self.tasks.activate(*id) {
                Some(_) => format!("task #{id} activated"),
                None => format!("task #{id} not found"),
            },
            TaskOp::Done { id } => match self.tasks.done(*id) {
                Some(_) => format!("task #{id} done"),
                None => format!("task #{id} not found"),
            },
        };
        self.run.feedback(note);
    }

    /// 最新のフレーム（サイズが変わったときはターンのフレーム）を切り抜き、
    /// 次のターンに添付する。
    async fn inspect(&mut self, rect: vsa_types::Rect) {
        let frame = self
            .sh
            .feed
            .newest()
            .filter(|f| f.width == self.turn.frame.width && f.height == self.turn.frame.height)
            .unwrap_or_else(|| Arc::clone(&self.turn.frame));
        let crop = tokio::task::spawn_blocking(move || inspect::crop(&frame, rect)).await;
        let where_ = format!("{} {} {} {}", rect.x, rect.y, rect.w, rect.h);
        match crop {
            Ok(Ok(img)) => {
                self.run.attach(Arc::new(img));
                self.run.feedback(format!(
                    "inspect {where_}: zoomed image attached (second image)"
                ));
            }
            Ok(Err(e)) => self.run.feedback(format!("inspect {where_} failed: {e}")),
            Err(e) => self.run.feedback(format!("inspect {where_} failed: {e}")),
        }
    }

    /// show コマンドは、presenter にグローバルなポイントで描く。
    fn show(&mut self, cmd: &Command) -> ExecOutcome {
        let m = self.turn.mapping;
        let p = &self.sh.presenter;
        match cmd {
            Command::PointAt { at, label } => {
                p.target(m.to_global(*at), label.as_deref().unwrap_or(""));
            }
            Command::PointElement { id, label } => {
                let Some(el) = self.turn.table.as_deref().and_then(|t| t.get(*id)) else {
                    return ExecOutcome::failed(ExecError::UnknownElement(*id));
                };
                let label = point_label(label.as_deref(), el);
                p.target(m.to_global(el.rect.center()), &label);
            }
            Command::Circle { center, radius } => {
                let r = f64::from(*radius);
                let (rx, ry) = m.scale_delta(r, r);
                p.ink(Ink::Circle {
                    center: m.to_global(*center),
                    radius: (rx + ry) / 2.0,
                });
            }
            Command::Arrow { from, to } => p.ink(Ink::Arrow {
                from: m.to_global(*from),
                to: m.to_global(*to),
            }),
            Command::Highlight { rect } => {
                let (width, height) = m.scale_delta(f64::from(rect.w), f64::from(rect.h));
                p.ink(Ink::Highlight {
                    origin: corner(&m, vsa_types::Point::new(rect.x, rect.y)),
                    width,
                    height,
                });
            }
            Command::Clear => p.clear(),
            _ => return noop(),
        }
        overlay()
    }
}

/// 判定から実行までの間に（確認なしに）画面が変わったコマンドを、新しい画面で
/// 判定し直す回数。これを超えたら、返信の残りと一緒に捨てる。
/// この検査が実行を引き止めるのは、decider を数回呼ぶ時間までに抑える。
const MAX_REJUDGE: u32 = 2;

/// 操作のあとに画面で判定したコマンドが、実行されなかった理由。
const NO_SCREENSHOT: &str = "no screenshot showed the screen after the last action";

/// [`Dispatcher::screen_still_as_judged`] が見つけたもの。
enum Screen {
    /// コマンドを判定した画面は、いまも同じ画面。実行する。
    AsJudged,
    /// 変わった。これが最新のフレーム。
    Changed(SharedFrame),
    /// 画面が写ったフレームがなかった（プロンプトがあれば、そのあとで）。
    Unconfirmed,
}

/// 承認されたコマンドが実行されなかった理由。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Recheck {
    /// ユーザーに尋ねている間に、画面が変わった。
    Changed,
    /// 答えのあとの画面を確認したフレームがなかった。
    Unconfirmed,
}

/// コマンドが実行されない理由。
enum NotRun {
    /// 実行が止まりかけている、またはユーザーが操作を取り戻した。
    Halted,
    /// このコマンドと返信の残りを、この理由で捨てる。
    DropRest(String),
    /// ユーザーは承認したが、画面が保たれなかった。
    AfterPrompt(Recheck),
}

/// ポインタのコマンドを実行するために、周りが変わっていてはならない点。
/// その対象と、drag の両端。キーの press では空。
fn screen_points(cmd: &Command) -> Vec<Point> {
    let mut points: Vec<Point> = pointer_target(cmd).into_iter().collect();
    if let Command::Drag { to, .. } = cmd {
        points.push(*to);
    }
    points
}

/// 履歴の行に添える、`#N` の対象の名前（` [untrusted: button "次の日"]`。アプリの文字）。`#N` の番号は
/// ターンごとに振り直されるので、番号だけでは前に何を押したのかがモデルにわからない。
/// 実行したターンの表から引く。`#N` でない行と、表にない番号では空。
pub(crate) fn target_label(cmd: &Command, table: Option<&ElementTable>) -> String {
    cmd.element_id()
        .and_then(|id| table?.get(id))
        .map(|el| format!(" [untrusted: {}]", describe_element(el, 40)))
        .unwrap_or_default()
}
