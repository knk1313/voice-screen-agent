//! プランナーの 1 ターン。コンテキストを組み立て、モデルをストリームし、
//! モデルが書き続けている間に、完結した行を 1 行ずつディスパッチャに渡す。
//!
//! ターンの中で 2 つの future が並んで動く（spawn はしないので、借用してよい）。
//! プロデューサーは、モデルのストリームと行パーサーを持つ。行が完結した
//! 瞬間に、そのコマンドの安全評価を始め（操作するコマンドが最初に来るまで。
//! それ以降は、画面で判定するコマンドを、ディスパッチャが新しいフレームで
//! 評価する）、キューに入れる。ディスパッチャ（`dispatch.rs` を参照）は、
//! シンクと実行の状態を持ち、キューのコマンドを厳密に順番どおり実行する。
//! ターンを drop するとストリームも drop され（リクエストがキャンセルされる）、
//! 保留中の評価は中止される。
//!
//! プロデューサーは、リクエストと各チャンクを、stop と interrupt のフラグと
//! 競わせて待つ。ディスパッチャも、自分の待機について同じことをする。
//! そのため、stop や操作の引き継ぎがあれば、ターンはすぐに終わる
//! （押されている入力も離される）。

use std::future::pending;
use std::sync::Arc;

use futures_util::StreamExt;
use serde_json::json;
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;
use vsa_grammar::{LineParser, ParserConfig};
use vsa_types::{
    AgentState, Assessment, ChatRequest, Command, CommandSink, Effort, ElementTable, Mapping, Mode,
    ModelError, Parsed, ParsedCommand, Rejected, SharedFrame, TextStream, UsageSlot, quote,
};

use crate::LoopCheck;
use crate::brain::Shared;
use crate::decide::{early_done, replan_watch};
use crate::dispatch::Dispatcher;
use crate::log::kinds;
use crate::progress;
use crate::prompt::{ContextInput, build_context, done_in_last_reply, system_prompt};
use crate::run::{DoneAhead, Run, View, fill_app_responses, typed_feedback};
use crate::tasks::TaskStore;
use crate::timing::ActionTiming;
use crate::util::{Abort, AbortOnDrop, cut, describe_element, global_shortcut, halted, snap_point};

pub(crate) const NO_COMMANDS: &str = "Last reply had no valid commands. Reply with commands only.";
pub(crate) const REPLAN: &str = "Screen changed unexpectedly; replan from new screenshot.";
/// これより長い行（改行がまだない）は、返信を終わらせる。改行を送ってこない
/// ストリームのせいで、パーサーのバッファが増え続けてはならない。
pub(crate) const MAX_PENDING_LINE: usize = 16 * 1024;
/// ログのために保持する返信テキスト。
const MAX_LOGGED_TEXT: usize = 64 * 1024;
/// コンテキストに表示するメモ。
const CONTEXT_NOTES: usize = 5;

/// ディスパッチャへ向かう途中のコマンド 1 つ。
pub(crate) struct Queued {
    pub cmd: ParsedCommand,
    pub timing: ActionTiming,
    /// gate の前で拒否された行（guide、background）は `None`。
    pub assess: Option<AbortOnDrop<Assessment>>,
}

pub(crate) enum Item {
    Command(Box<Queued>),
    Rejected(Rejected),
    /// 実行されない行（`done` のあと、ターンごとの上限を超えたもの）。
    Ignored {
        line: String,
        reason: String,
    },
}

/// ディスパッチャが埋める、ターンごとの状態。
pub(crate) struct Turn {
    pub n: u32,
    pub frame: SharedFrame,
    pub table: Option<Arc<ElementTable>>,
    pub mapping: Mapping,
    /// このターンでディスパッチした動詞（拒否された行と deny された行を含む）。
    pub verbs: Vec<&'static str>,
    pub mutated: bool,
    /// このターンで実行した操作の行（[`crate::repeat`] が比べる）。
    pub acts: Vec<String>,
    /// 繰り返しとして実行しなかった操作の行の数。
    pub repeat_skipped: u32,
    pub inspected: bool,
    /// 拒否されなかった行が実行された。
    pub showed: bool,
    /// Background: グローバルなショートカットが拒否された。残りは飛ばす。
    pub refused: bool,
    /// このターンで `Working` を報告した。
    pub working: bool,
    pub done_summary: Option<String>,
}

impl Turn {
    pub(crate) fn new(n: u32, frame: SharedFrame, table: Option<Arc<ElementTable>>) -> Self {
        Self {
            n,
            mapping: Mapping::for_frame(&frame),
            frame,
            table,
            verbs: Vec::new(),
            mutated: false,
            acts: Vec::new(),
            repeat_skipped: 0,
            inspected: false,
            showed: false,
            refused: false,
            working: false,
            done_summary: None,
        }
    }

    /// `say`（と note/task）の行だけ。ユーザーへの質問。
    pub(crate) fn asked(&self) -> bool {
        self.verbs.contains(&"say")
            && self
                .verbs
                .iter()
                .all(|v| matches!(*v, "say" | "note" | "task"))
    }
}

/// ターンがどう終わったか。
#[derive(Debug)]
pub(crate) struct TurnEnd {
    pub commands: u32,
    /// stop フラグか割り込みで、途中で止まった。
    pub stopped: bool,
    pub mutated: bool,
    /// このターンで実行した操作の行。
    pub acts: Vec<String>,
    /// 繰り返しとして実行しなかった操作の行の数。
    pub repeat_skipped: u32,
    pub showed: bool,
    pub inspected: bool,
    pub asked: bool,
    pub done_summary: Option<String>,
    /// 再計画の監視がターンを中断した（ユーザーではない）。
    pub replanned: bool,
    /// このターンが見たフレームと表。`done` の確認が、画面が変わっていなければ使う。
    pub observed: Observed,
}

pub(crate) enum Step {
    Played(Result<TurnEnd, String>),
    /// 並行して走らせた `step_done` が、タスクは完了したと答えた。
    /// ターンは、コマンドが 1 つも実行される前にキャンセルされた。
    EarlyDone(f64),
}

/// `frame` の要素テーブル。待つのは最大 `element_wait` まで
/// （実行が止まりかけているときは待たない。そのターンは何も計画しない）。
pub(crate) async fn read_table(sh: &Shared, frame: &SharedFrame) -> Option<Arc<ElementTable>> {
    let src = sh.elements.as_ref()?;
    let read = timeout(sh.cfg.element_wait, src.table_for(frame));
    let table = tokio::select! {
        biased;
        () = halted(&sh.stop, &sh.interrupt) => None,
        t = read => t.ok().flatten(),
    }?;
    table.fits(frame).then_some(table)
}

/// gate のコンテキスト。対象の要素（信頼しないアプリのテキストとして）、タスク、
/// そして直近 4 つの確定済みコマンド。対象は、要素コマンドならその要素、ポインターを
/// 押すコマンドなら、その点の下で最小の名前のある要素（Freefall の `_hit`。名前の下限が
/// 使う）。`table_is_current` が false（表を読んだあとに画面が変わったフレームで判定
/// する）なら、点の下の要素は渡さない。古い表の名前は、いまその点にあるものではない。
pub(crate) fn assess_context(
    cmd: &ParsedCommand,
    table: Option<&ElementTable>,
    table_is_current: bool,
    task: &str,
    recent: &str,
) -> String {
    let mut ctx = String::new();
    if let Some(el) = cmd
        .command
        .element_id()
        .and_then(|id| table.and_then(|t| t.get(id)))
    {
        // 入力欄は、その中心をポインターで押す。上に別の要素があれば、そちらに当たる。
        let covered = matches!(
            el.role.as_str(),
            "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox"
        ) && table.is_some_and(|t| !is_topmost(t, el, el.rect.center()));
        // 表を読んだあとに画面が変わったら、いまその要素の上に何かが重なっているかもしれない。
        ctx.push_str(&format!(
            "Target element (untrusted app text): {}{}\n",
            describe_element(el, 80),
            if !table_is_current {
                " (as listed before the last action)"
            } else if covered {
                " (something else is on top)"
            } else {
                ""
            }
        ));
    } else if let Some(el) = pressed_point(&cmd.command)
        .filter(|_| table_is_current)
        .and_then(|p| under(table?, p))
    {
        // 名前のないボタンや、表に載りきらなかったものが、上にあるかもしれない。
        let topmost = table.is_some_and(|t| {
            !t.truncated && pressed_point(&cmd.command).is_some_and(|p| is_topmost(t, el, p))
        });
        ctx.push_str(&format!(
            "Target element (untrusted app text): {} (under the point{})\n",
            describe_element(el, 80),
            if topmost { ", topmost" } else { "" }
        ));
    }
    ctx.push_str(&format!("Task: {task}"));
    if !recent.is_empty() {
        ctx.push_str(&format!("\nRecent: {recent}"));
    }
    ctx
}

/// コマンドが当たる要素の名前。ターンの表でわからなければ `None`。
pub(crate) fn target_name(cmd: &Command, table: Option<&ElementTable>) -> Option<String> {
    let table = table?;
    let el = match cmd.element_id() {
        Some(id) => table.get(id),
        None => pressed_point(cmd).and_then(|p| under(table, p)),
    }?;
    crate::util::element_name(el).map(|n| crate::util::cut(n, 40))
}

/// ポインターを押すコマンドが押す点（ドラッグは落とす点）。
fn pressed_point(cmd: &Command) -> Option<vsa_types::Point> {
    match cmd {
        Command::Click { at, .. } | Command::Double { at } => Some(*at),
        Command::Drag { to, .. } => Some(*to),
        _ => None,
    }
}

/// 点の下で最小の、名前のある要素(アイコンだけのボタンの、名前のない中の画像は選ばない)。
fn under(table: &ElementTable, p: vsa_types::Point) -> Option<&vsa_types::Element> {
    table
        .elements
        .iter()
        .filter(|e| e.rect.contains(p) && crate::util::element_name(e).is_some())
        .min_by_key(|e| (e.rect.area(), e.id))
}

/// 点 `p` の下で、`el` より小さい要素（名前のないものも含む）がないか。押しても何も起きない
/// 静的な文字（欄の中の薄い文字など）は数えない。
fn is_topmost(table: &ElementTable, el: &vsa_types::Element, p: vsa_types::Point) -> bool {
    table
        .elements
        .iter()
        .filter(|e| e.rect.contains(p) && (e.role != "AXStaticText" || e.id == el.id))
        .min_by_key(|e| (e.rect.area(), e.id))
        .is_some_and(|e| e.id == el.id)
}

/// gate の評価を、いま始める。モデルが書き続けている間に進む。
pub(crate) fn spawn_assess(
    sh: &Shared,
    cmd: &ParsedCommand,
    frame: &SharedFrame,
    context: String,
) -> AbortOnDrop<Assessment> {
    let gate = Arc::clone(&sh.gate);
    let cmd = cmd.clone();
    let frame = Arc::clone(frame);
    AbortOnDrop::spawn(async move { gate.assess(&cmd, Some(frame), &context).await })
}

/// gate が見る前に、モードが拒否する行。
pub(crate) fn refused_by_mode(mode: Mode, cmd: &Command) -> bool {
    match mode {
        Mode::Guide => !cmd.allowed_in_guide(),
        Mode::Background => global_shortcut(cmd),
        Mode::Drive => false,
    }
}

/// プロデューサーが返信について見たこと。
struct Produced {
    commands: u32,
    stopped: bool,
    error: Option<String>,
    text: String,
    prose: Vec<String>,
    first_token_t: Option<f64>,
    /// 返信がトークン上限に達した。終わっていない最後の行は捨てた。
    truncated: Option<String>,
    /// ターンごとの上限を超えた行は、無視した。
    over_limit: bool,
    /// 行が [`MAX_PENDING_LINE`] を超えて伸びた。残りは読んでいない。
    overflow: bool,
}

/// ターンのストリーム側。
struct Producer<'a> {
    sh: &'a Shared,
    frame: SharedFrame,
    table: Option<Arc<ElementTable>>,
    task: String,
    view: watch::Receiver<View>,
    n: u32,
    request_t: f64,
    obs_t: f64,
    tx: mpsc::UnboundedSender<Item>,
    parser: LineParser,
    abort: &'a Abort,
    commands: u32,
    done_queued: bool,
    over_limit: bool,
    first_token_t: Option<f64>,
    /// 操作するコマンドが、このターンでキューに入った。
    acted: bool,
}

/// プロバイダのエラーで、プロデューサーがどう終わるか。
enum StreamEnd {
    /// ストリームが正常に終わった。最後の行を確定させる。
    Finished,
    /// 返信がトークン上限で切れた。終わっていない末尾は捨てる。
    Truncated,
}

impl Producer<'_> {
    fn failed(&mut self, e: &ModelError) -> String {
        self.sh.log(
            kinds::PROVIDER_ERROR,
            json!({ "turn": self.n, "error": cut(&e.to_string(), 500) }),
        );
        self.abort.set();
        format!("provider error: {e}")
    }

    async fn run(mut self, request: ChatRequest) -> Produced {
        let mut text = String::new();
        let mut line_start: Option<f64> = None;
        let mut stopped = false;
        let mut error = None;
        let mut truncated = None;
        let mut overflow = false;
        let sh = self.sh;
        // リクエスト自体（レスポンスヘッダーに時間がかかることがある）も、
        // フラグと競わせて待つ。
        let started = tokio::select! {
            biased;
            () = halted(&sh.stop, &sh.interrupt) => None,
            () = self.abort.wait() => Some(None),
            r = sh.provider.stream(request) => Some(Some(r)),
        };
        let mut stream: TextStream = match started {
            None => {
                stopped = true;
                Box::pin(futures_util::stream::empty())
            }
            Some(None) => Box::pin(futures_util::stream::empty()),
            Some(Some(r)) => match r {
                Ok(stream) => stream,
                Err(e) => {
                    error = Some(self.failed(&e));
                    Box::pin(futures_util::stream::empty())
                }
            },
        };
        while !stopped && error.is_none() {
            let next = tokio::select! {
                biased;
                () = halted(&sh.stop, &sh.interrupt) => {
                    stopped = true;
                    break;
                }
                // この返信の残りは実行されない。読むのをやめる。
                () = self.abort.wait() => break,
                item = stream.next() => item,
            };
            let end = match next {
                None => StreamEnd::Finished,
                Some(Err(ModelError::Truncated)) => StreamEnd::Truncated,
                Some(Err(e)) => {
                    error = Some(self.failed(&e));
                    break;
                }
                Some(Ok(chunk)) => {
                    let now = sh.clock.now();
                    if sh.halted() {
                        stopped = true;
                        break;
                    }
                    if self.first_token_t.is_none() && !chunk.is_empty() {
                        self.first_token_t = Some(now);
                    }
                    if text.len() < MAX_LOGGED_TEXT {
                        text.push_str(&cut(&chunk, MAX_LOGGED_TEXT));
                    }
                    if line_start.is_none() && !chunk.trim().is_empty() {
                        line_start = Some(now);
                    }
                    let parsed = self.parser.feed(&chunk);
                    if chunk.contains('\n') {
                        self.handle(parsed, now, line_start);
                        line_start = (!self.parser.pending().trim().is_empty()).then_some(now);
                    }
                    if self.over_limit {
                        // この返信の残りは実行されない。読むのをやめる。
                        break;
                    }
                    if self.parser.pending().len() > MAX_PENDING_LINE {
                        overflow = true;
                        break;
                    }
                    continue;
                }
            };
            match end {
                StreamEnd::Finished => {
                    let parsed = self.parser.flush();
                    let now = sh.clock.now();
                    self.handle(parsed, now, line_start);
                }
                StreamEnd::Truncated => {
                    // 途中で切れた `click 640 80` は `click 640 8` と読める。
                    // 終わっていない末尾は、決して実行しない。
                    let tail = self.parser.pending().trim().to_owned();
                    sh.log(
                        kinds::TRUNCATED,
                        json!({ "turn": self.n, "tail": cut(&tail, 200) }),
                    );
                    truncated = Some(tail);
                }
            }
            break;
        }
        // ストリームを drop すると、リクエストがキャンセルされる。
        drop(stream);
        let prose = self.parser.prose();
        Produced {
            commands: self.commands,
            stopped,
            error,
            text,
            prose: prose
                .get(prose.len().saturating_sub(5)..)
                .unwrap_or(&[])
                .to_vec(),
            first_token_t: self.first_token_t,
            truncated,
            over_limit: self.over_limit,
            overflow,
        }
    }

    /// 実行されない行。
    fn ignore(&mut self, kind: &str, raw: String, reason: &str) {
        self.sh.log(kind, json!({ "turn": self.n, "raw": raw }));
        let _ = self.tx.send(Item::Ignored {
            line: raw,
            reason: reason.to_owned(),
        });
    }

    fn handle(&mut self, parsed: Vec<Parsed>, now: f64, line_start: Option<f64>) {
        for p in parsed {
            let raw = || match &p {
                Parsed::Command(c) => c.as_written().to_owned(),
                Parsed::Rejected(r) => r.raw.clone(),
            };
            if self.done_queued {
                // `done` はターンを終わらせる。そのあとに書かれた行は実行されない。
                let raw = raw();
                self.ignore(kinds::AFTER_DONE, raw, "after done");
                continue;
            }
            if self.over_limit {
                let raw = raw();
                self.ignore(kinds::OVER_LIMIT, raw, "over the per-turn command limit");
                continue;
            }
            match p {
                Parsed::Rejected(r) => {
                    self.sh.log(
                        kinds::REJECTED,
                        json!({ "turn": self.n, "raw": r.raw, "reason": r.reason }),
                    );
                    let _ = self.tx.send(Item::Rejected(r));
                }
                Parsed::Command(cmd) if self.commands >= self.sh.cfg.max_commands_per_turn => {
                    self.over_limit = true;
                    let raw = cmd.as_written().to_owned();
                    self.ignore(kinds::OVER_LIMIT, raw, "over the per-turn command limit");
                }
                Parsed::Command(cmd) => self.queue(cmd, now, line_start),
            }
        }
    }

    fn queue(&mut self, cmd: ParsedCommand, now: f64, line_start: Option<f64>) {
        self.commands += 1;
        let cmd = snap_point(cmd, self.table.as_deref());
        let line_start = line_start.unwrap_or(now).min(now);
        let first_token_t = self.first_token_t.map(|t| t.min(line_start));
        let timing = ActionTiming {
            first_token_t,
            line_start_t: line_start,
            line_done_t: now,
            mutating: cmd.command.is_mutating(),
            frame_t: self.obs_t,
            request_t: self.request_t,
            ..ActionTiming::at(self.n, self.commands, cmd.as_written(), self.request_t)
        };
        let refused = refused_by_mode(self.sh.cfg.mode, &cmd.command);
        // 操作するコマンドがキューに入ったあとは、画面で判定するコマンドは、
        // その操作が実行されたあとに撮ったフレームで、ディスパッチャが評価する。
        // いま、ターンのフレームで評価を始めても、無駄になる。
        let after_action = self.acted
            && self.sh.cfg.acts()
            && self.sh.cfg.asks()
            && cmd.command.judged_on_screen();
        if !refused && cmd.command.is_mutating() {
            self.acted = true;
        }
        let assess = if refused || after_action {
            None
        } else {
            let recent = crate::run::Run::recent(&self.view.borrow(), 4);
            let ctx = assess_context(&cmd, self.table.as_deref(), true, &self.task, &recent);
            Some(spawn_assess(self.sh, &cmd, &self.frame, ctx))
        };
        let is_done = matches!(cmd.command, Command::Done { .. });
        self.sh.log(
            kinds::LINE,
            json!({ "turn": self.n, "index": self.commands, "line": cmd.line, "written": cmd.as_written() }),
        );
        let _ = self.tx.send(Item::Command(Box::new(Queued {
            cmd,
            timing,
            assess,
        })));
        if is_done {
            self.done_queued = true;
        }
    }
}

/// ターンが計画に使うフレームと、その要素テーブル。ターンごとに 1 度だけ読む。
/// プランナー、早期の `step_done`、すべての `#N` が、同じ組を使う。
#[derive(Debug)]
pub(crate) struct Observed {
    pub frame: SharedFrame,
    pub table: Option<Arc<ElementTable>>,
}

/// ループで考える量を上げたターンの、出力トークンの上限の下限。
const ESCALATED_MAX_TOKENS: u32 = 4000;

/// ループのフィードバックで並べる、確定した行の最大数。
const LOOP_LINES: usize = 6;
/// この回数ループしたら、やり方を変えさせるのをやめ、何が妨げているかを利用者に
/// 伝えて終えるよう求める（`say` だけのターンは、実行を `Asked` で終える）。
const LOOP_GIVE_UP: u32 = 4;

/// ターンの画面の指紋を取り、前のターンと比べる。同じ画面に戻るループなら、
/// 設定に応じてフィードバックを足し、2 回目からはこのターンの考える量を上げる。
/// このターンのリクエストに使う考える量を返す。
async fn check_progress(
    sh: &Shared,
    run: &mut Run,
    n: u32,
    frame: &SharedFrame,
    table: Option<&Arc<ElementTable>>,
) -> Option<Effort> {
    let base = sh.cfg.effort;
    if sh.cfg.loop_check == LoopCheck::Off {
        return base;
    }
    let (f, t) = (Arc::clone(frame), table.cloned());
    let Some(fp) = tokio::task::spawn_blocking(move || progress::fingerprint(&f, t.as_deref()))
        .await
        .ok()
        .flatten()
    else {
        return base;
    };
    let digest = fp.digest();
    let acted_at = run.acted_at;
    let (found, distances) = run
        .progress
        .observe(n, fp, run.confirmed_total, |at| acted_at > at);
    let mut effort = base;
    if let Some(l) = &found
        && sh.cfg.loop_check != LoopCheck::Log
    {
        let take = usize::try_from(l.lines)
            .unwrap_or(usize::MAX)
            .min(LOOP_LINES);
        let start = run.confirmed.len().saturating_sub(take);
        let steps = run.confirmed.get(start..).unwrap_or(&[]).join("; ");
        let what = if l.since_turn + 1 == n {
            "The screen did not visibly change after".to_owned()
        } else {
            format!(
                "Loop: the screen is back to how it was at turn {} after",
                l.since_turn
            )
        };
        let next = if l.count >= LOOP_GIVE_UP && sh.cfg.loop_check == LoopCheck::Escalate {
            "You have looped several times. Stop now: say in the task's language what blocks \
             you, and write no other command."
        } else {
            "Repeating those steps will not help. Try another way (type into a field, a keyboard \
             shortcut, inspect) or ask the user with say."
        };
        run.feedback(format!("{what}: {steps}. {next}"));
        if sh.cfg.loop_check == LoopCheck::Escalate && l.count >= 2 {
            effort = Some(match base {
                Some(Effort::Low) => Effort::Medium,
                _ => Effort::High,
            });
        }
    }
    let changed: serde_json::Map<String, serde_json::Value> = distances
        .iter()
        .map(|(t, c)| (t.to_string(), json!(c)))
        .collect();
    sh.log(
        kinds::SCREEN,
        json!({
            "turn": n,
            "digest": digest,
            "changed_cells": changed,
            "loop": found.as_ref().map(|l| json!({
                "since_turn": l.since_turn,
                "lines": l.lines,
                "count": l.count,
            })),
            "effort": effort.map(Effort::as_str),
        }),
    );
    effort
}

/// `seen` に対してプランナーのターンを 1 回実行する。最初のコマンドがディスパッチされる
/// 前に `hold` が true になっていなければならない（並行の `step_done` が、
/// それでもタスクを終わらせることがある）。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn play_turn(
    sh: &Shared,
    sink: &mut dyn CommandSink,
    tasks: &mut TaskStore,
    run: &mut Run,
    transcript: &[String],
    n: u32,
    seen: Observed,
    hold: watch::Receiver<bool>,
) -> Result<TurnEnd, String> {
    let observed = Observed {
        frame: Arc::clone(&seen.frame),
        table: seen.table.clone(),
    };
    let Observed { frame, table } = seen;
    let request_t = sh.clock.now();
    let obs_t = frame
        .t
        .max(sh.feed.verified_t().unwrap_or(frame.t))
        .min(request_t);
    fill_app_responses(&mut run.timings, sh);
    typed_feedback(run, sh.cfg.app_response_timeout);

    let cursor = sh
        .cursor
        .as_ref()
        .filter(|_| frame.display.is_some())
        .and_then(|f| f())
        .and_then(|g| Mapping::for_frame(&frame).to_shot(g));
    let active = tasks.active().map(|t| t.id);
    let notes = tasks.notes(active, CONTEXT_NOTES);
    let tasks_summary = tasks.summary();
    let held = sink.held().describe();
    let effort = check_progress(sh, run, n, &frame, table.as_ref()).await;
    let today = crate::util::local_date();
    let context = build_context(&ContextInput {
        task: &run.task,
        earlier: &run.earlier,
        mode: sh.cfg.mode,
        live: sh.cfg.live,
        space: sh.space,
        frame: &frame,
        turn: n,
        max_turns: sh.cfg.max_turns,
        held: &held,
        confirmed: &run.confirmed,
        approved: &run.approved,
        feedback: &run.feedback,
        tasks_summary: &tasks_summary,
        notes: &notes,
        transcript,
        cursor,
        elements: table.as_deref(),
        today: today.as_deref(),
    });
    // うまくいった入力の続きは、考えさせずに次の行を書かせる。つまずいたターン、ループで
    // 考える量を上げたターン、入力のあとに画面を進めたターン、声で話しかけられている実行は、
    // ふだんどおり考えさせる。
    let quick = sh.cfg.quick_turns
        && effort == sh.cfg.effort
        && transcript.is_empty()
        && run.last_was_plain_type
        && !run.refused
        && crate::run::only_typed_ok(&run.feedback);
    run.refused = false;
    run.feedback.clear();
    let mut images = vec![Arc::clone(&frame)];
    images.append(&mut run.extra_images);
    let mut system = system_prompt(sh.space, table.is_some(), sh.cfg.mode == Mode::Guide);
    if !sh.cfg.asks() {
        system = done_in_last_reply(&system);
    }
    system.push_str(&run.rules);
    sh.log(
        kinds::TURN,
        json!({
            "turn": n,
            "frame_seq": frame.seq,
            "frame_t": frame.t,
            "request_t": request_t,
            "observation_ms": ((request_t - obs_t) * 10_000.0).round() / 10.0,
            "context": context,
            "images": images.len(),
            "quick": quick,
            "elements": table.as_ref().map_or(0, |t| t.elements.len()),
        }),
    );
    let parser = LineParser::new(ParserConfig {
        width: Some(frame.width),
        height: Some(frame.height),
        space: sh.space,
        elements: table.clone(),
    })
    .map_err(|e| e.to_string())?;
    let usage = UsageSlot::new();
    let request = ChatRequest {
        system,
        user: context,
        images,
        // 考える量を上げたターンは、思考で上限を使い切らないよう、上限も広げる
        max_tokens: if effort == sh.cfg.effort {
            sh.cfg.max_tokens
        } else {
            sh.cfg.max_tokens.max(ESCALATED_MAX_TOKENS)
        },
        effort,
        no_thinking: quick,
        usage: Some(usage.clone()),
    };

    let mut turn = Turn::new(n, Arc::clone(&frame), table.clone());
    let abort = Abort::default();
    let (tx, rx) = mpsc::unbounded_channel();
    let producer = Producer {
        sh,
        frame: Arc::clone(&frame),
        table,
        task: run.judged_task(),
        view: run.view.subscribe(),
        n,
        request_t,
        obs_t,
        tx,
        parser,
        abort: &abort,
        commands: 0,
        done_queued: false,
        over_limit: false,
        first_token_t: None,
        acted: false,
    };
    let task = run.judged_task();
    let view = run.view.subscribe();
    let replan = async move {
        if sh.cfg.replan_enabled() {
            replan_watch(sh, frame, request_t, task, view).await;
        } else {
            pending::<()>().await;
        }
    };
    let (produced, replanned) = {
        let dispatcher = Dispatcher::new(sh, sink, tasks, &mut *run, &mut turn, &abort);
        let abort = &abort;
        let main = async move {
            let work = async {
                let (produced, ()) =
                    tokio::join!(producer.run(request), dispatcher.drain(rx, hold));
                produced
            };
            tokio::pin!(work);
            tokio::select! {
                biased;
                produced = &mut work => produced,
                // 次の指示が来た: 返信の残りを読まず、待っているコマンドを捨てる。
                // 実行中のコマンドは最後まで動く。
                () = wrap_up_aborts(sh, abort) => work.await,
            }
        };
        tokio::pin!(main);
        let first = tokio::select! {
            biased;
            produced = &mut main => Some(produced),
            () = replan => None,
        };
        match first {
            Some(produced) => (produced, false),
            None => (main.await, true),
        }
    };
    if replanned {
        run.feedback(REPLAN);
    }
    if let Some(tail) = &produced.truncated {
        run.feedback(if tail.is_empty() {
            "Last reply hit token limit; write fewer lines.".to_owned()
        } else {
            format!(
                "Last reply hit token limit; unfinished line {} skipped. Write fewer lines.",
                quote(&cut(tail, 80))
            )
        });
    }
    if produced.over_limit {
        run.feedback(format!(
            "Only first {} commands per reply run; rest ignored. Write fewer commands.",
            sh.cfg.max_commands_per_turn
        ));
    }
    if produced.overflow {
        run.feedback(format!(
            "A line exceeded {} bytes; it and the rest were dropped.",
            MAX_PENDING_LINE
        ));
    }
    sh.log(
        kinds::TURN_DONE,
        json!({
            "turn": n,
            "commands": produced.commands,
            "text": produced.text,
            "prose": produced.prose,
            "ttft_ms": produced.first_token_t.map(|t| ((t - request_t) * 10_000.0).round() / 10.0),
            "stopped": produced.stopped,
            "usage": usage.get().to_json(),
        }),
    );
    if let Some(e) = produced.error {
        return Err(e);
    }
    if produced.commands == 0 && !produced.stopped && produced.truncated.is_none() {
        run.feedback(NO_COMMANDS);
    }
    Ok(TurnEnd {
        commands: produced.commands,
        stopped: produced.stopped,
        mutated: turn.mutated,
        acts: std::mem::take(&mut turn.acts),
        repeat_skipped: turn.repeat_skipped,
        showed: turn.showed,
        inspected: turn.inspected,
        asked: turn.asked(),
        done_summary: turn.done_summary,
        replanned,
        observed,
    })
}

/// 区切りフラグが立つまで待ち、返信の残りを捨てる。
async fn wrap_up_aborts(sh: &Shared, abort: &Abort) {
    sh.wrap_up.wait_set().await;
    abort.set();
}

/// 計画と並行して尋ねる `step_done` を、プランナーのリクエストより遅らせる時間。
const AHEAD_DELAY: std::time::Duration = std::time::Duration::from_millis(30);

/// 前のターンが操作したときは、1 ターンを、早期の `step_done` と競わせる。
/// プランナーは同じフレームで始まり、その間に decider がそれを判定する。
/// ターンのコマンドは、その答えを待つ。
pub(crate) async fn step_turn(
    sh: &Arc<Shared>,
    sink: &mut dyn CommandSink,
    tasks: &mut TaskStore,
    run: &mut Run,
    transcript: &[String],
    n: u32,
) -> Step {
    sh.presenter
        .state(AgentState::Thinking, &format!("turn {n}"));
    let Some(frame) = sh.feed.newest() else {
        return Step::Played(Err("no frame to plan on".to_owned()));
    };
    sh.presenter.turn(n, frame.seq);
    let table = read_table(sh, &frame).await;
    // 画面を見られない decider は、タスクが完了したとは言えない。
    let worth_asking = run.turn_mutated && sh.decider_sees_screen() && sh.cfg.acts();
    let threshold = sh
        .cfg
        .early_done_threshold
        .filter(|_| worth_asking && sh.cfg.asks());
    run.turn_mutated = false;
    // `Auto` では、並行して尋ねるだけで、ターンは待たせない。このターンが `done` を書いたら、
    // その確認に使う。
    run.ahead = (worth_asking && !sh.cfg.asks() && sh.cfg.verify_done).then(|| {
        let ask = early_done(
            Arc::clone(sh),
            run.judged_task(),
            run.opened.clone(),
            Arc::clone(&frame),
            table.clone(),
        );
        DoneAhead {
            frame_seq: frame.seq,
            said: run.said.len(),
            answer: AbortOnDrop::spawn(async move {
                // 開いてある接続は、プランナーに使わせる。
                tokio::time::sleep(AHEAD_DELAY).await;
                ask.await
            }),
        }
    });
    let seen = Observed {
        frame: Arc::clone(&frame),
        table: table.clone(),
    };
    let Some(threshold) = threshold else {
        let (_hold_tx, hold_rx) = watch::channel(true);
        return Step::Played(play_turn(sh, sink, tasks, run, transcript, n, seen, hold_rx).await);
    };
    let early = early_done(
        Arc::clone(sh),
        run.judged_task(),
        run.opened.clone(),
        frame,
        table,
    );
    let (hold_tx, hold_rx) = watch::channel(false);
    let played = play_turn(sh, sink, tasks, run, transcript, n, seen, hold_rx);
    tokio::pin!(early, played);
    // ターンを優先する。2 つがどの順で終わっても、ターンのリクエストは
    // すぐに出て、decider と重なる。
    let first = tokio::select! {
        biased;
        end = &mut played => Err(end),
        p = &mut early => Ok(p),
    };
    let (p, finished) = match first {
        Ok(p) => (p, None),
        Err(end) => {
            // ターンが待たずに終わった（コマンドがない、stop、
            // または操作の引き継ぎ）。stop や引き継ぎは、decider を待ってはならない。
            let p = tokio::select! {
                biased;
                () = halted(&sh.stop, &sh.interrupt) => None,
                p = &mut early => p,
            };
            (p, Some(end))
        }
    };
    sh.log(kinds::EARLY_DONE_CHECK, json!({ "turn": n, "p": p }));
    if let Some(p) = p
        && p >= threshold
    {
        sh.log(kinds::EARLY_DONE, json!({ "turn": n, "p": p }));
        return Step::EarlyDone(p);
    }
    let _ = hold_tx.send(true);
    Step::Played(match finished {
        Some(end) => end,
        None => played.await,
    })
}
