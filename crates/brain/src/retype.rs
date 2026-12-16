//! 同じテキストを、同じ欄へ続けて打つことを一度だけ止める。
//!
//! モデルは、自分の `type` の結果が画面で見えないと、欄をクリックし直して同じ文を
//! もう一度打つ。欄には文が2回入る。実際の実行では、そのあと全選択して消すまで
//! 進んだ。そこで、直前に確かに打った `type` と同じテキストの `type` を、その間に
//! 状態を変えないコマンドか、同じ場所へのクリックしかなければ、実行せずに
//! フィードバックを返す。止めるのは一度だけで、モデルがもう一度書けば通す
//! (わざと2回打つこともある)。

use vsa_types::{Command, MouseButton, Point};

/// 同じ場所へのクリックとみなす距離(フレームのピクセル)。
const SAME_SPOT_PX: i32 = 10;

/// クリックした先。`type` の前に欄を選んだ操作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Spot {
    At(Point),
    Element(u32),
}

impl Spot {
    fn of(cmd: &Command) -> Option<Self> {
        match cmd {
            Command::Click {
                at,
                button: MouseButton::Left,
                count: 1,
            } => Some(Self::At(*at)),
            Command::PressElement { id } | Command::FocusElement { id } => Some(Self::Element(*id)),
            _ => None,
        }
    }

    fn same_as(self, other: Self) -> bool {
        match (self, other) {
            (Self::At(a), Self::At(b)) => {
                (a.x - b.x).abs() <= SAME_SPOT_PX && (a.y - b.y).abs() <= SAME_SPOT_PX
            }
            (Self::Element(a), Self::Element(b)) => a == b,
            _ => false,
        }
    }
}

/// 打ったテキストと、その前に選んだ欄。
#[derive(Clone, Debug, PartialEq)]
struct Typed {
    text: String,
    spot: Option<Spot>,
}

/// 実行ごとの状態。ディスパッチャが、実行したコマンドを [`RetypeGuard::ran`] で知らせ、
/// 実行する前の `type` を [`RetypeGuard::blocks`] で尋ねる。
#[derive(Debug, Default)]
pub(crate) struct RetypeGuard {
    typed: Option<Typed>,
    /// 直前に成功したクリック(次の `type` の欄)。
    last_spot: Option<Spot>,
}

impl RetypeGuard {
    /// `cmd` を、そのまま実行してはいけないか。止めるのは一度だけで、止めたら
    /// 記録を消す。次に同じ行が来れば通す。
    pub(crate) fn blocks(&mut self, cmd: &Command) -> bool {
        let (Some(text), Some(typed)) = (cmd.typed_text(), self.typed.as_ref()) else {
            return false;
        };
        if text.is_empty() || text != typed.text {
            return false;
        }
        self.typed = None;
        self.last_spot = None;
        true
    }

    /// コマンドを実行した。`ok` は、エラーなしで終わったか。
    pub(crate) fn ran(&mut self, cmd: &Command, ok: bool) {
        if !cmd.is_mutating() {
            return;
        }
        if !ok {
            self.typed = None;
            self.last_spot = None;
            return;
        }
        if let Some(text) = cmd.typed_text() {
            let spot = match cmd {
                Command::TypeElement { id, .. } => Some(Spot::Element(*id)),
                _ => self.last_spot,
            };
            self.typed = Some(Typed {
                text: text.to_owned(),
                spot,
            });
            self.last_spot = None;
            return;
        }
        let spot = Spot::of(cmd);
        // 同じ欄をクリックし直しただけなら、打った記録を残す。
        let same = match (spot, self.typed.as_ref().and_then(|t| t.spot)) {
            (Some(now), Some(then)) => now.same_as(then),
            _ => false,
        };
        if !same {
            self.typed = None;
        }
        self.last_spot = spot;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vsa_types::Key;

    fn click(x: i32, y: i32) -> Command {
        Command::Click {
            at: Point::new(x, y),
            button: MouseButton::Left,
            count: 1,
        }
    }

    fn typ(text: &str) -> Command {
        Command::Type {
            text: text.to_owned(),
        }
    }

    fn run(g: &mut RetypeGuard, cmds: &[Command]) {
        for c in cmds {
            assert!(!g.blocks(c), "{c} was blocked");
            g.ran(c, true);
        }
    }

    #[test]
    fn same_text_after_a_click_on_the_same_spot_is_stopped_once() {
        let mut g = RetypeGuard::default();
        run(
            &mut g,
            &[
                click(400, 120),
                typ("みどり公園\n"),
                Command::Wait { ms: 1000 },
                Command::Inspect {
                    rect: vsa_types::Rect::new(0, 0, 10, 10),
                },
                click(402, 121),
            ],
        );
        assert!(g.blocks(&typ("みどり公園\n")));
        // モデルがもう一度書けば通す。
        assert!(!g.blocks(&typ("みどり公園\n")));
    }

    #[test]
    fn same_text_right_after_is_stopped() {
        let mut g = RetypeGuard::default();
        run(&mut g, &[typ("hello")]);
        assert!(g.blocks(&typ("hello")));
    }

    #[test]
    fn other_text_or_other_steps_in_between_pass() {
        let mut g = RetypeGuard::default();
        run(&mut g, &[click(10, 10), typ("hello")]);
        assert!(!g.blocks(&typ("world")));

        let mut g = RetypeGuard::default();
        run(&mut g, &[click(10, 10), typ("hello"), click(300, 300)]);
        assert!(!g.blocks(&typ("hello")));

        let mut g = RetypeGuard::default();
        let enter = Command::Press {
            keys: vec![Key::canonical("return").expect("key")],
        };
        run(&mut g, &[typ("hello"), enter]);
        assert!(!g.blocks(&typ("hello")));

        let mut g = RetypeGuard::default();
        run(
            &mut g,
            &[
                typ("hello"),
                Command::Open {
                    name: "Notes".into(),
                },
            ],
        );
        assert!(!g.blocks(&typ("hello")));
    }

    #[test]
    fn a_failed_type_is_not_remembered() {
        let mut g = RetypeGuard::default();
        g.ran(&typ("hello"), false);
        assert!(!g.blocks(&typ("hello")));
    }

    #[test]
    fn type_into_the_same_element_is_stopped() {
        let mut g = RetypeGuard::default();
        let into = |id| Command::TypeElement {
            id,
            text: "abc".into(),
        };
        run(&mut g, &[into(4), Command::PressElement { id: 4 }]);
        assert!(g.blocks(&into(4)));
        let mut g = RetypeGuard::default();
        run(&mut g, &[into(4), Command::PressElement { id: 9 }]);
        assert!(!g.blocks(&into(4)));
    }
}
