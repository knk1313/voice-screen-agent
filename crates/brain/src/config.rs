//! Configuration and dependencies of a [`crate::Brain`].

use std::sync::Arc;
use std::time::Duration;

use vsa_types::{
    Activity, AppRef, Autonomy, CommandSink, CoordinateSpace, Decider, ElementSource, EventLog,
    FrameFeed, GlobalPoint, InterruptFlag, Mode, NullLog, NullPresenter, Presenter, Provider,
    SafetyGate, SessionClock, StopFlag,
};

/// Where the pointer is now, in global points (`None`: unknown).
pub type CursorFn = Arc<dyn Fn() -> Option<GlobalPoint> + Send + Sync>;
/// The frontmost app's name (`None`: unknown).
pub type FrontmostAppFn = Arc<dyn Fn() -> Option<String> + Send + Sync>;
/// The app input would reach right now: the frontmost app in Drive, the
/// target app in Background (`None`: unknown).
pub type ReceiverFn = Arc<dyn Fn() -> Option<AppRef> + Send + Sync>;
/// Whether the agent may post input right now; `Err` says why not (e.g.
/// "Secure Input hides keys from the kill switch").
pub type CanActFn = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

/// Limits and behaviour of the planner loop.
#[derive(Clone, Debug)]
pub struct BrainConfig {
    /// Planner turns per run.
    pub max_turns: u32,
    /// Wall-clock budget of one run, in seconds.
    pub max_seconds: f64,
    /// Output token cap per planner reply.
    pub max_tokens: u32,
    /// How long to wait for the screen to react after an action.
    pub app_response_timeout: Duration,
    pub mode: Mode,
    /// Whether commands reach the OS. Off by default: the run plans, judges
    /// and records exactly what the mode would do, and posts nothing.
    pub live: bool,
    /// Ask the decider `step_done` when the model writes `done`.
    pub verify_done: bool,
    /// `step_done` below this: keep going, or report unverified.
    pub done_threshold: f64,
    /// After a turn that acted, ask `step_done` about the whole task while
    /// the next planner turn starts; at or above this the run ends verified
    /// and that turn's commands never run. `None` disables it.
    pub early_done_threshold: Option<f64>,
    /// Mid-stream stale-plan check. `None`: on only when the run acts with
    /// `Autonomy::Ask`.
    pub replan_check: Option<bool>,
    /// Screen changes smaller than this share of the frame never ask
    /// `needs_replan`.
    pub replan_min_area: f64,
    /// How the planner writes X Y. `None`: the provider's convention.
    pub coordinate_space: Option<CoordinateSpace>,
    /// Bounded wait for the element table of a turn's frame.
    pub element_wait: Duration,
    /// After an interrupt, how long the user must leave input alone before
    /// the loop re-plans.
    pub idle_before_resume: Duration,
    /// Bound on one decider call (`step_done`, `needs_replan`).
    pub decision_timeout: Duration,
    /// How long a run waits for the first frame.
    pub first_frame_timeout: Duration,
    /// Command lines that run per planner reply; later lines are ignored
    /// with feedback (a runaway reply cannot act blind for long).
    pub max_commands_per_turn: u32,
    /// A live run refuses to plan when the newest frame (or its last
    /// verification) is older than this, whether or not capture reported an
    /// error.
    pub stale_frame_limit: Duration,
    /// `needs_replan` at or above this interrupts the streaming turn.
    pub replan_threshold: f64,
    /// Screen changes this soon after our own mutating dispatch are the
    /// app reacting to us, not a stale plan.
    pub own_dispatch_window: Duration,
    /// `Ask` (the default here): every check of decision 2 in DESIGN.md
    /// (commands judged on the screen are judged again on a frame after
    /// the reply's last action, and run only while that screen holds), the
    /// early `step_done` and the replan watch. `Auto`: none of them; lines
    /// dispatch the moment they parse and `done` is verified once.
    pub autonomy: Autonomy,
    /// `Autonomy::Auto`, in a run that acts: how long to wait before a
    /// command a fixed rule would have asked about (`Assessment::pause`),
    /// shown through `Presenter::pausing`. A stop or a takeover during the
    /// wait skips the command. Zero runs it at once.
    pub auto_pause: Duration,
}

impl Default for BrainConfig {
    fn default() -> Self {
        Self {
            max_turns: 30,
            max_seconds: 300.0,
            max_tokens: 600,
            app_response_timeout: Duration::from_millis(1500),
            mode: Mode::Drive,
            live: false,
            verify_done: true,
            done_threshold: 0.5,
            early_done_threshold: Some(0.8),
            replan_check: None,
            replan_min_area: 0.02,
            coordinate_space: None,
            element_wait: Duration::from_millis(300),
            idle_before_resume: Duration::from_millis(1500),
            decision_timeout: Duration::from_secs(8),
            first_frame_timeout: Duration::from_secs(5),
            max_commands_per_turn: 12,
            stale_frame_limit: Duration::from_secs(5),
            replan_threshold: 0.6,
            own_dispatch_window: Duration::from_secs(1),
            autonomy: Autonomy::Ask,
            auto_pause: Duration::from_secs(3),
        }
    }
}

impl BrainConfig {
    /// True when commands can reach the OS: live, and not Guide mode.
    pub fn acts(&self) -> bool {
        self.live && self.mode != Mode::Guide
    }

    /// Whether the mid-stream stale-plan check runs (never in Guide mode;
    /// by default only when the run acts with `Autonomy::Ask`).
    pub fn replan_enabled(&self) -> bool {
        self.mode != Mode::Guide && self.replan_check.unwrap_or(self.acts() && self.asks())
    }

    /// `Autonomy::Ask`: the screen checks, the early `step_done` and the
    /// replan watch are on.
    pub fn asks(&self) -> bool {
        self.autonomy == Autonomy::Ask
    }
}

/// Everything the brain talks to.
pub struct BrainDeps {
    pub provider: Arc<dyn Provider>,
    pub decider: Option<Arc<dyn Decider>>,
    pub feed: Arc<dyn FrameFeed>,
    /// Owned: one dispatcher runs commands, in order.
    pub sink: Box<dyn CommandSink>,
    pub gate: Arc<dyn SafetyGate>,
    pub clock: SessionClock,
    pub stop: StopFlag,
    pub interrupt: InterruptFlag,
    pub presenter: Arc<dyn Presenter>,
    pub log: Arc<dyn EventLog>,
    /// Accessibility element tables (background mode).
    pub elements: Option<Arc<dyn ElementSource>>,
    /// How long the user has been idle (for resuming after an interrupt).
    pub activity: Option<Arc<dyn Activity>>,
    pub cursor: Option<CursorFn>,
    pub frontmost_app: Option<FrontmostAppFn>,
    /// Read right before every command is finalised, so the gate can refuse
    /// input that would reach the terminal running the agent.
    pub receiver: Option<ReceiverFn>,
    /// Checked right before a command that posts input runs (not before
    /// `say`, `note`, show commands...). On `Err` held input is released,
    /// the command is skipped with that reason and the turn ends.
    pub can_act: Option<CanActFn>,
}

impl BrainDeps {
    /// The required parts; everything else starts empty (no decider, a new
    /// clock and flags, no presenter output, no log).
    pub fn new(
        provider: Arc<dyn Provider>,
        feed: Arc<dyn FrameFeed>,
        sink: Box<dyn CommandSink>,
        gate: Arc<dyn SafetyGate>,
    ) -> Self {
        Self {
            provider,
            decider: None,
            feed,
            sink,
            gate,
            clock: SessionClock::new(),
            stop: StopFlag::new(),
            interrupt: InterruptFlag::new(),
            presenter: Arc::new(NullPresenter),
            log: Arc::new(NullLog),
            elements: None,
            activity: None,
            cursor: None,
            frontmost_app: None,
            receiver: None,
            can_act: None,
        }
    }
}
