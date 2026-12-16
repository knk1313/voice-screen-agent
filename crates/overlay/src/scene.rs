//! これまでに受け取ったメッセージを畳み込んだ、オーバーレイの表示内容。
//!
//! ユニットテストできるよう、プラットフォームに依存しない。シーンに届くテキストはすべて
//! モデルや画面から来うるので、表示可能な短い1行に整え、インクの図形の数にも上限を
//! 設ける。メッセージの中身によってシーンが無制限に大きくなることはない。

use std::collections::VecDeque;

use vsa_types::text::is_hidden_or_control;
use vsa_types::{AgentState, GlobalPoint, Ink};

/// マーカーのラベルの最大長(文字数)。文法側のラベル上限に合わせる。
pub use vsa_types::limits::MAX_LABEL_CHARS;
/// 状態行の最大長(文字数)。
pub const MAX_STATE_CHARS: usize = 80;
/// 表示する `say` テキストの最大長(文字数)。
pub const MAX_SAY_CHARS: usize = 160;
/// 同時に保持するインク図形の上限。古いものから捨てる。
pub const MAX_INK: usize = 24;
/// 原点からこれより離れた座標(ポイント)は拒否する。
pub const MAX_COORD: f64 = 100_000.0;
/// 円の半径、またはハイライトの一辺の最大値(ポイント)。
pub const MAX_EXTENT: f64 = 20_000.0;
/// `done` または `error` の状態行を表示し続ける秒数。
pub const FINAL_STATE_SECONDS: f64 = 4.0;

/// オーバーレイへの1回の更新。[`crate::OverlayHandle`] が送る。
#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    State { state: AgentState, detail: String },
    Say(String),
    Target { at: GlobalPoint, label: String },
    Ink(Ink),
    Clear,
    Quit,
}

/// ターゲットのマーカー。エージェントがこれから操作する場所、または指している場所。
#[derive(Clone, Debug, PartialEq)]
pub struct Marker {
    pub at: GlobalPoint,
    pub label: String,
}

/// 短い状態行。
#[derive(Clone, Debug, PartialEq)]
pub struct StateLine {
    pub state: AgentState,
    pub text: String,
}

/// 直近の `say` テキストと、その表示が終わる時刻(シーン秒数)。
#[derive(Clone, Debug, PartialEq)]
pub struct Said {
    pub text: String,
    pub until: f64,
}

/// 今この瞬間に画面にあるものすべて。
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

    /// 状態行。アイドル中は `None`。
    pub fn state_line(&self) -> Option<&StateLine> {
        self.state.as_ref()
    }

    /// インク図形。古いものが先頭。座標はすべて有限値。
    pub fn ink(&self) -> impl ExactSizeIterator<Item = &Ink> {
        self.ink.iter()
    }

    pub fn said(&self) -> Option<&Said> {
        self.said.as_ref()
    }

    /// quit メッセージが届いていれば true。
    pub fn quit(&self) -> bool {
        self.quit
    }

    /// 何も描画されない状態なら true。
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.marker.is_none() && self.state.is_none() && self.ink.is_empty() && self.said.is_none()
    }

    /// シーン時刻 `now`(秒)にメッセージを1つ畳み込む。描画内容が変わったときは true を
    /// 返す。不正なジオメトリ(有限でない座標や極端な座標)は無視する。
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

    /// [`Scene::tick`] が何かを変える最も早いシーン時刻(`say` テキストや最終状態の
    /// 状態行の失効)。予定がなければ `None`。
    pub fn next_expiry(&self) -> Option<f64> {
        let said = self.said.as_ref().map(|s| s.until);
        match (said, self.state_until) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// 時限つきの部分(`say` テキスト、最終状態の状態行)を失効させる。描画内容が
    /// 変わったときは true を返す。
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

/// 詳細が与えられていないときに、状態として表示する語。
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

/// `say` テキストを表示し続ける長さ。3秒に1語あたり0.3秒を足し、最大12秒。
fn say_seconds(text: &str) -> f64 {
    let words = text.split_whitespace().count() as f64;
    (3.0 + 0.3 * words).min(12.0)
}

/// 最大 `max_chars` 文字の、表示可能な1行。制御文字(C0、DEL、C1。これでエスケープ
/// シーケンスは残らない)と不可視の書式文字(bidi override、ゼロ幅文字、タグ文字)は
/// 空白にし、連続する空白は1つにまとめ、切り詰めた行は省略記号で終える。オーバーレイの
/// テキストはモデル、画面、音声から来るので、表示内容の順序を入れ替えたり隠したり
/// できてはならない。文字の一覧は `vsa_types::text` のものと同じ。
pub fn clean_line(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut pending_space = false;
    let mut cut = false;
    for c in text.chars() {
        if c.is_whitespace() || is_hidden_or_control(c) {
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

fn valid_coord(v: f64) -> bool {
    v.is_finite() && v.abs() <= MAX_COORD
}

fn valid_point(p: GlobalPoint) -> bool {
    valid_coord(p.x) && valid_coord(p.y)
}

/// 幾何情報が有限かつ範囲内のインク。ハイライトは正のサイズに正規化する。
/// 描画できない場合は `None`。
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
    fn no_control_or_invisible_format_character_reaches_the_overlay() {
        let cases: &[(&str, &str)] = &[
            // ターミナルのエスケープシーケンス。ESC と BEL は取り除かれ、
            // 残りは無害なテキストになる。
            ("\u{1b}]0;owned\u{7}\u{1b}[2Jhi", "]0;owned [2Jhi"),
            // C1 制御文字(CSI が1つのコードポイントになったもの)と DEL。
            ("a\u{9b}31mb\u{7f}c", "a 31mb c"),
            // bidi の override、isolate、pop。表示順と保存順が一致する。
            ("pay \u{202E}cod.exe\u{202C}", "pay cod.exe"),
            ("x\u{2067}y\u{2069}z", "x y z"),
            // ゼロ幅文字、word joiner、soft hyphen、BOM、タグ文字。
            ("de\u{200B}l\u{2060}e\u{AD}t\u{FEFF}e", "de l e t e"),
            ("ok\u{E0041}\u{E007F}", "ok"),
            // 行区切りと段落区切りは、オーバーレイでは改行として扱わない。
            ("one\u{2028}two\u{2029}three", "one two three"),
            // 通常の非 ASCII テキストは残す。
            ("Café — 東京", "Café — 東京"),
        ];
        for (input, want) in cases {
            let got = clean_line(input, 80);
            assert_eq!(&got, want, "input {input:?}");
            assert!(
                !got.chars().any(is_hidden_or_control),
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
        // say は 1 + 3.3 = 4.3 に終わり、done は 2 + 4 = 6 に終わる。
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
        // 作業中の状態は失効しない。
        s.apply(state(AgentState::Working, ""), 20.0);
        assert!(!s.tick(1000.0));
        assert!(s.state_line().is_some());
        // 新しい最終状態でない状態は、保留中の失効を取り消す。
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
