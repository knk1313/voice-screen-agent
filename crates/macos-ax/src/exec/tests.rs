use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use vsa_types::{
    AppOpener, Command, CommandSink, ExecError, ExecOutcome, Frame, HeldState, HoldTarget, Key,
    Mapping, MouseButton, OsEvent, ParsedCommand, Point, SessionClock, StopFlag, Via,
};

use super::{ExecConfig, ExecCore};
use crate::fake::{FakeNode, FakeTree, NodeSpec};
use crate::node::AxNode;
use crate::table::{SourceCore, WalkLimits};

/// 記録用の fallback が求められたこと。
#[derive(Default)]
struct Log {
    executed: Vec<(ParsedCommand, Option<u64>)>,
    releases: usize,
}

/// fallback の sink。すべてのコマンドを(フレームの seq とともに)記録し、指示された
/// ものを保持して、`outcome` で応答する。
#[derive(Clone, Default)]
struct Sink {
    log: Arc<Mutex<Log>>,
    held: Arc<Mutex<HeldState>>,
    /// この verb のコマンドを失敗させる。
    fail_verb: Option<&'static str>,
}

impl Sink {
    fn executed(&self) -> Vec<ParsedCommand> {
        self.log
            .lock()
            .map(|g| g.executed.iter().map(|(c, _)| c.clone()).collect())
            .unwrap_or_default()
    }

    fn frames(&self) -> Vec<Option<u64>> {
        self.log
            .lock()
            .map(|g| g.executed.iter().map(|(_, f)| *f).collect())
            .unwrap_or_default()
    }

    fn releases(&self) -> usize {
        self.log.lock().map(|g| g.releases).unwrap_or_default()
    }

    fn hold(&self, k: Key) {
        if let Ok(mut g) = self.held.lock() {
            g.keys.push(k);
        }
    }
}

/// 委譲したコマンド1つにつきマーカーイベントを1つ。連結の様子が見えるようにする。
fn marker(cmd: &ParsedCommand) -> OsEvent {
    OsEvent::Unicode {
        text: cmd.line.clone(),
        flags: vsa_types::Modifiers::empty(),
    }
}

#[async_trait]
impl CommandSink for Sink {
    async fn execute(&mut self, cmd: &ParsedCommand, frame: Option<&Frame>) -> ExecOutcome {
        if let Ok(mut g) = self.log.lock() {
            g.executed.push((cmd.clone(), frame.map(|f| f.seq)));
        }
        if self.fail_verb == Some(cmd.command.verb()) {
            return ExecOutcome::failed(ExecError::Failed("fallback_failed".into()));
        }
        ExecOutcome {
            events: vec![marker(cmd)],
            posted_t: Some(1.5),
            injected: true,
            via: Via::PidEvents,
            error: None,
        }
    }

    fn held(&self) -> HeldState {
        self.held.lock().map(|g| g.clone()).unwrap_or_default()
    }

    fn release_all(&mut self) -> Vec<OsEvent> {
        let mut out = Vec::new();
        if let Ok(mut g) = self.held.lock() {
            while let Some(key) = g.keys.pop() {
                out.push(OsEvent::KeyUp {
                    key,
                    flags: vsa_types::Modifiers::empty(),
                });
            }
        }
        if let Ok(mut g) = self.log.lock() {
            g.releases += 1;
        }
        out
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
        changed_in_focus: true,
        label: String::new(),
    }
}

fn pc(command: Command) -> ParsedCommand {
    ParsedCommand {
        line: format!("{command:?}"),
        command,
        source: None,
        index: 7,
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

/// press できるボタン、編集できるフィールド、パスワードフィールド、AXPress のない
/// ボタン、無効なボタンを持つウィンドウ。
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
    sink: Sink,
    opener: Arc<Opener>,
    stop: StopFlag,
    exec: ExecCore<FakeNode>,
}

fn rig_with(sink: Sink) -> Rig {
    rig_live(sink, true)
}

fn rig_live(sink: Sink, live: bool) -> Rig {
    let (tree, ids) = world();
    let source = Arc::new(SourceCore::new(
        Some(tree.node(ids.app)),
        WalkLimits::default(),
    ));
    let opener = Arc::new(Opener::default());
    let stop = StopFlag::new();
    let mut exec = ExecCore::new(
        Arc::clone(&source),
        Box::new(sink.clone()),
        Arc::clone(&opener) as Arc<dyn AppOpener>,
        SessionClock::new(),
        stop.clone(),
        live,
    );
    exec.set_config(ExecConfig {
        insert_settle: std::time::Duration::from_millis(20),
        ..ExecConfig::default()
    });
    Rig {
        tree,
        ids,
        source,
        sink,
        opener,
        stop,
        exec,
    }
}

fn rig() -> Rig {
    rig_with(Sink::default())
}

/// 委譲した結果。記録用の sink が返すとおりのもの。
fn assert_delegated(out: &ExecOutcome, cmd: &ParsedCommand) {
    assert_eq!(out.error, None);
    assert_eq!(out.via, Via::PidEvents);
    assert_eq!(out.posted_t, Some(1.5));
    assert!(out.injected);
    assert_eq!(out.events, vec![marker(cmd)]);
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
    assert!(r.sink.executed().is_empty());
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
    assert!(r.sink.executed().is_empty());
}

#[tokio::test]
async fn text_with_a_newline_is_typed_as_keys_not_inserted() {
    // AX の挿入は改行を文字として入れるだけで、Return にならない。キーで送る。
    let mut r = rig();
    let f = frame();
    let out = r.exec.execute(&click(150, 210), Some(&f)).await;
    assert_eq!(out.via, Via::AxFocus);
    let cmd = pc(Command::Type {
        text: "ada\n".into(),
    });
    let out = r.exec.execute(&cmd, Some(&f)).await;
    assert_delegated(&out, &cmd);
    assert_eq!(r.sink.executed(), vec![cmd]);
    // AX では何も書き込んでいない。
    assert_eq!(r.tree.string(r.ids.field, "AXValue").as_deref(), Some(""));
}

#[tokio::test]
async fn type_element_with_a_tab_focuses_then_types_keys() {
    let mut r = rig();
    let f = frame();
    assert!(r.source.read(Mapping::for_frame(&f), f.seq).is_some());
    let to = element_id(&r, "To");
    let out = r
        .exec
        .execute(
            &pc(Command::TypeElement {
                id: to,
                text: "Jev\tnext".into(),
            }),
            Some(&f),
        )
        .await;
    assert_eq!(out.error, None);
    let executed = r.sink.executed();
    assert_eq!(
        executed.iter().map(|c| &c.command).collect::<Vec<_>>(),
        vec![&Command::Type {
            text: "Jev\tnext".into()
        }]
    );
    // AX では何も書き込んでいない。
    assert_eq!(r.tree.string(r.ids.field, "AXValue").as_deref(), Some(""));
}

#[tokio::test]
async fn click_without_an_ax_target_is_delegated_unchanged() {
    let mut r = rig();
    let f = frame();
    let cmd = click(1500, 800);
    let out = r.exec.execute(&cmd, Some(&f)).await;
    assert_delegated(&out, &cmd);
    assert_eq!(r.sink.executed(), vec![cmd]);
    assert_eq!(r.sink.frames(), vec![Some(f.seq)]);
    assert!(r.tree.performed().is_empty());
}

#[tokio::test]
async fn commands_without_an_ax_route_are_delegated() {
    let mut r = rig();
    let f = frame();
    let cmds = vec![
        pc(Command::Click {
            at: Point::new(120, 110),
            button: MouseButton::Right,
            count: 1,
        }),
        pc(Command::Double {
            at: Point::new(120, 110),
        }),
        pc(Command::Press {
            keys: vec![key("tab")],
        }),
        pc(Command::Hold(HoldTarget::Key(key("shift")))),
        pc(Command::Say { text: "hi".into() }),
        pc(Command::Note { text: "n".into() }),
        pc(Command::Done {
            summary: "ok".into(),
        }),
        pc(Command::Wait { ms: 10 }),
        pc(Command::Inspect {
            rect: vsa_types::Rect::new(0, 0, 10, 10),
        }),
    ];
    for cmd in &cmds {
        let out = r.exec.execute(cmd, Some(&f)).await;
        assert_delegated(&out, cmd);
    }
    assert_eq!(r.sink.executed(), cmds);
    assert!(r.tree.performed().is_empty());
}

#[tokio::test]
async fn a_failed_fallback_outcome_is_returned_unchanged() {
    let mut r = rig_with(Sink {
        fail_verb: Some("click"),
        ..Sink::default()
    });
    let f = frame();
    let out = r.exec.execute(&click(1500, 800), Some(&f)).await;
    assert_eq!(out.error, Some(ExecError::Failed("fallback_failed".into())));
    assert_eq!(out.via, Via::Noop);
}

#[tokio::test]
async fn typing_into_a_password_field_is_delegated_and_never_reads_it() {
    let mut r = rig();
    let f = frame();
    let out = r.exec.execute(&click(150, 310), Some(&f)).await;
    assert_eq!(out.via, Via::AxFocus);
    let cmd = pc(Command::Type { text: "pw".into() });
    let out = r.exec.execute(&cmd, Some(&f)).await;
    assert_delegated(&out, &cmd);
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
    assert_eq!(
        out.error,
        Some(ExecError::Failed("ax_insert_unconfirmed".into()))
    );
    assert!(r.sink.executed().is_empty());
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
    assert!(r.sink.executed().is_empty());
    // AXCancel のない Escape は委譲される。
    let esc = pc(Command::Press {
        keys: vec![key("escape")],
    });
    let out = r.exec.execute(&esc, Some(&f)).await;
    assert_delegated(&out, &esc);
    assert_eq!(r.sink.executed(), vec![esc]);
}

#[tokio::test]
async fn anything_held_by_the_fallback_skips_ax() {
    let mut r = rig();
    r.sink.hold(key("shift"));
    let f = frame();
    let cmds = vec![
        click(120, 110),
        pc(Command::Type { text: "x".into() }),
        pc(Command::Press {
            keys: vec![key("return")],
        }),
    ];
    for cmd in &cmds {
        let out = r.exec.execute(cmd, Some(&f)).await;
        assert_delegated(&out, cmd);
    }
    assert_eq!(r.sink.executed(), cmds);
    assert!(r.tree.performed().is_empty());
}

#[tokio::test]
async fn held_and_release_all_are_the_fallbacks() {
    let mut r = rig();
    assert!(r.exec.held().is_empty());
    r.sink.hold(key("cmd"));
    assert_eq!(r.exec.held().keys, vec![key("cmd")]);
    let released = r.exec.release_all();
    assert_eq!(
        released,
        vec![OsEvent::KeyUp {
            key: key("cmd"),
            flags: vsa_types::Modifiers::empty(),
        }]
    );
    assert_eq!(r.sink.releases(), 1);
    assert!(r.exec.held().is_empty());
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
    assert!(r.sink.executed().is_empty());
    // secure なフィールドは、列挙も読み取りもされなかった。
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
    assert_eq!(
        out.error,
        Some(ExecError::StaleTarget("the element's name changed".into()))
    );
    r.tree.set_string(r.ids.send, "AXTitle", "Send");
    r.tree.set_frame(r.ids.send, 100.0, 400.0, 80.0, 40.0);
    let out = r
        .exec
        .execute(&pc(Command::PressElement { id: send }), Some(&f))
        .await;
    assert_eq!(
        out.error,
        Some(ExecError::StaleTarget("the element moved".into()))
    );
    r.tree.remove(r.ids.send);
    let out = r
        .exec
        .execute(&pc(Command::PressElement { id: send }), Some(&f))
        .await;
    assert_eq!(
        out.error,
        Some(ExecError::StaleTarget("the element is gone".into()))
    );
    assert!(r.tree.performed().is_empty());
    assert!(r.sink.executed().is_empty());
}

#[tokio::test]
async fn element_errors() {
    let mut r = rig();
    let f = frame();
    let out = r
        .exec
        .execute(&pc(Command::PressElement { id: 1 }), Some(&f))
        .await;
    assert_eq!(out.error, Some(ExecError::NoElementTable));
    assert!(r.source.read(Mapping::for_frame(&f), f.seq).is_some());
    let out = r
        .exec
        .execute(&pc(Command::PressElement { id: 99 }), Some(&f))
        .await;
    assert_eq!(out.error, Some(ExecError::UnknownElement(99)));
    let archive = element_id(&r, "Archive");
    let out = r
        .exec
        .execute(&pc(Command::PressElement { id: archive }), Some(&f))
        .await;
    assert_eq!(out.error, Some(ExecError::ElementDisabled));
    assert!(r.sink.executed().is_empty());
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
    // 500,100 の 100x40 の中心(ここではフレームのピクセルとポイントが同じ)。
    let want = ParsedCommand {
        command: Command::Click {
            at: Point::new(550, 120),
            button: MouseButton::Left,
            count: 1,
        },
        line: "click 550 120 left".into(),
        source: None,
        index: 7,
    };
    assert_delegated(&out, &want);
    assert_eq!(r.sink.executed(), vec![want]);
    assert_eq!(r.sink.frames(), vec![Some(f.seq)]);
    assert!(r.tree.performed().is_empty());
    let _ = r.ids.plain;
}

/// フォーカスも AX の書き込みも受け付けないテキストフィールドを追加する。
fn add_stiff_field(r: &Rig) -> usize {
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
    stiff
}

#[tokio::test]
async fn type_element_falls_back_to_a_click_then_type() {
    let mut r = rig();
    add_stiff_field(&r);
    let f = frame();
    assert!(r.source.read(Mapping::for_frame(&f), f.seq).is_some());
    let id = element_id(&r, "Stiff");
    let text = "say \"hi\"\\\nnext";
    let out = r
        .exec
        .execute(
            &pc(Command::TypeElement {
                id,
                text: text.into(),
            }),
            Some(&f),
        )
        .await;
    let executed = r.sink.executed();
    let lines: Vec<&str> = executed.iter().map(|c| c.line.as_str()).collect();
    assert_eq!(
        lines,
        vec!["click 250 620 left", r#"type "say \"hi\"\\\nnext""#]
    );
    assert_eq!(
        executed.get(1).map(|c| &c.command),
        Some(&Command::Type { text: text.into() })
    );
    assert!(executed.iter().all(|c| c.index == 7 && c.source.is_none()));
    assert_eq!(out.error, None);
    assert_eq!(out.via, Via::PidEvents);
    assert!(out.injected);
    // 2つの委譲した結果のイベントを、順番どおりに。
    let events: Vec<OsEvent> = executed.iter().map(marker).collect();
    assert_eq!(out.events, events);
}

#[tokio::test]
async fn type_element_stops_when_the_fallback_click_fails() {
    let mut r = rig_with(Sink {
        fail_verb: Some("click"),
        ..Sink::default()
    });
    add_stiff_field(&r);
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
    assert_eq!(out.error, Some(ExecError::Failed("fallback_failed".into())));
    assert_eq!(r.sink.executed().len(), 1);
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
    assert_eq!(out.error, Some(ExecError::Failed("open_not_found".into())));
    let calls = r.opener.calls.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(
        calls,
        vec![
            ("Notes".to_owned(), false, false),
            ("Nope".to_owned(), false, false)
        ]
    );
    let out = r.exec.execute(&pc(Command::Clear), None).await;
    assert_eq!(out.error, Some(ExecError::WrongSink("guide")));
    assert!(r.sink.executed().is_empty());
}

#[tokio::test]
async fn stop_refuses_every_ax_action() {
    let mut r = rig();
    let f = frame();
    assert!(r.source.read(Mapping::for_frame(&f), f.seq).is_some());
    let send = element_id(&r, "Send");
    r.stop.trigger("test");
    let cmds = vec![
        click(120, 110),
        pc(Command::Type { text: "x".into() }),
        pc(Command::Press {
            keys: vec![key("return")],
        }),
        pc(Command::PressElement { id: send }),
        pc(Command::Open {
            name: "Notes".into(),
        }),
    ];
    for cmd in &cmds {
        let out = r.exec.execute(cmd, Some(&f)).await;
        assert_eq!(out.error, Some(ExecError::Stopped), "{cmd:?}");
    }
    assert!(r.tree.performed().is_empty());
    assert!(r.sink.executed().is_empty());
    assert!(
        r.opener
            .calls
            .lock()
            .map(|g| g.is_empty())
            .unwrap_or_default()
    );
}

#[test]
fn fallback_lines_are_canonical() {
    assert_eq!(
        super::click_command(Point::new(-3, 40), 2).line,
        "click -3 40 left"
    );
    assert_eq!(super::type_command("plain", 0).line, r#"type "plain""#);
    assert_eq!(
        super::type_command("a\"b\\c\nd\re\tf", 0).line,
        r#"type "a\"b\\c\nd\re\tf""#
    );
}

#[tokio::test]
async fn not_live_decides_ax_routes_without_performing_them() {
    let mut r = rig_live(Sink::default(), false);
    let f = frame();
    // ポインタの下にボタンがある。AX の press が経路になるが、実行はされない。
    let out = r.exec.execute(&click(120, 110), Some(&f)).await;
    assert_eq!((out.via, out.error.clone()), (Via::DryRun, None));
    assert!(!out.injected);
    assert!(r.sink.executed().is_empty());

    assert!(r.source.read(Mapping::for_frame(&f), f.seq).is_some());
    let send = element_id(&r, "Send");
    let to = element_id(&r, "To");
    let value_before = r.tree.string(r.ids.field, "AXValue");
    for cmd in [
        Command::PressElement { id: send },
        Command::PressElement { id: to },
        Command::FocusElement { id: to },
        Command::TypeElement {
            id: to,
            text: "Jev".into(),
        },
    ] {
        let out = r.exec.execute(&pc(cmd.clone()), Some(&f)).await;
        assert_eq!((out.via, out.error.clone()), (Via::DryRun, None), "{cmd:?}");
        assert!(!out.injected, "{cmd:?}");
    }
    assert!(r.tree.performed().is_empty());
    assert_eq!(r.tree.string(r.ids.field, "AXValue"), value_before);
    assert!(r.sink.executed().is_empty());

    // チェックは実行される。無効な要素は、live の場合と同じように拒否される。
    let archive = element_id(&r, "Archive");
    let out = r
        .exec
        .execute(&pc(Command::PressElement { id: archive }), Some(&f))
        .await;
    assert_eq!(out.error, Some(ExecError::ElementDisabled));
}

#[tokio::test]
async fn not_live_open_only_resolves_the_name() {
    let mut r = rig_live(Sink::default(), false);
    let out = r
        .exec
        .execute(
            &pc(Command::Open {
                name: "Notes".into(),
            }),
            None,
        )
        .await;
    assert_eq!((out.via, out.error.clone()), (Via::DryRun, None));
    assert!(!out.injected);
    let out = r
        .exec
        .execute(
            &pc(Command::Open {
                name: "Nope".into(),
            }),
            None,
        )
        .await;
    assert_eq!(out.error, Some(ExecError::Failed("open_not_found".into())));
    let calls = r.opener.calls.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(
        calls,
        vec![
            ("Notes".to_owned(), false, true),
            ("Nope".to_owned(), false, true)
        ]
    );
}

#[tokio::test]
async fn not_live_hands_commands_without_an_ax_route_to_the_fallback() {
    let mut r = rig_live(Sink::default(), false);
    let f = frame();
    let cmd = click(1500, 800);
    let out = r.exec.execute(&cmd, Some(&f)).await;
    assert_delegated(&out, &cmd);
    assert!(r.tree.performed().is_empty());
}

#[tokio::test]
async fn posted_t_is_stamped_after_the_ax_call_returned() {
    let r = rig();
    // ボタンの応答が遅い。時刻のスタンプは、それより後でなければならない。
    r.tree
        .set_delay(r.ids.send, std::time::Duration::from_millis(40));
    let clock = SessionClock::new();
    let mut exec = ExecCore::new(
        Arc::clone(&r.source),
        Box::new(r.sink.clone()),
        Arc::clone(&r.opener) as Arc<dyn AppOpener>,
        clock,
        r.stop.clone(),
        true,
    );
    let f = frame();
    let before = clock.now();
    let out = exec.execute(&click(120, 110), Some(&f)).await;
    let after = clock.now();
    assert_eq!(out.via, Via::AxPress);
    let t = out.posted_t.unwrap_or(f64::NAN);
    assert!(t >= before + 0.04 && t <= after, "{before} {t} {after}");
    // live でない場合は、判断の後にスタンプが付く。
    let mut dry = ExecCore::new(
        Arc::clone(&r.source),
        Box::new(r.sink.clone()),
        Arc::clone(&r.opener) as Arc<dyn AppOpener>,
        clock,
        r.stop.clone(),
        false,
    );
    let before = clock.now();
    let out = dry.execute(&click(120, 110), Some(&f)).await;
    assert_eq!(out.via, Via::DryRun);
    assert!(out.posted_t.unwrap_or(f64::NAN) >= before + 0.04);
    // 拒否されたコマンドにはスタンプがない。
    let out = exec.execute(&pc(Command::Clear), None).await;
    assert_eq!(out.posted_t, None);
}

#[tokio::test]
async fn stop_is_checked_right_before_the_ax_action() {
    let mut r = rig();
    // ヒットテストが遅い。それが動いている間に停止が届く。
    r.tree
        .set_delay(r.ids.send, std::time::Duration::from_millis(30));
    let stop = r.stop.clone();
    let trigger = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(10));
        stop.trigger("test");
    });
    let f = frame();
    let out = r.exec.execute(&click(120, 110), Some(&f)).await;
    let _ = trigger.join();
    assert_eq!(out.error, Some(ExecError::Stopped));
    assert!(r.tree.performed().is_empty());
    assert!(r.sink.executed().is_empty());
}

#[tokio::test]
async fn dry_never_performs_any_ax_action_or_write() {
    let mut r = rig_live(Sink::default(), false);
    let f = frame();
    assert!(r.source.read(Mapping::for_frame(&f), f.seq).is_some());
    let to = element_id(&r, "To");
    let send = element_id(&r, "Send");
    for cmd in [
        click(120, 110),
        click(150, 210),
        pc(Command::Type { text: "x".into() }),
        pc(Command::PressElement { id: send }),
        pc(Command::FocusElement { id: to }),
        pc(Command::TypeElement {
            id: to,
            text: "y".into(),
        }),
    ] {
        let out = r.exec.execute(&cmd, Some(&f)).await;
        // 実行されなかったものとして報告された AX の経路か、fallback に渡されたもの
        // (本物の dry run では、fallback 自身も live でない)のどちらか。
        assert!(
            out.via == Via::DryRun || r.sink.executed().last() == Some(&cmd),
            "{cmd:?}"
        );
    }
    assert!(r.tree.performed().is_empty());
    assert!(r.tree.sets().is_empty());
}

#[tokio::test]
async fn pixel_pointer_presses_need_the_target_app_in_front() {
    // フレームに写るのは、X Y で最前面にあるアプリである。ピクセルの press は、
    // 隠れている対象アプリのその位置にあるものに届くが、それは誰も判断していない。
    let front = Arc::new(Mutex::new(Some(99)));
    let reads = Arc::clone(&front);
    let mut r = rig();
    r.exec
        .set_front_check(42, Arc::new(move || reads.lock().ok().and_then(|g| *g)));
    let f = frame();
    let presses = [
        click(120, 110),
        click(1500, 800),
        pc(Command::Double {
            at: Point::new(120, 110),
        }),
        pc(Command::Drag {
            from: Point::new(10, 10),
            to: Point::new(120, 110),
        }),
        pc(Command::Hold(HoldTarget::Mouse(MouseButton::Left))),
    ];
    for cmd in &presses {
        let out = r.exec.execute(cmd, Some(&f)).await;
        assert_eq!(
            out.error,
            Some(ExecError::Failed(
                "the target app is not in front: use #N".into()
            )),
            "{}",
            cmd.line
        );
    }
    // どのアプリが最前面か分からない場合も同じ。
    if let Ok(mut g) = front.lock() {
        *g = None;
    }
    let out = r.exec.execute(&click(1500, 800), Some(&f)).await;
    assert!(out.error.is_some());
    assert!(r.sink.executed().is_empty());
    assert!(r.tree.performed().is_empty());
    // ある点を press しないコマンドと、要素コマンドは、引き続き実行される。
    let others = [
        pc(Command::Move {
            at: Point::new(120, 110),
        }),
        pc(Command::Scroll {
            at: Point::new(120, 110),
            dx: 0,
            dy: 100,
        }),
        pc(Command::Press {
            keys: vec![key("down")],
        }),
    ];
    for cmd in &others {
        let out = r.exec.execute(cmd, Some(&f)).await;
        assert_eq!(out.error, None, "{}", cmd.line);
    }
    assert!(r.source.read(Mapping::for_frame(&f), f.seq).is_some());
    let custom = element_id(&r, "Custom");
    let out = r
        .exec
        .execute(&pc(Command::PressElement { id: custom }), Some(&f))
        .await;
    assert_eq!(out.error, None);
    // 対象アプリが最前面にあれば、ピクセルの press は実行される。
    if let Ok(mut g) = front.lock() {
        *g = Some(42);
    }
    let out = r.exec.execute(&click(1500, 800), Some(&f)).await;
    assert_eq!(out.error, None);
}
