//! `vsa parse`: command lines on stdin -> parsed commands, rejection reasons
//! and the OS events each command maps to on an assumed frame.

use std::io::BufRead;

use vsa_act::plan_events;
use vsa_grammar::{ParserConfig, parse_line};
use vsa_types::{HeldState, Mapping, OsEvent, Parsed};

use crate::args::ParseArgs;
use crate::term::{errln, outln, shown};

/// One planned event as shown: pauses in plain words, everything else as
/// the event prints itself.
pub fn event_text(e: &OsEvent) -> String {
    match e {
        OsEvent::Sleep { ms } => format!("(pause {ms} ms)"),
        other => shown(&other.to_string()),
    }
}

/// A 1:1 mapping for a frame of this size at the screen origin.
pub fn assumed_mapping(width: u32, height: u32) -> Mapping {
    Mapping {
        shot_w: width,
        shot_h: height,
        origin_x: 0.0,
        origin_y: 0.0,
        width_pt: f64::from(width),
        height_pt: f64::from(height),
    }
}

/// The report for one input line. Hold and release carry over between lines
/// through `held`, as they would in a run.
pub fn describe_line(
    line: &str,
    index: usize,
    cfg: &ParserConfig,
    mapping: &Mapping,
    held: &mut HeldState,
) -> String {
    match parse_line(line, index, cfg) {
        None => format!("  \"{}\": prose, ignored", shown(line)),
        Some(Parsed::Rejected(r)) => {
            format!("x \"{}\": rejected: {}", shown(&r.raw), shown(&r.reason))
        }
        Some(Parsed::Command(cmd)) => {
            let mut out = format!("> {}", shown(&cmd.line));
            if let Some(src) = &cmd.source {
                out.push_str(&format!("   (written: {})", shown(src)));
            }
            match plan_events(&cmd.command, Some(mapping), held) {
                Ok(events) if events.is_empty() => {
                    out.push_str("\n    (no input events)");
                }
                Ok(events) => {
                    for e in &events {
                        out.push_str(&format!("\n    {}", event_text(e)));
                    }
                }
                Err(e) => out.push_str(&format!("\n    cannot plan: {}", shown(&e.to_string()))),
            }
            out
        }
    }
}

pub fn run(args: &ParseArgs) -> u8 {
    if args.width == 0 || args.height == 0 {
        errln!("vsa: --width and --height must be positive");
        return 1;
    }
    let cfg = ParserConfig::pixels(args.width, args.height);
    let mapping = assumed_mapping(args.width, args.height);
    let mut held = HeldState::default();
    outln!(
        "frame {}x{} px (1 px = 1 pt at the screen origin)",
        args.width,
        args.height
    );
    let stdin = std::io::stdin();
    for (i, line) in stdin.lock().lines().enumerate() {
        let line = match line {
            Ok(l) => l,
            Err(e) => {
                errln!("vsa: cannot read stdin: {e}");
                return 1;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        outln!("{}", describe_line(&line, i, &cfg, &mapping, &mut held));
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn describe(lines: &[&str]) -> Vec<String> {
        let cfg = ParserConfig::pixels(1280, 800);
        let m = assumed_mapping(1280, 800);
        let mut held = HeldState::default();
        lines
            .iter()
            .enumerate()
            .map(|(i, l)| describe_line(l, i, &cfg, &m, &mut held))
            .collect()
    }

    #[test]
    fn commands_show_their_events() {
        let out = describe(&["click 10 20"]);
        assert!(out[0].starts_with("> click 10 20"), "{}", out[0]);
        assert!(out[0].contains("mouse_move(10.5,20.5)"), "{}", out[0]);
        assert!(out[0].contains("mouse_down"), "{}", out[0]);
    }

    #[test]
    fn rejections_and_prose() {
        let out = describe(&["click 5000 20", "I will now click the button"]);
        assert!(
            out[0].starts_with("x \"click 5000 20\": rejected:"),
            "{}",
            out[0]
        );
        assert!(out[1].contains("prose, ignored"), "{}", out[1]);
    }

    #[test]
    fn non_input_commands_and_held_keys() {
        let out = describe(&["say \"hi\"", "hold shift", "click 1 1", "release all"]);
        assert!(out[0].contains("(no input events)"), "{}", out[0]);
        assert!(out[1].contains("key_down(shift)"), "{}", out[1]);
        assert!(
            out[2].contains("flags="),
            "held shift flags the click: {}",
            out[2]
        );
    }

    #[test]
    fn pauses_show_and_escape_bytes_do_not() {
        let out = describe(&["click 10 20", "say \"\u{1b}]0;owned\u{7}\""]);
        assert!(out[0].contains("(pause "), "{}", out[0]);
        assert!(!out[1].contains('\u{1b}'), "{:?}", out[1]);
        assert!(out[1].contains("\\u{1b}"), "{}", out[1]);
    }
}
