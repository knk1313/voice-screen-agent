use vsa_types::{
    Command, HoldTarget, Key, MouseButton, Parsed, Point, Rect, ReleaseTarget, TaskOp,
};

use super::*;
use crate::{ParserConfig, parse_line};

fn key(n: &str) -> Key {
    Key::canonical(n).unwrap()
}

#[test]
fn pointer_commands() {
    assert_eq!(
        cmd("move 10 20"),
        Command::Move {
            at: Point::new(10, 20)
        }
    );
    assert_eq!(
        cmd("double 10 20"),
        Command::Double {
            at: Point::new(10, 20)
        }
    );
    assert_eq!(
        cmd("click 640 80"),
        Command::Click {
            at: Point::new(640, 80),
            button: MouseButton::Left,
            count: 1
        }
    );
    assert_eq!(
        cmd("click 5 6 right x2"),
        Command::Click {
            at: Point::new(5, 6),
            button: MouseButton::Right,
            count: 2
        }
    );
    assert_eq!(
        cmd("click 5 6 x3 middle"),
        Command::Click {
            at: Point::new(5, 6),
            button: MouseButton::Middle,
            count: 3
        }
    );
    assert_eq!(
        cmd("drag 1 2 30 40"),
        Command::Drag {
            from: Point::new(1, 2),
            to: Point::new(30, 40)
        }
    );
    assert_eq!(
        cmd("scroll 100 100 0 -240"),
        Command::Scroll {
            at: Point::new(100, 100),
            dx: 0,
            dy: -240
        }
    );
    assert_eq!(
        cmd("inspect 1 2 30 40"),
        Command::Inspect {
            rect: Rect::new(1, 2, 30, 40)
        }
    );
}

#[test]
fn keyboard_commands() {
    assert_eq!(
        cmd(r#"type "hello world""#),
        Command::Type {
            text: "hello world".into()
        }
    );
    assert_eq!(
        cmd("press enter"),
        Command::Press {
            keys: vec![key("return")]
        }
    );
    assert_eq!(
        cmd("press Cmd+Shift+T"),
        Command::Press {
            keys: vec![key("cmd"), key("shift"), key("t")]
        }
    );
    assert_eq!(
        cmd("press cmd + shift + t"),
        Command::Press {
            keys: vec![key("cmd"), key("shift"), key("t")]
        }
    );
    assert_eq!(
        cmd("press cmd++"),
        Command::Press {
            keys: vec![key("cmd"), key("+")]
        }
    );
    assert_eq!(
        cmd("hold shift"),
        Command::Hold(HoldTarget::Key(key("shift")))
    );
    assert_eq!(
        cmd("release shift"),
        Command::Release(ReleaseTarget::Key(key("shift")))
    );
    assert_eq!(
        cmd("hold mouse"),
        Command::Hold(HoldTarget::Mouse(MouseButton::Left))
    );
    assert_eq!(
        cmd("hold mouse right"),
        Command::Hold(HoldTarget::Mouse(MouseButton::Right))
    );
    assert_eq!(cmd("release mouse"), Command::Release(ReleaseTarget::Mouse));
    assert_eq!(cmd("release all"), Command::Release(ReleaseTarget::All));
}

#[test]
fn no_pointer_text_commands() {
    assert_eq!(cmd("wait 500"), Command::Wait { ms: 500 });
    assert_eq!(cmd("wait 0"), Command::Wait { ms: 0 });
    assert_eq!(cmd("wait 10000"), Command::Wait { ms: 10_000 });
    assert_eq!(cmd("wait 2s"), Command::Wait { ms: 2000 });
    assert_eq!(cmd("wait 250ms"), Command::Wait { ms: 250 });
    assert_eq!(
        cmd(r#"open "Safari""#),
        Command::Open {
            name: "Safari".into()
        }
    );
    assert_eq!(
        cmd(r#"open "~/Projects""#),
        Command::Open {
            name: "~/Projects".into()
        }
    );
    assert_eq!(
        cmd(r#"say "On it""#),
        Command::Say {
            text: "On it".into()
        }
    );
    assert_eq!(
        cmd(r#"note "uses dark mode""#),
        Command::Note {
            text: "uses dark mode".into()
        }
    );
    assert_eq!(
        cmd(r#"done "sent the mail""#),
        Command::Done {
            summary: "sent the mail".into()
        }
    );
    assert_eq!(
        cmd("done"),
        Command::Done {
            summary: String::new()
        }
    );
}

#[test]
fn task_commands() {
    assert_eq!(
        cmd(r#"task add "buy milk""#),
        Command::Task(TaskOp::Add {
            text: "buy milk".into()
        })
    );
    assert_eq!(
        cmd("task activate 12"),
        Command::Task(TaskOp::Activate { id: 12 })
    );
    assert_eq!(
        cmd(r#"task done "7""#),
        Command::Task(TaskOp::Done { id: 7 })
    );
    assert_eq!(reason("task done x"), "task done needs a numeric ID");
    assert_eq!(
        reason("task done 1234567890123456789"),
        "task done needs a numeric ID"
    );
    assert_eq!(reason(r#"task add """#), "task add needs text");
    assert_eq!(reason("task frob"), "task needs add|activate|done");
    assert!(is_prose("Task list for tomorrow"));
}

#[test]
fn leniency_in_decoration() {
    let want = Command::Click {
        at: Point::new(10, 20),
        button: MouseButton::Left,
        count: 1,
    };
    for line in [
        "- click 10 20",
        "* click 10 20",
        "\u{2022} click 10 20",
        "1. click 10 20",
        "12) click 10 20",
        "`click 10 20`",
        "  click   10,  20  ",
        "click(10, 20)",
        "click(10, 20);",
        "click (10, 20)",
        "CLICK 10 20",
        "1. `click(10,20)`",
        "```click 10 20```",
    ] {
        assert_eq!(cmd(line), want, "{line:?}");
    }
}

#[test]
fn verb_aliases() {
    let at = Point::new(3, 4);
    assert_eq!(cmd("doubleclick 3 4"), Command::Double { at });
    assert_eq!(cmd("double_click 3 4"), Command::Double { at });
    assert_eq!(cmd("dblclick 3 4"), Command::Double { at });
    assert_eq!(cmd("hover 3 4"), Command::Move { at });
    assert_eq!(cmd("mouse_move 3 4"), Command::Move { at });
    assert_eq!(
        cmd("rightclick 3 4"),
        Command::Click {
            at,
            button: MouseButton::Right,
            count: 1
        }
    );
    assert_eq!(
        cmd("right_click 3 4"),
        Command::Click {
            at,
            button: MouseButton::Right,
            count: 1
        }
    );
    assert_eq!(cmd("key enter"), cmd("press enter"));
    assert_eq!(cmd("hotkey cmd+c"), cmd("press cmd+c"));
    assert_eq!(cmd("sleep 100"), Command::Wait { ms: 100 });
    assert_eq!(
        cmd(r#"finish "ok""#),
        Command::Done {
            summary: "ok".into()
        }
    );
    assert_eq!(cmd(r#"write "hi""#), Command::Type { text: "hi".into() });
}

#[test]
fn smart_quotes_delimit_strings() {
    assert_eq!(
        cmd("type \u{201C}hi there\u{201D}"),
        Command::Type {
            text: "hi there".into()
        }
    );
    assert_eq!(
        cmd("say \u{2018}ok\u{2019}"),
        Command::Say { text: "ok".into() }
    );
    // Curly quotes inside the text are kept as typed.
    assert_eq!(
        cmd("type \"it\u{2019}s fine\""),
        Command::Type {
            text: "it\u{2019}s fine".into()
        }
    );
}

#[test]
fn string_escapes_and_bare_text() {
    assert_eq!(
        cmd(r#"type "a\nb\t\"c\" \\""#),
        Command::Type {
            text: "a\nb\t\"c\" \\".into()
        }
    );
    assert!(reason("type hello").contains("double quotes"));
    assert_eq!(cmd("type: \"x\""), Command::Type { text: "x".into() });
    assert_eq!(
        cmd("say hello there"),
        Command::Say {
            text: "hello there".into()
        }
    );
}

#[test]
fn source_only_when_the_line_changed() {
    let p = parsed("click 10 20 left", &px()).unwrap();
    let Parsed::Command(c) = p else { panic!() };
    assert_eq!(c.line, "click 10 20 left");
    assert_eq!(c.source, None);
    assert_eq!(c.as_written(), "click 10 20 left");

    let Some(Parsed::Command(c)) = parsed("1. click(10, 20)", &px()) else {
        panic!()
    };
    assert_eq!(c.line, "click 10 20 left");
    assert_eq!(c.source.as_deref(), Some("click 10, 20"));
    assert_eq!(c.as_written(), "click 10, 20");
}

#[test]
fn index_is_carried() {
    let Some(Parsed::Command(c)) = parse_line("wait 5", 9, &px()) else {
        panic!()
    };
    assert_eq!(c.index, 9);
    let Some(Parsed::Rejected(r)) = parse_line("wait 99999", 4, &px()) else {
        panic!()
    };
    assert_eq!(r.index, 4);
}

#[test]
fn blank_and_prose_are_none() {
    for line in [
        "",
        "   ",
        "I will click the button now.",
        "Here is the plan:",
        "# a heading",
        "// a comment",
        "```",
        "click10",
        "----",
        "42",
        "Type the query into the search box",
        "Move the mouse to the left",
        "Click the Apply button",
        "Click Send",
        "Scroll down the page",
        "Wait for the page to load",
        "Open the app and click Send",
        "Say hello to the user",
        "Done.",
        "Note that the window moved",
        "Press the button",
        "Hold on a second",
        "Release the mouse button",
        "Focus on the input",
        "Point to the Apply button",
        "Circle the total",
        "Highlight the heading",
        "Arrow keys move the cursor",
        "Clear the field first",
        "clear the field",
        "Drag the slider to the right",
        "Inspect the dialog",
    ] {
        assert!(is_prose(line), "{line:?} should be prose");
    }
}

#[test]
fn rejections_carry_actionable_reasons() {
    assert_eq!(reason("click 2000 10"), "point 2000,10 outside screenshot");
    assert_eq!(reason("click 10 800"), "point 10,800 outside screenshot");
    assert_eq!(reason("move -1 5"), "point -1,5 outside screenshot");
    assert_eq!(reason("click 10"), "click needs X Y");
    assert_eq!(reason("move 10 abc"), "move needs X Y");
    assert_eq!(
        reason("click 10 20 sideways"),
        "unknown click option \"sideways\""
    );
    assert_eq!(reason("click 10 20 x4"), "click count must be 1-3");
    assert_eq!(reason("click 10 20 x0"), "click count must be 1-3");
    assert_eq!(reason("drag 1 2 3"), "drag needs X1 Y1 X2 Y2");
    assert_eq!(reason("drag 1 2 3 9999"), "drag point outside screenshot");
    assert_eq!(reason("scroll 1 2 3"), "scroll needs X Y DX DY");
    assert_eq!(reason("scroll down"), "scroll needs X Y DX DY");
    assert_eq!(
        reason("scroll 5000 2 0 3"),
        "scroll point outside screenshot"
    );
    assert_eq!(reason("inspect 1 2 0 5"), "inspect needs positive W H");
    assert_eq!(reason("inspect 1 2 3"), "inspect needs X Y W H");
    assert_eq!(
        reason("inspect 5000 2 3 3"),
        "inspect corner 5000,2 outside screenshot"
    );
    assert_eq!(reason("wait 10001"), "wait must be 0-10000 ms");
    assert_eq!(reason("wait -5"), "wait must be 0-10000 ms");
    assert_eq!(reason("wait soon"), "wait needs MS");
    assert_eq!(reason("press"), "press needs KEY[+KEY]");
    assert_eq!(reason("press cmd+nope"), "unknown key in \"cmd+nope\"");
    assert_eq!(reason("hold"), "hold needs KEY");
    assert_eq!(reason("hold banana"), "unknown key \"banana\"");
    assert_eq!(reason("hold all"), "unknown key \"all\"");
    assert_eq!(
        reason("hold mouse sideways"),
        "unknown mouse button \"sideways\""
    );
    assert_eq!(reason("type"), "type needs text");
    assert_eq!(reason(r#"type """#), "type needs text");
    assert_eq!(reason(r#"type "unfinished"#), "unterminated quoted string");
    assert_eq!(reason(r#"say "unfinished"#), "unterminated quoted string");
    assert_eq!(
        reason(r#"open """#),
        "open needs an app or folder name (1-60 printable chars)"
    );
    assert_eq!(reason("click 99999999999 5"), "click needs X Y");
}

#[test]
fn limits() {
    let ok = format!("type \"{}\"", "a".repeat(2000));
    assert!(matches!(cmd(&ok), Command::Type { .. }));
    let long = format!("type \"{}\"", "a".repeat(2001));
    assert_eq!(reason(&long), "type text longer than 2000 chars");
    // Characters, not bytes.
    let multibyte = format!("type \"{}\"", "\u{3042}".repeat(2000));
    assert!(matches!(cmd(&multibyte), Command::Type { .. }));

    let open60 = format!("open \"{}\"", "a".repeat(60));
    assert!(matches!(cmd(&open60), Command::Open { .. }));
    assert!(reason(&format!("open \"{}\"", "a".repeat(61))).starts_with("open needs"));
    assert!(reason("open \"a\nb\"").starts_with("open needs") || is_prose("open \"a\nb\""));
    assert!(reason("open \"   \"").starts_with("open needs"));
}

#[test]
fn bounds_follow_the_config() {
    assert_eq!(cmd("click 1279 799"), cmd("click 1279 799"));
    assert!(matches!(
        parsed("click 1280 0", &px()),
        Some(Parsed::Rejected(_))
    ));
    // No size: only non-negative is checked.
    assert!(matches!(
        cmd_with("click 99999 99999", &unbounded()),
        Command::Click { .. }
    ));
    assert_eq!(
        reason_with("click -1 5", &unbounded()),
        "point -1,5 outside screenshot"
    );
    // One side alone does not bound.
    let half = ParserConfig {
        width: Some(100),
        ..ParserConfig::default()
    };
    assert!(matches!(
        cmd_with("click 500 500", &half),
        Command::Click { .. }
    ));
}

#[test]
fn fractional_numbers_round() {
    assert_eq!(
        cmd("move 10.4 20.6"),
        Command::Move {
            at: Point::new(10, 21)
        }
    );
}

// ------------------------------------------------------------- elements

fn with_table() -> ParserConfig {
    px().with_elements(table())
}

#[test]
fn element_lines_with_a_table() {
    let cfg = with_table();
    assert_eq!(cmd_with("press #1", &cfg), Command::PressElement { id: 1 });
    assert_eq!(
        cmd_with("click #12", &cfg),
        Command::PressElement { id: 12 }
    );
    assert_eq!(
        cmd_with("focus #12", &cfg),
        Command::FocusElement { id: 12 }
    );
    assert_eq!(
        cmd_with(r#"type #12 "rust""#, &cfg),
        Command::TypeElement {
            id: 12,
            text: "rust".into()
        }
    );
    assert_eq!(
        cmd_with("point #1", &cfg),
        Command::PointElement { id: 1, label: None }
    );
    assert_eq!(
        cmd_with(r#"point #1 "Press Send""#, &cfg),
        Command::PointElement {
            id: 1,
            label: Some("Press Send".into())
        }
    );
}

#[test]
fn element_lines_without_a_table() {
    for line in [
        "press #1",
        "click #1",
        "focus #1",
        "type #1 \"x\"",
        "point #1",
    ] {
        assert_eq!(
            reason(line),
            "no element table this turn; use coordinates",
            "{line}"
        );
    }
}

#[test]
fn element_lines_validate_against_the_table() {
    let cfg = with_table();
    assert_eq!(reason_with("press #3", &cfg), "no element #3 in the table");
    assert_eq!(reason_with("focus #3", &cfg), "no element #3 in the table");
    assert_eq!(reason_with("press #2", &cfg), "element #2 is disabled");
    assert_eq!(
        reason_with(r#"type #2 "x""#, &cfg),
        "element #2 is disabled"
    );
    // Focusing or pointing at a disabled element is harmless.
    assert_eq!(cmd_with("focus #2", &cfg), Command::FocusElement { id: 2 });
    assert_eq!(
        cmd_with("point #2", &cfg),
        Command::PointElement { id: 2, label: None }
    );
}

#[test]
fn element_line_syntax_errors() {
    let cfg = with_table();
    assert!(reason_with("press #0", &cfg).contains("1-9999"));
    assert!(reason_with("press #10000", &cfg).contains("1-9999"));
    assert_eq!(
        reason_with("press #1 right", &cfg),
        "press #N takes no options; use coordinates for right or multiple clicks"
    );
    assert_eq!(
        reason_with("rightclick #1", &cfg),
        "press #N takes no options; use coordinates for right or multiple clicks"
    );
    assert_eq!(
        reason_with("focus #1 now", &cfg),
        "focus #N takes no options"
    );
    assert_eq!(
        reason_with("type #1 hello", &cfg),
        "type #N needs quoted text: type #N \"text\""
    );
    assert_eq!(reason_with(r#"type #1 """#, &cfg), "type needs text");
    assert!(
        reason_with("point #1 label", &cfg).starts_with("point #N takes an optional quoted label")
    );
    assert_eq!(
        reason_with("press #abc", &cfg),
        "press needs #N (an element id from the table)"
    );
    assert_eq!(
        reason_with("press #1x", &cfg),
        "press needs #N (an element id from the table)"
    );
    assert_eq!(
        reason_with("press #1234567", &cfg),
        "press needs #N (an element id from the table)"
    );
    assert!(is_prose("Focus on the input"));
}

#[test]
fn type_hash_text_is_plain_typing() {
    assert!(reason("type #hashtag").contains("double quotes"));
    assert_eq!(cmd(r##"type "#3""##), Command::Type { text: "#3".into() });
}

// ---------------------------------------------------------------- guide

#[test]
fn point_lines() {
    assert_eq!(
        cmd("point 100 200"),
        Command::PointAt {
            at: Point::new(100, 200),
            label: None
        }
    );
    assert_eq!(
        cmd(r#"point 100, 200 "Apply""#),
        Command::PointAt {
            at: Point::new(100, 200),
            label: Some("Apply".into())
        }
    );
    assert_eq!(
        cmd("point 5 5 : \"  two   words \""),
        Command::PointAt {
            at: Point::new(5, 5),
            label: Some("two words".into())
        }
    );
    assert!(reason("point 5000 18 \"x\"").contains("outside screenshot"));
    assert!(reason("point 5 5 nope").starts_with("point X Y takes an optional quoted label"));
    assert!(reason("point 5").starts_with("point needs X Y or #N"));
    assert!(reason("point to the button").starts_with("point needs X Y or #N"));
    let label40 = "a".repeat(40);
    assert!(matches!(
        cmd(&format!("point 1 1 \"{label40}\"")),
        Command::PointAt { .. }
    ));
    let label41 = "a".repeat(41);
    assert!(reason(&format!("point 1 1 \"{label41}\"")).starts_with("point X Y takes"));
}

#[test]
fn ink_lines() {
    assert_eq!(
        cmd("circle 100 100 20"),
        Command::Circle {
            center: Point::new(100, 100),
            radius: 20
        }
    );
    assert_eq!(
        cmd("arrow 1 2 30 40"),
        Command::Arrow {
            from: Point::new(1, 2),
            to: Point::new(30, 40)
        }
    );
    assert_eq!(
        cmd("highlight 4 10 80 16"),
        Command::Highlight {
            rect: Rect::new(4, 10, 80, 16)
        }
    );
    assert_eq!(cmd("clear"), Command::Clear);
    assert_eq!(cmd("ink circle 100 100 20"), cmd("circle 100 100 20"));
    assert_eq!(cmd("ink clear"), Command::Clear);
    assert_eq!(cmd("- Ink arrow 1 2 30 40"), cmd("arrow 1 2 30 40"));
}

#[test]
fn ink_rejections() {
    assert!(reason("circle 5000 10 12").contains("outside screenshot"));
    assert_eq!(reason("circle 10 10 0"), "circle needs a positive R");
    assert_eq!(reason("circle 10 10"), "circle needs X Y R");
    assert_eq!(reason("circle 10 10 5 5"), "circle needs X Y R");
    assert_eq!(reason("arrow 1 1 1 1"), "arrow needs two different points");
    assert_eq!(reason("arrow 1 1 2"), "arrow needs X1 Y1 X2 Y2");
    assert_eq!(reason("arrow 1 1 9999 2"), "arrow point outside screenshot");
    assert_eq!(reason("highlight 1 1 0 5"), "highlight needs positive W H");
    assert_eq!(
        reason("highlight 9999 1 5 5"),
        "highlight corner 9999,1 outside screenshot"
    );
    assert_eq!(
        reason("ink nonsense"),
        "ink needs circle, arrow, highlight or clear"
    );
    assert!(is_prose("Ink the outline"));
}

// ------------------------------------------------------------ Norm1000

fn grid() -> ParserConfig {
    ParserConfig::norm1000(1280, 800)
}

#[test]
fn norm1000_converts_points() {
    assert_eq!(cmd_with("click 500 500", &grid()), cmd("click 640 400"));
    assert_eq!(
        cmd_with("move 0 0", &grid()),
        Command::Move {
            at: Point::new(0, 0)
        }
    );
    // 1000 is the edge: clamped to the last pixel.
    assert_eq!(
        cmd_with("move 1000 1000", &grid()),
        Command::Move {
            at: Point::new(1279, 799)
        }
    );
    // int(v/1000*size)
    assert_eq!(
        cmd_with("move 333 333", &grid()),
        Command::Move {
            at: Point::new(426, 266)
        }
    );
    assert_eq!(
        cmd_with("drag 100 100 900 900", &grid()),
        Command::Drag {
            from: Point::new(128, 80),
            to: Point::new(1152, 720)
        }
    );
}

#[test]
fn norm1000_validates_on_the_grid() {
    assert_eq!(
        reason_with("click 1001 5", &grid()),
        "point 1001,5 outside screenshot"
    );
    assert_eq!(
        reason_with("click 5 -1", &grid()),
        "point 5,-1 outside screenshot"
    );
    // 1280 is a fine pixel, not a fine grid number.
    assert!(matches!(
        parsed("click 1280 5", &grid()),
        Some(Parsed::Rejected(_))
    ));
}

#[test]
fn norm1000_scales_lengths_and_keeps_scroll_amounts() {
    assert_eq!(
        cmd_with("scroll 500 500 0 -3", &grid()),
        Command::Scroll {
            at: Point::new(640, 400),
            dx: 0,
            dy: -3
        }
    );
    assert_eq!(
        cmd_with("inspect 100 100 500 500", &grid()),
        Command::Inspect {
            rect: Rect::new(128, 80, 640, 400)
        }
    );
    // A one-unit length never collapses to zero pixels.
    assert_eq!(
        cmd_with("highlight 0 0 1 1", &grid()),
        Command::Highlight {
            rect: Rect::new(0, 0, 1, 1)
        }
    );
    assert_eq!(
        reason_with("highlight 0 0 0 5", &grid()),
        "highlight needs positive W H"
    );
}

#[test]
fn norm1000_circle_radius_uses_the_mean_size() {
    // mean(1280, 800) = 1040; 100/1000 of that is 104.
    assert_eq!(
        cmd_with("circle 500 500 100", &grid()),
        Command::Circle {
            center: Point::new(640, 400),
            radius: 104
        }
    );
    assert_eq!(
        cmd_with("circle 500 500 1", &grid()),
        Command::Circle {
            center: Point::new(640, 400),
            radius: 1
        }
    );
}

#[test]
fn norm1000_keeps_what_the_model_wrote() {
    let Some(Parsed::Command(c)) = parsed("click 500 500", &grid()) else {
        panic!()
    };
    assert_eq!(c.line, "click 640 400 left");
    assert_eq!(c.source.as_deref(), Some("click 500 500"));
    assert_eq!(c.as_written(), "click 500 500");
}

#[test]
fn norm1000_leaves_non_spatial_lines_alone() {
    assert_eq!(cmd_with("press enter", &grid()), cmd("press enter"));
    assert_eq!(cmd_with("wait 500", &grid()), Command::Wait { ms: 500 });
    let cfg = grid().with_elements(table());
    assert_eq!(cmd_with("press #1", &cfg), Command::PressElement { id: 1 });
}

#[test]
fn norm1000_without_a_size_rejects_spatial_lines() {
    let bad = ParserConfig {
        space: vsa_types::CoordinateSpace::Norm1000,
        ..ParserConfig::default()
    };
    assert!(reason_with("click 1 1", &bad).contains("norm1000"));
    assert_eq!(cmd_with("press enter", &bad), cmd("press enter"));
}

#[test]
fn open_takes_http_and_https_urls_with_a_longer_cap() {
    let cal = "https://calendar.google.com/calendar/render?action=TEMPLATE&text=Team%20lunch\
               &dates=20261218T120000/20261218T130000&details=Bring%20notes&location=Room%201";
    assert!(cal.chars().count() > 60);
    assert_eq!(
        cmd(&format!("open \"{cal}\"")),
        Command::Open {
            name: cal.to_owned()
        }
    );
    assert_eq!(
        cmd("open \"http://example.com\""),
        Command::Open {
            name: "http://example.com".to_owned()
        }
    );
    // The canonical line round-trips.
    let line = cmd(&format!("open \"{cal}\"")).to_string();
    assert_eq!(cmd(&line).to_string(), line);
    let long = format!("open \"https://example.com/{}\"", "a".repeat(2100));
    assert!(reason(&long).contains("2048"), "{}", reason(&long));
    for (bad, why) in [
        ("open \"file:///etc/passwd\"", "http"),
        ("open \"javascript:alert(1)\"", "http"),
        ("open \"mailto:someone@example.com\"", "http"),
        ("open \"https://exa mple.com\"", "space"),
        ("open \"https://example.com/\\t\"", "control"),
        ("open \"https://\"", "host"),
    ] {
        let r = reason(bad);
        assert!(r.contains(why), "{bad}: {r}");
    }
    // App and folder names are unchanged.
    assert_eq!(
        cmd(r#"open "Google Chrome""#),
        Command::Open {
            name: "Google Chrome".to_owned()
        }
    );
}
