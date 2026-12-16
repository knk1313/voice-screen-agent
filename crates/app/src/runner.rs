//! The real [`AgentRunner`]: `vsa-runtime` on the app's tokio runtime.
//!
//! One `vsa_runtime::Runtime` is kept between tasks and rebuilt when the
//! settings change. It is built with a [`SwitchPresenter`], which forwards
//! to the task running now, and, in Ask mode, with the [`AppConfirmer`]
//! (an alert on the main thread). The key lookup reads the [`KeyCache`]
//! the main thread filled from the Keychain at task start.
//!
//! A stop sets the task's cancel flag. While the task runs, a watcher
//! calls `Runtime::stop` every poll once the flag is set: `Runtime::stop`
//! only stops a task that has begun, so a stop that lands while the
//! runtime is still starting the task is repeated until it takes.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use vsa_brain::RunResult;
use vsa_runtime::{Runtime, RuntimeError, RuntimeOptions, StopKey};
use vsa_types::{Confirmer, Mode, Presenter};

use crate::agent::{AgentRunner, RunnerDeps, TaskRequest};
use crate::errors::StartError;
use crate::events::{AppConfirmer, SwitchPresenter, TaskEvents};
use crate::settings::{Autonomy, Settings};
use crate::state::TaskOutcome;

/// How often a running task's cancel flag is checked.
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// The runtime's options for `settings`.
pub fn options(
    settings: &Settings,
    deps: &RunnerDeps,
    confirmer: Arc<dyn Confirmer>,
) -> RuntimeOptions {
    let keys = Arc::clone(&deps.keys);
    let key_lookup: vsa_runtime::KeyLookup = Arc::new(move |env: &str| keys.lookup(env));
    RuntimeOptions {
        provider: settings.model.clone(),
        decider: None,
        mode: Mode::Drive,
        live: true,
        autonomy: match settings.autonomy {
            Autonomy::Auto => vsa_runtime::Autonomy::Auto,
            Autonomy::Ask => vsa_runtime::Autonomy::Ask,
        },
        stop_key: StopKey::Esc,
        target_app: None,
        max_turns: settings.max_turns,
        max_seconds: settings.max_seconds,
        key_lookup: Some(key_lookup),
        base_urls: Vec::new(),
        log_dir: deps.log_dir.clone(),
        confirmer: match settings.autonomy {
            Autonomy::Ask => Some(confirmer),
            Autonomy::Auto => None,
        },
        host_app_pid: Some(deps.host_pid),
        ..RuntimeOptions::default()
    }
}

/// The runtime's start error as the app's.
pub fn start_error(e: RuntimeError) -> StartError {
    match e {
        RuntimeError::MissingKey { env } => StartError::MissingKey { env },
        RuntimeError::Permission { what, fix } => StartError::Permission { what, fix },
        RuntimeError::Unsupported(why) => StartError::Unsupported(why),
        RuntimeError::Other(why) => StartError::Other(why),
    }
}

/// How a run ended, as the app's outcome.
pub fn outcome(r: RunResult) -> TaskOutcome {
    TaskOutcome {
        status: r.status,
        summary: r.summary,
        error: r.error,
    }
}

#[derive(Default)]
struct Inner {
    /// The runtime and the settings it was built with.
    cached: Option<(Settings, Arc<Runtime>)>,
    /// The running task's cancel flag.
    cancel: Option<Arc<AtomicBool>>,
    running: bool,
}

pub struct RuntimeRunner {
    deps: RunnerDeps,
    inner: Arc<Mutex<Inner>>,
    presenter: Arc<SwitchPresenter>,
    confirmer: Arc<dyn Confirmer>,
}

fn lock(inner: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    inner.lock().unwrap_or_else(|e| e.into_inner())
}

impl RuntimeRunner {
    pub fn new(deps: RunnerDeps) -> Self {
        let presenter = Arc::new(SwitchPresenter::default());
        let confirmer: Arc<dyn Confirmer> =
            Arc::new(AppConfirmer::new(deps.hub.clone(), Arc::clone(&presenter)));
        Self {
            deps,
            inner: Arc::default(),
            presenter,
            confirmer,
        }
    }
}

/// Reports the end of a task exactly once, also when the task's future
/// panics or is dropped, and marks the runner idle.
struct Reporter {
    events: TaskEvents,
    inner: Arc<Mutex<Inner>>,
    presenter: Arc<SwitchPresenter>,
    sent: bool,
}

impl Reporter {
    fn finish(mut self, end: Result<TaskOutcome, StartError>) {
        self.close();
        match end {
            Ok(o) => self.events.finished(o),
            Err(e) => self.events.start_failed(e),
        }
        self.sent = true;
    }

    fn close(&self) {
        self.presenter.set(None);
        let mut inner = lock(&self.inner);
        inner.running = false;
        inner.cancel = None;
    }
}

impl Drop for Reporter {
    fn drop(&mut self) {
        if !self.sent {
            self.close();
            self.events.finished(TaskOutcome {
                status: vsa_brain::RunStatus::Error,
                summary: String::new(),
                error: Some("the agent stopped unexpectedly".into()),
            });
        }
    }
}

/// The cached runtime for `settings`, or a new one (the old one is shut
/// down off the async threads).
fn runtime_for(
    inner: &Mutex<Inner>,
    settings: &Settings,
    deps: &RunnerDeps,
    presenter: &Arc<SwitchPresenter>,
    confirmer: &Arc<dyn Confirmer>,
) -> Result<Arc<Runtime>, RuntimeError> {
    let old = {
        let mut guard = lock(inner);
        match guard.cached.as_ref() {
            Some((s, rt)) if s == settings => return Ok(Arc::clone(rt)),
            _ => guard.cached.take(),
        }
    };
    if let Some((_, rt)) = old
        && let Ok(rt) = Arc::try_unwrap(rt)
    {
        let _ = std::thread::Builder::new()
            .name("vsa-app-shutdown".into())
            .spawn(move || rt.shutdown());
    }
    let shown: Arc<dyn Presenter> = Arc::clone(presenter) as Arc<dyn Presenter>;
    let rt = Arc::new(Runtime::start(
        options(settings, deps, Arc::clone(confirmer)),
        shown,
    )?);
    lock(inner).cached = Some((settings.clone(), Arc::clone(&rt)));
    Ok(rt)
}

impl AgentRunner for RuntimeRunner {
    fn start_task(&self, request: TaskRequest, events: TaskEvents) {
        {
            let mut inner = lock(&self.inner);
            if inner.running {
                drop(inner);
                events.start_failed(StartError::Other("another task is still running".into()));
                return;
            }
            inner.running = true;
            inner.cancel = Some(Arc::clone(&request.cancel));
        }
        let reporter = Reporter {
            events: events.clone(),
            inner: Arc::clone(&self.inner),
            presenter: Arc::clone(&self.presenter),
            sent: false,
        };
        let inner = Arc::clone(&self.inner);
        let deps = self.deps.clone();
        let presenter = Arc::clone(&self.presenter);
        let confirmer = Arc::clone(&self.confirmer);
        self.deps.handle.spawn(async move {
            // Starting a session blocks (capture, the input tap): off the
            // async threads, still inside the runtime.
            let settings = request.settings.clone();
            let shown = Arc::clone(&presenter);
            let started = tokio::task::spawn_blocking(move || {
                runtime_for(&inner, &settings, &deps, &shown, &confirmer)
            })
            .await;
            let rt = match started {
                Ok(Ok(rt)) => rt,
                Ok(Err(e)) => {
                    reporter.finish(Err(start_error(e)));
                    return;
                }
                Err(e) => {
                    reporter.finish(Err(StartError::Other(format!(
                        "the agent could not start: {e}"
                    ))));
                    return;
                }
            };
            if request.cancelled() {
                reporter.finish(Ok(TaskOutcome::stopped()));
                return;
            }
            presenter.set(Some(events.clone()));
            events.started();
            let watch_rt = Arc::clone(&rt);
            let cancel = Arc::clone(&request.cancel);
            let watcher = tokio::spawn(async move {
                loop {
                    if cancel.load(Ordering::SeqCst) {
                        watch_rt.stop();
                    }
                    tokio::time::sleep(CANCEL_POLL).await;
                }
            });
            let result = rt.run(&request.text).await;
            watcher.abort();
            reporter.finish(Ok(outcome(result)));
        });
    }

    fn stop(&self) {
        let (cancel, rt) = {
            let inner = lock(&self.inner);
            (
                inner.cancel.clone(),
                inner.cached.as_ref().map(|(_, rt)| Arc::clone(rt)),
            )
        };
        if let Some(c) = cancel {
            c.store(true, Ordering::SeqCst);
            if let Some(rt) = rt {
                rt.stop();
            }
        }
    }

    fn is_running(&self) -> bool {
        lock(&self.inner).running
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::events::hub;
    use crate::keys::{ApiKey, KeyCache};

    fn deps(handle: tokio::runtime::Handle) -> RunnerDeps {
        let keys = Arc::new(KeyCache::default());
        if let Some(k) = ApiKey::new("sk-test") {
            keys.replace("VSA_APP_TEST_KEY", k);
        }
        RunnerDeps {
            handle,
            keys,
            hub: hub().0,
            log_dir: Some(PathBuf::from("/tmp/logs")),
            host_pid: 4242,
        }
    }

    #[tokio::test]
    async fn options_follow_the_settings() {
        let d = deps(tokio::runtime::Handle::current());
        let confirmer: Arc<dyn Confirmer> =
            Arc::new(AppConfirmer::new(d.hub.clone(), Arc::default()));
        let settings = Settings {
            model: "anthropic:claude-haiku-5-5".into(),
            autonomy: Autonomy::Auto,
            max_turns: 12,
            max_seconds: 90.0,
        };
        let o = options(&settings, &d, Arc::clone(&confirmer));
        assert_eq!(o.provider, "anthropic:claude-haiku-5-5");
        assert_eq!(o.mode, Mode::Drive);
        assert!(o.live);
        assert!(matches!(o.autonomy, vsa_runtime::Autonomy::Auto));
        assert!(matches!(o.stop_key, StopKey::Esc));
        assert_eq!((o.max_turns, o.max_seconds), (12, 90.0));
        assert_eq!(o.host_app_pid, Some(4242));
        assert_eq!(o.log_dir, Some(PathBuf::from("/tmp/logs")));
        assert!(o.confirmer.is_none(), "auto never asks");
        let lookup = o.key_lookup.as_ref().map(|f| f("VSA_APP_TEST_KEY"));
        assert_eq!(lookup, Some(Some("sk-test".to_owned())));

        let ask = Settings {
            autonomy: Autonomy::Ask,
            ..settings
        };
        let o = options(&ask, &d, confirmer);
        assert!(matches!(o.autonomy, vsa_runtime::Autonomy::Ask));
        assert!(o.confirmer.is_some(), "ask mode asks through the app");
    }

    #[test]
    fn runtime_errors_become_app_errors() {
        assert_eq!(
            start_error(RuntimeError::MissingKey {
                env: "ANTHROPIC_API_KEY".into()
            }),
            StartError::MissingKey {
                env: "ANTHROPIC_API_KEY".into()
            }
        );
        assert_eq!(
            start_error(RuntimeError::Permission {
                what: "Accessibility".into(),
                fix: "System Settings".into()
            }),
            StartError::Permission {
                what: "Accessibility".into(),
                fix: "System Settings".into()
            }
        );
        assert_eq!(
            start_error(RuntimeError::Unsupported("x".into())),
            StartError::Unsupported("x".into())
        );
        assert_eq!(
            start_error(RuntimeError::Other("y".into())),
            StartError::Other("y".into())
        );
    }

    #[test]
    fn a_fresh_runner_is_idle_and_stop_is_harmless() {
        let rt = tokio::runtime::Builder::new_current_thread().build();
        let Ok(rt) = rt else {
            return;
        };
        let runner = RuntimeRunner::new(deps(rt.handle().clone()));
        assert!(!runner.is_running());
        runner.stop();
        assert!(!runner.is_running());
    }
}
