//! The main-thread controller: owns the UI, the state model, the runner
//! and the tokio runtime, and turns UI actions and agent messages into
//! model events, effects and redraws.
//!
//! Rule for every method: borrow a cell, copy or take what is needed, drop
//! the borrow, then call AppKit. AppKit calls can re-enter the controller
//! (a window resigning key, a sheet's completion handler), so a borrow
//! held across one could fail; `try_borrow*` keeps such a failure a no-op
//! instead of a panic.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSApplication, NSModalResponse,
    NSRunningApplication, NSScreen,
};
use objc2_foundation::NSString;
use tokio::sync::oneshot;

use super::ui::{self, PanelUi, SettingsUi, StatusUi};
use super::{AppDelegate, defaults, keychain::Keychain, on_main, with_controller};
use crate::agent::{AgentRunner, FOCUS_SETTLE, Launch, RunnerDeps, TaskRequest, launch};
use crate::events::{CONFIRM_TIMEOUT, ConfirmRequest, Hub, MainMsg, MainReceiver, hub};
use crate::geometry::{Frame, panel_top_left};
use crate::keys::{KeyCache, KeyStore, check_typed_key, key_for_task};
use crate::settings::{Settings, SettingsForm, key_account, validate};
use crate::state::{AgentEvent, AppModel, DONE_ICON_SECONDS, Effect, TaskId};

/// How long quitting waits for a running task to release held input.
const QUIT_WAIT: Duration = Duration::from_millis(1500);

struct PendingConfirm {
    generation: u64,
    alert: Retained<NSAlert>,
    reply: oneshot::Sender<bool>,
}

pub struct Controller {
    mtm: MainThreadMarker,
    model: RefCell<AppModel>,
    status: StatusUi,
    panel: PanelUi,
    settings: RefCell<Option<SettingsUi>>,
    runner: Arc<dyn AgentRunner>,
    hub: Hub,
    rx: MainReceiver,
    store: Arc<dyn KeyStore>,
    keys: Arc<KeyCache>,
    /// The app in front when the panel last opened (never us).
    return_to: Cell<Option<i32>>,
    /// The app the running task works in.
    task_app: Cell<Option<i32>>,
    cancel: RefCell<Option<Arc<AtomicBool>>>,
    confirm: RefCell<Option<PendingConfirm>>,
    confirm_generation: Cell<u64>,
    /// Owns the worker threads the agent runs on.
    tokio: RefCell<Option<tokio::runtime::Runtime>>,
}

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

fn frame_of(r: objc2_foundation::NSRect) -> Frame {
    Frame::new(r.origin.x, r.origin.y, r.size.width, r.size.height)
}

impl Controller {
    pub fn new(mtm: MainThreadMarker, delegate: &AppDelegate) -> Result<Self, String> {
        let tokio = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("vsa-app-agent")
            .build()
            .map_err(|e| format!("cannot start the async runtime: {e}"))?;
        let (hub, rx) = hub();
        let keys = Arc::new(KeyCache::default());
        let runner = crate::build_runner(RunnerDeps {
            handle: tokio.handle().clone(),
            keys: Arc::clone(&keys),
            hub: hub.clone(),
            log_dir: crate::paths::log_dir(crate::paths::home().as_deref()),
            host_pid: i32::try_from(std::process::id()).unwrap_or(0),
        });
        let target = delegate.as_target();
        Ok(Self {
            mtm,
            model: RefCell::new(AppModel::new()),
            status: ui::status_item(mtm, target),
            panel: ui::panel(mtm, delegate, target),
            settings: RefCell::new(None),
            runner,
            hub,
            rx,
            store: Arc::new(Keychain),
            keys,
            return_to: Cell::new(None),
            task_app: Cell::new(None),
            cancel: RefCell::new(None),
            confirm: RefCell::new(None),
            confirm_generation: Cell::new(0),
            tokio: RefCell::new(Some(tokio)),
        })
    }

    /// Install the waker and draw the first state.
    pub fn start(&self) {
        self.rx.set_waker(Some(Arc::new(|| {
            on_main(|c| c.drain());
        })));
        self.drain();
        self.render();
    }

    fn render(&self) {
        let Ok(model) = self.model.try_borrow() else {
            return;
        };
        let view = model.view();
        drop(model);
        let p = &self.panel;
        p.status.setStringValue(&ns(&view.status_line));
        p.status.setToolTip(Some(&ns(&view.status_line)));
        p.stop.setHidden(!view.stop_visible);
        p.input.setEnabled(view.input_enabled);
        ui::show_icon(self.mtm, &self.status.item, view.icon, &view.tooltip);
    }

    // ---- the status item and the panel ----

    pub fn status_item_clicked(&self) {
        let app = NSApplication::sharedApplication(self.mtm);
        let menu_click = app
            .currentEvent()
            .is_some_and(|e| ui::is_menu_click(e.r#type(), e.modifierFlags()));
        if menu_click {
            self.show_menu();
        } else if self.panel.panel.isVisible() {
            self.close_panel();
        } else {
            self.open_panel();
        }
    }

    /// The menu under the status item: set it, click, unset (so a left
    /// click keeps opening the panel).
    fn show_menu(&self) {
        let item = &self.status.item;
        item.setMenu(Some(&self.status.menu));
        if let Some(button) = item.button(self.mtm) {
            // SAFETY: `performClick:` takes any sender, `nil` included.
            unsafe { button.performClick(None) };
        }
        item.setMenu(None);
    }

    fn open_panel(&self) {
        let busy = self
            .model
            .try_borrow()
            .is_ok_and(|m| m.current_task().is_some());
        if !busy {
            self.return_to
                .set(vsa_macos::frontmost_app().map(|a| a.pid));
        }
        self.place_panel();
        let app = NSApplication::sharedApplication(self.mtm);
        app.activate();
        self.panel.panel.makeKeyAndOrderFront(None);
        if self.panel.input.isEnabled() {
            let _ = self.panel.panel.makeFirstResponder(Some(&self.panel.input));
        }
        if let Ok(mut m) = self.model.try_borrow_mut() {
            m.panel_opened();
        }
        self.render();
    }

    fn place_panel(&self) {
        let item_window = self.status.item.button(self.mtm).and_then(|b| b.window());
        let Some(item_window) = item_window else {
            self.panel.panel.center();
            return;
        };
        let item = frame_of(item_window.frame());
        let visible = item_window
            .screen()
            .or_else(|| NSScreen::mainScreen(self.mtm))
            .map(|s| frame_of(s.visibleFrame()))
            .unwrap_or(Frame::new(0.0, 0.0, 0.0, 0.0));
        let size = self.panel.panel.frame().size;
        let (x, y) = panel_top_left(item, size.width, size.height, visible);
        self.panel
            .panel
            .setFrameTopLeftPoint(objc2_foundation::NSPoint::new(x, y));
    }

    fn close_panel(&self) {
        self.panel.panel.orderOut(None);
    }

    /// The panel lost key focus (a click elsewhere): hide it, unless it is
    /// showing a confirmation.
    pub fn panel_resigned_key(&self) {
        let asking = self.confirm.try_borrow().map_or(true, |c| c.is_some());
        if !asking && self.panel.panel.attachedSheet().is_none() {
            self.close_panel();
        }
    }

    /// Return in the task field.
    pub fn submit(&self) {
        let text = self.panel.input.stringValue().to_string();
        let effects = match self.model.try_borrow_mut() {
            Ok(mut m) => m.submit(&text),
            Err(_) => return,
        };
        self.apply(effects);
        self.render();
    }

    /// Esc in the task field.
    pub fn escape(&self) {
        let effects = match self.model.try_borrow_mut() {
            Ok(mut m) => m.escape(),
            Err(_) => return,
        };
        self.apply(effects);
        self.render();
    }

    /// The Stop button.
    pub fn stop(&self) {
        let effects = match self.model.try_borrow_mut() {
            Ok(mut m) => m.stop(),
            Err(_) => return,
        };
        self.apply(effects);
        self.render();
    }

    fn apply(&self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::ClosePanel => self.close_panel(),
                Effect::StartTask { id, text } => self.start_task(id, text),
                Effect::StopTask { .. } => {
                    if let Ok(c) = self.cancel.try_borrow()
                        && let Some(flag) = c.as_ref()
                    {
                        flag.store(true, Ordering::SeqCst);
                    }
                    self.runner.stop();
                }
                Effect::ResetIconLater { generation } => {
                    let when = DispatchTime::try_from(Duration::from_secs_f64(DONE_ICON_SECONDS));
                    if let Ok(when) = when {
                        let _ = DispatchQueue::main().after(when, move || {
                            with_controller(|c| {
                                if let Ok(mut m) = c.model.try_borrow_mut() {
                                    m.icon_timer(generation);
                                }
                                c.render();
                            });
                        });
                    }
                }
                Effect::DismissConfirm => self.dismiss_confirm(None),
            }
        }
    }

    /// Read the settings and the key, then run the start sequence on a
    /// worker thread. A key problem fails the task at once.
    fn start_task(&self, id: TaskId, text: String) {
        self.panel.input.setStringValue(&ns(""));
        let settings = defaults::load();
        let account = key_account(&settings.model);
        match key_for_task(self.store.as_ref(), account.as_deref(), |name| {
            std::env::var(name).ok()
        }) {
            Ok(Some((account, key))) => self.keys.replace(&account, key),
            Ok(None) => self.keys.clear(),
            Err(err) => {
                self.agent_event(id, AgentEvent::StartFailed(err));
                return;
            }
        }
        let return_to = self.return_to.get();
        self.task_app.set(return_to);
        self.yield_to(return_to);
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut c) = self.cancel.try_borrow_mut() {
            *c = Some(Arc::clone(&cancel));
        }
        launch(
            Arc::clone(&self.runner),
            TaskRequest {
                text,
                settings,
                cancel,
            },
            self.hub.task(id),
            Launch {
                return_to,
                settle: FOCUS_SETTLE,
                activate: Arc::new(vsa_macos::activate_app),
            },
        );
    }

    /// Let the app we hand focus back to activate (macOS 14 cooperative
    /// activation); `vsa_macos::activate_app` then asks it to come forward.
    fn yield_to(&self, pid: Option<i32>) {
        let Some(pid) = pid else {
            return;
        };
        if let Some(other) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
            NSApplication::sharedApplication(self.mtm).yieldActivationToApplication(&other);
        }
    }

    // ---- messages from the agent ----

    pub fn drain(&self) {
        for msg in self.rx.drain() {
            match msg {
                MainMsg::Agent { id, event } => self.agent_event(id, event),
                MainMsg::Confirm(req) => self.show_confirm(req),
            }
        }
        self.render();
    }

    fn agent_event(&self, id: TaskId, event: AgentEvent) {
        let effects = match self.model.try_borrow_mut() {
            Ok(mut m) => m.agent(id, event),
            Err(_) => return,
        };
        self.apply(effects);
        self.render();
    }

    // ---- confirmations (Ask mode) ----

    fn show_confirm(&self, req: ConfirmRequest) {
        let current = self.model.try_borrow().ok().and_then(|m| m.current_task());
        let busy = self.confirm.try_borrow().map_or(true, |c| c.is_some());
        if req.task.is_none() || req.task != current || busy {
            // Not for the running task, or one is already open: no.
            let _ = req.reply.send(false);
            return;
        }
        let generation = self.confirm_generation.get() + 1;
        self.confirm_generation.set(generation);
        let alert = ui::confirm_alert(self.mtm, &req.prompt);
        match self.confirm.try_borrow_mut() {
            Ok(mut slot) => {
                *slot = Some(PendingConfirm {
                    generation,
                    alert: alert.clone(),
                    reply: req.reply,
                });
            }
            Err(_) => {
                let _ = req.reply.send(false);
                return;
            }
        }
        self.place_panel();
        NSApplication::sharedApplication(self.mtm).activate();
        self.panel.panel.makeKeyAndOrderFront(None);
        let handler = RcBlock::new(move |response: NSModalResponse| {
            let yes = response == NSAlertSecondButtonReturn;
            on_main(move |c| c.confirm_answered(generation, yes));
        });
        alert.beginSheetModalForWindow_completionHandler(&self.panel.panel, Some(&handler));
        if let Ok(when) = DispatchTime::try_from(CONFIRM_TIMEOUT) {
            let _ = DispatchQueue::main().after(when, move || {
                with_controller(|c| c.dismiss_confirm(Some(generation)));
            });
        }
    }

    /// Take the pending confirmation if it is `generation` (any, for `None`).
    fn take_confirm(&self, generation: Option<u64>) -> Option<PendingConfirm> {
        let mut slot = self.confirm.try_borrow_mut().ok()?;
        let matches = slot
            .as_ref()
            .is_some_and(|p| generation.is_none_or(|g| g == p.generation));
        if matches { slot.take() } else { None }
    }

    /// The user answered: hide the panel, bring the task's app back on a
    /// worker thread, then reply (yes only when the app came back).
    fn confirm_answered(&self, generation: u64, yes: bool) {
        let Some(pending) = self.take_confirm(Some(generation)) else {
            return;
        };
        self.close_panel();
        let return_to = self.task_app.get();
        self.yield_to(return_to);
        let reply = pending.reply;
        let spawned = std::thread::Builder::new()
            .name("vsa-app-confirm".into())
            .spawn(move || {
                let answer =
                    crate::confirm::settle_answer(yes, return_to, &vsa_macos::activate_app);
                let _ = reply.send(answer);
            });
        // Without a thread the reply was dropped with the closure: no.
        let _ = spawned;
    }

    /// Close an open confirmation as "no": on timeout (its `generation`)
    /// or when its task ended (`None`).
    fn dismiss_confirm(&self, generation: Option<u64>) {
        let Some(pending) = self.take_confirm(generation) else {
            return;
        };
        // The completion handler runs for this end too; the slot is empty
        // by then, so it does nothing.
        self.panel
            .panel
            .endSheet_returnCode(&pending.alert.window(), NSAlertFirstButtonReturn);
        let _ = pending.reply.send(false);
        if generation.is_some() {
            self.close_panel();
            let return_to = self.task_app.get();
            self.yield_to(return_to);
            if let Some(pid) = return_to {
                let _ = std::thread::Builder::new()
                    .name("vsa-app-refocus".into())
                    .spawn(move || vsa_macos::activate_app(pid));
            }
        }
    }

    // ---- menu actions ----

    pub fn open_logs(&self) {
        let Some(dir) = crate::paths::log_dir(crate::paths::home().as_deref()) else {
            return;
        };
        if std::fs::create_dir_all(&dir).is_ok() {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        let _ = std::process::Command::new("/usr/bin/open")
            .arg(&dir)
            .spawn();
    }

    // ---- the Settings window ----

    pub fn open_settings(&self, target: &AnyObject) {
        let exists = self.settings.try_borrow().is_ok_and(|s| s.is_some());
        if !exists {
            let made = ui::settings_window(self.mtm, target);
            if let Ok(mut s) = self.settings.try_borrow_mut() {
                *s = Some(made);
            }
        }
        let Some(window) = self.fill_settings() else {
            return;
        };
        self.close_panel();
        window.center();
        NSApplication::sharedApplication(self.mtm).activate();
        window.makeKeyAndOrderFront(None);
    }

    /// Put the stored settings, the key state and the permissions into the
    /// window; returns the window.
    fn fill_settings(&self) -> Option<Retained<objc2_app_kit::NSWindow>> {
        let settings = defaults::load();
        let form = SettingsForm::from_settings(&settings);
        let key_line = self.key_line(&settings.model);
        let perms = crate::perms::permission_lines(&vsa_macos::permissions()).join("\n");
        let slot = self.settings.try_borrow().ok()?;
        let s = slot.as_ref()?;
        s.key.setStringValue(&ns(""));
        s.key_hint.setStringValue(&ns(&key_line));
        s.model.setStringValue(&ns(&form.model));
        s.autonomy.selectItemAtIndex(form.autonomy_index);
        s.max_turns.setStringValue(&ns(&form.max_turns));
        s.max_seconds.setStringValue(&ns(&form.max_seconds));
        s.permissions.setStringValue(&ns(&perms));
        s.message.setStringValue(&ns(""));
        Some(s.window.clone())
    }

    /// Whether a key is stored for `model`, in words (never the key).
    fn key_line(&self, model: &str) -> String {
        match key_account(model) {
            None => "This model needs no API key.".to_owned(),
            Some(account) => match self.store.get(&account) {
                Ok(Some(_)) => format!("A key is saved in the Keychain ({account})."),
                Ok(None) => format!("No key saved yet ({account})."),
                Err(e) => format!("Keychain: {e}"),
            },
        }
    }

    fn settings_message(&self, text: &str) {
        if let Ok(slot) = self.settings.try_borrow()
            && let Some(s) = slot.as_ref()
        {
            s.message.setStringValue(&ns(text));
        }
    }

    pub fn settings_save(&self) {
        let read = self.settings.try_borrow().ok().and_then(|slot| {
            slot.as_ref().map(|s| {
                (
                    SettingsForm {
                        model: s.model.stringValue().to_string(),
                        autonomy_index: s.autonomy.indexOfSelectedItem(),
                        max_turns: s.max_turns.stringValue().to_string(),
                        max_seconds: s.max_seconds.stringValue().to_string(),
                    },
                    s.key.stringValue().to_string(),
                )
            })
        });
        let Some((form, typed_key)) = read else {
            return;
        };
        let settings: Settings = match validate(&form) {
            Ok(s) => s,
            Err(problems) => {
                self.settings_message(&problems.join(" "));
                return;
            }
        };
        if !typed_key.trim().is_empty() {
            let key = match check_typed_key(&typed_key) {
                Ok(k) => k,
                Err(e) => {
                    self.settings_message(&e);
                    return;
                }
            };
            let Some(account) = key_account(&settings.model) else {
                self.settings_message("This model needs no API key: clear the key field.");
                return;
            };
            if let Err(e) = self.store.set(&account, &key) {
                self.settings_message(&format!("Could not save the key: {e}"));
                return;
            }
        }
        defaults::save(&settings);
        self.settings_close();
    }

    pub fn settings_close(&self) {
        let window = self
            .settings
            .try_borrow()
            .ok()
            .and_then(|slot| slot.as_ref().map(|s| s.window.clone()));
        if let Some(w) = window {
            if let Ok(slot) = self.settings.try_borrow()
                && let Some(s) = slot.as_ref()
            {
                s.key.setStringValue(&ns(""));
            }
            w.orderOut(None);
        }
    }

    pub fn settings_remove_key(&self) {
        let model = self
            .settings
            .try_borrow()
            .ok()
            .and_then(|slot| slot.as_ref().map(|s| s.model.stringValue().to_string()))
            .unwrap_or_default();
        let model = if model.trim().is_empty() {
            defaults::load().model
        } else {
            model
        };
        let Some(account) = key_account(&model) else {
            self.settings_message("This model needs no API key.");
            return;
        };
        let line = match self.store.delete(&account) {
            Ok(()) => self.key_line(&model),
            Err(e) => format!("Could not remove the key: {e}"),
        };
        if let Ok(slot) = self.settings.try_borrow()
            && let Some(s) = slot.as_ref()
        {
            s.key_hint.setStringValue(&ns(&line));
        }
    }

    pub fn settings_request_permissions(&self) {
        let missing = vsa_macos::request_missing(&crate::perms::NEEDS);
        let lines = crate::perms::permission_lines(&vsa_macos::permissions()).join("\n");
        let note = if missing.is_empty() {
            String::new()
        } else {
            let names: Vec<&str> = missing.iter().map(|m| m.name).collect();
            format!(
                "Asked for: {}. Turn them on in System Settings, then quit and reopen the app.",
                names.join(", ")
            )
        };
        if let Ok(slot) = self.settings.try_borrow()
            && let Some(s) = slot.as_ref()
        {
            s.permissions.setStringValue(&ns(&lines));
            s.message.setStringValue(&ns(&note));
        }
    }

    // ---- quitting ----

    /// Stop a running task and give it a moment to release held input.
    pub fn shutdown(&self) {
        self.dismiss_confirm(None);
        if let Ok(c) = self.cancel.try_borrow()
            && let Some(flag) = c.as_ref()
        {
            flag.store(true, Ordering::SeqCst);
        }
        self.runner.stop();
        let deadline = std::time::Instant::now() + QUIT_WAIT;
        while self.runner.is_running() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        self.rx.set_waker(None);
        self.keys.clear();
        if let Ok(mut t) = self.tokio.try_borrow_mut()
            && let Some(rt) = t.take()
        {
            rt.shutdown_timeout(Duration::from_millis(200));
        }
    }
}
