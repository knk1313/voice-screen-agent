//! Per-command timing: session-clock marks and the milliseconds between them.
//!
//! The marks for one command, in order:
//!
//! - `frame_t`: the screen was last seen to match the frame the model got
//! - `request_t`: the planner request was sent
//! - `first_token_t`: the first text of that reply arrived
//! - `line_start_t` / `line_done_t`: the command's line started / ended
//! - `dispatched_t`: the command reached the OS (or was planned, in dry-run)
//! - `app_response_t`: the first changed frame after it (the app reacted)

use serde_json::{Value, json};
use vsa_types::{Verdict, Via};

#[derive(Clone, Debug, PartialEq)]
pub struct ActionTiming {
    pub turn: u32,
    /// 1-based position among this turn's commands.
    pub index: u32,
    /// The line as the model wrote it.
    pub command: String,
    pub frame_t: f64,
    pub request_t: f64,
    pub first_token_t: Option<f64>,
    pub line_start_t: f64,
    pub line_done_t: f64,
    pub dispatched_t: Option<f64>,
    pub app_response_t: Option<f64>,
    /// The frame that showed the app's response.
    pub app_frame_seq: Option<u64>,
    /// True when the command can change the outside world.
    pub mutating: bool,
    pub verdict: Option<Verdict>,
    pub risk: Option<f64>,
    pub risk_ms: Option<f64>,
    pub risk_backend: Option<String>,
    pub via: Option<Via>,
    pub error: Option<String>,
}

/// Derived milliseconds for one command. `None` when a mark is missing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Clocks {
    /// Frame seen -> request sent (age of what the model looked at).
    pub observation: Option<f64>,
    /// Request sent -> first text of the reply.
    pub ttft: Option<f64>,
    /// The model writing this line.
    pub line: Option<f64>,
    /// Line complete -> OS; includes the safety gate.
    pub dispatch: Option<f64>,
    /// OS -> the screen showed a reaction.
    pub app_response: Option<f64>,
    /// Frame seen -> OS.
    pub total: Option<f64>,
}

/// Milliseconds from `a` to `b` (session seconds), to 0.1 ms.
fn ms(a: f64, b: f64) -> f64 {
    ((b - a) * 10_000.0).round() / 10.0
}

impl ActionTiming {
    /// A timing whose every mark is `t` (instant commands, tests).
    pub fn at(turn: u32, index: u32, command: impl Into<String>, t: f64) -> Self {
        Self {
            turn,
            index,
            command: command.into(),
            frame_t: t,
            request_t: t,
            first_token_t: None,
            line_start_t: t,
            line_done_t: t,
            dispatched_t: None,
            app_response_t: None,
            app_frame_seq: None,
            mutating: false,
            verdict: None,
            risk: None,
            risk_ms: None,
            risk_backend: None,
            via: None,
            error: None,
        }
    }

    pub(crate) fn clocks(&self) -> Clocks {
        Clocks {
            observation: Some(ms(self.frame_t, self.request_t)),
            ttft: self.first_token_t.map(|t| ms(self.request_t, t)),
            line: Some(ms(self.line_start_t, self.line_done_t)),
            dispatch: self.dispatched_t.map(|t| ms(self.line_done_t, t)),
            app_response: self
                .dispatched_t
                .zip(self.app_response_t)
                .map(|(d, a)| ms(d, a)),
            total: self.dispatched_t.map(|t| ms(self.frame_t, t)),
        }
    }

    /// One line for people: `obs=12 ttft=340 line=20 disp=3 app=180 total=375 ms`.
    pub fn format(&self) -> String {
        let c = self.clocks();
        let f = |v: Option<f64>| v.map_or_else(|| "-".to_owned(), |v| format!("{v:.0}"));
        format!(
            "obs={} ttft={} line={} disp={} app={} total={} ms",
            f(c.observation),
            f(c.ttft),
            f(c.line),
            f(c.dispatch),
            f(c.app_response),
            f(c.total)
        )
    }

    /// The marks, the derived clocks and the gate's verdict as a JSON object.
    pub fn to_json(&self) -> Value {
        let c = self.clocks();
        json!({
            "turn": self.turn,
            "index": self.index,
            "command": self.command,
            "frame_t": self.frame_t,
            "request_t": self.request_t,
            "first_token_t": self.first_token_t,
            "line_start_t": self.line_start_t,
            "line_done_t": self.line_done_t,
            "dispatched_t": self.dispatched_t,
            "app_response_t": self.app_response_t,
            "app_frame_seq": self.app_frame_seq,
            "mutating": self.mutating,
            "verdict": self.verdict.map(Verdict::name),
            "risk": self.risk,
            "risk_ms": self.risk_ms,
            "risk_backend": self.risk_backend,
            "via": self.via.map(Via::name),
            "error": self.error,
            "clocks": {
                "observation": c.observation,
                "ttft": c.ttft,
                "line": c.line,
                "dispatch": c.dispatch,
                "app_response": c.app_response,
                "total": c.total,
            },
        })
    }

    /// Read back what [`to_json`](Self::to_json) wrote (e.g. from a JSONL
    /// `timing` event). Verdict and via names are kept only when known.
    pub fn from_json(v: &Value) -> Option<Self> {
        let f = |k: &str| v.get(k).and_then(Value::as_f64);
        let u = |k: &str| {
            v.get(k)
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
        };
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        let verdict = match v.get("verdict").and_then(Value::as_str) {
            Some("allow") => Some(Verdict::Allow),
            Some("confirm") => Some(Verdict::Confirm),
            Some("deny") => Some(Verdict::Deny),
            _ => None,
        };
        let via = v.get("via").and_then(Value::as_str).and_then(|name| {
            [
                Via::DryRun,
                Via::HidEvents,
                Via::PidEvents,
                Via::AxPress,
                Via::AxFocus,
                Via::AxInsert,
                Via::Subprocess,
                Via::Overlay,
                Via::Noop,
            ]
            .into_iter()
            .find(|via| via.name() == name)
        });
        Some(Self {
            turn: u("turn")?,
            index: u("index")?,
            command: s("command")?,
            frame_t: f("frame_t")?,
            request_t: f("request_t")?,
            first_token_t: f("first_token_t"),
            line_start_t: f("line_start_t")?,
            line_done_t: f("line_done_t")?,
            dispatched_t: f("dispatched_t"),
            app_response_t: f("app_response_t"),
            app_frame_seq: v.get("app_frame_seq").and_then(Value::as_u64),
            mutating: v.get("mutating").and_then(Value::as_bool).unwrap_or(false),
            verdict,
            risk: f("risk"),
            risk_ms: f("risk_ms"),
            risk_backend: s("risk_backend"),
            via,
            error: s("error"),
        })
    }
}

/// A fixed-width table of the derived clocks, one row per command.
/// `text` cut (with "...") and padded to exactly `width` terminal columns,
/// counting East Asian wide characters as two.
fn fit_columns(text: &str, width: usize) -> String {
    use vsa_types::text::{char_width, display_width};
    let mut out = String::new();
    let mut used = 0;
    if display_width(text) <= width {
        out.push_str(text);
        used = display_width(text);
    } else {
        for c in text.chars() {
            let w = char_width(c);
            if used + w > width.saturating_sub(3) {
                break;
            }
            out.push(c);
            used += w;
        }
        out.push_str("...");
        used += 3;
    }
    out.push_str(&" ".repeat(width.saturating_sub(used)));
    out
}

pub fn timing_table(timings: &[ActionTiming]) -> String {
    const WIDTH: usize = 34;
    let head = format!(
        "{:>5}  {:<WIDTH$}{:>7}{:>7}{:>7}{:>7}{:>7}{:>7}",
        "#", "command", "obs", "ttft", "line", "disp", "app", "total"
    );
    let mut rows = vec![head.clone(), "-".repeat(head.chars().count())];
    for t in timings {
        let c = t.clocks();
        let cells: String = [
            c.observation,
            c.ttft,
            c.line,
            c.dispatch,
            c.app_response,
            c.total,
        ]
        .iter()
        .map(|v| match v {
            Some(v) => format!("{v:>7.0}"),
            None => format!("{:>7}", "-"),
        })
        .collect();
        let command = fit_columns(&t.command, WIDTH);
        let id = format!("{}.{}", t.turn, t.index);
        rows.push(format!("{id:>5}  {command}{cells}"));
    }
    rows.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ActionTiming {
        ActionTiming {
            first_token_t: Some(1.3),
            line_start_t: 1.35,
            line_done_t: 1.4,
            dispatched_t: Some(1.41),
            app_response_t: Some(1.6),
            app_frame_seq: Some(7),
            mutating: true,
            verdict: Some(Verdict::Allow),
            via: Some(Via::HidEvents),
            ..ActionTiming::at(2, 1, "click 10 20 left", 1.0)
        }
    }

    #[test]
    fn clocks_are_milliseconds_between_marks() {
        let mut t = sample();
        t.frame_t = 0.9;
        let c = t.clocks();
        assert_eq!(c.observation, Some(100.0));
        assert_eq!(c.ttft, Some(300.0));
        assert_eq!(c.line, Some(50.0));
        assert_eq!(c.dispatch, Some(10.0));
        assert_eq!(c.app_response, Some(190.0));
        assert_eq!(c.total, Some(510.0));
        assert!(t.format().contains("ttft=300"));
    }

    #[test]
    fn missing_marks_give_none() {
        let t = ActionTiming::at(1, 1, "say \"hi\"", 2.0);
        let c = t.clocks();
        assert_eq!(c.dispatch, None);
        assert_eq!(c.app_response, None);
        assert_eq!(c.ttft, None);
        assert!(t.format().contains("disp=-"));
    }

    #[test]
    fn json_round_trips() {
        let t = sample();
        let back = ActionTiming::from_json(&t.to_json());
        assert_eq!(back, Some(t));
    }

    #[test]
    fn table_has_a_row_per_command_and_cuts_long_lines() {
        let mut long = sample();
        long.command = format!("type \"{}\"", "x".repeat(60));
        let table = timing_table(&[sample(), long]);
        let rows: Vec<&str> = table.lines().collect();
        assert_eq!(rows.len(), 4);
        assert!(rows[0].contains("ttft"));
        assert!(rows[2].starts_with("  2.1  click 10 20 left"));
        assert!(rows[3].contains("..."));
        assert!(rows[2].contains("190"));
    }

    #[test]
    fn the_table_aligns_by_display_width_with_cjk_text() {
        let mut ja = sample();
        ja.command = "type \"会議の予定を入れる\"".into();
        let mut long = sample();
        long.command = format!("type \"{}\"", "長".repeat(40));
        let table = timing_table(&[sample(), ja, long]);
        let widths: Vec<usize> = table.lines().map(vsa_types::text::display_width).collect();
        assert!(
            widths.iter().all(|w| *w == widths[0]),
            "{table}\n{widths:?}"
        );
        assert!(table.contains("..."), "{table}");
    }
}
