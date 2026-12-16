//! macOS: the AppKit application.
//!
//! Threading: the main thread runs `NSApplication::run` with an accessory
//! activation policy (no Dock icon). Everything that touches AppKit lives
//! in the [`Controller`], which only the main thread sees. Agent threads
//! push messages through the [`crate::events::Hub`]; its waker dispatches a
//! drain onto the main queue, which the main run loop services (also while
//! menus track and sheets run). A tokio multi-thread runtime, owned by the
//! controller, runs the agent.
//!
//! Every closure the main queue runs avoids panics (dispatch calls it
//! through an `extern "C"` trampoline): the controller's cells are only
//! ever borrowed with `try_borrow*`, and no borrow is held across an
//! AppKit call that can call back into the controller.

mod controller;
mod defaults;
mod keychain;
mod ui;

use std::cell::{OnceCell, RefCell};
use std::process::ExitCode;
use std::rc::{Rc, Weak};

use dispatch2::DispatchQueue;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSControl,
    NSControlTextEditingDelegate, NSTextFieldDelegate, NSTextView, NSWindowDelegate,
};
use objc2_foundation::{NSNotification, NSObject};

use controller::Controller;

thread_local! {
    /// The controller, for work dispatched onto the main queue. Only the
    /// main thread ever sets or reads it.
    static CONTROLLER: RefCell<Weak<Controller>> = const { RefCell::new(Weak::new()) };
}

/// Run `f` with the controller, on the main thread only. Does nothing
/// elsewhere, before launch, or while the slot is busy.
fn with_controller(f: impl FnOnce(&Controller)) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    let controller = CONTROLLER.with(|slot| slot.try_borrow().ok().and_then(|w| w.upgrade()));
    if let Some(c) = controller {
        autoreleasepool(|_| f(&c));
    }
}

/// Run `f` with the controller on the main thread, soon.
fn on_main(f: impl FnOnce(&Controller) + Send + 'static) {
    DispatchQueue::main().exec_async(move || with_controller(f));
}

#[derive(Default)]
struct DelegateIvars {
    controller: OnceCell<Rc<Controller>>,
}

define_class!(
    // SAFETY:
    // - NSObject has no subclassing requirements.
    // - `AppDelegate` does not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = DelegateIvars]
    struct AppDelegate;

    // SAFETY: no requirements.
    unsafe impl NSObjectProtocol for AppDelegate {}

    // SAFETY: the methods below have the protocol's signatures.
    unsafe impl NSApplicationDelegate for AppDelegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _n: &NSNotification) {
            self.launch();
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _n: &NSNotification) {
            if let Some(c) = self.ivars().controller.get() {
                c.shutdown();
            }
        }
    }

    // SAFETY: `windowDidResignKey:` takes a notification and returns void.
    unsafe impl NSWindowDelegate for AppDelegate {
        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _n: &NSNotification) {
            if let Some(c) = self.ivars().controller.get() {
                c.panel_resigned_key();
            }
        }
    }

    // SAFETY: `control:textView:doCommandBySelector:` takes a control, a
    // text view and a selector and returns BOOL.
    unsafe impl NSControlTextEditingDelegate for AppDelegate {
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn do_command(&self, _control: &NSControl, _text_view: &NSTextView, command: Sel) -> bool {
            match self.ivars().controller.get() {
                Some(c) if command == objc2::sel!(insertNewline:) => {
                    c.submit();
                    true
                }
                Some(c) if command == objc2::sel!(cancelOperation:) => {
                    c.escape();
                    true
                }
                _ => false,
            }
        }
    }

    // SAFETY: no required methods.
    unsafe impl NSTextFieldDelegate for AppDelegate {}

    // Actions: each takes the sender and returns void.
    impl AppDelegate {
        #[unsafe(method(statusItemClicked:))]
        fn status_item_clicked(&self, _sender: Option<&AnyObject>) {
            if let Some(c) = self.ivars().controller.get() {
                c.status_item_clicked();
            }
        }

        #[unsafe(method(stopClicked:))]
        fn stop_clicked(&self, _sender: Option<&AnyObject>) {
            if let Some(c) = self.ivars().controller.get() {
                c.stop();
            }
        }

        #[unsafe(method(openSettings:))]
        fn open_settings(&self, _sender: Option<&AnyObject>) {
            if let Some(c) = self.ivars().controller.get() {
                c.open_settings(self.as_target());
            }
        }

        #[unsafe(method(openLogs:))]
        fn open_logs(&self, _sender: Option<&AnyObject>) {
            if let Some(c) = self.ivars().controller.get() {
                c.open_logs();
            }
        }

        #[unsafe(method(settingsSave:))]
        fn settings_save(&self, _sender: Option<&AnyObject>) {
            if let Some(c) = self.ivars().controller.get() {
                c.settings_save();
            }
        }

        #[unsafe(method(settingsCancel:))]
        fn settings_cancel(&self, _sender: Option<&AnyObject>) {
            if let Some(c) = self.ivars().controller.get() {
                c.settings_close();
            }
        }

        #[unsafe(method(settingsRemoveKey:))]
        fn settings_remove_key(&self, _sender: Option<&AnyObject>) {
            if let Some(c) = self.ivars().controller.get() {
                c.settings_remove_key();
            }
        }

        #[unsafe(method(settingsRequestPermissions:))]
        fn settings_request_permissions(&self, _sender: Option<&AnyObject>) {
            if let Some(c) = self.ivars().controller.get() {
                c.settings_request_permissions();
            }
        }
    }
);

impl AppDelegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars::default());
        // SAFETY: NSObject's `init` takes nothing and returns the object.
        unsafe { msg_send![super(this), init] }
    }

    fn as_target(&self) -> &AnyObject {
        self.as_ref()
    }

    /// Build the controller and its UI (once).
    fn launch(&self) {
        if self.ivars().controller.get().is_some() {
            return;
        }
        let mtm = self.mtm();
        match Controller::new(mtm, self) {
            Ok(c) => {
                let c = Rc::new(c);
                CONTROLLER.with(|slot| {
                    if let Ok(mut s) = slot.try_borrow_mut() {
                        *s = Rc::downgrade(&c);
                    }
                });
                let _ = self.ivars().controller.set(c);
                if let Some(c) = self.ivars().controller.get() {
                    c.start();
                }
            }
            Err(e) => {
                eprintln!("vsa-menubar: {e}");
                NSApplication::sharedApplication(mtm).terminate(None);
            }
        }
    }
}

/// Run the menu bar app until it quits. Must be called on the main thread.
pub fn run() -> ExitCode {
    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("vsa-menubar: must start on the main thread");
        return ExitCode::FAILURE;
    };
    vsa_macos::warm_keyboard_layout();
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    ui::install_edit_menu(mtm, &app);
    let delegate = AppDelegate::new(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.run();
    // `run` returns only when stopped (terminate exits the process).
    drop(delegate);
    ExitCode::SUCCESS
}
