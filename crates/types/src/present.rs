//! 表示。エージェントの作業中に、ユーザーが見聞きするもの。
//!
//! ターミナルへの出力、画面上のオーバーレイ、音声読み上げは、いずれも
//! [`Presenter`] である。呼び出しはすぐに返り、実行を失敗させてはならない。

use crate::command::ParsedCommand;
use crate::event::OsEvent;
use crate::exec::ExecOutcome;
use crate::geometry::GlobalPoint;
use crate::safety::Assessment;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentState {
    Idle,
    Listening,
    Thinking,
    Working,
    /// ユーザーを待っている（割り込まれた、または確認が保留中）。
    Paused,
    Error,
    Done,
}

/// グローバルポイントでの描画。
#[derive(Clone, Debug, PartialEq)]
pub enum Ink {
    Circle {
        center: GlobalPoint,
        radius: f64,
    },
    Arrow {
        from: GlobalPoint,
        to: GlobalPoint,
    },
    Highlight {
        origin: GlobalPoint,
        width: f64,
        height: f64,
    },
}

pub trait Presenter: Send + Sync {
    /// エージェントの状態が変わった。`detail` は、人に見せる短い 1 行。
    fn state(&self, _state: AgentState, _detail: &str) {}
    /// ユーザーへの返信（`say "..."`）。
    fn say(&self, _text: &str) {}
    /// エージェントがこれから操作する場所、または指している場所（guide モード）。
    fn target(&self, _at: GlobalPoint, _label: &str) {}
    fn ink(&self, _ink: Ink) {}
    /// 描いたインクとターゲットのマーカーを消す。
    fn clear(&self) {}
    /// 連番 `frame_seq` のフレームで、プランナーのターンが始まった。
    fn turn(&self, _turn: u32, _frame_seq: u64) {}
    /// 判定を通ったコマンドを、いまから executor に渡す（入力を送るコマンドと `open`、`wait`）。
    /// 実行が終わると [`Presenter::command`] が続く。「〜中」の表示に使う。
    fn acting(&self, _cmd: &ParsedCommand) {}
    /// コマンドを判定し、executor に渡した（最終判定が `Allow` でなければ
    /// 渡していない）。行、判定、何が起きたかを持つ。`outcome.events` には
    /// `Sleep` も含まれる。表示するとき、presenter はそれを除く。
    fn command(&self, _cmd: &ParsedCommand, _verdict: &Assessment, _outcome: &ExecOutcome) {}
    /// gate に届く前に実行されなかった行（パーサーが拒否した、モードが
    /// 断った、割り込みのあとに飛ばした）。理由は `reason` に書く。
    fn refused(&self, _line: &str, _reason: &str) {}
    /// live の実行で、押されていた入力を離した（stop、割り込み、実行の終わり）。
    /// `events` は投稿した release で、空になることはない。
    fn released(&self, _events: &[OsEvent]) {}
    /// `Autonomy::Auto`: 固定ルールなら尋ねるはずのコマンド（cmd+delete 系、
    /// Return を押すテキストなど）が、`seconds` 秒の一時停止のあとに実行される。
    /// その間にユーザーが止めるか、操作を取り戻したときは実行されない。
    /// `reason` はそのルールの理由。一時停止の前に、一度だけ表示する。
    fn pausing(&self, _cmd: &ParsedCommand, _reason: &str, _seconds: f64) {}
}

/// 何も表示しない。
#[derive(Clone, Copy, Debug, Default)]
pub struct NullPresenter;

impl Presenter for NullPresenter {}
