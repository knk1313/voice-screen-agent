//! Shared contracts for the voice-screen-agent workspace.
//!
//! Every other crate depends on this one and on nothing "sideways": the value
//! types and traits here are the only way crates talk to each other. The crate
//! does no I/O and has no async runtime (only tokio's sync primitives, so
//! the stop and interrupt flags can be awaited).
//!
//! Layout:
//! - [`geometry`], [`frame`]: what the screen looks like and where it sits.
//! - [`key`], [`command`]: the line-command grammar's parsed form.
//! - [`event`], [`exec`]: OS input events and the command executor contract.
//! - [`model`], [`decide`], [`audio`]: planner, decision and speech models.
//! - [`safety`], [`control`]: verdicts, the stop flag and user-input signals.
//! - [`element`]: accessibility element tables.
//! - [`present`], [`log`], [`mode`], [`clock`]: presentation, telemetry, modes, time.
//! - [`limits`]: sizes several crates must agree on.
//! - [`text`]: the one sanitiser for untrusted text shown to people.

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
pub use control::{Activity, InputKind, InterruptFlag, ObservedInput, StopFlag};
pub use decide::{Answer, AnswerValue, Decider, Question, QuestionKind};
pub use element::{Element, ElementSource, ElementTable};
pub use event::{HeldState, InputBackend, InputError, OsEvent, PostTarget};
pub use exec::{AppOpener, CommandSink, ExecError, ExecOutcome, Via};
pub use frame::{
    CaptureError, DisplayGeometry, Frame, FrameFeed, RawImage, ScreenGrabber, SharedFrame,
};
pub use geometry::{GlobalPoint, Mapping, Point, Rect, fit_size};
pub use key::{Key, Modifiers, MouseButton, SAFE_COMBOS, SAFE_KEYS};
pub use log::{EventLog, NullLog};
pub use mode::{Autonomy, Mode, StopKey};
pub use model::{ChatRequest, CoordinateSpace, ModelError, Provider, TextStream};
pub use present::{AgentState, Ink, NullPresenter, Presenter};
pub use safety::{AppRef, Assessment, Confirmer, SafetyGate, Situation, Verdict};
