//! 実行ループ。完了する、尋ねる、ターンか時間を使い切る、または stop されるまで、ターンを回す。

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};
use vsa_grammar::instant::{self, InstantError, Intent, LastScroll};
use vsa_grammar::{ParserConfig, parse_line};
use vsa_types::{
    Activity, AgentState, Command, CommandSink, CoordinateSpace, Decider, ElementSource, EventLog,
    FrameFeed, InterruptFlag, Mapping, Mode, Parsed, ParsedCommand, Presenter, Provider,
    SafetyGate, SessionClock, SharedFrame, StopFlag, Verdict,
};

use crate::config::{
    BrainConfig, BrainDeps, CanActFn, CursorFn, FocusFn, FrontmostAppFn, ReceiverFn,
};
use crate::decide::{app_check, step_done};
use crate::dispatch::Dispatcher;
use crate::inbox::{INBOX_CAP, Inbox};
use crate::log::kinds;
use crate::prompt::{Earlier, earlier_lines, follow_up_of};
use crate::result::{RunResult, RunStatus};
use crate::run::{
    DoneChecked, Run, fill_app_responses, settle, settle_after_input, shows_screen_after,
};
use crate::summary::RunStats;
use crate::tasks::TaskStore;
use crate::timing::ActionTiming;
use crate::turn::{Observed, Queued, Step, Turn, TurnEnd, read_table, step_turn};
use crate::util::{
    Pauses, ReleaseReport, SinkGuard, cut, deadline_after, halted, one_line, push_capped, secs,
    until_deadline,
};

/// 実行のどの部分も読むだけで、誰も書き換えないもの。
pub(crate) struct Shared {
    pub provider: Arc<dyn Provider>,
    pub decider: Option<Arc<dyn Decider>>,
    pub feed: Arc<dyn FrameFeed>,
    pub gate: Arc<dyn SafetyGate>,
    pub clock: SessionClock,
    pub stop: StopFlag,
    pub interrupt: InterruptFlag,
    pub presenter: Arc<dyn Presenter>,
    pub log: Arc<dyn EventLog>,
    pub elements: Option<Arc<dyn ElementSource>>,
    pub activity: Option<Arc<dyn Activity>>,
    pub cursor: Option<CursorFn>,
    pub frontmost_app: Option<FrontmostAppFn>,
    pub receiver: Option<ReceiverFn>,
    pub can_act: Option<CanActFn>,
    pub keyboard: Option<ReceiverFn>,
    pub focus: Option<FocusFn>,
    /// 区切りフラグ([`BrainDeps::wrap_up`])。
    pub wrap_up: InterruptFlag,
    pub cfg: BrainConfig,
    /// プランナーが座標を書く座標系。
    pub space: CoordinateSpace,
    /// この実行で確認のプロンプトに費やした時間（実行の時間には数えない）。
    pub pauses: Pauses,
    /// この実行で最新の decider のエラー。`done` を検証できなかったときに、
    /// 結果に使う。
    pub decision_error: Mutex<Option<String>>,
    /// 今の実行の、数字だけのイベント。`run_summary` を計算するために使う。
    pub trace: Mutex<Vec<Value>>,
}

impl Shared {
    pub(crate) fn log(&self, kind: &str, fields: Value) {
        if let Some(lean) = crate::summary::lean_event(kind, &fields, self.clock.now()) {
            let mut trace = self.trace.lock().unwrap_or_else(|e| e.into_inner());
            if kind == kinds::RUN_START {
                trace.clear();
            }
            trace.push(lean);
        }
        self.log.event(kind, fields);
    }

    /// 離した入力を報告する先。
    pub(crate) fn release_report(&self) -> ReleaseReport {
        ReleaseReport {
            log: Arc::clone(&self.log),
            presenter: Arc::clone(&self.presenter),
            live: self.cfg.live,
        }
    }

    /// decider がつながっていて、画面を見るなら true。
    pub(crate) fn decider_sees_screen(&self) -> bool {
        self.decider.as_ref().is_some_and(|d| d.sees_screen())
    }

    pub(crate) fn set_decision_error(&self, error: Option<String>) {
        *self
            .decision_error
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = error;
    }

    fn decision_error(&self) -> Option<String> {
        self.decision_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// kill switch が作動した、またはユーザーが操作を取り戻した。
    pub(crate) fn halted(&self) -> bool {
        self.stop.is_stopped() || self.interrupt.is_set()
    }
}

/// `fut`。先に実行が stop されるか、ユーザーが操作を取り戻したときは `None`
/// （フラグはポーリングせず、await で待つ）。
async fn unless_halted<F: Future>(sh: &Shared, fut: F) -> Option<F::Output> {
    tokio::select! {
        biased;
        () = halted(&sh.stop, &sh.interrupt) => None,
        v = fut => Some(v),
    }
}

/// ターンの操作を [`crate::repeat`] に数える。`acts` は、そのターンで実行した操作の行、
/// 繰り返しとして飛ばした行の数、ターンが見たフレームの時刻。そのフレームより後に変化した
/// フレームがなければ、画面は変わらなかった。操作しない実行(ドライラン)は画面が変わらない
/// ので数えない。実行を終えるなら true。
async fn count_repeats(
    sh: &Shared,
    run: &mut Run,
    result: &mut RunResult,
    (acts, skipped, seen_t): &(Vec<String>, u32, f64),
) -> bool {
    if !sh.cfg.acts() {
        return false;
    }
    if acts.is_empty() && *skipped > 0 {
        // 操作がすべて、3回目の写しとして止められた。
        result.fail(
            RunStatus::Error,
            "Stopped: the same actions kept repeating without progress".to_owned(),
        );
        return true;
    }
    if acts.is_empty() {
        return false;
    }
    let changed = sh
        .feed
        .wait_change_after(*seen_t, Duration::ZERO)
        .await
        .is_some();
    if run.repeats.end_turn(acts.clone(), changed) == Some(1) {
        run.feedback(crate::repeat::repeat_feedback(acts));
    }
    false
}

/// `fut`。先に実行が stop されたときは `None`。
async fn unless_stopped<F: Future>(sh: &Shared, fut: F) -> Option<F::Output> {
    tokio::select! {
        biased;
        () = sh.stop.stopped() => None,
        v = fut => Some(v),
    }
}

/// プランナーのループ。1 つの brain が 1 つのセッションを担当する。タスクの保存先、
/// 書き起こし、最後の即時スクロールは、実行をまたいで残る。それ以外は
/// 実行ごとに作り直す。
pub struct Brain {
    sh: Arc<Shared>,
    sink: Box<dyn CommandSink>,
    tasks: TaskStore,
    transcript: Vec<String>,
    inbox_tx: mpsc::Sender<String>,
    inbox_rx: mpsc::Receiver<String>,
    last_scroll: Option<LastScroll>,
    /// 次の実行のコンテキストに入れる前の指示([`Brain::set_earlier`])。
    earlier: Vec<Earlier>,
    /// 最後に画面を変える入力を送ったセッション時刻(前の実行のものも含む。
    /// [`Brain::set_after_input`])。次の実行の最初の画面は、この入力が落ち着いたあとのものにする。
    after_input: Option<f64>,
}

/// `open` の名前のアプリもフォルダもないときの、実行先のエラー。
const OPEN_NOT_FOUND: &str = "open_not_found";
const NO_FRAMES: &str = "no frames captured (Screen Recording permission?)";
/// 区切りフラグで終えた実行の要約。
pub(crate) const SUPERSEDED: &str = "superseded";
const INTERRUPTED: &str = "User interrupted; re-check screen before acting.";

/// 割り込みのあとのフィードバックに載せる、状態を変えたコマンドの数と、1行の文字数。
const ACTED_LINES: usize = 8;
const ACTED_CHARS: usize = 120;

/// 割り込みのあとのフィードバック。この指示ですでに実行した、状態を変えるコマンドを
/// 挙げ、画面に結果がなくても繰り返さないよう伝える(「Earlier requests」の決まりと
/// 同じ言い方)。利用者が引き継いで、わざと取り消したかもしれないためである。
pub(crate) fn interrupted_feedback(acted: &[String]) -> String {
    if acted.is_empty() {
        return INTERRUPTED.to_owned();
    }
    let start = acted.len().saturating_sub(ACTED_LINES);
    let lines: Vec<String> = acted
        .get(start..)
        .unwrap_or(&[])
        .iter()
        .map(|l| cut(&one_line(l), ACTED_CHARS))
        .collect();
    format!(
        "{INTERRUPTED} Already done (confirmed; do not repeat): {}. User took over and may have \
         undone/changed results on purpose: never create, send, post, pay, delete, or re-type \
         them even if absent on screen. If the screenshot shows the task's result, write done. \
         If impossible without repeating, use say \"...\" and stop.",
        lines.join("; ")
    )
}
/// コンテキストのために保持する final の書き起こし（直近 5 件を表示する）。
const MAX_TRANSCRIPT: usize = 50;

/// モデルなしの実行が行うこと。
enum Batch {
    /// 呼び出し側が組み立てた（パース済みの）コマンド。バッチを手で
    /// 作るのはテストだけで、いまのところ、どのフロントエンドも必要としていない。
    #[cfg(test)]
    Commands(Vec<ParsedCommand>),
    /// 即時コマンド。実行のフレームに対して計画する。
    Intent(Intent),
}

impl Brain {
    pub fn new(deps: BrainDeps, cfg: BrainConfig) -> Self {
        let BrainDeps {
            provider,
            decider,
            feed,
            sink,
            gate,
            clock,
            stop,
            interrupt,
            presenter,
            log,
            elements,
            activity,
            cursor,
            frontmost_app,
            receiver,
            can_act,
            keyboard,
            focus,
            wrap_up,
        } = deps;
        let space = cfg
            .coordinate_space
            .unwrap_or_else(|| provider.coordinate_space());
        let (inbox_tx, inbox_rx) = mpsc::channel(INBOX_CAP);
        Self {
            sh: Arc::new(Shared {
                provider,
                decider,
                feed,
                gate,
                clock,
                stop,
                interrupt,
                presenter,
                log,
                elements,
                activity,
                cursor,
                frontmost_app,
                receiver,
                can_act,
                keyboard,
                focus,
                wrap_up,
                cfg,
                space,
                pauses: Pauses::default(),
                decision_error: Mutex::new(None),
                trace: Mutex::new(Vec::new()),
            }),
            sink,
            tasks: TaskStore::new(),
            transcript: Vec::new(),
            inbox_tx,
            inbox_rx,
            last_scroll: None,
            earlier: Vec::new(),
            after_input: None,
        }
    }

    /// 前の実行(別の brain のものも含む)が最後に画面を変える入力を送ったセッション時刻。
    /// 次の実行は、最初のターンの前に、この入力のあとで落ち着いた画面を待つ(上限は
    /// アプリの応答の時間切れまで。ずっと前の入力なら待たない)。
    pub fn set_after_input(&mut self, t: Option<f64>) {
        self.after_input = t;
    }

    /// このセッションで最後に画面を変える入力を送ったセッション時刻(なければ
    /// [`Brain::set_after_input`] で渡した値)。
    pub fn last_input_t(&self) -> Option<f64> {
        self.after_input
    }

    /// 次の実行に渡す、同じ利用者の前の指示。次の実行が使い、そのあとは残らない。
    pub fn set_earlier(&mut self, earlier: Vec<Earlier>) {
        self.earlier = earlier;
    }

    /// `run()` の実行中に、final の書き起こしを入れる。
    pub fn inbox(&self) -> Inbox {
        Inbox::new(self.inbox_tx.clone())
    }

    pub fn config(&self) -> &BrainConfig {
        &self.sh.cfg
    }

    /// プランナーが書く座標系。
    pub fn coordinate_space(&self) -> CoordinateSpace {
        self.sh.space
    }

    pub fn tasks(&self) -> &TaskStore {
        &self.tasks
    }

    /// これまでに聞いた final の書き起こし。古い順で、新しい 50 件。
    pub fn transcript(&self) -> &[String] {
        &self.transcript
    }

    /// このセッションで最後に実行したスクロール（"again" がこれを繰り返す）。
    pub fn last_scroll(&self) -> Option<LastScroll> {
        self.last_scroll
    }

    /// 前の指示が最後に実行したスクロールを引き継ぐ。brain は指示ごとに作るため、
    /// 渡さないと、次の指示の "again" や「もっと」が何も繰り返せない。
    pub fn set_last_scroll(&mut self, last: Option<LastScroll>) {
        self.last_scroll = last;
    }

    /// `text` がいま即時コマンドなら true（モデルは呼ばない）。
    pub fn is_instant(&self, text: &str) -> bool {
        instant::match_intent(text, self.last_scroll, self.sh.clock.now()).is_some()
    }

    pub(crate) fn stop_flag(&self) -> &StopFlag {
        &self.sh.stop
    }

    pub(crate) fn presenter(&self) -> &dyn Presenter {
        self.sh.presenter.as_ref()
    }

    /// inbox に入れたが、どの実行も読んでいない書き起こし。古い順。
    pub(crate) fn take_unread(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(text) = self.inbox_rx.try_recv() {
            out.push(text);
        }
        out
    }

    /// タスクを実行する。どう終わっても（この future が drop されたときも）、
    /// また stop か割り込みを見た瞬間に、押されているキーとボタンを離す。
    pub async fn run(&mut self, task: &str) -> RunResult {
        self.run_task(task, false).await
    }

    /// 途中までの書き起こしから始めたタスクを実行する。[`Inbox`] に入れた、
    /// 異なる最初の final の書き起こしが、それを置き換える。
    pub(crate) async fn run_from_partial(&mut self, task: &str) -> RunResult {
        self.run_task(task, true).await
    }

    /// 入力された、または話された依頼が行うこと。`text` が即時コマンドなら
    /// それ（[`Brain::run_instant`]）、そうでなければプランナーのタスク（[`Brain::run`]）。
    /// 即時コマンドの `open` で、その名前のアプリがなければ、何も実行していないので、
    /// プランナーに任せる（アプリの代わりにブラウザーで開ける、など）。
    pub async fn run_request(&mut self, text: &str) -> RunResult {
        let earlier = self.earlier.clone();
        if let Some(result) = self.run_instant(text).await {
            let missing = result.status == RunStatus::Error
                && result
                    .error
                    .as_deref()
                    .is_some_and(|e| e.ends_with(OPEN_NOT_FOUND));
            if !missing {
                return result;
            }
            self.earlier = earlier;
        }
        self.run(text).await
    }

    /// `text` を、モデルなしで即時コマンドとして実行する。即時コマンドでなければ
    /// `None`（[`Brain::run`] に送る）。brain は最初のフレームを待ち、ユーザーの
    /// ポインタをそこに対応づけ（`cursor` 依存）、コマンドを計画し、gate を通して
    /// 実行し、実際に実行されたスクロールを、"again" と "a little more" のために覚える。
    pub async fn run_instant(&mut self, text: &str) -> Option<RunResult> {
        let now = self.sh.clock.now();
        let intent = instant::match_intent(text, self.last_scroll, now)?;
        Some(self.run_batch(text, Batch::Intent(intent)).await)
    }

    /// `commands` を、モデルも検証もなしに、最新のフレームに対して順に
    /// gate を通して実行する。各コマンドは、そのフレームに対してもう一度
    /// 検査する（座標がフレーム内か、要素 id がそのテーブルにあるか）。
    /// 拒否、失敗、割り込みのどれかがあれば、結果は `Error` になる。
    /// ターンごとの上限より長い一覧は、丸ごと拒否する。
    #[cfg(test)]
    pub(crate) async fn run_commands(&mut self, commands: Vec<ParsedCommand>) -> RunResult {
        let label = commands
            .iter()
            .map(|c| c.line.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        self.run_batch(&label, Batch::Commands(commands)).await
    }

    async fn run_task(&mut self, task: &str, from_partial: bool) -> RunResult {
        let sh = Arc::clone(&self.sh);
        let Self {
            sink,
            tasks,
            transcript,
            inbox_rx,
            last_scroll,
            earlier,
            after_input,
            ..
        } = self;
        let mut sink = SinkGuard::new(sink.as_mut(), sh.release_report());
        sh.interrupt.clear();
        // 前の指示の間に残った割り込みの原因を、この指示のものにしない。
        let _ = takeover_cause(&sh);
        sh.pauses.reset();
        sh.set_decision_error(None);
        if tasks.active().is_none_or(|t| t.title != task) {
            tasks.add(task, true);
        }
        let mut run = Run::new(task, from_partial);
        let earlier = std::mem::take(earlier);
        run.earlier = earlier_lines(&earlier);
        run.follow_up = follow_up_of(&earlier);
        let mut result = RunResult::new(RunStatus::MaxTurns);
        // 確認のプロンプトに費やした時間が、この締め切りをずらす（`Pauses` を参照）。
        let deadline = deadline_after(secs(sh.cfg.max_seconds));
        log_start(&sh, task, None);
        spawn_warm_up(&sh);
        let first = unless_stopped(
            &sh,
            until_deadline(
                &sh.pauses,
                deadline,
                sh.feed.wait_first(sh.cfg.first_frame_timeout),
            ),
        )
        .await
        .and_then(Result::ok)
        .flatten();
        let mut turn = 0;
        if first.is_none() {
            result.fail(RunStatus::Error, no_frames(&sh));
        } else if let Some(t) = *after_input {
            // 直前の実行の最後の入力の結果が写る前の画面で、最初のターンを計画しない。
            let _ = unless_stopped(
                &sh,
                until_deadline(&sh.pauses, deadline, settle_after_input(&sh, t)),
            )
            .await;
        }
        if first.is_some() && !from_partial {
            // 停止と引き継ぎはディスパッチャが見る。ここで打ち切ると、開いた記録が残らない。
            let opened = until_deadline(
                &sh.pauses,
                deadline,
                head_start(&sh, sink.sink(), tasks, &mut run, task),
            )
            .await;
            result.commands += opened.unwrap_or(0);
        }
        // 最後の割り込みは、ユーザーではなく、再計画の監視によるもの。
        let mut replanned = false;
        while first.is_some() {
            if sh.stop.is_stopped() {
                break;
            }
            if sh.wrap_up.is_set() {
                // 次の指示が来た。実行中のコマンドと確認は終わっている。
                sh.log(kinds::WRAP_UP, json!({ "turn": turn }));
                result.set(RunStatus::Stopped, SUPERSEDED);
                result.error = None;
                break;
            }
            if turn >= sh.cfg.max_turns {
                break;
            }
            if sh.pauses.passed(deadline) {
                result.status = RunStatus::Timeout;
                break;
            }
            if sh.interrupt.is_set() {
                sink.release();
                if replanned && sh.cfg.mode == Mode::Background {
                    // 操作の引き継ぎではなく、古くなった計画。Background モードでは
                    // ユーザーは作業を続けているので、待つべき一時停止がない。
                    sh.log(kinds::INTERRUPT, json!({ "source": "replan" }));
                } else {
                    wait_for_idle(&sh, sh.pauses.moved(deadline)).await;
                    run.feedback(interrupted_feedback(&run.acted));
                    run.typed_before_takeover = run.typed.clone();
                }
                replanned = false;
                sh.interrupt.clear();
                continue;
            }
            if let Some(why) = stale_screen(&sh) {
                result.fail(RunStatus::Error, why);
                break;
            }
            turn += 1;
            while let Ok(text) = inbox_rx.try_recv() {
                run.heard(&text);
                push_capped(transcript, text, MAX_TRANSCRIPT);
            }
            let step = until_deadline(
                &sh.pauses,
                deadline,
                step_turn(&sh, sink.sink(), tasks, &mut run, transcript, turn),
            )
            .await;
            let end = match step {
                Err(()) => {
                    result.status = RunStatus::Timeout;
                    break;
                }
                Ok(Step::EarlyDone(p)) => {
                    result.set(
                        RunStatus::Done,
                        format!(
                            "verified complete by step_done (p={p:.2}) without another planner turn"
                        ),
                    );
                    result.verified_p = Some(p);
                    // そのプランナーのターンは、操作する前に放棄された。
                    turn -= 1;
                    break;
                }
                Ok(Step::Played(Err(e))) => {
                    result.fail(RunStatus::Error, e);
                    break;
                }
                Ok(Step::Played(Ok(end))) => end,
            };
            if let Some(summary) = &end.done_summary {
                // 確認の前に入れる。確認の途中で止められても、次の指示に伝わる。
                result.claimed_done = Some(summary.clone());
            }
            result.commands += end.commands;
            if let Some(line) = run.declined.take() {
                // 取り消せない操作を、利用者が許可しなかった。ほかの方法で続けない。
                sink.release();
                let summary = format!(
                    "Not run: you did not approve {}.",
                    cut(&one_line(&line), 120)
                );
                result.set(RunStatus::Stopped, summary);
                break;
            }
            if let Some(line) = run.repeat_refused.take() {
                // 引き継ぎの前に済んだ入力を、繰り返そうとした。繰り返さずに尋ねて終える。
                sink.release();
                let ask = format!(
                    "I stopped before repeating {} because it already ran in this task before \
                     you took over. Tell me if it should run again.",
                    cut(&one_line(&line), 120)
                );
                sh.presenter.say(&ask);
                sh.log(kinds::ASKED, json!({ "turn": turn, "said": ask }));
                result.set(RunStatus::Asked, ask);
                break;
            }
            run.turn_mutated = end.mutated;
            replanned = end.replanned;
            let acts = (end.acts.clone(), end.repeat_skipped, end.observed.frame.t);
            if end.stopped && sh.halted() {
                // stop は下で実行を終わらせ、割り込みは上で再計画する。ただし `done` を
                // 書いたあとの利用者の引き継ぎでは、計画し直さずに終える。
                sink.release();
                if let (Some(summary), false, false) = (
                    end.done_summary.clone(),
                    sh.stop.is_stopped(),
                    end.replanned,
                ) {
                    done_then_takeover(&sh, &run, &mut result, summary).await;
                    break;
                }
                continue;
            }
            match conclude(&sh, &mut run, &mut result, end, turn, deadline).await {
                Next::Finish => break,
                Next::Continue => {
                    // 確認が「まだ」と答えた。書いた `done` は、もう結末ではない。
                    result.claimed_done = None;
                    // `click X; done` を画面を変えずに繰り返すループも数える。
                    if count_repeats(&sh, &mut run, &mut result, &acts).await {
                        break;
                    }
                    continue;
                }
                Next::Halted => {
                    sink.release();
                    // 確かめている間に利用者が操作を引き継いだ。計画し直さずに終える。
                    if let (Some(summary), false) =
                        (result.claimed_done.clone(), sh.stop.is_stopped())
                    {
                        done_then_takeover(&sh, &run, &mut result, summary).await;
                        break;
                    }
                    continue;
                }
                // 次の指示が来ている。画面を待たず、ループの先頭で終える。
                Next::Settle if sh.wrap_up.is_set() => continue,
                Next::Settle => {}
            }
            // 次の観測の前に、画面が反応するのを待つ。
            match unless_halted(
                &sh,
                until_deadline(&sh.pauses, deadline, settle(&sh, run.last_dispatch_t)),
            )
            .await
            {
                None => sink.release(),
                Some(Err(())) => {
                    result.status = RunStatus::Timeout;
                    break;
                }
                Some(Ok(())) => {}
            }
            if count_repeats(&sh, &mut run, &mut result, &acts).await {
                break;
            }
        }
        sink.release();
        stopped_wins(&sh, &mut result);
        remember_scroll(last_scroll, &run, false);
        if run.last_dispatch_t.is_some() {
            *after_input = run.last_dispatch_t;
        }
        finish(&sh, run, result, turn)
    }

    /// 即時コマンドと明示的なコマンド一覧。1 つのフレームに対して、順に
    /// gate を通して実行する。モデルの呼び出しも検証もない。
    async fn run_batch(&mut self, label: &str, batch: Batch) -> RunResult {
        let sh = Arc::clone(&self.sh);
        let Self {
            sink,
            tasks,
            last_scroll,
            ..
        } = self;
        let mut sink = SinkGuard::new(sink.as_mut(), sh.release_report());
        sh.interrupt.clear();
        let mut run = Run::new(label, false);
        run.follow_up = follow_up_of(&std::mem::take(&mut self.earlier));
        let mut result = RunResult::new(RunStatus::Done);
        let lines: Option<Vec<&str>> = match &batch {
            #[cfg(test)]
            Batch::Commands(c) => Some(c.iter().map(|c| c.line.as_str()).collect()),
            Batch::Intent(_) => None,
        };
        log_start(&sh, label, Some(lines.unwrap_or_default()));
        if let Some(t) = self.after_input {
            // 直前の入力の結果が写る前の画面で、コマンドを組み立てない。
            let _ = unless_stopped(&sh, settle_after_input(&sh, t)).await;
        }
        let frame = match sh.feed.newest() {
            Some(f) => Some(f),
            None => unless_stopped(&sh, sh.feed.wait_first(sh.cfg.first_frame_timeout))
                .await
                .flatten(),
        };
        let prepared = match frame {
            None => Err(match batch {
                Batch::Intent(_) => InstantError::NoFrame.to_string(),
                #[cfg(test)]
                Batch::Commands(_) => NO_FRAMES.to_owned(),
            }),
            Some(frame) => match stale_screen(&sh) {
                Some(why) => Err(why),
                None => prepare(&sh, frame, batch).await,
            },
        };
        let (frame, table, commands) = match prepared {
            Ok(p) => p,
            Err(e) => {
                result.fail(RunStatus::Error, e);
                sink.release();
                stopped_wins(&sh, &mut result);
                return finish(&sh, run, result, 0);
            }
        };
        result.commands = u32::try_from(commands.len()).unwrap_or(u32::MAX);
        let now = sh.clock.now();
        let frame_t = frame.t.min(now);
        let mut turn = Turn::new(0, Arc::clone(&frame), table);
        {
            let abort = crate::util::Abort::default();
            let mut dispatcher =
                Dispatcher::new(&sh, sink.sink(), tasks, &mut run, &mut turn, &abort);
            for (i, cmd) in commands.into_iter().enumerate() {
                let index = u32::try_from(i + 1).unwrap_or(u32::MAX);
                let timing = ActionTiming {
                    frame_t,
                    mutating: cmd.command.is_mutating(),
                    ..ActionTiming::at(0, index, cmd.as_written(), now)
                };
                // ディスパッチャが順に評価する。その前の行を
                // コンテキストにする。
                dispatcher
                    .dispatch(Queued {
                        cmd,
                        timing,
                        assess: None,
                    })
                    .await;
            }
        }
        let problem = run.timings.iter().find_map(|t| {
            if t.verdict == Some(Verdict::Deny) {
                Some(format!("{}: denied", t.command))
            } else {
                t.error.as_ref().map(|e| format!("{}: {e}", t.command))
            }
        });
        if run.superseded {
            // 次の指示が来て、始めなかったコマンドがある。済んだとは言えない。
            result.set(RunStatus::Stopped, SUPERSEDED);
            result.error = None;
        } else if let Some(problem) = problem {
            result.fail(RunStatus::Error, problem);
        } else if sh.interrupt.is_set() {
            result.fail(RunStatus::Error, "interrupted");
        } else {
            result.set(RunStatus::Done, label);
        }
        sink.release();
        stopped_wins(&sh, &mut result);
        remember_scroll(last_scroll, &run, true);
        if run.last_dispatch_t.is_some() {
            self.after_input = run.last_dispatch_t;
        }
        finish(&sh, run, result, 0)
    }
}

/// フレームと、その要素テーブル、そのフレームで実行するコマンド。intent は
/// ユーザーのポインタの位置で計画する。すべてのコマンドは、このフレームに対して
/// もう一度検査する。`Err` はユーザー向けのメッセージ。
async fn prepare(
    sh: &Shared,
    frame: SharedFrame,
    batch: Batch,
) -> Result<
    (
        SharedFrame,
        Option<Arc<vsa_types::ElementTable>>,
        Vec<ParsedCommand>,
    ),
    String,
> {
    let commands = match batch {
        #[cfg(test)]
        Batch::Commands(c) => c,
        Batch::Intent(intent) => {
            let pointer = sh
                .cursor
                .as_ref()
                .filter(|_| frame.display.is_some())
                .and_then(|f| f())
                .and_then(|g| Mapping::for_frame(&frame).to_shot(g));
            instant::plan(&intent, frame.width, frame.height, pointer).map_err(|e| e.to_string())?
        }
    };
    if commands.is_empty() {
        return Err("no command lines".to_owned());
    }
    let limit = usize::try_from(sh.cfg.max_commands_per_turn).unwrap_or(usize::MAX);
    if commands.len() > limit {
        return Err(format!(
            "{} commands: at most {limit} run at once",
            commands.len()
        ));
    }
    let table = read_table(sh, &frame).await;
    let cfg = ParserConfig {
        elements: table.clone(),
        ..ParserConfig::pixels(frame.width, frame.height)
    };
    let mut checked = Vec::with_capacity(commands.len());
    for (i, cmd) in commands.into_iter().enumerate() {
        match parse_line(&cmd.line, i, &cfg) {
            Some(Parsed::Command(c)) if c.command == cmd.command => checked.push(cmd),
            Some(Parsed::Rejected(r)) => return Err(format!("{:?}: {}", r.raw, r.reason)),
            _ => return Err(format!("{:?} is not a command", cmd.line)),
        }
    }
    Ok((frame, table, checked))
}

/// 「Chromeを開いて、…」のように、最初に開くアプリかフォルダがはっきりしている指示では、
/// 計画を待たずに先に開く。モデルの最初の返答は、開いたあとの画面を見て書けるので、
/// `open` だけの1ターンが減る。開いた結果は、ふつうの行と同じようにコンテキストに残る。
/// すでに最前面なら何もしない。返すのは、実行に回したコマンドの数。
async fn head_start(
    sh: &Shared,
    sink: &mut dyn CommandSink,
    tasks: &mut TaskStore,
    run: &mut Run,
    task: &str,
) -> u32 {
    let Some(name) = instant::head_open(task) else {
        return 0;
    };
    // Background では前面に出ないので、画面の変化を待つだけになる。
    if sh.cfg.mode != Mode::Drive
        || sh.stop.is_stopped()
        || sh.wrap_up.is_set()
        || stale_screen(sh).is_some()
    {
        return 0;
    }
    let front = sh.frontmost_app.as_ref().and_then(|f| f());
    if front.is_some_and(|f| crate::util::same_app(name, &f)) {
        return 0;
    }
    let Some(frame) = sh.feed.newest() else {
        return 0;
    };
    let now = sh.clock.now();
    let cmd = ParsedCommand::canonical(
        Command::Open {
            name: name.to_owned(),
        },
        0,
    );
    let timing = ActionTiming {
        frame_t: frame.t.min(now),
        mutating: cmd.command.is_mutating(),
        ..ActionTiming::at(0, 1, cmd.as_written(), now)
    };
    let mut turn = Turn::new(0, frame, None);
    let abort = crate::util::Abort::default();
    Dispatcher::new(sh, sink, tasks, run, &mut turn, &abort)
        .dispatch(Queued {
            cmd,
            timing,
            assess: None,
        })
        .await;
    1
}

/// 画面が1枚も届かなかった理由。
fn no_frames(sh: &Shared) -> String {
    match sh.feed.last_error() {
        Some(e) => format!("screen capture is failing ({})", cut(&e, 300)),
        None => NO_FRAMES.to_owned(),
    }
}

/// タスクを受けたら、最初のキャプチャと並行して、モデルへの接続を先に開く。
/// 待たない。省くかどうかは provider が決める(直近に使った接続があれば何もしない)。
fn spawn_warm_up(sh: &Arc<Shared>) {
    let sh = Arc::clone(sh);
    tokio::spawn(async move {
        if let Some(ms) = sh.provider.warm_up().await {
            sh.log(
                kinds::WARM_UP,
                json!({ "connect_ms": (ms * 10.0).round() / 10.0 }),
            );
        }
    });
}

fn log_start(sh: &Shared, task: &str, instant_lines: Option<Vec<&str>>) {
    let mut fields = json!({
        "task": task,
        "mode": sh.cfg.mode.name(),
        "live": sh.cfg.live,
        "provider": sh.provider.name(),
        "space": format!("{:?}", sh.space),
        "effort": sh.cfg.effort.map(vsa_types::Effort::as_str),
        "loop_check": format!("{:?}", sh.cfg.loop_check).to_lowercase(),
    });
    if let (Some(lines), Value::Object(map)) = (instant_lines, &mut fields) {
        map.insert("instant".to_owned(), Value::Bool(true));
        map.insert("lines".to_owned(), json!(lines));
    }
    sh.log(kinds::RUN_START, fields);
}

/// stop された実行は、同じ瞬間に何が起きていても（判定、プロバイダのエラー、
/// タイムアウト）`Stopped` を報告する。
fn stopped_wins(sh: &Shared, result: &mut RunResult) {
    if sh.stop.is_stopped() {
        result.set(RunStatus::Stopped, stop_reason(sh));
        result.error = None;
        result.verified_p = None;
    }
}

/// "again" は、直前の指示が即時コマンドのスクロールだったときだけ、それを繰り返す。
/// プランナーのタスクのあとの「もう一度」は、そのタスクへの返事のことが多い。
fn remember_scroll(last: &mut Option<LastScroll>, run: &Run, instant: bool) {
    match run.scrolled {
        Some((t, dx, dy)) if instant => *last = Some(LastScroll { t, dx, dy }),
        _ if !instant || run.last_dispatch_t.is_some() => *last = None,
        _ => {}
    }
}

/// live の実行は、古い画面に対して計画しない。最新のフレーム（またはその最後の検証）が
/// `stale_frame_limit` より古いときは、それが実行を終わらせる理由になる。
/// 判断は経過時間だけで行う。止まったグラバーはエラーを報告しない。
/// キャプチャのエラーは、あれば、理由の説明にだけ使う。
fn stale_screen(sh: &Shared) -> Option<String> {
    if !sh.cfg.live {
        return None;
    }
    let seen = sh
        .feed
        .newest()
        .map(|f| f.t.max(sh.feed.verified_t().unwrap_or(f.t)));
    let age = seen.map(|t| sh.clock.now() - t);
    if age.is_some_and(|a| a <= sh.cfg.stale_frame_limit.as_secs_f64()) {
        return None;
    }
    let error = sh.feed.last_error();
    sh.log(
        kinds::STALE_SCREEN,
        json!({ "error": error.as_deref().map(|e| cut(e, 300)), "age_s": age }),
    );
    let screen = match age {
        Some(a) => format!("the newest screenshot is {a:.1} s old"),
        None => "there is no screenshot".to_owned(),
    };
    Some(match error {
        Some(e) => format!(
            "screen capture is failing ({}); {screen}, so the agent will not act on it",
            cut(&e, 300)
        ),
        None => format!(
            "screen capture has stopped delivering frames; {screen}, so the agent will not act on it"
        ),
    })
}

fn stop_reason(sh: &Shared) -> String {
    sh.stop.reason().unwrap_or_else(|| "stopped".to_owned())
}

/// 割り込みを立てた入力の説明(イベントの型、送ったプロセスなど。打った文字は含まない)。
/// 次の実際の実行のログで、割り込みが本当に利用者の操作だったかを確かめるため。
fn takeover_cause(sh: &Shared) -> Option<String> {
    sh.activity.as_ref().and_then(|a| a.take_takeover_cause())
}

/// 割り込みのあと、ユーザーが `idle_before_resume` のあいだ入力に触れなく
/// なるまで待つ（実行の締め切りと stop フラグで上限を決める）。
/// ユーザーが十分長く操作をやめていたはずの時刻までちょうど sleep し、
/// そこでもう一度確かめる。固定のポーリング間隔は使わない。
async fn wait_for_idle(sh: &Shared, deadline: Instant) {
    sh.presenter
        .state(AgentState::Paused, "interrupted: waiting for you to finish");
    sh.log(
        kinds::INTERRUPT,
        json!({ "source": "user", "cause": takeover_cause(sh) }),
    );
    let Some(activity) = sh.activity.as_ref() else {
        return;
    };
    loop {
        let idle = activity.idle_for();
        let Some(left) = sh.cfg.idle_before_resume.checked_sub(idle) else {
            return;
        };
        if left.is_zero() || Instant::now() >= deadline {
            return;
        }
        let wake = Instant::now()
            .checked_add(left)
            .map_or(deadline, |t| t.min(deadline));
        tokio::select! {
            biased;
            () = sh.stop.stopped() => return,
            () = sh.wrap_up.wait_set() => return,
            () = sleep_until(wake) => {}
        }
    }
}

/// ターンのあと、実行ループが行うこと。
enum Next {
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
async fn conclude(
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
async fn done_then_takeover(sh: &Shared, run: &Run, result: &mut RunResult, summary: String) {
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

/// [`RunResult::recent`] に入れる行の数。
const RECENT_LINES: usize = 8;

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
    let p = step_done(sh, &task, summary, &run.said, &frame, table.as_deref()).await;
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

fn finish(sh: &Shared, mut run: Run, mut result: RunResult, turns: u32) -> RunResult {
    fill_app_responses(&mut run.timings, sh);
    for t in &run.timings {
        sh.log(kinds::TIMING, t.to_json());
    }
    result.turns = turns;
    result.done_check_ms = run.done_check_ms;
    let start = run.confirmed.len().saturating_sub(RECENT_LINES);
    result.recent = run.confirmed.get(start..).unwrap_or(&[]).to_vec();
    sh.log(
        kinds::RUN_DONE,
        json!({
            "status": result.status.name(),
            "summary": result.summary,
            "turns": turns,
            "commands": result.commands,
            "error": result.error,
            "verified_p": result.verified_p,
            "done_check_ms": result.done_check_ms,
        }),
    );
    let stats = {
        let trace = sh.trace.lock().unwrap_or_else(|e| e.into_inner());
        RunStats::from_events(&trace)
    };
    sh.log(kinds::RUN_SUMMARY, stats.to_json());
    let state = match result.status {
        RunStatus::Done | RunStatus::Asked | RunStatus::Unverified => AgentState::Done,
        RunStatus::MaxTurns | RunStatus::Timeout | RunStatus::Stopped | RunStatus::Error => {
            AgentState::Error
        }
    };
    let detail = match (&result.error, result.summary.is_empty()) {
        (Some(e), _) => format!("{}: {e}", result.status),
        (None, true) => result.status.name().to_owned(),
        (None, false) => format!("{}: {}", result.status, result.summary),
    };
    sh.presenter.state(state, &detail);
    result.timings = run.timings;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::fakes::Harness;

    #[test]
    fn stopped_wins_over_any_other_status() {
        let h = Harness::dry(vec![]);
        let brain = h.brain();
        for status in [
            RunStatus::Done,
            RunStatus::Error,
            RunStatus::Timeout,
            RunStatus::Unverified,
        ] {
            let mut r = RunResult::new(status);
            r.error = Some("provider error: connection reset".to_owned());
            r.verified_p = Some(0.9);
            stopped_wins(&brain.sh, &mut r);
            assert_eq!(r.status, status, "not stopped: unchanged");
        }
        h.stop.trigger("Esc pressed twice");
        for status in [RunStatus::Done, RunStatus::Error, RunStatus::Timeout] {
            let mut r = RunResult::new(status);
            r.error = Some("provider error: connection reset".to_owned());
            r.verified_p = Some(0.9);
            stopped_wins(&brain.sh, &mut r);
            assert_eq!(r.status, RunStatus::Stopped);
            assert_eq!(r.summary, "Esc pressed twice");
            assert_eq!((r.error, r.verified_p), (None, None));
        }
    }
}
