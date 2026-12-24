//! voice-screen-agent ワークスペースの共有契約。
//!
//! ほかのクレートはすべてこのクレートに依存し、「横」には何にも依存しない。
//! ここにある値の型とトレイトが、クレート同士が話すための唯一の経路になる。
//! このクレートは I/O をせず、async ランタイムも持たない（tokio の
//! 同期プリミティブだけを使う。stop と interrupt のフラグを await できるようにするため）。
//!
//! 構成:
//! - [`geometry`]、[`frame`]：画面がどう見えるか、どこにあるか。
//! - [`key`]、[`command`]：行コマンドの文法をパースした形。
//! - [`event`]、[`exec`]：OS の入力イベントと、コマンド executor の契約。
//! - [`model`]、[`decide`]、[`audio`]：プランナー、判定、音声のモデル。
//! - [`safety`]、[`control`]：判定結果、stop フラグ、ユーザー入力のシグナル。
//! - [`element`]：アクセシビリティの要素テーブル。
//! - [`present`]、[`log`]、[`mode`]、[`clock`]：表示、テレメトリ、モード、時刻。
//! - [`apps`]：話された名前から、アプリ・フォルダ・サイトを引く表。
//! - [`limits`]：複数のクレートが一致させるべきサイズ。
//! - [`text`]：人に見せる信頼できないテキストのための、唯一のサニタイザ。

pub mod apps;
pub mod audio;
pub mod clock;
pub mod command;
pub mod control;
pub mod decide;
pub mod element;
pub mod event;
pub mod exec;
pub mod frame;
pub mod geometry;
pub mod key;
pub mod limits;
pub mod log;
pub mod mode;
pub mod model;
pub mod present;
pub mod safety;
pub mod text;
pub mod url;

pub use audio::{AudioChunk, AudioError, AudioSource, AudioStream, Stt, VoiceEvent};
pub use clock::SessionClock;
pub use command::{
    Command, HoldTarget, Parsed, ParsedCommand, Rejected, ReleaseTarget, TaskOp, quote,
};
pub use control::{Activity, InputDetail, InputKind, InterruptFlag, ObservedInput, StopFlag};
pub use decide::{Answer, AnswerValue, Decider, Question, QuestionKind};
pub use element::{Element, ElementSource, ElementTable};
pub use event::{HeldState, InputBackend, InputError, OsEvent, PostTarget};
pub use exec::{AppOpener, CommandSink, ExecError, ExecOutcome, Via};
pub use frame::{
    CaptureError, DisplayGeometry, Frame, FrameFeed, RawImage, ScreenGrabber, SharedFrame,
};
pub use geometry::{GlobalPoint, Mapping, Point, Rect, fit_size};
pub use key::{
    Key, Modifiers, MouseButton, SAFE_COMBOS, SAFE_KEYS, key_in_text, text_presses_keys,
};
pub use log::{EventLog, NullLog};
pub use mode::{Autonomy, Mode, StopKey};
pub use model::{
    ChatRequest, CoordinateSpace, Effort, ModelError, ModelUsage, Provider, TextStream, UsageSlot,
};
pub use present::{AgentState, Ink, NullPresenter, Presenter};
pub use safety::{
    AppRef, Assessment, Confirmer, FieldFrame, FocusedField, SafetyGate, Situation, Verdict,
};
