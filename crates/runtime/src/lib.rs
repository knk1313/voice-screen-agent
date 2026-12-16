//! vsa-runtime: one agent session that front ends share (the `vsa` command
//! line and the menu bar app).
//!
//! [`Runtime::start`] builds what lives as long as the session: the models,
//! screen capture, the input tap behind the stop key, the input arbiter
//! and, for a live session, the input backend. [`Runtime::run`] runs one
//! task (an instant command or a planner task) with a fresh stop flag, a
//! fresh log file, sink, gate and brain, and can be called again for the
//! next task. [`Runtime::stop`] stops the running task from any thread.
//! [`Runtime::shutdown`] releases held input and stops capture and the tap.
//!
//! What a front end adds on top: how it shows things (a
//! [`vsa_types::Presenter`]), how it asks (a [`vsa_types::Confirmer`],
//! used only with [`Autonomy::Ask`]), and its own start-up rules (the
//! CLI's typed "yes" and countdown).

pub mod input;
pub mod killswitch;
pub mod wiring;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use vsa_brain::{Brain, BrainDeps, Inbox, JsonlLog};
use vsa_capture::{CaptureStats, Capturer, FrameRing};
use vsa_macos::{AppInfo, InputTap, MissingPermission, PermissionNeeds};
use vsa_safety::InputArbiter;
use vsa_types::{
    Activity, AudioStream, Confirmer, Decider, ElementSource, EventLog, FrameFeed, InputBackend,
    InterruptFlag, Presenter, Provider, SessionClock, StopFlag, Stt,
};
use vsa_voice::{MuteGate, VoiceConfig, VoicePipeline};

pub use input::SharedInput;
pub use vsa_brain::{RunResult, RunStatus, VoiceNotice, timing_table};
pub use vsa_types::{Autonomy, CoordinateSpace, Mode, StopKey};
pub use wiring::{CaptureKind, InvalidatorSlot, KeyLookup, ModelChoice};

/// A line for people from the runtime (what was chosen, what is on or off).
pub type Notice = Arc<dyn Fn(&str) + Send + Sync>;

/// Why a session could not start. The text is for people.
#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    /// A model needs an API key that is not set.
    #[error("the API key {env} is not set: add it, or choose another model")]
    MissingKey { env: String },
    /// A macOS permission is missing: what, and where to turn it on.
    #[error("{what} is not allowed yet. {fix}")]
    Permission { what: String, fix: String },
    /// This system cannot do it (screen capture outside macOS, ...).
    #[error("{0}")]
    Unsupported(String),
    #[error("{0}")]
    Other(String),
}

/// Default planner turns per task.
pub const DEFAULT_MAX_TURNS: u32 = 30;
/// Default seconds per task.
pub const DEFAULT_MAX_SECONDS: f64 = 300.0;
/// Default pause before a command a fixed rule would ask about, in
/// `Autonomy::Auto`.
pub const DEFAULT_AUTO_PAUSE: Duration = Duration::from_secs(3);

/// Everything a session is built from.
#[derive(Clone)]
pub struct RuntimeOptions {
    /// Planner spec (`vendor:model`).
    pub provider: String,
    /// Decider spec; `None`: the default for the provider.
    pub decider: Option<String>,
    /// Speech-to-text spec, for [`Runtime::run_voice`] only.
    pub stt: Option<String>,
    pub mode: Mode,
    /// Let input reach the OS. Without it a task is a dry run.
    pub live: bool,
    pub autonomy: Autonomy,
    pub stop_key: StopKey,
    /// Background mode: the app to act in (name or bundle id).
    pub target_app: Option<String>,
    pub max_turns: u32,
    pub max_seconds: f64,
    /// `Autonomy::Auto`: the pause before a command a fixed rule would ask
    /// about (the cmd+delete family, text that presses Return). Zero: none.
    pub auto_pause: Duration,
    /// Environment variable name -> value; `None`: the process environment.
    pub key_lookup: Option<KeyLookup>,
    /// Read a vendor's key from another variable: `(vendor, ENV)`.
    pub key_envs: Vec<(String, String)>,
    /// Send a vendor's requests elsewhere: `(vendor, URL)`.
    pub base_urls: Vec<(String, String)>,
    /// Folder for the run logs; `None`: [`default_log_dir`].
    pub log_dir: Option<PathBuf>,
    /// Asked about risky commands, only with `Autonomy::Ask` in a session
    /// that acts. `None` there means such commands are refused.
    pub confirmer: Option<Arc<dyn Confirmer>>,
    /// The process (app) that hosts the agent's own UI: input to it is
    /// refused, its controls are never read.
    pub host_app_pid: Option<i32>,
    /// How the planner writes coordinates; `None`: the model's convention.
    pub coords: Option<CoordinateSpace>,
    /// Replay these images instead of capturing the screen (dry runs only).
    pub frames: Vec<PathBuf>,
    pub capture: CaptureKind,
    /// Replies for a `fake:` planner (tests).
    pub fake_replies: Vec<String>,
    /// Let a live session use a scripted (`fake:`) planner.
    pub allow_fake_live: bool,
    /// The session will listen on the microphone (asks for it at start).
    pub microphone: bool,
    /// Lines for people while starting and running.
    pub notice: Option<Notice>,
    /// Where the overlay finds the capture's filter invalidator.
    pub invalidator: Option<InvalidatorSlot>,
}

impl Default for RuntimeOptions {
    fn default() -> Self {
        Self {
            provider: vsa_models::DEFAULT_PROVIDER.to_owned(),
            decider: None,
            stt: None,
            mode: Mode::Drive,
            live: false,
            autonomy: Autonomy::Auto,
            stop_key: StopKey::EscTwice,
            target_app: None,
            max_turns: DEFAULT_MAX_TURNS,
            max_seconds: DEFAULT_MAX_SECONDS,
            auto_pause: DEFAULT_AUTO_PAUSE,
            key_lookup: None,
            key_envs: Vec::new(),
            base_urls: Vec::new(),
            log_dir: None,
            confirmer: None,
            host_app_pid: None,
            coords: None,
            frames: Vec::new(),
            capture: CaptureKind::Sck,
            fake_replies: Vec::new(),
            allow_fake_live: false,
            microphone: false,
            notice: None,
            invalidator: None,
        }
    }
}

/// Stops whichever task is running (clone freely; any thread).
#[derive(Clone, Default)]
pub struct StopHandle(Arc<Mutex<StopFlag>>);

impl StopHandle {
    fn lock(&self) -> MutexGuard<'_, StopFlag> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Stop the running task (between tasks: nothing, the next task starts
    /// with a fresh flag). The first reason wins.
    pub fn stop(&self, reason: &str) {
        self.lock().trigger(reason);
    }

    /// The flag of the running task, or of the next one while idle.
    pub fn flag(&self) -> StopFlag {
        self.lock().clone()
    }

    /// The flag for a task that starts now: the current one when nothing
    /// stopped it, else a fresh one.
    fn begin_task(&self) -> StopFlag {
        let mut slot = self.lock();
        if slot.is_stopped() {
            *slot = StopFlag::new();
        }
        slot.clone()
    }
}

/// The models of a session.
struct Models {
    provider: Arc<dyn Provider>,
    decider: Arc<dyn Decider>,
    stt: Option<Arc<dyn Stt>>,
}

/// A started session. See the crate docs.
pub struct Runtime {
    opts: RuntimeOptions,
    plan: wiring::SessionPlan,
    clock: SessionClock,
    models: Models,
    ring: Arc<FrameRing>,
    capturer: Capturer,
    tap: Option<Arc<InputTap>>,
    arbiter: Arc<InputArbiter>,
    interrupt: InterruptFlag,
    input: SharedInput,
    presenter: Arc<dyn Presenter>,
    stop: StopHandle,
    running: AtomicBool,
    run_lock: tokio::sync::Mutex<()>,
    tasks_run: AtomicU32,
    protected: Mutex<Vec<i32>>,
    target: Mutex<Option<AppInfo>>,
    confirmer: Mutex<Option<Arc<dyn Confirmer>>>,
    last_log: Mutex<Option<PathBuf>>,
    /// The running task's inbox (further instructions); `None` between tasks.
    inbox: Mutex<Option<Inbox>>,
    log_dir: PathBuf,
    background: Vec<JoinHandle<()>>,
    notice: Notice,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How long releasing at shutdown may wait for the backend.
const RELEASE_WAIT: Duration = Duration::from_millis(500);

/// The grants a live session needs, all at once.
pub fn permission_needs(microphone: bool) -> PermissionNeeds {
    PermissionNeeds {
        screen_recording: true,
        accessibility: true,
        input_monitoring: true,
        microphone,
    }
}

/// Missing grants as a [`RuntimeError::Permission`].
pub fn permission_error(missing: &[MissingPermission]) -> RuntimeError {
    let what = missing
        .iter()
        .map(|m| m.name)
        .collect::<Vec<_>>()
        .join(", ");
    let mut fix = missing
        .iter()
        .map(|m| format!("{}: {}", m.name, m.settings_pane))
        .collect::<Vec<_>>()
        .join("; ");
    if missing.iter().any(|m| m.needs_restart) {
        fix.push_str(". Then quit and reopen the app that runs the agent.");
    } else {
        fix.push('.');
    }
    RuntimeError::Permission {
        what,
        fix: format!("Turn it on in System Settings > Privacy & Security > {fix}"),
    }
}

/// The default run-log folder: `~/Library/Logs/vsa` on macOS,
/// `$XDG_STATE_HOME/vsa` (an absolute path) or `~/.local/state/vsa`
/// elsewhere, and `./runs` only when there is no home folder. Not the
/// current folder: it is often a git repository or a synced folder, and the
/// logs hold typed text.
pub fn default_log_dir(macos: bool, home: Option<&Path>, xdg_state: Option<&Path>) -> PathBuf {
    let home = home.filter(|h| h.is_absolute());
    if macos {
        return home.map_or_else(
            || PathBuf::from("runs"),
            |h| h.join("Library").join("Logs").join("vsa"),
        );
    }
    if let Some(state) = xdg_state.filter(|p| p.is_absolute()) {
        return state.join("vsa");
    }
    home.map_or_else(
        || PathBuf::from("runs"),
        |h| h.join(".local").join("state").join("vsa"),
    )
}

/// `given`, else [`default_log_dir`] for this process.
pub fn log_dir(given: Option<&Path>) -> PathBuf {
    if let Some(dir) = given {
        return dir.to_path_buf();
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let xdg = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from);
    default_log_dir(cfg!(target_os = "macos"), home.as_deref(), xdg.as_deref())
}

impl Runtime {
    /// Build the session. Call it from a thread inside a tokio runtime (it
    /// spawns the kill switch's health watch), not from the main thread on
    /// macOS (that thread must keep servicing the main queue).
    pub fn start(
        options: RuntimeOptions,
        presenter: Arc<dyn Presenter>,
    ) -> Result<Runtime, RuntimeError> {
        let notice: Notice = options
            .notice
            .clone()
            .unwrap_or_else(|| Arc::new(|_: &str| {}));
        let say = |s: &str| notice(s);
        let mode = options.mode;
        let plan = wiring::plan_session(
            mode,
            options.live,
            wiring::PlanOptions {
                autonomy: options.autonomy,
                coords: options.coords,
                max_turns: options.max_turns,
                max_seconds: options.max_seconds,
                auto_pause: options.auto_pause,
                drive_elements: options.frames.is_empty(),
            },
        )
        .map_err(RuntimeError::Other)?;
        if plan.acts() && !options.frames.is_empty() {
            return Err(RuntimeError::Other(
                "replayed frames must never drive real input: a session with frames is a dry \
                 run"
                .to_owned(),
            ));
        }
        if plan.acts() && !options.allow_fake_live && vsa_models::is_fake_spec(&options.provider) {
            return Err(RuntimeError::Other(format!(
                "the planner {} is a test double: a live session would post its scripted \
                 commands",
                vsa_types::text::escape_hidden(options.provider.trim())
            )));
        }
        let models = build_models(&options, &plan, &say)?;
        if plan.acts() && cfg!(target_os = "macos") {
            // ScreenCaptureKit, not the preflight, decides Screen Recording.
            let sck = (options.capture == CaptureKind::Sck)
                .then(|| wiring::grabber(&options.frames, options.capture).is_ok());
            let missing = wiring::screen_recording_by_capture(
                vsa_macos::request_missing(&permission_needs(options.microphone)),
                sck,
            );
            if !missing.is_empty() {
                return Err(permission_error(&missing));
            }
        }

        let clock = SessionClock::new();
        let stop = StopHandle::default();
        let interrupt = InterruptFlag::new();
        let arbiter = Arc::new(
            InputArbiter::new(stop.flag(), interrupt.clone(), plan.takeover)
                .with_stop_key(options.stop_key),
        );
        let tap = start_kill_switch(&plan, &arbiter, &stop, options.stop_key, &say)?;

        let input = SharedInput::new().with_fallback(Arc::new(|| {
            vsa_macos::CgEventBackend::new()
                .ok()
                .map(|b| Box::new(b) as Box<dyn InputBackend>)
        }));
        if plan.acts() {
            let backend = vsa_macos::CgEventBackend::new()
                .map_err(|e| RuntimeError::Other(format!("cannot post input: {e}")))?;
            drop(input.install(Box::new(backend)));
        }

        let grab = wiring::grabber(&options.frames, options.capture).map_err(|e| {
            if cfg!(target_os = "macos") {
                RuntimeError::Other(e)
            } else {
                RuntimeError::Unsupported(e)
            }
        })?;
        if let Some(slot) = &options.invalidator {
            slot.set(grab.invalidator);
        }
        let display = grab.grabber.display();
        let grabber_name = grab.grabber.name().to_owned();
        let (ring, capturer) = wiring::start_capture(grab.grabber, clock);
        say(&format!(
            "capture: {grabber_name}, {:.0}x{:.0} pt @{}x",
            display.width_pt, display.height_pt, display.scale
        ));

        let protected: Vec<i32> = options.host_app_pid.into_iter().collect();
        let target = match (mode, options.target_app.as_deref()) {
            (Mode::Background, Some(name)) => {
                Some(wiring::target_app(Some(name), &protected).map_err(RuntimeError::Other)?)
            }
            (Mode::Background, None) if !plan.acts() => {
                Some(wiring::target_app(None, &protected).map_err(RuntimeError::Other)?)
            }
            _ => None,
        };
        if let Some(t) = &target {
            say(&format!(
                "target app: {} (pid {})",
                vsa_types::text::escape_hidden(&t.name),
                t.pid
            ));
        }
        if mode == Mode::Background && !vsa_macos_ax::is_trusted(!plan.acts()) {
            say(
                "Accessibility is off: the agent cannot read or press the app's controls. Turn \
                 it on in System Settings > Privacy & Security > Accessibility.",
            );
        }

        let mut background = Vec::new();
        if let (true, Some(tap)) = (plan.acts(), &tap) {
            background.push(killswitch::watch_health(
                Arc::clone(tap),
                stop.clone(),
                Arc::clone(&notice),
            ));
        }
        let log_dir = log_dir(options.log_dir.as_deref());
        let confirmer = options.confirmer.clone();
        Ok(Runtime {
            plan,
            clock,
            models,
            ring,
            capturer,
            tap,
            arbiter,
            interrupt,
            input,
            presenter,
            stop,
            running: AtomicBool::new(false),
            run_lock: tokio::sync::Mutex::new(()),
            tasks_run: AtomicU32::new(0),
            protected: Mutex::new(protected),
            target: Mutex::new(target),
            confirmer: Mutex::new(confirmer),
            last_log: Mutex::new(None),
            inbox: Mutex::new(None),
            log_dir,
            background,
            notice,
            opts: options,
        })
    }

    /// Run one task: an instant command ("scroll down") without the model,
    /// else a planner task. Each task gets a fresh stop flag (a stop while
    /// idle does not carry over), its own log file and a fresh brain. One
    /// task runs at a time; a second call waits for the first.
    pub async fn run(&self, text: &str) -> RunResult {
        let _one = self.run_lock.lock().await;
        let stop = self.stop.begin_task();
        self.arbiter.set_stop(stop.clone());
        self.running.store(true, Ordering::SeqCst);
        let result = match self.brain(&stop) {
            Ok(mut brain) => {
                *lock(&self.inbox) = Some(brain.inbox());
                self.capturer.set_active(true);
                let r = brain.run_request(text).await;
                self.capturer.set_active(false);
                *lock(&self.inbox) = None;
                r
            }
            Err(e) => RunResult::failed(e),
        };
        self.running.store(false, Ordering::SeqCst);
        result
    }

    /// Hand `text` to the running task as a further instruction from the
    /// user (it reaches the planner at its next turn). False when no task
    /// is running or its inbox is full.
    pub fn steer(&self, text: &str) -> bool {
        lock(&self.inbox)
            .as_ref()
            .is_some_and(|inbox| inbox.push(text))
    }

    /// Listen to `audio` and run what is addressed to the agent, until the
    /// audio ends or the session is stopped. `on` sees what was heard and
    /// each task as it starts and ends. Needs [`RuntimeOptions::stt`].
    pub async fn run_voice(
        &self,
        audio: AudioStream,
        mute: MuteGate,
        mut on: impl FnMut(VoiceNotice<'_>),
    ) -> Result<Option<RunStatus>, RuntimeError> {
        let stt = self.models.stt.clone().ok_or_else(|| {
            RuntimeError::Other("voice input needs a speech-to-text model".to_owned())
        })?;
        let _one = self.run_lock.lock().await;
        let stop = self.stop.begin_task();
        self.arbiter.set_stop(stop.clone());
        let mut brain = self.brain(&stop).map_err(RuntimeError::Other)?;
        self.running.store(true, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel(32);
        let pipeline = VoicePipeline::new(
            Arc::clone(&stt),
            Some(Arc::clone(&self.models.decider)),
            VoiceConfig::default(),
        )
        .with_mute(mute);
        let task = tokio::spawn(pipeline.run(audio, tx));
        let capturer = &self.capturer;
        let last = vsa_brain::run_voice(&mut brain, rx, |n| {
            match &n {
                VoiceNotice::Started { .. } => capturer.set_active(true),
                VoiceNotice::Finished(_) => capturer.set_active(false),
                VoiceNotice::Heard(_) => {}
            }
            on(n);
        })
        .await;
        task.abort();
        self.running.store(false, Ordering::SeqCst);
        Ok(last)
    }

    /// Stop the running task, if any. Safe from any thread.
    pub fn stop(&self) {
        if self.is_running() {
            self.stop.stop("stopped");
        }
    }

    /// A handle that stops the running task (signal handlers, other threads).
    pub fn stop_handle(&self) -> StopHandle {
        self.stop.clone()
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Release held input, stop capture and the tap (dropping the runtime
    /// does the same).
    pub fn shutdown(self) {
        self.stop.stop("shut down");
        drop(self);
    }

    /// The pids input must never reach and whose controls are never read:
    /// the host app (always), and these (the CLI: its terminal and the app
    /// the start-up "yes" was typed in). Replaces the earlier extra set.
    pub fn set_protected_pids(&self, pids: Vec<i32>) {
        let mut all: Vec<i32> = self.opts.host_app_pid.into_iter().collect();
        for p in pids {
            if !all.contains(&p) {
                all.push(p);
            }
        }
        *lock(&self.protected) = all;
    }

    /// Background mode: the app to act in from the next task on.
    pub fn set_target(&self, app: Option<AppInfo>) {
        *lock(&self.target) = app;
    }

    /// The confirmer for `Autonomy::Ask` from the next task on.
    pub fn set_confirmer(&self, confirmer: Option<Arc<dyn Confirmer>>) {
        *lock(&self.confirmer) = confirmer;
    }

    /// The arbiter that sees the user's input (a confirmer holds its
    /// prompt guard while it asks).
    pub fn arbiter(&self) -> Arc<InputArbiter> {
        Arc::clone(&self.arbiter)
    }

    /// The handle the kill switch releases held input through.
    pub fn input(&self) -> SharedInput {
        self.input.clone()
    }

    /// The frames the planner can see.
    pub fn frames(&self) -> Arc<FrameRing> {
        Arc::clone(&self.ring)
    }

    pub fn capture_stats(&self) -> CaptureStats {
        self.capturer.stats()
    }

    pub fn capture_failure(&self) -> Option<String> {
        self.capturer.last_failure()
    }

    /// The log file of the newest task.
    pub fn last_log(&self) -> Option<PathBuf> {
        lock(&self.last_log).clone()
    }

    /// The session's mode, liveness and autonomy.
    pub fn mode(&self) -> Mode {
        self.plan.brain.mode
    }

    /// Commands reach the OS (live, and not Guide mode).
    pub fn acts(&self) -> bool {
        self.plan.acts()
    }

    pub fn autonomy(&self) -> Autonomy {
        self.plan.brain.autonomy
    }

    /// True when `text` is an instant command (runs without the model).
    pub fn is_instant(&self, text: &str) -> bool {
        vsa_grammar_free_is_instant(text)
    }

    /// A brain for one task, with its own stop flag, sink, gate and log.
    fn brain(&self, stop: &StopFlag) -> Result<Brain, String> {
        let plan = &self.plan;
        let protected = lock(&self.protected).clone();
        let target = match (plan.brain.mode, lock(&self.target).clone()) {
            (Mode::Background, None) => Some(wiring::target_app(None, &protected)?),
            (_, t) => t,
        };
        let n = self.tasks_run.fetch_add(1, Ordering::SeqCst);
        let file_log = JsonlLog::in_dir_numbered(&self.log_dir, self.clock, n)
            .map_err(|e| format!("cannot write a log in {}: {e}", self.log_dir.display()))?;
        *lock(&self.last_log) = Some(file_log.path().to_path_buf());
        let log: Arc<dyn EventLog> = Arc::new(file_log);
        let front_skip = protected.clone();
        let front: wiring::FrontPid = Arc::new(move || {
            vsa_macos::frontmost_app()
                .map(|a| a.pid)
                .filter(|p| !front_skip.contains(p))
        });
        let parts = wiring::sink(
            plan,
            wiring::SinkDeps {
                target: target.as_ref(),
                clock: self.clock,
                stop,
                interrupt: &self.interrupt,
                input: &self.input,
                front: Some(front),
            },
        )?;
        let own = if plan.acts() { protected } else { Vec::new() };
        let receiver = wiring::receiver(plan, target.as_ref());
        let gate = wiring::gate(
            plan,
            Arc::clone(&self.models.decider),
            lock(&self.confirmer).clone(),
            own,
            receiver.is_some(),
        );
        let feed: Arc<dyn FrameFeed> = Arc::clone(&self.ring) as Arc<dyn FrameFeed>;
        let mut deps = BrainDeps::new(Arc::clone(&self.models.provider), feed, parts.sink, gate);
        deps.decider = Some(Arc::clone(&self.models.decider));
        deps.clock = self.clock;
        deps.stop = stop.clone();
        deps.interrupt = self.interrupt.clone();
        deps.presenter = Arc::clone(&self.presenter);
        deps.log = log;
        deps.elements = parts.elements.map(|e| e as Arc<dyn ElementSource>);
        deps.activity = Some(Arc::clone(&self.arbiter) as Arc<dyn Activity>);
        deps.cursor = Some(Arc::new(vsa_macos::cursor_position));
        deps.frontmost_app = Some(Arc::new(|| vsa_macos::frontmost_app().map(|a| a.name)));
        deps.receiver = receiver;
        if let (true, Some(tap)) = (plan.acts(), &self.tap) {
            deps.can_act = Some(killswitch::can_act_now(Arc::clone(tap)));
        }
        Ok(Brain::new(deps, plan.brain.clone()))
    }

    /// A line for people, through the session's notice callback.
    pub fn notice(&self, text: &str) {
        (self.notice)(text);
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        for t in &self.background {
            t.abort();
        }
        // Gives the keyboard input source back too (macOS: the main thread
        // must still service its queue, see the CLI's threads.rs).
        self.input.shutdown(RELEASE_WAIT);
    }
}

/// Instant commands are recognised from the text alone (the "again" of a
/// scroll needs the brain's memory; a new task never has it).
fn vsa_grammar_free_is_instant(text: &str) -> bool {
    vsa_grammar::instant::match_intent(text, None, 0.0).is_some()
}

/// Planner, decider and speech to text, with the lines that describe them.
fn build_models(
    o: &RuntimeOptions,
    plan: &wiring::SessionPlan,
    say: &dyn Fn(&str),
) -> Result<Models, RuntimeError> {
    let cfg = wiring::model_config(&o.key_envs, &o.base_urls, o.key_lookup.as_ref());
    let present = |n: &str| wiring::key_is_set(o.key_lookup.as_ref(), n);
    if let Some(env) = wiring::missing_key_env(&o.provider, &cfg, &present) {
        return Err(RuntimeError::MissingKey { env });
    }
    let provider =
        wiring::planner(&o.provider, &cfg, &o.fake_replies).map_err(RuntimeError::Other)?;
    let choice = ModelChoice {
        provider: o.provider.clone(),
        decider: o.decider.clone(),
        stt: o.stt.clone(),
    };
    let (decider_spec, fell_back) = wiring::decider_choice(&choice, &cfg, &present);
    if let Some(n) = fell_back {
        say(&n);
    }
    wiring::check_live_decider(plan.acts(), &decider_spec).map_err(RuntimeError::Other)?;
    let decider = wiring::decider(&decider_spec, &cfg).map_err(RuntimeError::Other)?;
    let stt = match &o.stt {
        Some(spec) => {
            if let Some(env) = wiring::missing_key_env(spec, &cfg, &present) {
                return Err(RuntimeError::MissingKey { env });
            }
            Some(wiring::stt(spec, &cfg).map_err(RuntimeError::Other)?)
        }
        None => None,
    };
    let shown = vsa_types::text::escape_hidden;
    say(&format!(
        "planner {} | decider {}{}",
        provider.name(),
        shown(&decider_spec),
        o.stt
            .as_deref()
            .map(|s| format!(" | stt {}", shown(s)))
            .unwrap_or_default()
    ));
    if plan.acts() {
        match plan.brain.autonomy {
            Autonomy::Ask if !decider.sees_screen() => {
                say(&wiring::blind_decider_warning(&decider_spec));
            }
            Autonomy::Auto => say(wiring::AUTO_LINE),
            Autonomy::Ask => {}
        }
    }
    Ok(Models {
        provider,
        decider,
        stt,
    })
}

/// The input tap behind the stop key. A session that acts refuses to start
/// without it; a dry run starts it only when Input Monitoring is already
/// granted.
fn start_kill_switch(
    plan: &wiring::SessionPlan,
    arbiter: &Arc<InputArbiter>,
    stop: &StopHandle,
    key: StopKey,
    say: &dyn Fn(&str),
) -> Result<Option<Arc<InputTap>>, RuntimeError> {
    if !killswitch::wants_tap(plan.acts(), vsa_macos::permissions().input_monitoring) {
        let why = if cfg!(target_os = "macos") {
            "Input Monitoring is not granted"
        } else {
            "there is no input tap on this system"
        };
        say(&format!(
            "kill switch off in this dry run ({why}; nothing is posted)"
        ));
        return Ok(None);
    }
    let on_input = {
        let a = Arc::clone(arbiter);
        Box::new(move |i| a.handle(i))
    };
    match killswitch::start_tap(on_input, stop.clone()) {
        Ok(tap) => {
            say(match key {
                StopKey::EscTwice => "kill switch on: Esc twice within 1 s stops everything",
                StopKey::Esc => "kill switch on: Esc stops everything",
            });
            Ok(Some(Arc::new(tap)))
        }
        Err(e) if plan.acts() => Err(RuntimeError::Permission {
            what: "Input Monitoring".to_owned(),
            fix: format!(
                "The kill switch's input tap could not start ({e}), and the agent never acts \
                 without it. Turn it on in System Settings > Privacy & Security > Input \
                 Monitoring."
            ),
        }),
        Err(e) => {
            say(&format!(
                "kill switch off ({e}): the stop key will not stop the agent (nothing is posted)"
            ));
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests;
