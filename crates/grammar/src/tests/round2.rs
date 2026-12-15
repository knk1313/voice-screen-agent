//! Regression tests for review round 2, named after the finding.

use vsa_types::{Command, TaskOp};

use super::{cmd, reason};

#[test]
fn r2_l1_control_characters_are_rejected_in_say_note_done_and_task_add() {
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
