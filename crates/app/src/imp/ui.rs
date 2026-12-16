//! Building the AppKit pieces: the status item, its menu, the panel, the
//! hidden main menu (for Cut/Copy/Paste) and the Settings window. Manual
//! frames, standard controls; every action goes to the app delegate.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{MainThreadMarker, MainThreadOnly, sel};
use objc2_app_kit::{
    NSAlertStyle, NSApplication, NSBackingStoreType, NSButton, NSColor, NSEventMask,
    NSEventModifierFlags, NSFont, NSImage, NSLineBreakMode, NSMenu, NSMenuItem, NSPanel,
    NSPopUpButton, NSSecureTextField, NSStatusBar, NSStatusItem, NSTextField, NSTextFieldDelegate,
    NSVariableStatusItemLength, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowDelegate,
    NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

use crate::settings::Autonomy;
use crate::state::Icon;

pub const PANEL_W: f64 = 380.0;
pub const PANEL_H: f64 = 100.0;

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

/// An SF Symbol, or `None` when the name is unknown on this system.
pub fn symbol(name: &str, description: &str) -> Option<Retained<NSImage>> {
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &ns(name),
        Some(&ns(description)),
    )?;
    image.setTemplate(true);
    Some(image)
}

/// The symbol and the text fallback for each status-item look.
pub fn icon_spec(icon: Icon) -> (&'static str, &'static str, &'static str) {
    match icon {
        Icon::Idle => ("cursorarrow.rays", "VSA", "VoiceScreenAgent"),
        Icon::Running => (
            "cursorarrow.motionlines",
            "VSA…",
            "VoiceScreenAgent is working",
        ),
        Icon::Done => ("checkmark.circle", "VSA ✓", "VoiceScreenAgent finished"),
        Icon::Attention => (
            "exclamationmark.circle",
            "VSA !",
            "VoiceScreenAgent needs attention",
        ),
    }
}

/// A control's target and action.
///
/// # Safety
///
/// `target` must implement `action` with one object argument (`sender`) and
/// stay alive as long as the control can send it.
unsafe fn set_action(control: &objc2_app_kit::NSControl, target: &AnyObject, action: Sel) {
    // SAFETY: the caller guarantees `target` answers `action`.
    unsafe {
        control.setTarget(Some(target));
        control.setAction(Some(action));
    }
}

/// A menu item that sends `action` to `target` (`None`: the responder chain).
///
/// # Safety
///
/// When given, `target` must implement `action` with one object argument
/// and outlive the menu.
unsafe fn menu_item(
    mtm: MainThreadMarker,
    title: &str,
    action: Option<Sel>,
    key: &str,
    target: Option<&AnyObject>,
) -> Retained<NSMenuItem> {
    // SAFETY: `action` is a valid selector; the target rule is the caller's.
    unsafe {
        let item = NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &ns(title),
            action,
            &ns(key),
        );
        item.setTarget(target);
        item
    }
}

pub struct StatusUi {
    pub item: Retained<NSStatusItem>,
    pub menu: Retained<NSMenu>,
}

/// The status item (left click and right click both send
/// `statusItemClicked:`) and the menu shown on right click.
pub fn status_item(mtm: MainThreadMarker, target: &AnyObject) -> StatusUi {
    let bar = NSStatusBar::systemStatusBar();
    let item = bar.statusItemWithLength(NSVariableStatusItemLength);
    if let Some(button) = item.button(mtm) {
        // SAFETY: the delegate implements `statusItemClicked:` and lives
        // for the whole run of the app.
        unsafe { set_action(&button, target, sel!(statusItemClicked:)) };
        button.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);
    }
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns("VoiceScreenAgent"));
    // SAFETY: the delegate implements these actions and outlives the menu;
    // `terminate:` goes to the application object.
    unsafe {
        menu.addItem(&menu_item(
            mtm,
            "Settings…",
            Some(sel!(openSettings:)),
            ",",
            Some(target),
        ));
        menu.addItem(&menu_item(
            mtm,
            "Open Logs Folder",
            Some(sel!(openLogs:)),
            "",
            Some(target),
        ));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        let app = NSApplication::sharedApplication(mtm);
        let app_obj: &AnyObject = &app;
        menu.addItem(&menu_item(
            mtm,
            "Quit VoiceScreenAgent",
            Some(sel!(terminate:)),
            "q",
            Some(app_obj),
        ));
    }
    StatusUi { item, menu }
}

/// Show `icon` on the status item: its symbol, else a short title.
pub fn show_icon(mtm: MainThreadMarker, item: &NSStatusItem, icon: Icon, tooltip: &str) {
    let Some(button) = item.button(mtm) else {
        return;
    };
    let (name, fallback, description) = icon_spec(icon);
    match symbol(name, description) {
        Some(image) => {
            button.setImage(Some(&image));
            button.setTitle(&ns(""));
        }
        None => {
            button.setImage(None);
            button.setTitle(&ns(fallback));
        }
    }
    button.setToolTip(Some(&ns(tooltip)));
}

/// An Edit menu as the (invisible) main menu, so Cmd+X/C/V/A/Z work in
/// text fields of an app without a menu bar of its own.
pub fn install_edit_menu(mtm: MainThreadMarker, app: &NSApplication) {
    let main = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns(""));
    let edit = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns("Edit"));
    let entries: [(&str, Sel, &str); 7] = [
        ("Undo", sel!(undo:), "z"),
        ("Redo", sel!(redo:), "Z"),
        ("Cut", sel!(cut:), "x"),
        ("Copy", sel!(copy:), "c"),
        ("Paste", sel!(paste:), "v"),
        ("Select All", sel!(selectAll:), "a"),
        ("Close Window", sel!(performClose:), "w"),
    ];
    for (title, action, key) in entries {
        // SAFETY: no target: these standard actions go to the first
        // responder, which implements them or disables the item.
        let item = unsafe { menu_item(mtm, title, Some(action), key, None) };
        edit.addItem(&item);
    }
    // SAFETY: no action and no target.
    let holder = unsafe { menu_item(mtm, "Edit", None, "", None) };
    holder.setSubmenu(Some(&edit));
    main.addItem(&holder);
    app.setMainMenu(Some(&main));
}

pub struct PanelUi {
    pub panel: Retained<NSPanel>,
    pub input: Retained<NSTextField>,
    pub status: Retained<NSTextField>,
    pub stop: Retained<NSButton>,
}

/// The task panel: a task field (Return starts, Esc stops or closes; both
/// through the field's delegate), a one-line status, a Stop button (Esc as
/// its key equivalent while the field is disabled) and a gear for Settings.
pub fn panel<D>(mtm: MainThreadMarker, delegate: &D, target: &AnyObject) -> PanelUi
where
    D: NSTextFieldDelegate + NSWindowDelegate + objc2::Message,
{
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        rect(0.0, 0.0, PANEL_W, PANEL_H),
        NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
        NSBackingStoreType::Buffered,
        false,
    );
    // SAFETY: we keep our own strong reference and only order the panel
    // out or close it; it must not be released on close.
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setTitle(&ns("VoiceScreenAgent"));
    panel.setFloatingPanel(true);
    panel.setHidesOnDeactivate(false);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::MoveToActiveSpace
            | NSWindowCollectionBehavior::FullScreenAuxiliary,
    );
    panel.setDelegate(Some(ProtocolObject::from_ref(delegate)));

    let input = NSTextField::initWithFrame(NSTextField::alloc(mtm), rect(14.0, 54.0, 310.0, 28.0));
    input.setPlaceholderString(Some(&ns("What should I do?")));
    input.setFont(Some(&NSFont::systemFontOfSize(14.0)));
    // SAFETY: the delegate lives for the whole run of the app.
    unsafe { input.setDelegate(Some(ProtocolObject::from_ref(delegate))) };

    let gear_image = symbol("gearshape", "Settings");
    // SAFETY: the delegate implements `openSettings:` and outlives the panel.
    let gear = unsafe {
        match &gear_image {
            Some(image) => NSButton::buttonWithImage_target_action(
                image,
                Some(target),
                Some(sel!(openSettings:)),
                mtm,
            ),
            None => NSButton::buttonWithTitle_target_action(
                &ns("Settings"),
                Some(target),
                Some(sel!(openSettings:)),
                mtm,
            ),
        }
    };
    gear.setFrame(rect(330.0, 52.0, 38.0, 32.0));
    gear.setToolTip(Some(&ns("Settings")));

    let status = NSTextField::labelWithString(&ns(""), mtm);
    status.setFrame(rect(16.0, 20.0, 270.0, 18.0));
    status.setFont(Some(&NSFont::systemFontOfSize(12.0)));
    status.setTextColor(Some(&NSColor::secondaryLabelColor()));
    status.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    status.setSelectable(true);

    // SAFETY: the delegate implements `stopClicked:` and outlives the panel.
    let stop = unsafe {
        NSButton::buttonWithTitle_target_action(
            &ns("Stop"),
            Some(target),
            Some(sel!(stopClicked:)),
            mtm,
        )
    };
    stop.setFrame(rect(292.0, 12.0, 78.0, 32.0));
    stop.setKeyEquivalent(&ns("\u{1b}"));
    stop.setHidden(true);

    if let Some(content) = panel.contentView() {
        let views: [&NSView; 4] = [&input, &gear, &status, &stop];
        for v in views {
            content.addSubview(v);
        }
    }
    panel.setInitialFirstResponder(Some(&input));
    PanelUi {
        panel,
        input,
        status,
        stop,
    }
}

pub struct SettingsUi {
    pub window: Retained<NSWindow>,
    pub key: Retained<NSSecureTextField>,
    pub key_hint: Retained<NSTextField>,
    pub model: Retained<NSTextField>,
    pub autonomy: Retained<NSPopUpButton>,
    pub max_turns: Retained<NSTextField>,
    pub max_seconds: Retained<NSTextField>,
    pub permissions: Retained<NSTextField>,
    pub message: Retained<NSTextField>,
}

const SETTINGS_W: f64 = 500.0;
const SETTINGS_H: f64 = 430.0;
const LABEL_X: f64 = 20.0;
const LABEL_W: f64 = 120.0;
const FIELD_X: f64 = 150.0;
const FIELD_W: f64 = 330.0;

fn label(mtm: MainThreadMarker, text: &str, frame: NSRect) -> Retained<NSTextField> {
    let l = NSTextField::labelWithString(&ns(text), mtm);
    l.setFrame(frame);
    l
}

fn note(mtm: MainThreadMarker, text: &str, frame: NSRect) -> Retained<NSTextField> {
    let l = NSTextField::wrappingLabelWithString(&ns(text), mtm);
    l.setFrame(frame);
    l.setFont(Some(&NSFont::systemFontOfSize(11.0)));
    l.setTextColor(Some(&NSColor::secondaryLabelColor()));
    l.setSelectable(false);
    l
}

/// # Safety
///
/// `target` must implement `action` with one object argument and outlive
/// the button.
unsafe fn button(
    mtm: MainThreadMarker,
    title: &str,
    target: &AnyObject,
    action: Sel,
    frame: NSRect,
) -> Retained<NSButton> {
    // SAFETY: the caller's guarantee.
    let b = unsafe {
        NSButton::buttonWithTitle_target_action(&ns(title), Some(target), Some(action), mtm)
    };
    b.setFrame(frame);
    b
}

/// The Settings window. Fields are filled by the controller.
pub fn settings_window(mtm: MainThreadMarker, target: &AnyObject) -> SettingsUi {
    // SAFETY: `releasedWhenClosed` is turned off right below, before the
    // window can be closed; we keep our own strong reference.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            rect(0.0, 0.0, SETTINGS_W, SETTINGS_H),
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // SAFETY: see above.
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&ns("VoiceScreenAgent Settings"));

    let top = SETTINGS_H - 20.0;
    let row = |n: f64| top - 26.0 - n;

    let key_label = label(mtm, "API key", rect(LABEL_X, row(0.0), LABEL_W, 22.0));
    let key = NSSecureTextField::initWithFrame(
        NSSecureTextField::alloc(mtm),
        rect(FIELD_X, row(0.0), FIELD_W, 24.0),
    );
    key.setPlaceholderString(Some(&ns("Paste a new key to save it")));
    let key_hint = note(mtm, "", rect(FIELD_X, row(38.0), FIELD_W - 100.0, 30.0));
    // SAFETY: the delegate implements every action below and outlives the
    // window.
    let remove = unsafe {
        button(
            mtm,
            "Remove Key",
            target,
            sel!(settingsRemoveKey:),
            rect(FIELD_X + FIELD_W - 100.0, row(36.0), 100.0, 28.0),
        )
    };

    let model_label = label(mtm, "Model", rect(LABEL_X, row(76.0), LABEL_W, 22.0));
    let model = NSTextField::initWithFrame(
        NSTextField::alloc(mtm),
        rect(FIELD_X, row(76.0), FIELD_W, 24.0),
    );
    model.setPlaceholderString(Some(&ns(vsa_models::DEFAULT_PROVIDER)));

    let autonomy_label = label(mtm, "Autonomy", rect(LABEL_X, row(112.0), LABEL_W, 22.0));
    let autonomy = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        rect(FIELD_X - 3.0, row(114.0), FIELD_W + 6.0, 28.0),
        false,
    );
    for a in Autonomy::ALL {
        autonomy.addItemWithTitle(&ns(a.title()));
    }

    let turns_label = label(mtm, "Max turns", rect(LABEL_X, row(150.0), LABEL_W, 22.0));
    let max_turns = NSTextField::initWithFrame(
        NSTextField::alloc(mtm),
        rect(FIELD_X, row(150.0), 80.0, 24.0),
    );
    let seconds_label = label(
        mtm,
        "Max seconds",
        rect(FIELD_X + 110.0, row(150.0), 100.0, 22.0),
    );
    let max_seconds = NSTextField::initWithFrame(
        NSTextField::alloc(mtm),
        rect(FIELD_X + 210.0, row(150.0), 80.0, 24.0),
    );

    let perm_label = label(mtm, "Permissions", rect(LABEL_X, row(192.0), LABEL_W, 22.0));
    let permissions = NSTextField::wrappingLabelWithString(&ns(""), mtm);
    permissions.setFrame(rect(FIELD_X, row(236.0), FIELD_W - 100.0, 62.0));
    permissions.setSelectable(false);
    // SAFETY: as above.
    let request = unsafe {
        button(
            mtm,
            "Request…",
            target,
            sel!(settingsRequestPermissions:),
            rect(FIELD_X + FIELD_W - 100.0, row(196.0), 100.0, 28.0),
        )
    };
    let perm_note = note(
        mtm,
        "Grant them to VoiceScreenAgent in System Settings > Privacy & Security. Screen Recording and Input Monitoring take effect after you quit and reopen the app.",
        rect(FIELD_X, row(282.0), FIELD_W, 42.0),
    );

    let message = NSTextField::wrappingLabelWithString(&ns(""), mtm);
    message.setFrame(rect(LABEL_X, 56.0, SETTINGS_W - 2.0 * LABEL_X, 36.0));
    message.setTextColor(Some(&NSColor::systemRedColor()));
    message.setSelectable(false);

    // SAFETY: as above.
    let (cancel, save) = unsafe {
        (
            button(
                mtm,
                "Cancel",
                target,
                sel!(settingsCancel:),
                rect(SETTINGS_W - 220.0, 14.0, 100.0, 32.0),
            ),
            button(
                mtm,
                "Save",
                target,
                sel!(settingsSave:),
                rect(SETTINGS_W - 116.0, 14.0, 100.0, 32.0),
            ),
        )
    };
    save.setKeyEquivalent(&ns("\r"));
    cancel.setKeyEquivalent(&ns("\u{1b}"));

    if let Some(content) = window.contentView() {
        let views: [&NSView; 19] = [
            &key_label,
            &key,
            &key_hint,
            &remove,
            &model_label,
            &model,
            &autonomy_label,
            &autonomy,
            &turns_label,
            &max_turns,
            &seconds_label,
            &max_seconds,
            &perm_label,
            &permissions,
            &request,
            &perm_note,
            &message,
            &cancel,
            &save,
        ];
        for v in views {
            content.addSubview(v);
        }
    }
    window.setInitialFirstResponder(Some(&key));
    SettingsUi {
        window,
        key,
        key_hint,
        model,
        autonomy,
        max_turns,
        max_seconds,
        permissions,
        message,
    }
}

/// The confirmation alert for a prompt line; default button: no.
pub fn confirm_alert(mtm: MainThreadMarker, prompt: &str) -> Retained<objc2_app_kit::NSAlert> {
    let alert = objc2_app_kit::NSAlert::new(mtm);
    alert.setMessageText(&ns(crate::confirm::TITLE));
    alert.setInformativeText(&ns(prompt));
    alert.setAlertStyle(NSAlertStyle::Warning);
    let _ = alert.addButtonWithTitle(&ns(crate::confirm::NO_BUTTON));
    let _ = alert.addButtonWithTitle(&ns(crate::confirm::YES_BUTTON));
    alert
}

/// True for a right click, or a left click with Control held.
pub fn is_menu_click(event_type: objc2_app_kit::NSEventType, flags: NSEventModifierFlags) -> bool {
    use objc2_app_kit::NSEventType;
    event_type == NSEventType::RightMouseUp
        || event_type == NSEventType::RightMouseDown
        || (event_type == NSEventType::LeftMouseUp && flags.contains(NSEventModifierFlags::Control))
}
