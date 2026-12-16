//! Quoted-text lines: type, say, note, done, open, and task.

use vsa_types::{Command, TaskOp};

use super::*;
use crate::clean::{Str, read_string};

pub(super) fn string_line(verb: &str, capital: bool, rest: &str) -> Out {
    let rest = match rest.strip_prefix(':') {
        Some(r) => r.trim(),
        None => rest,
    };
    let text = match read_string(rest) {
        Str::Quoted(t) => t,
        Str::Bare(_) | Str::Unterminated if capital => return Out::Prose,
        Str::Unterminated => return reject("unterminated quoted string"),
        // Text that is not in quotes is taken as written only where it
        // cannot do harm: a reader would not call `type the address into
        // the bar` or `done with step 1` a command.
        Str::Bare(t) if matches!(verb, "say" | "note") || (verb == "done" && t.is_empty()) => t,
        Str::Bare(t) if verb == "type" && t.is_empty() => return reject("type needs text"),
        Str::Bare(_) => {
            return reject(format!(
                "{verb} needs its text in double quotes: {verb} \"text\" \
                 (with nothing after the closing quote)"
            ));
        }
    };
    match verb {
        "type" => {
            if text.is_empty() {
                return reject("type needs text");
            }
            if has_bad_control(&text) {
                return reject("type text has a control character; send Return or Tab with press");
            }
            if text.chars().count() > MAX_TYPE_CHARS {
                return reject(format!("type text longer than {MAX_TYPE_CHARS} chars"));
            }
            Out::Command(Command::Type { text })
        }
        "open" if vsa_types::url::looks_like_url(&text) => {
            match vsa_types::url::check_web_url(&text) {
                Ok(()) => Out::Command(Command::Open { name: text }),
                Err(why) => reject(why),
            }
        }
        "open" => {
            if text.trim().is_empty() || text.chars().count() > MAX_OPEN_CHARS || has_control(&text)
            {
                return reject(format!(
                    "open needs an app or folder name (1-{MAX_OPEN_CHARS} printable chars)"
                ));
            }
            Out::Command(Command::Open { name: text })
        }
        // Every sink cleans its own copy, but raw control sequences stop
        // here, at the source. Format characters pass (emoji joiners).
        _ if has_bad_control(&text) => reject(format!(
            "{verb} text has a control character; write plain text"
        )),
        "say" => Out::Command(Command::Say { text }),
        "note" => Out::Command(Command::Note { text }),
        _ => Out::Command(Command::Done { summary: text }),
    }
}

pub(super) fn task_line(capital: bool, rest: &str) -> Out {
    let (sub, tail) = match rest.split_once(char::is_whitespace) {
        Some((s, t)) => (s, t.trim()),
        None => (rest, ""),
    };
    match sub.to_ascii_lowercase().as_str() {
        "add" => match read_string(tail) {
            Str::Unterminated => reject("unterminated quoted string"),
            Str::Quoted(t) | Str::Bare(t) if t.is_empty() => reject("task add needs text"),
            Str::Quoted(t) | Str::Bare(t) if has_bad_control(&t) => {
                reject("task add text has a control character; write plain text")
            }
            Str::Quoted(text) | Str::Bare(text) => {
                Out::Command(Command::Task(TaskOp::Add { text }))
            }
        },
        which @ ("activate" | "done") => {
            let id = tail.trim_matches(['"', '\'']).trim();
            let valid = !id.is_empty() && id.len() <= 18 && id.bytes().all(|b| b.is_ascii_digit());
            match id.parse::<u64>() {
                Ok(id) if valid => Out::Command(Command::Task(if which == "done" {
                    TaskOp::Done { id }
                } else {
                    TaskOp::Activate { id }
                })),
                _ => reject(format!("task {which} needs a numeric ID")),
            }
        }
        _ => reject_or_prose(capital, "task needs add|activate|done"),
    }
}
