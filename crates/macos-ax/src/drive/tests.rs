use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use vsa_types::{
    Command, CommandSink, ExecError, ExecOutcome, Frame, HeldState, Key, Mapping, MouseButton,
    OsEvent, ParsedCommand, Point, SessionClock, StopFlag, Via,
};

use super::{DriveExecCore, DriveSourceCore};
use crate::fake::{FakeNode, FakeTree, NodeSpec};
use crate::table::WalkLimits;

/// イベント executor の代役。実行を求められたものを記録する。
#[derive(Clone, Default)]
struct Sink {
    executed: Arc<Mutex<Vec<String>>>,
    held: Arc<Mutex<HeldState>>,
}

impl Sink {
    fn lines(&self) -> Vec<String> {
        self.executed.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

#[async_trait]
impl CommandSink for Sink {
    async fn execute(&mut self, cmd: &ParsedCommand, _frame: Option<&Frame>) -> ExecOutcome {
        if let Ok(mut g) = self.executed.lock() {
            g.push(cmd.command.to_string());
        }
        ExecOutcome {
            events: Vec::new(),
            posted_t: Some(1.0),
            injected: true,
            via: Via::HidEvents,
            error: None,
        }
    }

    fn held(&self) -> HeldState {
        self.held.lock().map(|g| g.clone()).unwrap_or_default()
    }

    fn release_all(&mut self) -> Vec<OsEvent> {
        Vec::new()
    }
}

fn frame(seq: u64) -> Frame {
    Frame {
        jpeg: bytes::Bytes::new(),
        width: 2000,
        height: 1000,
        t: 0.0,
        seq,
        display: None,
        changed: true,
        diff: 0.0,
        changed_rect: None,
        changed_in_focus: true,
        label: String::new(),
    }
}

fn pc(command: Command) -> ParsedCommand {
    ParsedCommand::canonical(command, 3)
}

/// 2つのアプリ。pid 10(ボタン、リンク、フィールド、チェックボックスがあるブラウザ風の
/// ページ)と pid 20(ボタン1つ)。`front` がどちらが最前面かを決める。
struct World {
    tree: FakeTree,
    front: Arc<AtomicI32>,
    save: usize,
    field: usize,
}

fn world() -> (World, Arc<DriveSourceCore<FakeNode>>) {
    let tree = FakeTree::new();
    let app = tree.add(NodeSpec::new("AXApplication"));
    let win = tree.add(NodeSpec::new("AXWindow").frame(0.0, 0.0, 2000.0, 1000.0));
    tree.set_windows(app, &[win]);
    let web = tree.add(NodeSpec::new("AXWebArea").frame(0.0, 100.0, 2000.0, 900.0));
    let save = tree.add(
        NodeSpec::new("AXButton")
            .title("Save")
            .action("AXPress")
            .frame(100.0, 200.0, 100.0, 40.0),
    );
    let link = tree.add(
        NodeSpec::new("AXLink")
            .title("Docs")
            .action("AXPress")
            .frame(300.0, 200.0, 100.0, 20.0),
    );
    let field = tree.add(
        NodeSpec::new("AXTextField")
            .placeholder("Title")
            .value("")
            .editable()
            .frame(500.0, 200.0, 400.0, 40.0),
    );
    tree.set_children(web, &[save, link, field]);
    tree.set_children(win, &[web]);
    let other = tree.add(NodeSpec::new("AXApplication"));
    let other_win = tree.add(NodeSpec::new("AXWindow").frame(0.0, 0.0, 2000.0, 1000.0));
    tree.set_windows(other, &[other_win]);
    let ok = tree.add(
        NodeSpec::new("AXButton")
            .title("OK")
            .action("AXPress")
            .frame(10.0, 10.0, 50.0, 30.0),
    );
    tree.set_children(other_win, &[ok]);
    let front = Arc::new(AtomicI32::new(10));
    let f = Arc::clone(&front);
    let t = tree.clone();
    let source = Arc::new(DriveSourceCore::new(
        Arc::new(move || {
            let pid = f.load(Ordering::SeqCst);
            (pid != 0).then_some(pid)
        }),
        Arc::new(move |pid| match pid {
            10 => Some(t.node(app)),
            20 => Some(t.node(other)),
            _ => None,
        }),
        WalkLimits::default(),
    ));
    (
        World {
            tree,
            front,
            save,
            field,
        },
        source,
    )
}

fn identity() -> Mapping {
    Mapping::for_frame(&frame(1))
}

fn id_of(source: &DriveSourceCore<FakeNode>, name: &str) -> u32 {
    source
        .latest()
        .and_then(|s| {
            s.table
                .elements
                .iter()
                .find(|e| e.name.as_deref() == Some(name))
                .map(|e| e.id)
        })
        .unwrap_or(0)
}

fn names(source: &DriveSourceCore<FakeNode>) -> Vec<String> {
    source
        .latest()
        .map(|s| {
            s.table
                .elements
                .iter()
                .filter_map(|e| e.name.clone())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn the_table_follows_the_app_in_front_and_never_the_host() {
    let (w, source) = world();
    assert!(source.read(identity(), 1).is_some());
    assert_eq!(source.pid(), Some(10));
    assert_eq!(names(&source), ["Title", "Save", "Docs"]);
    w.front.store(20, Ordering::SeqCst);
    assert!(source.read(identity(), 2).is_some());
    assert_eq!(source.pid(), Some(20));
    assert_eq!(names(&source), ["OK"]);
    // ホストアプリ(または誰か分からないもの)が最前面にある。テーブルはまったく出ない。
    w.front.store(0, Ordering::SeqCst);
    assert!(source.read(identity(), 3).is_none());
}

fn exec(
    source: &Arc<DriveSourceCore<FakeNode>>,
    sink: &Sink,
    live: bool,
) -> DriveExecCore<FakeNode> {
    DriveExecCore::new(
        Arc::clone(source),
        Box::new(sink.clone()),
        SessionClock::new(),
        StopFlag::new(),
        live,
    )
}

#[tokio::test]
async fn a_plain_button_is_pressed_through_accessibility() {
    let (w, source) = world();
    source.read(identity(), 1);
    let save = id_of(&source, "Save");
    let sink = Sink::default();
    let mut ex = exec(&source, &sink, true);
    let out = ex
        .execute(&pc(Command::PressElement { id: save }), Some(&frame(1)))
        .await;
    assert_eq!(out.via, Via::AxPress, "{out:?}");
    assert!(out.ok());
    assert_eq!(w.tree.performed(), [(w.save, "AXPress".to_owned())]);
    assert!(sink.lines().is_empty(), "no pointer event");
}

#[tokio::test]
async fn links_and_held_keys_get_a_real_pointer_click_at_the_centre() {
    let (w, source) = world();
    source.read(identity(), 1);
    let (save, docs) = (id_of(&source, "Save"), id_of(&source, "Docs"));
    let sink = Sink::default();
    let mut ex = exec(&source, &sink, true);
    let out = ex
        .execute(&pc(Command::PressElement { id: docs }), Some(&frame(1)))
        .await;
    assert!(out.ok(), "{out:?}");
    assert_eq!(sink.lines(), ["click 350 210 left"]);
    // cmd を押したままだと、普通のボタンでもクリックされる(cmd+クリック)。
    if let Ok(mut h) = sink.held.lock() {
        h.keys.push(Key::canonical("cmd").expect("cmd"));
    }
    ex.execute(&pc(Command::PressElement { id: save }), Some(&frame(1)))
        .await;
    assert_eq!(
        sink.lines().last().map(String::as_str),
        Some("click 150 220 left")
    );
    assert!(w.tree.performed().is_empty());
}

#[tokio::test]
async fn type_clicks_the_field_then_types() {
    let (_w, source) = world();
    source.read(identity(), 1);
    let title = id_of(&source, "Title");
    let sink = Sink::default();
    let mut ex = exec(&source, &sink, true);
    let out = ex
        .execute(
            &pc(Command::TypeElement {
                id: title,
                text: "Lunch".into(),
            }),
            Some(&frame(1)),
        )
        .await;
    assert!(out.ok(), "{out:?}");
    assert_eq!(sink.lines(), ["click 700 220 left", "type \"Lunch\""]);
}

#[tokio::test]
async fn focus_uses_accessibility_focus() {
    let (w, source) = world();
    source.read(identity(), 1);
    let title = id_of(&source, "Title");
    let sink = Sink::default();
    let mut ex = exec(&source, &sink, true);
    let out = ex
        .execute(&pc(Command::FocusElement { id: title }), Some(&frame(1)))
        .await;
    assert_eq!(out.via, Via::AxFocus, "{out:?}");
    assert!(
        w.tree
            .sets()
            .iter()
            .any(|(id, a, v)| *id == w.field && a == "AXFocused" && v == "true")
    );
    assert!(sink.lines().is_empty());
}

#[tokio::test]
async fn a_dry_run_decides_without_acting() {
    let (w, source) = world();
    source.read(identity(), 1);
    let save = id_of(&source, "Save");
    let sink = Sink::default();
    let mut ex = exec(&source, &sink, false);
    let out = ex
        .execute(&pc(Command::PressElement { id: save }), Some(&frame(1)))
        .await;
    assert_eq!(out.via, Via::DryRun);
    assert!(w.tree.performed().is_empty());
}

#[tokio::test]
async fn moved_unknown_and_missing_elements_fail_clearly_and_pixels_pass_through() {
    let (w, source) = world();
    let sink = Sink::default();
    let mut ex = exec(&source, &sink, true);
    let out = ex
        .execute(&pc(Command::PressElement { id: 1 }), Some(&frame(1)))
        .await;
    assert_eq!(out.error, Some(ExecError::NoElementTable));
    source.read(identity(), 1);
    let save = id_of(&source, "Save");
    let out = ex
        .execute(&pc(Command::PressElement { id: 99 }), Some(&frame(1)))
        .await;
    assert_eq!(out.error, Some(ExecError::UnknownElement(99)));
    w.tree.set_frame(w.save, 600.0, 600.0, 100.0, 40.0);
    let out = ex
        .execute(&pc(Command::PressElement { id: save }), Some(&frame(1)))
        .await;
    assert!(
        matches!(out.error, Some(ExecError::StaleTarget(_))),
        "{out:?}"
    );
    let click = Command::Click {
        at: Point::new(5, 5),
        button: MouseButton::Left,
        count: 1,
    };
    ex.execute(&pc(click), Some(&frame(1))).await;
    assert_eq!(sink.lines(), ["click 5 5 left"]);
}

#[test]
fn the_focused_field_is_read_from_the_front_app_after_asking_for_the_full_tree() {
    let tree = FakeTree::new();
    let app = tree.add(NodeSpec::new("AXApplication").settable("AXManualAccessibility"));
    let bar = tree.add(
        NodeSpec::new("AXTextField")
            .description("Address and search bar")
            .value("typed text"),
    );
    tree.set_focused(Some(bar));
    let t = tree.clone();
    let source = DriveSourceCore::new(
        Arc::new(|| Some(10)),
        Arc::new(move |_| Some(t.node(app))),
        WalkLimits::default(),
    );
    let field = source.focused_field().expect("field");
    assert_eq!(field.label.as_deref(), Some("Address and search bar"));
    assert_eq!(
        tree.sets(),
        vec![(app, "AXManualAccessibility".to_owned(), "true".to_owned())]
    );
    assert!(!tree.value_requested(bar));
}

#[test]
fn the_full_tree_is_requested_once_per_app_however_often_the_focus_is_read() {
    let (w, source) = world();
    for _ in 0..3 {
        let _ = source.focused_field();
    }
    let _ = source.read(Mapping::for_frame(&frame(1)), 1);
    let turned_on = w
        .tree
        .sets()
        .into_iter()
        .filter(|(_, _, v)| v == "true")
        .count();
    assert!(turned_on <= 1, "{:?}", w.tree.sets());
}

/// 手放すと、頼んだフルツリーを元に戻し、次に読むときに頼み直す。
#[test]
fn releasing_the_source_restores_the_app_and_the_next_read_starts_over() {
    let tree = FakeTree::new();
    let app = tree.add(NodeSpec::new("AXApplication").settable("AXManualAccessibility"));
    let t = tree.clone();
    let source = DriveSourceCore::new(
        Arc::new(|| Some(10)),
        Arc::new(move |_| Some(t.node(app))),
        WalkLimits::default(),
    );
    let _ = source.focused_field();
    source.release();
    source.release();
    assert_eq!(source.pid(), None);
    let _ = source.focused_field();
    let values: Vec<String> = tree.sets().into_iter().map(|(_, _, v)| v).collect();
    assert_eq!(values, ["true", "false", "true"]);
}

#[test]
fn the_focused_field_is_unknown_when_no_app_may_be_read() {
    let (w, source) = world();
    w.front.store(0, Ordering::SeqCst);
    assert!(source.focused_field().is_none());
}
