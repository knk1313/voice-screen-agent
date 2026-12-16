//! 同じ操作の繰り返しを止める。
//!
//! Freefallの対応箇所：`brain/loop.py` の `_repeats` と `_after_repeat`。あるターンの操作の
//! 行が、直前に操作したターンとまったく同じで、そのターンの間に画面が変わらなかったら
//! 繰り返しとする。1回目はモデルに伝え、3回目の写しは実行しない。画面が変わり続ける
//! 繰り返し(ウィザードの「次へ」、スクロール)は進んでいるので、繰り返しに数えない。

/// 直前に操作したターンの操作と、続いた繰り返しの数。
#[derive(Debug, Default)]
pub(crate) struct Repeats {
    last: Vec<String>,
    count: u32,
}

/// 1回目の繰り返しのあとにモデルへ伝える文。
pub(crate) fn repeat_feedback(acts: &[String]) -> String {
    format!(
        "You wrote exactly the same actions as last turn: {}. They did not finish the task. Do \
         something different, or say what is blocking you. The same actions again will be \
         skipped.",
        acts.join("; ")
    )
}

/// 3回目の写しを実行しなかった行に付ける理由。
pub(crate) const SKIPPED: &str = "skipped: the same action already ran in the last two turns";

impl Repeats {
    /// 操作したターンの終わりに呼ぶ。`acts` はそのターンに実行した操作の行、`changed` は
    /// そのターンの間に画面が変わったか。繰り返しなら、続いた数(1 から)。
    pub(crate) fn end_turn(&mut self, acts: Vec<String>, changed: bool) -> Option<u32> {
        if acts.is_empty() {
            return None;
        }
        let repeat = !changed && acts == self.last;
        self.count = if repeat { self.count + 1 } else { 0 };
        self.last = acts;
        repeat.then_some(self.count)
    }

    /// このターンで `line` を実行しない(直前の2ターンで同じ操作が画面を変えずに走った)。
    pub(crate) fn blocks(&self, line: &str) -> bool {
        self.count >= 1 && self.last.iter().any(|l| l == line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acts(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|l| (*l).to_owned()).collect()
    }

    #[test]
    fn a_copy_without_change_is_a_repeat_and_the_third_copy_is_blocked() {
        let mut r = Repeats::default();
        let a = acts(&["click 480 162", "type \"hi\""]);
        assert_eq!(r.end_turn(a.clone(), false), None);
        assert!(!r.blocks("click 480 162"));
        assert_eq!(r.end_turn(a.clone(), false), Some(1));
        assert!(r.blocks("click 480 162"));
        assert!(r.blocks("type \"hi\""));
        assert!(!r.blocks("click 10 10"));
    }

    #[test]
    fn a_screen_that_keeps_changing_is_progress() {
        let mut r = Repeats::default();
        let a = acts(&["click 900 600"]);
        r.end_turn(a.clone(), true);
        assert_eq!(r.end_turn(a.clone(), true), None);
        assert!(!r.blocks("click 900 600"));
    }

    #[test]
    fn a_different_turn_resets_the_count() {
        let mut r = Repeats::default();
        let a = acts(&["click 1 1"]);
        r.end_turn(a.clone(), false);
        r.end_turn(a.clone(), false);
        assert_eq!(r.end_turn(acts(&["click 2 2"]), false), None);
        assert!(!r.blocks("click 1 1"));
    }

    #[test]
    fn turns_without_actions_do_not_count() {
        let mut r = Repeats::default();
        let a = acts(&["click 1 1"]);
        r.end_turn(a.clone(), false);
        assert_eq!(r.end_turn(Vec::new(), false), None);
        assert_eq!(r.end_turn(a, false), Some(1));
    }
}
