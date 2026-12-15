//! What the overlay shows, folded from the messages received so far.
//!
//! Platform-free so it can be unit-tested. Every text that reaches the scene
//! may come from the model or from the screen, so it is cleaned to one short
//! printable line and the number of ink shapes is capped: nothing a message
//! carries can make the scene grow without bound.

use std::collections::VecDeque;

use vsa_types::{AgentState, GlobalPoint, Ink};

/// Longest marker label, in characters (the grammar's label limit).
pub use vsa_types::limits::MAX_LABEL_CHARS;
/// Longest state line, in characters.
pub const MAX_STATE_CHARS: usize = 80;
/// Longest `say` text shown, in characters.
pub const MAX_SAY_CHARS: usize = 160;
/// Most ink shapes kept at once; older ones are dropped first.
pub const MAX_INK: usize = 24;
/// Coordinates further than this from the origin (points) are rejected.
pub const MAX_COORD: f64 = 100_000.0;
/// Largest circle radius / highlight side, in points.
pub const MAX_EXTENT: f64 = 20_000.0;
/// How long a `done` or `error` state line stays up, in seconds.
pub const FINAL_STATE_SECONDS: f64 = 4.0;

/// One update for the overlay, as sent by [`crate::OverlayHandle`].
#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    State { state: AgentState, detail: String },
    Say(String),
    Target { at: GlobalPoint, label: String },
    Ink(Ink),
    Clear,
    Quit,
}

/// The target marker: where the agent is about to act or is pointing.
#[derive(Clone, Debug, PartialEq)]
pub struct Marker {
    pub at: GlobalPoint,
    pub label: String,
}

/// The short state line.
#[derive(Clone, Debug, PartialEq)]
pub struct StateLine {
    pub state: AgentState,
    pub text: String,
}

/// The last `say` text and when it stops being shown (scene seconds).
#[derive(Clone, Debug, PartialEq)]
pub struct Said {
    pub text: String,
    pub until: f64,
}

/// Everything on screen right now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scene {
    marker: Option<Marker>,
    state: Option<StateLine>,
    state_until: Option<f64>,
    ink: VecDeque<Ink>,
    said: Option<Said>,
    quit: bool,
}

impl Scene {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn marker(&self) -> Option<&Marker> {
        self.marker.as_ref()
    }

    /// The state line, or `None` while idle.
    pub fn state_line(&self) -> Option<&StateLine> {
        self.state.as_ref()
    }

    /// Ink shapes, oldest first. All coordinates are finite.
    pub fn ink(&self) -> impl ExactSizeIterator<Item = &Ink> {
        self.ink.iter()
    }

    pub fn said(&self) -> Option<&Said> {
        self.said.as_ref()
    }

    /// True once a quit message arrived.
    pub fn quit(&self) -> bool {
        self.quit
    }

    /// True when nothing would be drawn.
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.marker.is_none() && self.state.is_none() && self.ink.is_empty() && self.said.is_none()
    }

    /// Fold one message in at scene time `now` (seconds). Returns true when
    /// what is drawn changed. Invalid geometry (non-finite or absurd
    /// coordinates) is ignored.
    pub fn apply(&mut self, msg: Message, now: f64) -> bool {
        let before = self.clone();
        match msg {
            Message::State { state, detail } => self.set_state(state, &detail, now),
            Message::Say(text) => {
                let text = clean_line(&text, MAX_SAY_CHARS);
                self.said = if text.is_empty() {
                    None
                } else {
                    let until = now + say_seconds(&text);
                    Some(Said { text, until })
                };
            }
            Message::Target { at, label } => {
                if valid_point(at) {
                    self.marker = Some(Marker {
                        at,
                        label: clean_line(&label, MAX_LABEL_CHARS),
                    });
                }
            }
            Message::Ink(ink) => {
                if let Some(ink) = sanitize_ink(ink) {
                    while self.ink.len() >= MAX_INK {
                        self.ink.pop_front();
                    }
                    self.ink.push_back(ink);
                }
            }
            Message::Clear => {
                self.ink.clear();
                self.marker = None;
            }
            Message::Quit => self.quit = true,
        }
        *self != before
    }

    /// The earliest scene time at which [`Scene::tick`] will change
    /// something (the said text or a final state line expiring), or `None`
    /// when nothing is scheduled.
    pub fn next_expiry(&self) -> Option<f64> {
        let said = self.said.as_ref().map(|s| s.until);
        match (said, self.state_until) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Expire timed parts (the said text, a final state line). Returns true
    /// when what is drawn changed.
    pub fn tick(&mut self, now: f64) -> bool {
        let mut changed = false;
        if self.said.as_ref().is_some_and(|s| now >= s.until) {
            self.said = None;
            changed = true;
        }
        if self.state_until.is_some_and(|t| now >= t) {
            self.state = None;
            self.state_until = None;
            changed = true;
        }
        changed
    }

    fn set_state(&mut self, state: AgentState, detail: &str, now: f64) {
        let detail = clean_line(detail, MAX_STATE_CHARS);
        if state == AgentState::Idle {
            self.state = None;
            self.state_until = None;
            return;
        }
        let text = if detail.is_empty() {
            state_word(state).to_string()
        } else {
            detail
        };
        self.state = Some(StateLine { state, text });
        self.state_until = match state {
            AgentState::Done | AgentState::Error => Some(now + FINAL_STATE_SECONDS),
            _ => None,
        };
    }
}

/// The word shown for a state when no detail is given.
pub fn state_word(state: AgentState) -> &'static str {
    match state {
        AgentState::Idle => "",
        AgentState::Listening => "Listening",
        AgentState::Thinking => "Thinking",
        AgentState::Working => "Working",
        AgentState::Paused => "Paused",
        AgentState::Error => "Error",
        AgentState::Done => "Done",
    }
}

/// How long a said text stays up: 3 s plus 0.3 s per word, at most 12 s.
fn say_seconds(text: &str) -> f64 {
    let words = text.split_whitespace().count() as f64;
    (3.0 + 0.3 * words).min(12.0)
}

/// One printable line of at most `max_chars` characters: control characters
/// (C0, DEL, C1, so no escape sequence survives) and invisible format
/// characters (bidi overrides, zero-width and tag characters) become spaces,
/// whitespace runs collapse, and a cut line ends with an ellipsis. Text on the
/// overlay comes from the model, the screen and speech, so it must not be
/// able to reorder or hide what is shown.
pub fn clean_line(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut pending_space = false;
    let mut cut = false;
    for c in text.chars() {
        if c.is_whitespace() || c.is_control() || is_format_override(c) {
            pending_space = count > 0;
            continue;
        }
        let needed = if pending_space { 2 } else { 1 };
        if count + needed > max_chars {
            cut = true;
            break;
        }
        if pending_space {
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        out.push(c);
        count += 1;
    }
    if cut && max_chars > 0 {
        while count + 1 > max_chars {
            if out.pop().is_none() {
                break;
            }
            count -= 1;
        }
        let trimmed = out.trim_end().len();
        out.truncate(trimmed);
        out.push('…');
    }
    out
}

/// Invisible format characters that can hide or reorder text without being
/// visible themselves: soft hyphen, Arabic and Syriac format marks,
/// zero-width spaces and joiners, bidi marks, embeddings, overrides and
/// isolates, word joiners, the byte-order mark, interlinear annotation marks,
/// Egyptian and shorthand format controls, musical formatting and tag
/// characters. Same list as `vsa-macos-ax` uses for accessibility text.
fn is_format_override(c: char) -> bool {
    matches!(
        u32::from(c),
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x2028..=0x202E
            | 0x2060..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0000..=0xE007F
    )
}

fn valid_coord(v: f64) -> bool {
    v.is_finite() && v.abs() <= MAX_COORD
}

fn valid_point(p: GlobalPoint) -> bool {
    valid_coord(p.x) && valid_coord(p.y)
}

/// Ink with finite, bounded geometry; highlights normalised to a positive
/// size; `None` when it cannot be drawn.
fn sanitize_ink(ink: Ink) -> Option<Ink> {
    match ink {
        Ink::Circle { center, radius } => {
            if !valid_point(center) || !radius.is_finite() {
                return None;
            }
            let radius = radius.abs().clamp(2.0, MAX_EXTENT);
            Some(Ink::Circle { center, radius })
        }
        Ink::Arrow { from, to } => {
            if !valid_point(from) || !valid_point(to) {
                return None;
            }
            Some(Ink::Arrow { from, to })
        }
        Ink::Highlight {
            origin,
            width,
            height,
        } => {
            if !valid_point(origin) || !width.is_finite() || !height.is_finite() {
                return None;
            }
            let x = if width < 0.0 {
                origin.x + width
            } else {
                origin.x
            };
            let y = if height < 0.0 {
                origin.y + height
            } else {
                origin.y
            };
            Some(Ink::Highlight {
                origin: GlobalPoint::new(x, y),
                width: width.abs().clamp(1.0, MAX_EXTENT),
                height: height.abs().clamp(1.0, MAX_EXTENT),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f64, y: f64) -> GlobalPoint {
        GlobalPoint::new(x, y)
    }

    fn state(s: AgentState, d: &str) -> Message {
        Message::State {
            state: s,
            detail: d.to_string(),
        }
    }

    #[test]
    fn clean_line_table() {
        let cases: &[(&str, usize, &str)] = &[
            ("hello", 40, "hello"),
            ("  two\n lines\t here ", 40, "two lines here"),
            ("a\u{202E}b", 40, "a b"),
            ("\u{7}bell", 40, "bell"),
            ("abcdefghij", 5, "abcd…"),
            ("abc def ghi", 8, "abc def…"),
            ("abc   def", 5, "abc…"),
            ("日本語のテキスト", 4, "日本語…"),
            ("", 10, ""),
            ("abc", 0, ""),
            ("abcde", 5, "abcde"),
        ];
        for (input, max, want) in cases {
            let got = clean_line(input, *max);
            assert_eq!(&got, want, "input {input:?} max {max}");
            assert!(got.chars().count() <= *max, "{got:?} longer than {max}");
        }
    }

    #[test]
    fn s_m7_no_control_or_invisible_format_character_reaches_the_overlay() {
        let cases: &[(&str, &str)] = &[
            // Terminal escape sequences: ESC and BEL go, the rest is inert text.
            ("\u{1b}]0;owned\u{7}\u{1b}[2Jhi", "]0;owned [2Jhi"),
            // C1 controls (CSI as one code point) and DEL.
            ("a\u{9b}31mb\u{7f}c", "a 31mb c"),
            // Bidi override, isolate and pop: shown order equals stored order.
            ("pay \u{202E}cod.exe\u{202C}", "pay cod.exe"),
            ("x\u{2067}y\u{2069}z", "x y z"),
            // Zero-width, word joiner, soft hyphen, BOM, tag characters.
            ("de\u{200B}l\u{2060}e\u{AD}t\u{FEFF}e", "de l e t e"),
            ("ok\u{E0041}\u{E007F}", "ok"),
            // Line and paragraph separators are not line breaks on the overlay.
            ("one\u{2028}two\u{2029}three", "one two three"),
            // Ordinary non-ASCII text is kept.
            ("Café — 東京", "Café — 東京"),
        ];
        for (input, want) in cases {
            let got = clean_line(input, 80);
            assert_eq!(&got, want, "input {input:?}");
            assert!(
                !got.chars().any(|c| c.is_control() || is_format_override(c)),
                "{got:?} still has a control or format character"
            );
        }
    }

    #[test]
    fn next_expiry_is_the_earliest_timed_part() {
        let mut s = Scene::new();
        assert_eq!(s.next_expiry(), None);
        s.apply(state(AgentState::Working, ""), 0.0);
        assert_eq!(s.next_expiry(), None, "a working state never expires");
        s.apply(Message::Say("hi".into()), 1.0);
        let said_until = s.said().map(|x| x.until);
        assert_eq!(s.next_expiry(), said_until);
        s.apply(state(AgentState::Done, ""), 2.0);
        // said ends at 1 + 3.3 = 4.3, done at 2 + 4 = 6.
        assert_eq!(s.next_expiry(), said_until);
        s.tick(5.0);
        assert_eq!(s.next_expiry(), Some(2.0 + FINAL_STATE_SECONDS));
        s.tick(10.0);
        assert_eq!(s.next_expiry(), None);
    }

    #[test]
    fn state_line_shows_detail_or_word_and_hides_when_idle() {
        let mut s = Scene::new();
        assert!(s.apply(state(AgentState::Thinking, ""), 0.0));
        assert_eq!(s.state_line().map(|l| l.text.as_str()), Some("Thinking"));
        assert!(s.apply(state(AgentState::Working, "click Search"), 0.1));
        assert_eq!(
            s.state_line().map(|l| l.text.as_str()),
            Some("click Search")
        );
        assert!(!s.apply(state(AgentState::Working, "click Search"), 0.2));
        assert!(s.apply(state(AgentState::Idle, "ignored"), 0.3));
        assert!(s.state_line().is_none());
        assert!(s.is_empty());
    }

    #[test]
    fn final_states_expire() {
        let mut s = Scene::new();
        s.apply(state(AgentState::Done, "opened Safari"), 10.0);
        assert!(!s.tick(10.0 + FINAL_STATE_SECONDS - 0.1));
        assert!(s.state_line().is_some());
        assert!(s.tick(10.0 + FINAL_STATE_SECONDS));
        assert!(s.state_line().is_none());
        // A working state does not expire.
        s.apply(state(AgentState::Working, ""), 20.0);
        assert!(!s.tick(1000.0));
        assert!(s.state_line().is_some());
        // A new non-final state cancels a pending expiry.
        s.apply(state(AgentState::Error, ""), 30.0);
        s.apply(state(AgentState::Thinking, ""), 31.0);
        assert!(!s.tick(40.0));
        assert!(s.state_line().is_some());
    }

    #[test]
    fn said_text_shows_briefly_and_is_capped() {
        let mut s = Scene::new();
        s.apply(Message::Say("Which file?".into()), 1.0);
        let said = s.said().cloned();
        assert_eq!(said.as_ref().map(|x| x.text.as_str()), Some("Which file?"));
        let until = said.map(|x| x.until).unwrap_or(0.0);
        assert!((until - (1.0 + 3.6)).abs() < 1e-9);
        assert!(!s.tick(until - 0.01));
        assert!(s.tick(until));
        assert!(s.said().is_none());

        let long = "word ".repeat(500);
        s.apply(Message::Say(long), 0.0);
        let said = s.said().cloned();
        assert!(
            said.as_ref()
                .is_some_and(|x| x.text.chars().count() <= MAX_SAY_CHARS)
        );
        assert!(said.is_some_and(|x| x.until <= 12.0));

        s.apply(Message::Say("   ".into()), 0.0);
        assert!(s.said().is_none());
    }

    #[test]
    fn target_sets_marker_with_capped_label_and_rejects_bad_points() {
        let mut s = Scene::new();
        let label = "x".repeat(500);
        assert!(s.apply(
            Message::Target {
                at: p(10.0, 20.0),
                label
            },
            0.0
        ));
        let m = s.marker().cloned();
        assert_eq!(m.as_ref().map(|m| m.at), Some(p(10.0, 20.0)));
        assert!(m.is_some_and(|m| m.label.chars().count() == MAX_LABEL_CHARS));

        for bad in [
            p(f64::NAN, 1.0),
            p(1.0, f64::INFINITY),
            p(MAX_COORD * 2.0, 0.0),
        ] {
            assert!(!s.apply(
                Message::Target {
                    at: bad,
                    label: "bad".into()
                },
                0.0
            ));
        }
        assert_eq!(s.marker().map(|m| m.at), Some(p(10.0, 20.0)));
    }

    #[test]
    fn ink_is_capped_oldest_first() {
        let mut s = Scene::new();
        for i in 0..(MAX_INK + 10) {
            s.apply(
                Message::Ink(Ink::Circle {
                    center: p(i as f64, 0.0),
                    radius: 10.0,
                }),
                0.0,
            );
        }
        assert_eq!(s.ink().len(), MAX_INK);
        let first = s.ink().next().cloned();
        assert_eq!(
            first,
            Some(Ink::Circle {
                center: p(10.0, 0.0),
                radius: 10.0
            })
        );
    }

    #[test]
    fn ink_is_sanitized() {
        let mut s = Scene::new();
        assert!(!s.apply(
            Message::Ink(Ink::Circle {
                center: p(0.0, 0.0),
                radius: f64::NAN
            }),
            0.0
        ));
        assert!(!s.apply(
            Message::Ink(Ink::Arrow {
                from: p(0.0, 0.0),
                to: p(f64::NEG_INFINITY, 0.0)
            }),
            0.0
        ));
        s.apply(
            Message::Ink(Ink::Circle {
                center: p(0.0, 0.0),
                radius: -1e9,
            }),
            0.0,
        );
        s.apply(
            Message::Ink(Ink::Highlight {
                origin: p(100.0, 100.0),
                width: -40.0,
                height: -20.0,
            }),
            0.0,
        );
        let ink: Vec<Ink> = s.ink().cloned().collect();
        assert_eq!(
            ink,
            vec![
                Ink::Circle {
                    center: p(0.0, 0.0),
                    radius: MAX_EXTENT
                },
                Ink::Highlight {
                    origin: p(60.0, 80.0),
                    width: 40.0,
                    height: 20.0
                },
            ]
        );
    }

    #[test]
    fn clear_erases_ink_and_marker_but_keeps_state_and_said() {
        let mut s = Scene::new();
        s.apply(state(AgentState::Working, ""), 0.0);
        s.apply(Message::Say("hi".into()), 0.0);
        s.apply(
            Message::Target {
                at: p(1.0, 1.0),
                label: "here".into(),
            },
            0.0,
        );
        s.apply(
            Message::Ink(Ink::Arrow {
                from: p(0.0, 0.0),
                to: p(5.0, 5.0),
            }),
            0.0,
        );
        assert!(s.apply(Message::Clear, 0.0));
        assert!(s.marker().is_none());
        assert_eq!(s.ink().len(), 0);
        assert!(s.state_line().is_some());
        assert!(s.said().is_some());
        assert!(!s.apply(Message::Clear, 0.0));
    }

    #[test]
    fn quit_is_remembered() {
        let mut s = Scene::new();
        assert!(!s.quit());
        assert!(s.apply(Message::Quit, 0.0));
        assert!(s.quit());
    }
}
