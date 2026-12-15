//! `format_command` must print what `parse_line` reads back unchanged.

use vsa_types::{
    Command, HoldTarget, Key, MouseButton, Parsed, Point, Rect, ReleaseTarget, TaskOp,
};

use super::*;
use crate::{format_command, parse_line};

fn key(n: &str) -> Key {
    Key::canonical(n).unwrap()
}

fn every_variant() -> Vec<Command> {
    let p = Point::new;
    vec![
        Command::Move { at: p(1, 2) },
        Command::Click {
            at: p(640, 80),
            button: MouseButton::Left,
            count: 1,
        },
        Command::Click {
            at: p(640, 80),
            button: MouseButton::Right,
            count: 2,
        },
        Command::Click {
            at: p(0, 0),
            button: MouseButton::Middle,
            count: 3,
        },
        Command::Double { at: p(3, 4) },
        Command::Drag {
            from: p(1, 2),
            to: p(30, 40),
        },
        Command::Scroll {
            at: p(5, 6),
            dx: -7,
            dy: 240,
        },
        Command::Type {
            text: "hello world".into(),
        },
        Command::Type {
            text: "quote \" back \\ nl \n tab \t cr \r end".into(),
        },
        Command::Type {
            text: "caf\u{e9} \u{3042} \u{201C}smart\u{201D} it\u{2019}s".into(),
        },
        Command::Type {
            text: "#hashtag and (parens), commas; ok".into(),
        },
        Command::Type {
            text: "'single'".into(),
        },
        Command::Press {
            keys: vec![key("return")],
        },
        Command::Press {
            keys: vec![key("cmd"), key("shift"), key("t")],
        },
        Command::Press {
            keys: vec![key("control"), key("option"), key("delete")],
        },
        Command::Press {
            keys: vec![key("cmd"), key("+")],
        },
        Command::Press {
            keys: vec![key("cmd"), key("=")],
        },
        Command::Press {
            keys: vec![key("+")],
        },
        Command::Press {
            keys: vec![key("f12")],
        },
        Command::Hold(HoldTarget::Key(key("shift"))),
        Command::Hold(HoldTarget::Key(key("rightcmd"))),
        Command::Hold(HoldTarget::Mouse(MouseButton::Left)),
        Command::Hold(HoldTarget::Mouse(MouseButton::Right)),
        Command::Release(ReleaseTarget::Key(key("shift"))),
        Command::Release(ReleaseTarget::Mouse),
        Command::Release(ReleaseTarget::All),
        Command::Wait { ms: 0 },
        Command::Wait { ms: 10_000 },
        Command::Open {
            name: "Safari".into(),
        },
        Command::Open {
            name: "~/Projects/my \"app\"".into(),
        },
        Command::PressElement { id: 1 },
        Command::PressElement { id: 9999 },
        Command::TypeElement {
            id: 12,
            text: "rust \"lang\"".into(),
        },
        Command::FocusElement { id: 12 },
        Command::Inspect {
            rect: Rect::new(1, 2, 30, 40),
        },
        Command::Say {
            text: "On it".into(),
        },
        Command::Say {
            text: String::new(),
        },
        Command::Note {
            text: "line one\nline two".into(),
        },
        Command::Task(TaskOp::Add {
            text: "buy \"milk\"".into(),
        }),
        Command::Task(TaskOp::Activate { id: 12 }),
        Command::Task(TaskOp::Done {
            id: 123_456_789_012_345_678,
        }),
        Command::Done {
            summary: "sent the mail".into(),
        },
        Command::Done {
            summary: String::new(),
        },
        Command::PointAt {
            at: p(10, 20),
            label: None,
        },
        Command::PointAt {
            at: p(10, 20),
            label: Some("Apply \"now\"".into()),
        },
        Command::PointElement {
            id: 12,
            label: None,
        },
        Command::PointElement {
            id: 12,
            label: Some("Search".into()),
        },
        Command::Circle {
            center: p(100, 100),
            radius: 20,
        },
        Command::Arrow {
            from: p(1, 2),
            to: p(30, 40),
        },
        Command::Highlight {
            rect: Rect::new(4, 10, 80, 16),
        },
        Command::Clear,
    ]
}

#[test]
fn every_variant_round_trips_through_parse_line() {
    let cfg = px().with_elements(table_with_ids());
    for original in every_variant() {
        let line = format_command(&original);
        assert!(!line.contains('\n'), "{line:?} spans lines");
        let parsed = parse_line(&line, 3, &cfg);
        let Some(Parsed::Command(back)) = parsed else {
            panic!("{original:?} printed as {line:?} which parsed as {parsed:?}");
        };
        assert_eq!(back.command, original, "{line:?}");
        assert_eq!(back.line, line, "canonical lines are stable");
        assert_eq!(back.source, None, "a canonical line needs no source");
        assert_eq!(back.index, 3);
    }
}

#[test]
fn round_trip_covers_every_command_variant() {
    // Adding a Command variant without a round-trip case must fail here.
    let mut verbs: Vec<&str> = every_variant().iter().map(Command::verb).collect();
    verbs.sort_unstable();
    verbs.dedup();
    let mut want = vec![
        "move",
        "click",
        "double",
        "drag",
        "scroll",
        "type",
        "press",
        "hold",
        "release",
        "wait",
        "open",
        "inspect",
        "say",
        "note",
        "task",
        "done",
        "point",
        "circle",
        "arrow",
        "highlight",
        "clear",
        "focus",
    ];
    want.sort_unstable();
    assert_eq!(verbs, want);
}

#[test]
fn canonical_lines() {
    let cases = [
        (
            Command::Click {
                at: Point::new(640, 80),
                button: MouseButton::Left,
                count: 1,
            },
            "click 640 80 left",
        ),
        (
            Command::Click {
                at: Point::new(1, 2),
                button: MouseButton::Right,
                count: 2,
            },
            "click 1 2 right x2",
        ),
        (
            Command::Press {
                keys: vec![key("cmd"), key("shift"), key("t")],
            },
            "press cmd+shift+t",
        ),
        (
            Command::Type {
                text: "a\"b\\c\nd".into(),
            },
            "type \"a\\\"b\\\\c\\nd\"",
        ),
        (
            Command::Hold(HoldTarget::Mouse(MouseButton::Left)),
            "hold mouse left",
        ),
        (Command::Release(ReleaseTarget::All), "release all"),
        (
            Command::TypeElement {
                id: 3,
                text: "x".into(),
            },
            "type #3 \"x\"",
        ),
        (
            Command::PointAt {
                at: Point::new(1, 2),
                label: Some("L".into()),
            },
            "point 1 2 \"L\"",
        ),
        (Command::Clear, "clear"),
    ];
    for (c, line) in cases {
        assert_eq!(format_command(&c), line);
    }
}

#[test]
fn aliases_normalise_to_the_canonical_line() {
    let cases = [
        ("rightclick 5 6", "click 5 6 right"),
        ("hover 5 6", "move 5 6"),
        ("press Enter", "press return"),
        ("press ctrl+alt+esc", "press control+option+escape"),
        ("press t+cmd", "press cmd+t"),
        ("click(5, 6)", "click 5 6 left"), // source is the unwrapped call
        ("ink circle 5 6 7", "circle 5 6 7"),
        ("sleep 50", "wait 50"),
    ];
    for (written, canon) in cases {
        let Some(Parsed::Command(c)) = parse_line(written, 0, &px()) else {
            panic!("{written}")
        };
        assert_eq!(c.line, canon);
        assert_ne!(c.source.as_deref(), Some(canon));
        assert!(c.source.is_some());
        // The canonical line is a fixed point.
        let Some(Parsed::Command(again)) = parse_line(&c.line, 0, &px()) else {
            panic!()
        };
        assert_eq!(again.command, c.command);
    }
}

fn table_with_ids() -> std::sync::Arc<vsa_types::ElementTable> {
    use vsa_types::{Element, ElementTable};
    let elements = [1, 12, 9999]
        .into_iter()
        .map(|id| Element {
            id,
            role: "AXButton".into(),
            name: None,
            value: None,
            enabled: true,
            rect: Rect::new(0, 0, 1, 1),
        })
        .collect();
    std::sync::Arc::new(ElementTable {
        table_id: 1,
        frame_seq: 1,
        width: 1280,
        height: 800,
        elements,
        truncated: false,
    })
}
