//! 音声のルーティング。音声パイプラインの各 [`VoiceEvent`] が何を引き起こすか。
//!
//! [`VoiceRouter`] は純粋なステートマシン（I/O も時間も持たない）。イベントと、
//! brain が実行中かどうかを受け取り、タスクを始める、実行中のタスクの
//! [`crate::Inbox`] に書き起こしを入れる、何もしない、のいずれかを返す。
//! [`run_voice`] はフロントエンドが呼ぶ async のドライバで、パイプラインの
//! イベントを [`Brain`] につなぎ、1 度に 1 つずつ実行する。
//!
//! 規則は、発話 1 つごとに考える（発話は、`Partial` の並び、多くても 1 つの
//! `Intent`、そして `Final` か `Ignored` で成る。書き起こしに失敗したときは、
//! 何も送られないこともある）。
//!
//! - アイドル中の `Intent` は、途中までのテキストからプランナーのタスクを
//!   始める（`from_partial`）。ただしテキストが即時コマンドなら始めない。
//!   即時コマンドは、発話の全体を待つ。
//! - タスクを始めた発話の `Final` は、そのタスクの inbox に入る（タスクを
//!   差し替える）。そのタスクがすでに終わっていれば捨てる。同じ依頼が
//!   2 回実行されることはない。
//! - それ以外の `Final` は、アイドル中なら実行を始める（即時コマンドならそれを、
//!   そうでなければプランナーのタスクを）。実行中なら、実行中のタスクの inbox に入る。
//! - 新しい `Intent` や `Ignored` は、前の発話を閉じる。そのため、final が
//!   来なかったことで、次の依頼が飲み込まれることはない。
//! - 実行中のタスクが読まなかった書き起こし（最後のターンの間に
//!   届いたもの）は、キューに入れ、タスクが終わったら古い順に開始する。
//!   待てるのは最大 [`MAX_QUEUED`] 件で、それより古いものは捨てる。

use std::collections::VecDeque;

use tokio::sync::mpsc;
use vsa_types::{AgentState, VoiceEvent};

use crate::brain::Brain;
use crate::result::RunResult;

/// 実行中のタスクが終わるまで待てる依頼。
pub const MAX_QUEUED: usize = 4;

/// フロントエンドが、1 つの音声イベントに対して何をすべきか。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoiceStep {
    /// 実行を始める。`from_partial` は、早い段階の intent から始めるプランナーの
    /// タスク（最終的な書き起こしは inbox 経由で続く）。そうでなければ、
    /// まず即時コマンドとして試す（[`Brain::run_request`]）。
    Start { text: String, from_partial: bool },
    /// この final の書き起こしを、実行中のタスクの inbox に入れる。
    Inbox(String),
    /// 実行するものはない（イベントは表示するだけ）。
    Nothing,
}

/// 進行中の発話。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Utterance {
    /// 前回の final 以降、intent は見ていない。
    #[default]
    Open,
    /// intent を見た。タスクを始めたときは `started`。
    Intent { started: bool },
}

/// 音声イベントを実行に振り分ける。規則はモジュールのドキュメントを参照。
#[derive(Clone, Debug, Default)]
pub struct VoiceRouter {
    utterance: Utterance,
    /// 始めたタスクの差し替えとして inbox に入れた final
    /// （新しい依頼としてキューに入れることはない）。
    upgrades: Vec<String>,
    queue: VecDeque<String>,
}

impl VoiceRouter {
    pub fn new() -> Self {
        Self::default()
    }

    /// イベントを 1 つ振り分ける。`busy` は、実行が進行中かどうか。`is_instant` は、
    /// テキストがいま即時コマンドかどうか（[`Brain::is_instant`]）で、
    /// アイドル中にだけ尋ねる。
    pub fn event(
        &mut self,
        ev: &VoiceEvent,
        busy: bool,
        is_instant: impl Fn(&str) -> bool,
    ) -> VoiceStep {
        match ev {
            VoiceEvent::Partial { .. } => VoiceStep::Nothing,
            VoiceEvent::Ignored { .. } => {
                // 使える final のないまま、発話が終わった。
                self.utterance = Utterance::Open;
                VoiceStep::Nothing
            }
            VoiceEvent::Intent { text, .. } => {
                // 新しい発話。前の発話が開いたままにしていたものは、
                // ここで閉じる。
                let start = !busy && !is_instant(text);
                self.utterance = Utterance::Intent { started: start };
                if start {
                    VoiceStep::Start {
                        text: text.clone(),
                        from_partial: true,
                    }
                } else {
                    VoiceStep::Nothing
                }
            }
            VoiceEvent::Final { text } => {
                let started = matches!(
                    std::mem::take(&mut self.utterance),
                    Utterance::Intent { started: true }
                );
                match (started, busy) {
                    (true, true) => {
                        self.upgrades.push(text.clone());
                        VoiceStep::Inbox(text.clone())
                    }
                    // この発話が始めたタスクは、すでに終わっている。
                    (true, false) => VoiceStep::Nothing,
                    (false, true) => VoiceStep::Inbox(text.clone()),
                    (false, false) => VoiceStep::Start {
                        text: text.clone(),
                        from_partial: false,
                    },
                }
            }
        }
    }

    /// 実行が終わった。`unread` は、inbox に入れたのに実行が読まなかった書き起こし。
    /// そのうち依頼であるもの（タスク自身の発話の差し替えは除く）を
    /// キューに入れる。
    pub fn run_ended(&mut self, unread: Vec<String>) {
        let upgrades = std::mem::take(&mut self.upgrades);
        for text in unread {
            if upgrades.contains(&text) {
                continue;
            }
            if self.queue.len() >= MAX_QUEUED {
                self.queue.pop_front();
            }
            self.queue.push_back(text);
        }
    }

    /// アイドル中に開始する、キューの次の依頼。
    pub fn next_queued(&mut self) -> Option<VoiceStep> {
        self.queue.pop_front().map(|text| VoiceStep::Start {
            text,
            from_partial: false,
        })
    }
}

/// [`run_voice`] がフロントエンドに報告するもの。
#[derive(Debug)]
pub enum VoiceNotice<'a> {
    /// パイプラインからのイベント（表示用）。
    Heard(&'a VoiceEvent),
    /// 実行が始まる。
    Started { text: &'a str, from_partial: bool },
    /// 実行が終わった。
    Finished(&'a RunResult),
}

/// 音声パイプラインのイベントで `brain` を動かす。イベントストリームが終わるか、
/// stop フラグが立つまで続ける。1 度に 1 つの実行を、[`VoiceRouter`] で
/// 振り分ける。実行の進行中もイベントは届き続け、final の書き起こしは
/// その inbox に入る。発話を待つ間は presenter に `Listening` を、
/// 戻るときは `Idle` を報告する。
///
/// 最後の実行のステータスを返す。依頼が 1 つも聞こえなかったときは `None`。
/// stop された実行は、ドライバを終わらせる。
pub async fn run_voice(
    brain: &mut Brain,
    mut events: mpsc::Receiver<VoiceEvent>,
    mut on: impl FnMut(VoiceNotice<'_>),
) -> Option<crate::RunStatus> {
    let stop = brain.stop_flag().clone();
    let inbox = brain.inbox();
    let mut router = VoiceRouter::new();
    let mut last = None;
    let mut open = true;
    while open && !stop.is_stopped() {
        let step = match router.next_queued() {
            Some(step) => step,
            None => {
                brain.presenter().state(AgentState::Listening, "listening");
                let ev = tokio::select! {
                    biased;
                    () = stop.stopped() => break,
                    ev = events.recv() => ev,
                };
                let Some(ev) = ev else { break };
                on(VoiceNotice::Heard(&ev));
                router.event(&ev, false, |t| brain.is_instant(t))
            }
        };
        let VoiceStep::Start { text, from_partial } = step else {
            continue;
        };
        on(VoiceNotice::Started {
            text: &text,
            from_partial,
        });
        let result = {
            let run = async {
                if from_partial {
                    brain.run_from_partial(&text).await
                } else {
                    brain.run_request(&text).await
                }
            };
            tokio::pin!(run);
            loop {
                tokio::select! {
                    r = &mut run => break r,
                    ev = events.recv(), if open => match ev {
                        Some(ev) => {
                            on(VoiceNotice::Heard(&ev));
                            if let VoiceStep::Inbox(t) = router.event(&ev, true, |_| false) {
                                inbox.push(t);
                            }
                        }
                        None => open = false,
                    },
                }
            }
        };
        router.run_ended(brain.take_unread());
        on(VoiceNotice::Finished(&result));
        last = Some(result.status);
        if result.status == crate::RunStatus::Stopped {
            break;
        }
    }
    brain
        .presenter()
        .state(AgentState::Idle, "voice input ended");
    last
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intent(t: &str) -> VoiceEvent {
        VoiceEvent::Intent {
            text: t.into(),
            probability: 0.9,
        }
    }
    fn fin(t: &str) -> VoiceEvent {
        VoiceEvent::Final { text: t.into() }
    }
    fn ignored(t: &str) -> VoiceEvent {
        VoiceEvent::Ignored {
            text: t.into(),
            reason: "not addressed".into(),
        }
    }
    fn partial(t: &str) -> VoiceEvent {
        VoiceEvent::Partial { text: t.into() }
    }
    fn instant(t: &str) -> bool {
        t.starts_with("scroll")
    }
    fn start(t: &str, from_partial: bool) -> VoiceStep {
        VoiceStep::Start {
            text: t.into(),
            from_partial,
        }
    }

    #[test]
    fn intent_starts_a_task_and_its_final_upgrades_it() {
        let mut r = VoiceRouter::new();
        assert_eq!(
            r.event(&partial("open the"), false, instant),
            VoiceStep::Nothing
        );
        assert_eq!(
            r.event(&intent("open the downloads"), false, instant),
            start("open the downloads", true)
        );
        assert_eq!(
            r.event(&fin("open the downloads folder"), true, instant),
            VoiceStep::Inbox("open the downloads folder".into())
        );
        // 実行がそれを読んだので、キューには何も残らない。
        r.run_ended(Vec::new());
        assert_eq!(r.next_queued(), None);
    }

    #[test]
    fn a_final_after_its_task_ended_is_not_run_again() {
        let mut r = VoiceRouter::new();
        assert_eq!(
            r.event(&intent("open mail"), false, instant),
            start("open mail", true)
        );
        r.run_ended(Vec::new());
        assert_eq!(
            r.event(&fin("open mail"), false, instant),
            VoiceStep::Nothing
        );
        // 次の発話は、通常どおり実行される。
        assert_eq!(
            r.event(&intent("scroll down"), false, instant),
            VoiceStep::Nothing
        );
        assert_eq!(
            r.event(&fin("scroll down"), false, instant),
            start("scroll down", false)
        );
    }

    #[test]
    fn instant_commands_wait_for_the_final() {
        let mut r = VoiceRouter::new();
        assert_eq!(
            r.event(&intent("scroll down"), false, instant),
            VoiceStep::Nothing
        );
        assert_eq!(
            r.event(&fin("scroll down"), false, instant),
            start("scroll down", false)
        );
    }

    #[test]
    fn missing_final_does_not_drop_the_next_instant_command() {
        // タスクを始めた発話の final が、届かない
        // （書き起こしに失敗し、パイプラインは何も送らなかった）。
        let mut r = VoiceRouter::new();
        assert_eq!(
            r.event(&intent("open the downloads"), false, instant),
            start("open the downloads", true)
        );
        r.run_ended(Vec::new());
        // 次の発話は即時コマンド。
        assert_eq!(
            r.event(&intent("scroll down"), false, instant),
            VoiceStep::Nothing
        );
        assert_eq!(
            r.event(&fin("scroll down"), false, instant),
            start("scroll down", false)
        );
        // 失敗した final の代わりに `Ignored` が来た場合も同じ。
        let mut r = VoiceRouter::new();
        assert_eq!(
            r.event(&intent("open mail"), false, instant),
            start("open mail", true)
        );
        r.run_ended(Vec::new());
        assert_eq!(r.event(&ignored(""), false, instant), VoiceStep::Nothing);
        assert_eq!(
            r.event(&fin("scroll up"), false, instant),
            start("scroll up", false)
        );
    }

    #[test]
    fn busy_finals_go_to_the_inbox_and_unread_requests_are_queued() {
        let mut r = VoiceRouter::new();
        assert_eq!(
            r.event(&intent("rename the file"), false, instant),
            start("rename the file", true)
        );
        assert_eq!(
            r.event(&fin("rename the file to notes"), true, instant),
            VoiceStep::Inbox("rename the file to notes".into())
        );
        // 実行中の 2 つ目の依頼は、それ自身では実行を始めない。
        assert_eq!(
            r.event(&intent("open safari"), true, instant),
            VoiceStep::Nothing
        );
        assert_eq!(
            r.event(&fin("open safari"), true, instant),
            VoiceStep::Inbox("open safari".into())
        );
        // 実行はどちらも読まないまま終わった。差し替えは捨てられ、
        // 新しい依頼はキューに入る。
        r.run_ended(vec![
            "rename the file to notes".into(),
            "open safari".into(),
        ]);
        assert_eq!(r.next_queued(), Some(start("open safari", false)));
        assert_eq!(r.next_queued(), None);
    }

    #[test]
    fn the_queue_is_bounded() {
        let mut r = VoiceRouter::new();
        r.run_ended((0..10).map(|i| format!("r{i}")).collect());
        let mut got = Vec::new();
        while let Some(VoiceStep::Start { text, .. }) = r.next_queued() {
            got.push(text);
        }
        assert_eq!(got, ["r6", "r7", "r8", "r9"]);
    }

    #[test]
    fn partials_and_ignored_never_start_anything() {
        let mut r = VoiceRouter::new();
        assert_eq!(
            r.event(&partial("hello"), false, instant),
            VoiceStep::Nothing
        );
        assert_eq!(
            r.event(&ignored("hello"), false, instant),
            VoiceStep::Nothing
        );
        assert_eq!(
            r.event(&partial("hello"), true, instant),
            VoiceStep::Nothing
        );
    }
}
