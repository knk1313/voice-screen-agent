//! 同じ画面に戻ってくるループを見つける。
//!
//! モデルが、ポップオーバーを開いては閉じる、日付を進めては戻すといった操作を繰り返すと、
//! 画面は変わり続けるのに、作業は進まない。同じ URL を開き直し続けるときは、画面が
//! 変わりもしない。ターンごとに画面の指紋（小さな白黒の格子と、要素の名前と値）を残し、
//! 前のターンと同じ画面に、操作を挟んで戻ってきたら（直前のターンなら、操作しても
//! 変わらなかったら）ループとみなす。止めはせず、次のターンのフィードバックで伝える
//! （同じ画面に戻るのが正しいこともある。メニューを開いて確かめて閉じる、など）。

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use image::{ImageFormat, imageops::FilterType, load_from_memory_with_format};
use vsa_types::{ElementTable, Frame};

/// 格子の大きさ。1008x655 px の画面で 1 マスはおよそ 16 px 四方で、日付の見出しの
/// 文字が変わると複数のマスが変わる。
const GRID_W: u32 = 64;
const GRID_H: u32 = 40;
/// マスの平均の輝度がこれより大きく違えば、そのマスは変わったとみなす。
const CELL_DIFF: u8 = 6;
/// 変わったマスがこの数以下なら、同じ画面とみなす（点滅するキャレットの 1 マスを許す）。
const SAME_MAX_CELLS: usize = 1;
/// 覚えておくターンの数。
const KEEP: usize = 12;

/// 1 ターンの画面の指紋。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Fingerprint {
    /// `GRID_W` x `GRID_H` の平均の輝度。いちばん上の行（メニューバーの時計）は比べない。
    grid: Vec<u8>,
    /// 要素の役割、名前、値の組を、並びによらずに混ぜた値。表がなければ `None`。
    table: Option<u64>,
}

impl Fingerprint {
    /// ログに書く短い値（格子と表の値を混ぜたもの）。
    pub(crate) fn digest(&self) -> String {
        let mut h = DefaultHasher::new();
        self.grid.hash(&mut h);
        self.table.hash(&mut h);
        format!("{:016x}", h.finish())
    }
}

/// `frame` と `table` の指紋。JPEG を読めなければ `None`。
pub(crate) fn fingerprint(frame: &Frame, table: Option<&ElementTable>) -> Option<Fingerprint> {
    let img = load_from_memory_with_format(&frame.jpeg, ImageFormat::Jpeg).ok()?;
    let small = image::DynamicImage::from(img.into_luma8()).resize_exact(
        GRID_W,
        GRID_H,
        FilterType::Triangle,
    );
    Some(Fingerprint {
        grid: small.into_luma8().into_raw(),
        table: table.map(table_hash),
    })
}

fn table_hash(table: &ElementTable) -> u64 {
    let mut rows: Vec<u64> = table
        .elements
        .iter()
        .map(|e| {
            let mut h = DefaultHasher::new();
            (&e.role, &e.name, &e.value).hash(&mut h);
            h.finish()
        })
        .collect();
    rows.sort_unstable();
    let mut h = DefaultHasher::new();
    rows.hash(&mut h);
    h.finish()
}

/// 2 つの指紋のあいだで変わったマスの数（いちばん上の行は数えない）。大きさが違えば `usize::MAX`。
pub(crate) fn changed_cells(a: &Fingerprint, b: &Fingerprint) -> usize {
    if a.grid.len() != b.grid.len() {
        return usize::MAX;
    }
    let skip = GRID_W as usize;
    a.grid
        .iter()
        .zip(&b.grid)
        .skip(skip)
        .filter(|(x, y)| x.abs_diff(**y) > CELL_DIFF)
        .count()
}

/// 同じ画面か。表がどちらにもあれば、表も同じでなければならない。
pub(crate) fn same_screen(a: &Fingerprint, b: &Fingerprint) -> bool {
    let tables_agree = match (a.table, b.table) {
        (Some(x), Some(y)) => x == y,
        _ => true,
    };
    tables_agree && changed_cells(a, b) <= SAME_MAX_CELLS
}

#[derive(Clone, Debug)]
struct Seen {
    turn: u32,
    fp: Fingerprint,
    /// そのターンを見た時点で、確定した行の通し番号。
    confirmed_at: u64,
}

/// 見つけたループ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Loop {
    /// 同じ画面だった、前のターン。
    pub since_turn: u32,
    /// そのターンから今までに確定した行の数。
    pub lines: u64,
    /// この実行で見つけたループの数（これを含む）。
    pub count: u32,
}

/// 実行ごとの、ターンの画面の記録。
#[derive(Clone, Debug, Default)]
pub(crate) struct Progress {
    seen: Vec<Seen>,
    loops: u32,
}

impl Progress {
    /// ターン `turn` の画面を記録し、ループなら返す。`confirmed_total` は、ここまでに
    /// 確定した行の通し番号（操作したかどうかを、前のターンとの差で見る）。
    /// `mutated_since` は、前のターンの記録から操作した行があったかを答える。
    pub(crate) fn observe(
        &mut self,
        turn: u32,
        fp: Fingerprint,
        confirmed_total: u64,
        mutated_since: impl Fn(u64) -> bool,
    ) -> (Option<Loop>, Vec<(u32, usize)>) {
        let distances: Vec<(u32, usize)> = self
            .seen
            .iter()
            .map(|s| (s.turn, changed_cells(&s.fp, &fp)))
            .collect();
        let hit = self
            .seen
            .iter()
            .filter(|s| s.turn < turn)
            .find(|s| same_screen(&s.fp, &fp) && mutated_since(s.confirmed_at))
            .map(|s| (s.turn, confirmed_total.saturating_sub(s.confirmed_at)));
        self.seen.push(Seen {
            turn,
            fp,
            confirmed_at: confirmed_total,
        });
        if self.seen.len() > KEEP {
            self.seen.remove(0);
        }
        let found = hit.map(|(since_turn, lines)| {
            self.loops += 1;
            Loop {
                since_turn,
                lines,
                count: self.loops,
            }
        });
        (found, distances)
    }

    /// この実行で見つけたループの数。
    #[cfg(test)]
    pub(crate) fn loops(&self) -> u32 {
        self.loops
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fp(fill: u8, table: Option<u64>) -> Fingerprint {
        Fingerprint {
            grid: vec![fill; (GRID_W * GRID_H) as usize],
            table,
        }
    }

    fn with_cells(mut f: Fingerprint, cells: &[usize], v: u8) -> Fingerprint {
        for &c in cells {
            f.grid[c] = v;
        }
        f
    }

    #[test]
    fn the_top_row_and_one_blinking_cell_do_not_make_a_new_screen() {
        let a = fp(100, Some(1));
        // いちばん上の行（時計）
        let clock = with_cells(a.clone(), &[60, 61, 62], 200);
        assert!(same_screen(&a, &clock));
        // キャレットの 1 マス
        let caret = with_cells(a.clone(), &[GRID_W as usize * 10 + 5], 200);
        assert!(same_screen(&a, &caret));
        // 見出しの文字が変われば、複数のマスが変わる
        let heading = with_cells(a.clone(), &[200, 201, 202], 160);
        assert!(!same_screen(&a, &heading));
        // 小さな輝度の揺れ（JPEG）は変化にしない
        assert!(same_screen(&a, &fp(104, Some(1))));
    }

    #[test]
    fn a_different_element_table_is_a_different_screen() {
        assert!(!same_screen(&fp(100, Some(1)), &fp(100, Some(2))));
        // 表のない側があれば、絵だけで比べる
        assert!(same_screen(&fp(100, Some(1)), &fp(100, None)));
    }

    #[test]
    fn returning_to_a_screen_two_turns_back_after_acting_is_a_loop() {
        let mut p = Progress::default();
        let a = fp(100, Some(1));
        let b = fp(30, Some(2));
        let acted = |_: u64| true;
        assert_eq!(p.observe(1, a.clone(), 0, acted).0, None);
        assert_eq!(p.observe(2, b.clone(), 2, acted).0, None);
        let (hit, distances) = p.observe(3, a.clone(), 4, acted);
        assert_eq!(
            hit,
            Some(Loop {
                since_turn: 1,
                lines: 4,
                count: 1
            })
        );
        assert_eq!(distances[0], (1, 0));
        // 次に戻ってきたときは 2 回目
        let (hit, _) = p.observe(5, b, 6, acted);
        assert_eq!(hit.map(|l| (l.since_turn, l.count)), Some((2, 2)));
        assert_eq!(p.loops(), 2);
    }

    #[test]
    fn acting_without_changing_the_screen_counts_from_the_previous_turn() {
        // 同じ URL を開き直し続けた実際の形：毎ターン操作しても画面が変わらない
        let mut p = Progress::default();
        let a = fp(100, Some(1));
        assert_eq!(p.observe(1, a.clone(), 0, |_| true).0, None);
        let (hit, _) = p.observe(2, a.clone(), 1, |_| true);
        assert_eq!(hit.map(|l| (l.since_turn, l.count)), Some((1, 1)));
        // 次のターンは、いちばん古い同じ画面（ターン 1）を指し、2 回目と数える
        let (hit, _) = p.observe(3, a, 2, |_| true);
        assert_eq!(hit.map(|l| (l.since_turn, l.count)), Some((1, 2)));
    }

    #[test]
    fn the_same_screen_without_acting_is_not_a_loop() {
        // 待っただけ、say だけのターン
        let mut p = Progress::default();
        let a = fp(100, Some(1));
        assert_eq!(p.observe(1, a.clone(), 0, |_| false).0, None);
        assert_eq!(p.observe(2, a.clone(), 1, |_| false).0, None);
        assert_eq!(p.observe(3, a, 1, |_| false).0, None);
    }

    #[test]
    fn only_the_last_turns_are_kept() {
        let mut p = Progress::default();
        for t in 1..=20 {
            p.observe(
                t,
                fp(u8::try_from(t * 10).unwrap_or(0), None),
                u64::from(t),
                |_| true,
            );
        }
        assert_eq!(p.seen.len(), KEEP);
        assert_eq!(p.seen[0].turn, 9);
    }
}
