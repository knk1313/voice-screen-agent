//! 1つの返信の中で、画面を変えるコマンドのあとに続けて実行してよいコマンドと、
//! 画面が落ち着くのを待つ時間の決まり。ここが唯一の定義である。
//!
//! - `open`（Drive で操作する実行）が成功したあとは、新しいスクリーンショットを
//!   見ずに続けてよいコマンドだけを実行する。ほかは返信の残りごと捨てる
//! - コマンドが失敗したあとは、何も続けない

use std::time::Duration;

use vsa_types::Command;

/// 画面がこの時間、変わらなければ「落ち着いた」とみなす。
pub(crate) const QUIET: Duration = Duration::from_millis(300);

/// `open` のあとの自動の待ちの上限。
pub(crate) const OPEN_SETTLE_MAX: Duration = Duration::from_secs(2);

/// `open` が成功したあと、同じ返信で続けてよいコマンドか。
///
/// 続けてよいのは、画面の位置や要素の番号に頼らないもの。キー入力（ショートカット、
/// 同じ欄への `type`、`press return`）、別の `open`、`wait`、`say`、`done` など。
/// 座標のクリックや `#N` の要素コマンド、`inspect`、表示のコマンドは、
/// 開いた先の画面を見てからでなければ書けないので続けない。
pub(crate) fn may_follow_open(next: &Command) -> bool {
    matches!(
        next,
        Command::Open { .. }
            | Command::Type { .. }
            | Command::Press { .. }
            | Command::Release(_)
            | Command::Wait { .. }
            | Command::Say { .. }
            | Command::Note { .. }
            | Command::Task(_)
            | Command::Done { .. }
    )
}

/// 成功した `open` のあとに、続きを制限するか。操作する Drive の実行だけ。
pub(crate) fn open_needs_look(prev: &Command, drive: bool, acts: bool) -> bool {
    drive && acts && matches!(prev, Command::Open { .. })
}

#[cfg(test)]
mod tests {
    use super::*;
    use vsa_types::{Point, Rect};

    fn p() -> Point {
        Point::new(1, 1)
    }

    #[test]
    fn chains_keyboard_open_wait_say_and_done_after_open() {
        for c in [
            Command::Open { name: "x".into() },
            Command::Type { text: "x".into() },
            Command::Wait { ms: 5 },
            Command::Say { text: "x".into() },
            Command::Done {
                summary: "x".into(),
            },
        ] {
            assert!(may_follow_open(&c), "{c:?}");
        }
    }

    #[test]
    fn stops_before_commands_that_need_a_fresh_look_after_open() {
        for c in [
            Command::Click {
                at: p(),
                button: vsa_types::MouseButton::Left,
                count: 1,
            },
            Command::Double { at: p() },
            Command::Drag { from: p(), to: p() },
            Command::Scroll {
                at: p(),
                dx: 0,
                dy: 1,
            },
            Command::Move { at: p() },
            Command::PressElement { id: 1 },
            Command::TypeElement {
                id: 1,
                text: "x".into(),
            },
            Command::FocusElement { id: 1 },
            Command::Inspect {
                rect: Rect {
                    x: 0,
                    y: 0,
                    w: 1,
                    h: 1,
                },
            },
            Command::PointAt {
                at: p(),
                label: None,
            },
        ] {
            assert!(!may_follow_open(&c), "{c:?}");
        }
    }

    #[test]
    fn only_a_live_drive_open_limits_the_rest_of_the_reply() {
        let open = Command::Open { name: "x".into() };
        assert!(open_needs_look(&open, true, true));
        assert!(!open_needs_look(&open, false, true));
        assert!(!open_needs_look(&open, true, false));
        assert!(!open_needs_look(&Command::Wait { ms: 1 }, true, true));
    }
}
