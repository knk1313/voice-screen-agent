//! The seam between the app and the agent: [`AgentRunner`], and the start
//! sequence every task goes through ([`launch`]): hand focus back to the
//! app that was in front before the panel opened, wait a moment, then
//! start the agent, unless the user stopped it meanwhile.
//!
//! The real runner over `vsa-runtime` is in `runner.rs`; tests use
//! [`fake::FakeRunner`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::events::TaskEvents;
use crate::settings::Settings;
use crate::state::TaskOutcome;

/// How long the app that gets focus back has before the first frame.
pub const FOCUS_SETTLE: Duration = Duration::from_millis(300);
/// How often the wait checks for a stop.
const CANCEL_POLL: Duration = Duration::from_millis(20);

/// One task for the agent.
#[derive(Clone, Debug)]
pub struct TaskRequest {
    pub text: String,
    pub settings: Settings,
    /// Set when the user stops the task. A runner checks it before it
    /// starts the agent and watches it while the agent runs, so a stop that
    /// lands between the two is never lost.
    pub cancel: Arc<AtomicBool>,
}

impl TaskRequest {
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
}

/// Runs agent tasks, one at a time, off the main thread.
pub trait AgentRunner: Send + Sync {
    /// Start `request` and return at once. Later, from any thread:
    /// `events.started()` once the agent runs, presenter calls while it
    /// works, then exactly one of `events.finished(..)` or
    /// `events.start_failed(..)`.
    fn start_task(&self, request: TaskRequest, events: TaskEvents);
    /// Stop the running task (the end is still reported through its events).
    fn stop(&self);
    fn is_running(&self) -> bool;
}

/// What a runner is built from.
#[derive(Clone)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct RunnerDeps {
    /// The tokio runtime the agent runs on.
    pub handle: tokio::runtime::Handle,
    /// Keys read at task start; the runtime's key lookup reads them.
    pub keys: Arc<crate::keys::KeyCache>,
    /// Where events and confirmation questions go.
    pub hub: crate::events::Hub,
    pub log_dir: Option<std::path::PathBuf>,
    /// This process: the agent never types into it.
    pub host_pid: i32,
}

/// Brings an app to the front by pid; true when it came.
pub type Activate = Arc<dyn Fn(i32) -> bool + Send + Sync>;

/// How to start one task.
#[derive(Clone)]
pub struct Launch {
    /// The app that was in front before the panel opened.
    pub return_to: Option<i32>,
    pub settle: Duration,
    pub activate: Activate,
}

/// Run the start sequence on a new thread: give focus back to
/// `launch.return_to`, wait `launch.settle` (stopping early on cancel), then
/// hand the task to `runner`. A cancel before the hand-over reports the task
/// as stopped. Fails only when no thread can be started; the task is then
/// reported as failed.
pub fn launch(
    runner: Arc<dyn AgentRunner>,
    request: TaskRequest,
    events: TaskEvents,
    launch: Launch,
) {
    let failed = events.clone();
    let spawned = std::thread::Builder::new()
        .name("vsa-app-launch".into())
        .spawn(move || run_launch(runner.as_ref(), request, events, &launch));
    if let Err(e) = spawned {
        failed.start_failed(crate::errors::StartError::Other(format!(
            "cannot start a thread: {e}"
        )));
    }
}

fn run_launch(runner: &dyn AgentRunner, request: TaskRequest, events: TaskEvents, launch: &Launch) {
    if let Some(pid) = launch.return_to
        && !request.cancelled()
    {
        // Not coming back is not fatal: the agent then sees whatever is in
        // front, as it would after the user switched apps.
        let _ = (launch.activate)(pid);
    }
    let until = Instant::now() + launch.settle;
    while !request.cancelled() {
        let now = Instant::now();
        if now >= until {
            break;
        }
        std::thread::sleep(CANCEL_POLL.min(until - now));
    }
    if request.cancelled() {
        events.finished(TaskOutcome::stopped());
        return;
    }
    runner.start_task(request, events);
}

/// The runner of a build without the agent runtime: every task fails with
/// a message that says so.
#[derive(Debug, Default)]
#[cfg_attr(all(target_os = "macos", feature = "runtime"), allow(dead_code))]
pub struct UnavailableRunner;

impl AgentRunner for UnavailableRunner {
    fn start_task(&self, _request: TaskRequest, events: TaskEvents) {
        events.start_failed(crate::errors::StartError::Unsupported(
            "this build has no agent runtime (build with --features runtime)".into(),
        ));
    }

    fn stop(&self) {}

    fn is_running(&self) -> bool {
        false
    }
}

#[cfg(test)]
pub mod fake {
    //! A scripted runner for tests.

    use std::sync::Mutex;

    use vsa_brain::RunStatus;
    use vsa_types::{AgentState, Presenter};

    use super::*;

    /// Plays a script on its own thread: started, a few states, then done
    /// (or stopped, when cancelled in between).
    #[derive(Default)]
    pub struct FakeRunner {
        pub requests: Mutex<Vec<String>>,
        running: AtomicBool,
        current: Mutex<Option<Arc<AtomicBool>>>,
        pub steps: usize,
        pub step: Duration,
    }

    impl FakeRunner {
        pub fn new(steps: usize, step: Duration) -> Self {
            Self {
                steps,
                step,
                ..Self::default()
            }
        }
    }

    impl AgentRunner for Arc<FakeRunner> {
        fn start_task(&self, request: TaskRequest, events: TaskEvents) {
            if let Ok(mut r) = self.requests.lock() {
                r.push(request.text.clone());
            }
            if let Ok(mut c) = self.current.lock() {
                *c = Some(Arc::clone(&request.cancel));
            }
            self.running.store(true, Ordering::SeqCst);
            let me = Arc::clone(self);
            std::thread::spawn(move || {
                events.started();
                let mut stopped = false;
                for i in 0..me.steps {
                    if request.cancelled() {
                        stopped = true;
                        break;
                    }
                    events.state(AgentState::Working, &format!("step {i}"));
                    std::thread::sleep(me.step);
                }
                stopped |= request.cancelled();
                me.running.store(false, Ordering::SeqCst);
                events.finished(if stopped {
                    TaskOutcome::stopped()
                } else {
                    TaskOutcome {
                        status: RunStatus::Done,
                        summary: "did it".into(),
                        error: None,
                    }
                });
            });
        }

        fn stop(&self) {
            if let Ok(c) = self.current.lock()
                && let Some(flag) = c.as_ref()
            {
                flag.store(true, Ordering::SeqCst);
            }
        }

        fn is_running(&self) -> bool {
            self.running.load(Ordering::SeqCst)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use vsa_brain::RunStatus;

    use super::fake::FakeRunner;
    use super::*;
    use crate::events::{MainMsg, MainReceiver, hub};
    use crate::state::{AgentEvent, AppModel, Effect, Phase, TaskId};

    fn request(text: &str) -> TaskRequest {
        TaskRequest {
            text: text.into(),
            settings: Settings::default(),
            cancel: Arc::default(),
        }
    }

    fn recording_activate() -> (Activate, Arc<Mutex<Vec<i32>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = Arc::clone(&seen);
        let f: Activate = Arc::new(move |pid| {
            if let Ok(mut v) = s.lock() {
                v.push(pid);
            }
            true
        });
        (f, seen)
    }

    /// Drain until a finished or failed event arrives (or time runs out).
    fn wait_end(rx: &MainReceiver) -> Vec<(TaskId, AgentEvent)> {
        let mut all = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            for m in rx.drain() {
                if let MainMsg::Agent { id, event } = m {
                    all.push((id, event));
                }
            }
            if all
                .iter()
                .any(|(_, e)| matches!(e, AgentEvent::Finished(_) | AgentEvent::StartFailed(_)))
            {
                return all;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        all
    }

    #[test]
    fn launch_returns_focus_waits_then_runs() {
        let (hub, rx) = hub();
        let runner = Arc::new(FakeRunner::new(2, Duration::from_millis(1)));
        let (activate, seen) = recording_activate();
        let t0 = Instant::now();
        launch(
            Arc::new(Arc::clone(&runner)),
            request("do it"),
            hub.task(1),
            Launch {
                return_to: Some(42),
                settle: Duration::from_millis(60),
                activate,
            },
        );
        let events = wait_end(&rx);
        assert!(t0.elapsed() >= Duration::from_millis(60));
        assert_eq!(seen.lock().map(|v| v.clone()).unwrap_or_default(), vec![42]);
        assert_eq!(
            runner
                .requests
                .lock()
                .map(|v| v.clone())
                .unwrap_or_default(),
            vec!["do it".to_owned()]
        );
        assert_eq!(events.first().map(|e| &e.1), Some(&AgentEvent::Started));
        assert!(matches!(
            events.last().map(|e| &e.1),
            Some(AgentEvent::Finished(o)) if o.status == RunStatus::Done
        ));
    }

    #[test]
    fn a_stop_during_the_wait_never_starts_the_agent() {
        let (hub, rx) = hub();
        let runner = Arc::new(FakeRunner::new(2, Duration::from_millis(1)));
        let (activate, _) = recording_activate();
        let req = request("x");
        let cancel = Arc::clone(&req.cancel);
        launch(
            Arc::new(Arc::clone(&runner)),
            req,
            hub.task(2),
            Launch {
                return_to: None,
                settle: Duration::from_secs(10),
                activate,
            },
        );
        cancel.store(true, Ordering::SeqCst);
        let events = wait_end(&rx);
        assert_eq!(
            events,
            vec![(2, AgentEvent::Finished(TaskOutcome::stopped()))]
        );
        assert!(
            runner
                .requests
                .lock()
                .map(|v| v.is_empty())
                .unwrap_or(false)
        );
    }

    #[test]
    fn the_unavailable_runner_fails_every_task_with_a_reason() {
        let (hub, rx) = hub();
        UnavailableRunner.start_task(request("x"), hub.task(3));
        let events = wait_end(&rx);
        assert!(matches!(
            events.as_slice(),
            [(3, AgentEvent::StartFailed(_))]
        ));
        assert!(!UnavailableRunner.is_running());
    }

    /// The whole loop without AppKit: model effects drive the launch and
    /// the fake runner; its events drive the model.
    #[test]
    fn model_and_runner_together_run_and_stop_tasks() {
        let (hub, rx) = hub();
        let runner = Arc::new(FakeRunner::new(500, Duration::from_millis(2)));
        let dyn_runner: Arc<dyn AgentRunner> = Arc::new(Arc::clone(&runner));
        let (activate, _) = recording_activate();
        let mut model = AppModel::new();
        let mut cancel: Option<Arc<AtomicBool>> = None;
        let apply = |effects: Vec<Effect>, cancel: &mut Option<Arc<AtomicBool>>| {
            for e in effects {
                match e {
                    Effect::StartTask { id, text } => {
                        let req = request(&text);
                        *cancel = Some(Arc::clone(&req.cancel));
                        launch(
                            Arc::clone(&dyn_runner),
                            req,
                            hub.task(id),
                            Launch {
                                return_to: Some(1),
                                settle: Duration::from_millis(5),
                                activate: Arc::clone(&activate),
                            },
                        );
                    }
                    Effect::StopTask { .. } => {
                        if let Some(c) = cancel.as_ref() {
                            c.store(true, Ordering::SeqCst);
                        }
                        dyn_runner.stop();
                    }
                    _ => {}
                }
            }
        };
        let fx = model.submit("long task");
        apply(fx, &mut cancel);
        // Wait until it runs, then stop it.
        let deadline = Instant::now() + Duration::from_secs(5);
        while model.phase() != Phase::Running && Instant::now() < deadline {
            for m in rx.drain() {
                if let MainMsg::Agent { id, event } = m {
                    model.agent(id, event);
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(model.phase(), Phase::Running);
        let fx = model.stop();
        apply(fx, &mut cancel);
        for (id, event) in wait_end(&rx) {
            model.agent(id, event);
        }
        assert_eq!(model.phase(), Phase::Finished);
        assert_eq!(model.view().status_line, "Stopped.");
        assert!(model.view().input_enabled);
    }
}
