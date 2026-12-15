use std::sync::{Arc, Mutex};

use vsa_types::{
    AppOpener, Command, Frame, HeldState, HoldTarget, InputBackend, InputError, Key, Mapping,
    MouseButton, OsEvent, ParsedCommand, Point, PostTarget, SessionClock, StopFlag, Via,
};

use super::{ExecConfig, ExecCore};
use crate::EventPlanner;
use crate::fake::{FakeNode, FakeTree, NodeSpec};
use crate::node::AxNode;
use crate::table::{SourceCore, WalkLimits};

const PID: i32 = 4242;

#[derive(Clone, Default)]
struct Recorder {
    posted: Arc<Mutex<Vec<(OsEvent, PostTarget)>>>,
    fail_after: Option<usize>,
}

impl Recorder {
    fn posted(&self) -> Vec<(OsEvent, PostTarget)> {
        self.posted.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl InputBackend for Recorder {
    fn name(&self) -> &str {
        "recorder"
    }
    fn post(&mut self, event: &OsEvent, target: PostTarget) -> Result<(), InputError> {
        let mut g = self
            .posted
            .lock()
            .map_err(|_| InputError::Failed("poisoned".into()))?;
        if self.fail_after.is_some_and(|n| g.len() >= n) {
            return Err(InputError::Failed("backend refused".into()));
        }
        g.push((event.clone(), target));
        Ok(())
    }
}

#[derive(Default)]
struct Opener {
    calls: Mutex<Vec<(String, bool, bool)>>,
}

impl AppOpener for Opener {
    fn open(&self, name: &str, activate: bool, check_only: bool) -> Result<(), String> {
        if let Ok(mut g) = self.calls.lock() {
            g.push((name.to_owned(), activate, check_only));
        }
        if name == "Nope" {
            Err("open_not_found".into())
        } else {
            Ok(())
        }
    }
}

fn key(k: &str) -> Key {
    Key::canonical(k).unwrap_or_else(|| panic!("bad key {k}"))
}

/// A tiny stand-in for `vsa_act::plan_events`.
fn planner() -> EventPlanner {
    Arc::new(
        |cmd: &Command,
         m: Option<&Mapping>,
         held: &mut HeldState|
         -> Result<Vec<OsEvent>, String> {
            let flags = held.flags();
            match cmd {
                Command::Click { at, button, .. } => {
                    let m = m.ok_or("pointer command without a frame mapping")?;
                    let g = m.to_global(*at);
                    Ok(vec![
                        OsEvent::MouseMove { at: g, flags },
                        OsEvent::MouseDown {
                            at: Some(g),
                            button: *button,
                            click_state: 1,
                            flags,
                        },
                        OsEvent::MouseUp {
                            at: Some(g),
                            button: *button,
                            click_state: 1,
                            flags,
                        },
                    ])
                }
                Command::Type { text } => Ok(vec![OsEvent::Unicode {
                    text: text.clone(),
                    flags,
                }]),
                Command::Press { keys } => {
                    let mut v = Vec::new();
                    for k in keys {
                        v.push(OsEvent::KeyDown {
                            key: k.clone(),
                            flags,
                        });
                    }
                    for k in keys.iter().rev() {
                        v.push(OsEvent::KeyUp {
                            key: k.clone(),
                            flags,
                        });
                    }
                    Ok(v)
                }
                Command::Hold(HoldTarget::Key(k)) => {
                    held.keys.push(k.clone());
                    Ok(vec![OsEvent::KeyDown {
                        key: k.clone(),
                        flags,
                    }])
                }
                Command::Wait { ms } => Ok(vec![OsEvent::Sleep { ms: *ms }]),
                _ => Ok(Vec::new()),
            }
        },
    )
}

fn frame() -> Frame {
    Frame {
        jpeg: bytes::Bytes::new(),
        width: 2000,
        height: 1000,
        t: 0.0,
        seq: 1,
        display: None,
        changed: true,
        diff: 0.0,
        changed_rect: None,
        label: String::new(),
    }
}

fn pc(command: Command) -> ParsedCommand {
    ParsedCommand {
        line: format!("{command:?}"),
        command,
        source: None,
        index: 0,
    }
}

struct Ids {
    app: usize,
    send: usize,
    field: usize,
    pw: usize,
    plain: usize,
    off: usize,
}

/// A window with a pressable button, an editable field, a password field,
/// a button without AXPress and a disabled button.
fn world() -> (FakeTree, Ids) {
    let tree = FakeTree::new();
    let app = tree.add(NodeSpec::new("AXApplication"));
    let win = tree.add(NodeSpec::new("AXWindow").frame(0.0, 0.0, 2000.0, 1000.0));
    tree.set_windows(app, &[win]);
    let send = tree.add(
        NodeSpec::new("AXButton")
            .title("Send")
            .action("AXPress")
            .frame(100.0, 100.0, 80.0, 40.0),
    );
    let field = tree.add(
        NodeSpec::new("AXTextField")
            .placeholder("To")
            .value("")
            .editable()
            .frame(100.0, 200.0, 300.0, 40.0),
    );
    let pw = tree.add(
        NodeSpec::new("AXTextField")
            .subrole("AXSecureTextField")
            .value("secret")
            .editable()
            .frame(100.0, 300.0, 300.0, 40.0),
    );
    let plain = tree.add(
        NodeSpec::new("AXButton")
            .title("Custom")
            .frame(500.0, 100.0, 100.0, 40.0),
    );
    let off = tree.add(
        NodeSpec::new("AXButton")
            .title("Archive")
            .action("AXPress")
            .enabled(false)
            .frame(700.0, 100.0, 100.0, 40.0),
    );
    tree.set_children(win, &[send, field, pw, plain, off]);
    (
        tree,
        Ids {
            app,
            send,
            field,
            pw,
            plain,
            off,
        },
    )
}

struct Rig {
    tree: FakeTree,
    ids: Ids,
    source: Arc<SourceCore<FakeNode>>,
    rec: Recorder,
    opener: Arc<Opener>,
    stop: StopFlag,
    exec: ExecCore<FakeNode>,
}

fn rig_with(rec: Recorder, with_planner: bool) -> Rig {
    let (tree, ids) = world();
    let source = Arc::new(SourceCore::new(
        Some(tree.node(ids.app)),
        WalkLimits::default(),
    ));
    let opener = Arc::new(Opener::default());
    let stop = StopFlag::new();
    let mut exec = ExecCore::new(
        PID,
        Arc::clone(&source),
        Box::new(rec.clone()),
        Arc::clone(&opener) as Arc<dyn AppOpener>,
        SessionClock::new(),
        stop.clone(),
    );
    exec.set_config(ExecConfig {
        insert_settle: std::time::Duration::from_millis(20),
        ..ExecConfig::default()
    });
    if with_planner {
        exec.set_planner(planner());
    }
    Rig {
        tree,
        ids,
        source,
        rec,
        opener,
        stop,
        exec,
    }
}

fn rig() -> Rig {
    rig_with(Recorder::default(), true)
}

fn click(x: i32, y: i32) -> ParsedCommand {
    pc(Command::Click {
        at: Point::new(x, y),
        button: MouseButton::Left,
        count: 1,
    })
}

fn element_id(r: &Rig, title_or_placeholder: &str) -> u32 {
    let Some(t) = r.source.latest() else {
        panic!("no table");
    };
    t.table
        .elements
        .iter()
        .find(|e| e.name.as_deref() == Some(title_or_placeholder))
        .map(|e| e.id)
        .unwrap_or_else(|| panic!("{title_or_placeholder} not listed"))
}

#[tokio::test]
async fn left_click_on_a_button_presses_it_through_ax() {
    let mut r = rig();
    let f = frame();
    let out = r.exec.execute(&click(120, 110), Some(&f)).await;
    assert_eq!(out.error, None);
    assert_eq!(out.via, Via::AxPress);
    assert!(out.injected);
    assert!(r.rec.posted().is_empty());
    assert_eq!(r.tree.performed(), vec![(r.ids.send, "AXPress".to_owned())]);
}

#[tokio::test]
async fn click_focuses_a_field_and_type_inserts_into_it() {
    let mut r = rig();
    let f = frame();
    let out = r.exec.execute(&click(150, 210), Some(&f)).await;
    assert_eq!(out.via, Via::AxFocus);
    let out = r
        .exec
        .execute(&pc(Command::Type { text: "ada".into() }), Some(&f))
        .await;
    assert_eq!(out.error, None);
    assert_eq!(out.via, Via::AxInsert);
    assert_eq!(
        r.tree.string(r.ids.field, "AXValue").as_deref(),
        Some("ada")
    );
    assert!(r.rec.posted().is_empty());
}

#[tokio::test]
async fn click_without_an_ax_target_posts_to_the_process() {
    let mut r = rig();
    let f = frame();
    let out = r.exec.execute(&click(1500, 800), Some(&f)).await;
    assert_eq!(out.error, None);
    assert_eq!(out.via, Via::PidEvents);
    let posted = r.rec.posted();
    assert_eq!(posted.len(), 3);
    assert!(posted.iter().all(|(_, t)| *t == PostTarget::Process(PID)));
    assert_eq!(out.events.len(), 3);
    assert!(r.exec.held().is_empty());
}

#[tokio::test]
async fn right_click_and_modified_click_skip_ax() {
    let mut r = rig();
    let f = frame();
    let out = r
        .exec
        .execute(
            &pc(Command::Click {
                at: Point::new(120, 110),
                button: MouseButton::Right,
                count: 1,
            }),
            Some(&f),
        )
        .await;
    assert_eq!(out.via, Via::PidEvents);
    assert!(r.tree.performed().is_empty());
}

#[tokio::test]
async fn without_a_planner_the_event_path_reports_it() {
    let mut r = rig_with(Recorder::default(), false);
    let f = frame();
    let out = r.exec.execute(&click(1500, 800), Some(&f)).await;
    assert_eq!(out.error.as_deref(), Some("no_event_planner"));
    // The AX path still works without one.
    let out = r.exec.execute(&click(120, 110), Some(&f)).await;
    assert_eq!(out.via, Via::AxPress);
}

#[tokio::test]
async fn typing_into_a_password_field_uses_events_and_never_reads_it() {
    let mut r = rig();
    let f = frame();
    let out = r.exec.execute(&click(150, 310), Some(&f)).await;
    assert_eq!(out.via, Via::AxFocus);
    let out = r
        .exec
        .execute(&pc(Command::Type { text: "pw".into() }), Some(&f))
        .await;
    assert_eq!(out.error, None);
    assert_eq!(out.via, Via::PidEvents);
    assert!(!r.tree.value_requested(r.ids.pw));
    assert_eq!(
        r.tree.string(r.ids.pw, "AXValue").as_deref(),
        Some("secret")
    );
}

#[tokio::test]
async fn an_unconfirmed_insert_is_an_error_not_a_second_typing() {
    let mut r = rig();
    let dead = r.tree.add(
        NodeSpec::new("AXTextArea")
            .value("v")
            .settable("AXSelectedText")
            .settable("AXFocused"),
    );
    r.tree.set_focused(Some(dead));
    let f = frame();
    let out = r
        .exec
        .execute(&pc(Command::Type { text: "x".into() }), Some(&f))
        .await;
    assert_eq!(out.error.as_deref(), Some("ax_insert_unconfirmed"));
    assert!(r.rec.posted().is_empty());
}

#[tokio::test]
async fn return_confirms_through_ax_when_supported() {
    let mut r = rig();
    let field = r.tree.add(NodeSpec::new("AXTextField").action("AXConfirm"));
    r.tree.set_focused(Some(field));
    let f = frame();
    let ret = pc(Command::Press {
        keys: vec![key("return")],
    });
    let out = r.exec.execute(&ret, Some(&f)).await;
    assert_eq!(out.via, Via::AxPress);
    assert_eq!(r.tree.performed(), vec![(field, "AXConfirm".to_owned())]);
    let tab = pc(Command::Press {
        keys: vec![key("tab")],
    });
    let out = r.exec.execute(&tab, Some(&f)).await;
    assert_eq!(out.via, Via::PidEvents);
    assert_eq!(r.rec.posted().len(), 2);
    // Escape without AXCancel: events.
    let esc = pc(Command::Press {
        keys: vec![key("escape")],
    });
    let out = r.exec.execute(&esc, Some(&f)).await;
    assert_eq!(out.via, Via::PidEvents);
}

#[tokio::test]
async fn element_commands_act_through_ax_after_a_recheck() {
    let mut r = rig();
    let f = frame();
    assert!(r.source.read(Mapping::for_frame(&f), f.seq).is_some());
    let send = element_id(&r, "Send");
    let to = element_id(&r, "To");

    let out = r
        .exec
        .execute(&pc(Command::PressElement { id: send }), Some(&f))
        .await;
    assert_eq!((out.via, out.error.clone()), (Via::AxPress, None));

    let out = r
        .exec
        .execute(&pc(Command::PressElement { id: to }), Some(&f))
        .await;
    assert_eq!(out.via, Via::AxFocus);

    let out = r
        .exec
        .execute(
            &pc(Command::TypeElement {
                id: to,
                text: "Jev".into(),
            }),
            Some(&f),
        )
        .await;
    assert_eq!((out.via, out.error.clone()), (Via::AxInsert, None));
    assert_eq!(
        r.tree.string(r.ids.field, "AXValue").as_deref(),
        Some("Jev")
    );

    let out = r
        .exec
        .execute(&pc(Command::FocusElement { id: to }), Some(&f))
        .await;
    assert_eq!(out.via, Via::AxFocus);
    assert!(r.rec.posted().is_empty());
    // The secure field was never listed or read.
    assert!(!r.tree.value_requested(r.ids.pw));
}

#[tokio::test]
async fn a_changed_element_is_stale() {
    let mut r = rig();
    let f = frame();
    assert!(r.source.read(Mapping::for_frame(&f), f.seq).is_some());
    let send = element_id(&r, "Send");
    r.tree.set_string(r.ids.send, "AXTitle", "Delete");
    let out = r
        .exec
        .execute(&pc(Command::PressElement { id: send }), Some(&f))
        .await;
    assert_eq!(out.error.as_deref(), Some("stale_target"));
    r.tree.set_string(r.ids.send, "AXTitle", "Send");
    r.tree.set_frame(r.ids.send, 100.0, 400.0, 80.0, 40.0);
    let out = r
        .exec
        .execute(&pc(Command::PressElement { id: send }), Some(&f))
        .await;
    assert_eq!(out.error.as_deref(), Some("stale_target"));
    r.tree.remove(r.ids.send);
    let out = r
        .exec
        .execute(&pc(Command::PressElement { id: send }), Some(&f))
        .await;
    assert_eq!(out.error.as_deref(), Some("stale_target"));
    assert!(r.tree.performed().is_empty());
}

#[tokio::test]
async fn element_errors() {
    let mut r = rig();
    let f = frame();
    let out = r
        .exec
        .execute(&pc(Command::PressElement { id: 1 }), Some(&f))
        .await;
    assert_eq!(out.error.as_deref(), Some("no_element_table"));
    assert!(r.source.read(Mapping::for_frame(&f), f.seq).is_some());
    let out = r
        .exec
        .execute(&pc(Command::PressElement { id: 99 }), Some(&f))
        .await;
    assert_eq!(out.error.as_deref(), Some("unknown_element"));
    let archive = element_id(&r, "Archive");
    let out = r
        .exec
        .execute(&pc(Command::PressElement { id: archive }), Some(&f))
        .await;
    assert_eq!(out.error.as_deref(), Some("element_disabled"));
    let _ = r.ids.off;
}

#[tokio::test]
async fn an_element_without_its_ax_action_is_clicked_at_its_centre() {
    let mut r = rig();
    let f = frame();
    assert!(r.source.read(Mapping::for_frame(&f), f.seq).is_some());
    let custom = element_id(&r, "Custom");
    let out = r
        .exec
        .execute(&pc(Command::PressElement { id: custom }), Some(&f))
        .await;
    assert_eq!((out.via, out.error.clone()), (Via::PidEvents, None));
    let posted = r.rec.posted();
    let Some((OsEvent::MouseMove { at, .. }, PostTarget::Process(PID))) = posted.first() else {
        panic!("expected a move to the process, got {posted:?}");
    };
    // Centre of 500,100 100x40 (frame pixels == points here).
    assert_eq!((at.x, at.y), (550.5, 120.5));
    let _ = r.ids.plain;
}

#[tokio::test]
async fn type_element_falls_back_to_click_and_keys() {
    let mut r = rig();
    // A field that cannot take focus or AX writes.
    let stiff = r.tree.add(
        NodeSpec::new("AXTextField")
            .title("Stiff")
            .frame(100.0, 600.0, 300.0, 40.0),
    );
    let win = r
        .tree
        .node(r.ids.app)
        .nodes_attr("AXWindows")
        .first()
        .map(FakeNode::id)
        .unwrap_or_default();
    let kids = [
        r.ids.send,
        r.ids.field,
        r.ids.pw,
        r.ids.plain,
        r.ids.off,
        stiff,
    ];
    r.tree.set_children(win, &kids);
    let f = frame();
    assert!(r.source.read(Mapping::for_frame(&f), f.seq).is_some());
    let id = element_id(&r, "Stiff");
    let out = r
        .exec
        .execute(
            &pc(Command::TypeElement {
                id,
                text: "hi".into(),
            }),
            Some(&f),
        )
        .await;
    assert_eq!(out.error, None);
    assert_eq!(out.via, Via::PidEvents);
    let kinds: Vec<_> = out
        .events
        .iter()
        .map(|e| e.to_string().split('(').next().unwrap_or("").to_owned())
        .collect();
    assert_eq!(
        kinds,
        vec!["mouse_move", "mouse_down", "mouse_up", "unicode"]
    );
}

#[tokio::test]
async fn open_never_activates_and_guide_is_refused() {
    let mut r = rig();
    let out = r
        .exec
        .execute(
            &pc(Command::Open {
                name: "Notes".into(),
            }),
            None,
        )
        .await;
    assert_eq!((out.via, out.error.clone()), (Via::Subprocess, None));
    let out = r
        .exec
        .execute(
            &pc(Command::Open {
                name: "Nope".into(),
            }),
            None,
        )
        .await;
    assert_eq!(out.error.as_deref(), Some("open_not_found"));
    let calls = r.opener.calls.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(
        calls,
        vec![
            ("Notes".to_owned(), false, false),
            ("Nope".to_owned(), false, false)
        ]
    );
    let out = r.exec.execute(&pc(Command::Clear), None).await;
    assert_eq!(out.error.as_deref(), Some("guide commands need an overlay"));
    let out = r
        .exec
        .execute(&pc(Command::Say { text: "hi".into() }), None)
        .await;
    assert_eq!((out.via, out.error), (Via::Noop, None));
}

#[tokio::test]
async fn held_keys_are_tracked_and_released_to_the_process() {
    let mut r = rig();
    let out = r
        .exec
        .execute(&pc(Command::Hold(HoldTarget::Key(key("shift")))), None)
        .await;
    assert_eq!(out.error, None);
    assert_eq!(r.exec.held().keys, vec![key("shift")]);
    // A held modifier makes a click skip AX.
    let f = frame();
    let out = r.exec.execute(&click(120, 110), Some(&f)).await;
    assert_eq!(out.via, Via::PidEvents);
    let released = r.exec.release_all();
    assert_eq!(
        released,
        vec![OsEvent::KeyUp {
            key: key("shift"),
            flags: vsa_types::Modifiers::empty(),
        }]
    );
    assert!(r.exec.held().is_empty());
    assert_eq!(
        r.rec.posted().last(),
        Some(&(released[0].clone(), PostTarget::Process(PID)))
    );
}

#[tokio::test]
async fn stop_refuses_and_backend_errors_release_held_input() {
    let rec = Recorder {
        fail_after: Some(1),
        ..Recorder::default()
    };
    let mut r = rig_with(rec, true);
    let out = r
        .exec
        .execute(&pc(Command::Hold(HoldTarget::Key(key("cmd")))), None)
        .await;
    assert_eq!(out.error, None);
    let out = r
        .exec
        .execute(
            &pc(Command::Press {
                keys: vec![key("a")],
            }),
            None,
        )
        .await;
    assert_eq!(out.error.as_deref(), Some("input failed: backend refused"));
    assert!(r.exec.held().is_empty());

    r.stop.trigger("test");
    let out = r.exec.execute(&click(120, 110), Some(&frame())).await;
    assert_eq!(out.error.as_deref(), Some("stopped"));
    assert!(r.tree.performed().is_empty());
}

#[tokio::test]
async fn wait_sleeps_and_stops_early() {
    let mut r = rig();
    let out = r.exec.execute(&pc(Command::Wait { ms: 10 }), None).await;
    assert_eq!((out.via, out.error), (Via::Noop, None));
    r.stop.trigger("test");
    let out = r.exec.execute(&pc(Command::Wait { ms: 10 }), None).await;
    assert_eq!(out.error.as_deref(), Some("stopped"));
}

#[test]
fn release_events_let_go_of_the_button_then_keys_in_reverse() {
    let mut held = HeldState {
        keys: vec![key("cmd"), key("shift")],
        button: Some(MouseButton::Left),
    };
    let ev = super::release_events(&mut held);
    assert!(held.is_empty());
    let shown: Vec<String> = ev.iter().map(ToString::to_string).collect();
    assert_eq!(
        shown,
        vec![
            "mouse_up(cursor) left flags=Modifiers(CMD | SHIFT)",
            "key_up(shift) flags=Modifiers(CMD)",
            "key_up(cmd)",
        ]
    );
}
