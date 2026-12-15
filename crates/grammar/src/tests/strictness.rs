//! Strictness: lines that look like commands but are not quite one, limits
//! shared with `vsa-types`, and characters that must never get through.

use vsa_types::limits::{MAX_LABEL_CHARS as SHARED_LABEL, SCROLL_PX_PER_LINE};
use vsa_types::{Command, HoldTarget, Key, MouseButton, Parsed, Point, ReleaseTarget, TaskOp, key};

use super::{cmd, cmd_with, is_prose, px, reason, reason_with, unbounded};
use crate::instant::{Intent, plan};
use crate::keys::normalize_key;
use crate::{ParserConfig, parse_line};

#[test]
fn plan_returns_parsed_commands() {
    let intent = Intent::Scroll { dx: 0, dy: 360 };
    let planned = plan(&intent, 1000, 600, Some(Point::new(10, 20))).unwrap();
    assert_eq!(planned.len(), 1);
    let first = &planned[0];
    assert_eq!(
        first.command,
        Command::Scroll {
            at: Point::new(10, 20),
            dx: 0,
            dy: 360
        }
    );
    assert_eq!(first.line, first.command.to_string());
    assert_eq!(first.source, None);
}

#[test]
fn quote_and_format_command_are_the_shared_ones() {
    assert_eq!(crate::quote("a\"b\n"), vsa_types::quote("a\"b\n"));
    let c = Command::Type {
        text: "x\ty".into(),
    };
    assert_eq!(c.to_string(), c.to_string());
}

#[test]
fn limits_come_from_vsa_types() {
    assert_eq!(crate::MAX_LABEL_CHARS, SHARED_LABEL);
    assert_eq!(crate::MAX_TYPE_CHARS, vsa_types::limits::MAX_TYPE_CHARS);
    // A repeat is never smaller than one scroll line.
    let tiny = Intent::Repeat {
        dx: 0,
        dy: 1,
        half: true,
    };
    let out = plan(&tiny, 100, 100, None).unwrap();
    assert_eq!(
        out[0].command,
        Command::Scroll {
            at: Point::new(50, 50),
            dx: 0,
            dy: SCROLL_PX_PER_LINE
        }
    );
}

#[test]
fn hold_accepts_only_modifiers_and_mouse() {
    for line in [
        "hold return",
        "hold a",
        "hold space",
        "hold delete",
        "hold f5",
    ] {
        let r = reason(line);
        assert!(r.contains("use press"), "{line}: {r}");
        assert!(r.contains("modifier"), "{line}: {r}");
    }
    assert!(reason("release return").contains("modifier"));
    for m in ["cmd", "shift", "option", "control", "fn", "rightcmd"] {
        assert!(matches!(
            cmd(&format!("hold {m}")),
            Command::Hold(HoldTarget::Key(_))
        ));
    }
    assert_eq!(
        cmd("hold mouse right"),
        Command::Hold(HoldTarget::Mouse(MouseButton::Right))
    );
    assert_eq!(cmd("release all"), Command::Release(ReleaseTarget::All));
    assert!(reason("hold cmd q").contains("one key"));
}

#[test]
fn press_with_trailing_words_is_not_a_key_press() {
    for line in [
        "press return to send",
        "press enter key",
        "press cmd+q to quit",
        "press a b",
        "press return then wait",
    ] {
        assert!(!reason(line).is_empty(), "{line}");
    }
    assert!(is_prose("Press return to send it."));
}

#[test]
fn press_with_spaced_modifiers_is_the_whole_combo() {
    let keys = |names: &[&str]| Command::Press {
        keys: names.iter().filter_map(|n| normalize_key(n)).collect(),
    };
    assert_eq!(cmd("press cmd q"), keys(&["cmd", "q"]));
    assert_eq!(cmd("press ctrl c"), keys(&["control", "c"]));
    assert_eq!(cmd("press shift tab"), keys(&["shift", "tab"]));
    assert_eq!(cmd("press return"), keys(&["return"]));
}

#[test]
fn wait_with_words_is_rejected() {
    assert_eq!(cmd("wait 5 seconds"), Command::Wait { ms: 5000 });
    assert_eq!(cmd("wait 2 s"), Command::Wait { ms: 2000 });
    assert_eq!(cmd("wait 250 ms"), Command::Wait { ms: 250 });
    for line in [
        "wait 3 minutes",
        "wait 5 seconds please",
        "wait 5 more",
        "wait a bit",
        "wait 5 6",
    ] {
        assert_eq!(reason(line), "wait needs MS", "{line}");
    }
    assert_eq!(reason("wait 11 seconds"), "wait must be 0-10000 ms");
}

#[test]
fn bare_text_needs_quotes_for_type_open_and_done() {
    for line in [
        "type the address into the bar",
        "open the door",
        "done with step 1, now clicking",
        "finish typing the email",
        "type hello world",
        "open Safari",
    ] {
        assert!(reason(line).contains("double quotes"), "{line}");
    }
    assert!(is_prose("Type the query into the box"));
    assert!(is_prose("Done with step 1"));
    assert_eq!(
        cmd("done"),
        Command::Done {
            summary: String::new()
        }
    );
}

#[test]
fn trailing_words_after_a_complete_command_are_rejected() {
    for line in [
        "move 10 20 and click",
        "move 10 20 30",
        "double 10 20 30",
        "drag 1 2 3 4 5 6",
        "drag 1 2 3 4 and release",
        "scroll 5 5 0 100 down",
        "inspect 1 2 3 4 5",
        r#"type "abc" and press return"#,
        r#"open "Safari" now"#,
        r#"done "ok" thanks"#,
        "click 10 20 and then",
    ] {
        assert!(
            matches!(parse_line(line, 0, &px()), Some(Parsed::Rejected(_))),
            "{line}"
        );
    }
}

#[test]
fn control_characters_in_type_are_rejected() {
    for c in [
        '\u{3}', '\u{8}', '\u{b}', '\u{c}', '\u{1b}', '\u{7f}', '\u{85}', '\u{2028}', '\u{2029}',
    ] {
        let line = format!("type \"ok{c}\"");
        assert!(reason(&line).contains("control character"), "{c:?}");
    }
    // Line breaks and tabs stay allowed: the gate asks about them.
    assert!(matches!(
        cmd("type \"a\\nb\\tc\""),
        Command::Type { text } if text == "a\nb\tc"
    ));
}

#[test]
fn control_characters_in_element_type_are_rejected() {
    let cfg = px().with_elements(super::table());
    let r = reason_with("type #1 \"ok\u{3}\"", &cfg);
    assert!(r.contains("control character"));
}

#[test]
fn scroll_amounts_are_bounded() {
    assert!(matches!(cmd("scroll 5 5 0 10000"), Command::Scroll { .. }));
    assert!(matches!(cmd("scroll 5 5 -10000 0"), Command::Scroll { .. }));
    for line in [
        "scroll 5 5 0 2147483647",
        "scroll 5 5 0 10001",
        "scroll 5 5 -10001 0",
        "scroll 5 5 0 -2147483648",
    ] {
        assert!(reason(line).contains("scroll amounts"), "{line}");
        assert!(reason_with(line, &unbounded()).contains("scroll amounts"));
    }
}

#[test]
fn shape_sizes_are_bounded_by_the_frame() {
    assert!(matches!(
        cmd("inspect 0 0 1280 800"),
        Command::Inspect { .. }
    ));
    assert!(matches!(cmd("circle 5 5 1280"), Command::Circle { .. }));
    assert!(reason("inspect 0 0 2147483647 2147483647").contains("larger"));
    assert!(reason("inspect 0 0 1281 10").contains("larger"));
    assert!(reason("highlight 0 0 2147483647 2147483647").contains("larger"));
    assert!(reason("highlight 0 0 10 801").contains("larger"));
    assert!(reason("circle 5 5 2147483647").contains("larger"));
    assert!(reason("circle 5 5 1281").contains("larger"));
}

#[test]
fn unbounded_config_still_caps_sizes_and_places() {
    let cfg = unbounded();
    assert!(reason_with("highlight 0 0 2147483647 5", &cfg).contains("larger"));
    assert!(reason_with("inspect 0 0 5 2147483647", &cfg).contains("larger"));
    assert!(reason_with("circle 5 5 2147483647", &cfg).contains("larger"));
    assert!(reason_with("highlight 2147483647 0 10 10", &cfg).contains("outside"));
    assert!(reason_with("click 2147483647 0", &cfg).contains("outside"));
}

#[test]
fn norm1000_sizes_are_bounded_by_the_grid() {
    let cfg = ParserConfig::norm1000(1280, 800);
    assert!(matches!(
        cmd_with("highlight 0 0 1000 1000", &cfg),
        Command::Highlight { .. }
    ));
    assert!(reason_with("highlight 0 0 1001 10", &cfg).contains("larger"));
    assert!(reason_with("circle 5 5 1001", &cfg).contains("larger"));
    assert!(reason_with("scroll 5 5 0 10001", &cfg).contains("scroll amounts"));
}

#[test]
fn instant_plans_stay_within_the_scroll_bound() {
    let huge = Intent::Repeat {
        dx: 0,
        dy: i32::MAX,
        half: false,
    };
    let out = plan(&huge, 100, 100, None).unwrap();
    assert!(matches!(out[0].command, Command::Scroll { dy: 10_000, .. }));
    let big = Intent::Scroll {
        dx: 0,
        dy: i32::MIN,
    };
    let out = plan(&big, 100, 100, None).unwrap();
    assert!(matches!(
        out[0].command,
        Command::Scroll { dy: -10_000, .. }
    ));
}

fn every_key() -> Vec<Key> {
    let mut names: Vec<String> = key::NAMED_KEYS.iter().map(|k| (*k).to_owned()).collect();
    names.extend(key::MODIFIER_KEYS.iter().map(|(n, _)| (*n).to_owned()));
    names.extend(('a'..='z').map(String::from));
    names.extend(('0'..='9').map(String::from));
    names.extend("=+-][';\\,/.`".chars().map(String::from));
    names.iter().filter_map(|n| Key::canonical(n)).collect()
}

#[test]
fn every_key_round_trips_in_press() {
    let keys = every_key();
    assert!(keys.len() > 80);
    for key in &keys {
        let original = Command::Press {
            keys: vec![key.clone()],
        };
        let line = original.to_string();
        assert_eq!(cmd(&line), original, "{line:?}");
        // With a modifier in front.
        let combo = Command::Press {
            keys: vec![Key::canonical("cmd").unwrap(), key.clone()],
        };
        if key.is_modifier() {
            continue;
        }
        let line = combo.to_string();
        assert_eq!(cmd(&line), combo, "{line:?}");
    }
}

#[test]
fn backtick_survives_decoration() {
    let backtick = Command::Press {
        keys: vec![Key::canonical("`").unwrap()],
    };
    assert_eq!(backtick.to_string(), "press `");
    for line in [
        "press `",
        "`press ``",
        "- press `",
        "1. `press ```",
        "press grave",
        "press backtick",
    ] {
        assert_eq!(cmd(line), backtick, "{line:?}");
    }
    let combo = Command::Press {
        keys: vec![Key::canonical("cmd").unwrap(), Key::canonical("`").unwrap()],
    };
    assert_eq!(cmd("press cmd+`"), combo);
    assert_eq!(cmd("`press cmd+``"), combo);
    // Ordinary fenced commands still lose their closing backtick.
    assert_eq!(cmd("`click 1 2`"), cmd("click 1 2"));
    assert_eq!(cmd("click 1 2`"), cmd("click 1 2"));
}

#[test]
fn held_modifier_sequences_parse_as_separate_commands() {
    // The gate (vsa-safety) judges `hold cmd` + `press q` as cmd+q; the
    // grammar's part is that the lines stay separate and `hold` of a plain
    // key cannot smuggle a press in.
    let out = crate::parse_all("hold cmd\npress q\nhold delete\nrelease cmd", &px());
    let kinds: Vec<&str> = out
        .iter()
        .map(|p| match p {
            Parsed::Command(c) => c.command.verb(),
            Parsed::Rejected(_) => "rejected",
        })
        .collect();
    assert_eq!(kinds, ["hold", "press", "rejected", "release"]);
}

#[test]
fn control_characters_are_rejected_in_say_note_done_and_task_add() {
    for (line, verb) in [
        ("say \"\u{1b}]0;owned\u{7}\"", "say"),
        ("note \"a\u{1b}[2Jb\"", "note"),
        ("done \"x\u{9b}31m\"", "done"),
        ("say \"a\u{7f}\"", "say"),
        ("say \"a\u{2028}b\"", "say"),
    ] {
        assert_eq!(
            reason(line),
            format!("{verb} text has a control character; write plain text"),
            "{line:?}"
        );
    }
    assert_eq!(
        reason("task add \"\u{1b}[2J\""),
        "task add text has a control character; write plain text"
    );
    // Line breaks and tabs are what the sinks expect; format characters
    // (emoji joiners, bidi marks) pass and are escaped where shown.
    assert_eq!(
        cmd("say \"a\\nb\\tc\""),
        Command::Say {
            text: "a\nb\tc".into()
        }
    );
    assert_eq!(
        cmd("note \"👩\u{200d}💻 a\u{202e}b\""),
        Command::Note {
            text: "👩\u{200d}💻 a\u{202e}b".into()
        }
    );
    assert_eq!(
        cmd("task add \"plain\""),
        Command::Task(TaskOp::Add {
            text: "plain".into()
        })
    );
}
