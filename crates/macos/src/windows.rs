//! 画面上のウィンドウ一覧(前面から背面の順。`CGWindowListCopyWindowInfo` が返す形)に
//! 対する、純粋な検索。

use vsa_types::frame::DisplayGeometry;
use vsa_types::geometry::GlobalPoint;

/// 画面上のウィンドウ1つ(グローバルポイント)。
#[derive(Clone, Debug, PartialEq)]
pub struct WinInfo {
    pub id: u32,
    pub pid: i32,
    pub layer: i64,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub owner: String,
    /// `kCGWindowAlpha`。画面上にあるが見えないウィンドウでは 0。
    pub alpha: f64,
}

impl WinInfo {
    /// 人に見えるウィンドウ。不透明度が多少あり、一辺が8ポイント以上。画面全体を覆う
    /// 透明なヘルパーウィンドウ(アノテーションや録画のツール、一部のメニューバーアプリ)は、
    /// layer 0 で alpha 0 になっている。
    pub fn is_visible(&self) -> bool {
        self.alpha > 0.0 && self.w >= 8.0 && self.h >= 8.0
    }

    pub fn contains(&self, p: GlobalPoint) -> bool {
        p.x >= self.x && p.x < self.x + self.w && p.y >= self.y && p.y < self.y + self.h
    }
}

/// 最前面の通常(layer 0)の可視ウィンドウで、所有者が `skip_pids`(自分たちのプロセス、
/// 自分たちを動かしているターミナル)に含まれないもの。小さいウィンドウと、完全に透明な
/// ウィンドウは飛ばす。
pub fn frontmost<'a>(windows: &'a [WinInfo], skip_pids: &[i32]) -> Option<&'a WinInfo> {
    windows
        .iter()
        .find(|w| w.layer == 0 && !skip_pids.contains(&w.pid) && w.is_visible())
}

/// `p` の下にある `pid` のウィンドウ。なければ、そのアプリの最前面の通常ウィンドウ。
/// プロセス宛てに post したイベントはウィンドウサーバーのヒットテストを通らないので、
/// マウスイベントを AppKit にルーティングさせるには、このウィンドウ番号が必要になる。
pub fn window_for(windows: &[WinInfo], pid: i32, p: GlobalPoint) -> Option<u32> {
    let mut fallback = None;
    for w in windows.iter().filter(|w| w.pid == pid && w.layer == 0) {
        if w.contains(p) {
            return Some(w.id);
        }
        if fallback.is_none() {
            fallback = Some(w.id);
        }
    }
    fallback
}

/// `pid` が所有する画面上のウィンドウの数。スクリーンショットの grabber は、自分たちの
/// 数が変わったとき(オーバーレイのウィンドウが作られたか閉じた)に content filter を
/// 作り直す。そのため、自分たちのウィンドウが画像に残り続けることはない。
pub fn window_count(windows: &[WinInfo], pid: i32) -> usize {
    windows.iter().filter(|w| w.pid == pid).count()
}

/// `p` を含むディスプレイ。なければ `None`。
pub fn display_at(displays: &[DisplayGeometry], p: GlobalPoint) -> Option<&DisplayGeometry> {
    displays.iter().find(|d| {
        p.x >= d.origin_x
            && p.x < d.origin_x + d.width_pt
            && p.y >= d.origin_y
            && p.y < d.origin_y + d.height_pt
    })
}

/// `w` がいちばん広く重なるディスプレイ。どれにも重ならなければ `None`。
fn display_of<'a>(displays: &'a [DisplayGeometry], w: &WinInfo) -> Option<&'a DisplayGeometry> {
    let overlap = |d: &DisplayGeometry| {
        let x = (w.x + w.w).min(d.origin_x + d.width_pt) - w.x.max(d.origin_x);
        let y = (w.y + w.h).min(d.origin_y + d.height_pt) - w.y.max(d.origin_y);
        x.max(0.0) * y.max(0.0)
    };
    displays
        .iter()
        .filter(|d| overlap(d) > 0.0)
        .max_by(|a, b| overlap(a).total_cmp(&overlap(b)))
}

/// 操作するウィンドウがあるディスプレイ。`pid` のアプリの、いちばん手前の通常ウィンドウで
/// 決める。そのアプリにウィンドウがなければ `None` で、ほかのアプリの画面は選ばない。`pid` が
/// 不明なら、`skip_pids` を除く最前面のウィンドウで決める。
pub fn working_display<'a>(
    windows: &[WinInfo],
    displays: &'a [DisplayGeometry],
    pid: Option<i32>,
    skip_pids: &[i32],
) -> Option<&'a DisplayGeometry> {
    let window = match pid {
        Some(p) => windows
            .iter()
            .find(|w| w.pid == p && w.layer == 0 && w.is_visible()),
        None => frontmost(windows, skip_pids),
    };
    display_of(displays, window?)
}

/// 飾りとして浮いているウィンドウの層（`kCGFloatingWindowLevel` の 3 の前後）。Spotlight、
/// メニュー、ステータス項目のポップオーバー、通知はもっと上の層にあり、エージェントが操作
/// することもあるので除かない。
const FLOATING_LAYERS: std::ops::RangeInclusive<i64> = 1..=5;
/// 除くのは、ディスプレイのこの割合までの大きさのもの。
const FLOATING_MAX_SHARE: f64 = 0.25;
/// 飾りより上の層のウィンドウ（Spotlight、ポップオーバー、通知）を、操作中の範囲に入れる条件。
/// メニューバーとその項目（時計など）は低すぎ、Dock や注釈のツールは画面全体を覆うので、
/// どちらも入れない。
const PANEL_MIN_HEIGHT: f64 = 40.0;
const PANEL_MAX_SHARE: f64 = 0.9;

/// グローバルポイントの矩形 `(x, y, w, h)`。
pub type Area = (f64, f64, f64, f64);

/// 操作中のアプリ `pid` のウィンドウ（と、上の層に出ている Spotlight などのパネル）と、その上に
/// 浮いている、ほかのアプリの小さな飾りのウィンドウ。
/// `skip_pids` のウィンドウは画像に写らないので、どちらにも入れない。`pid` の通常のウィンドウ
/// が `display` になければ `None`(どこを操作しているかわからない)。
pub fn working_area(
    windows: &[WinInfo],
    display: &DisplayGeometry,
    pid: i32,
    skip_pids: &[i32],
) -> Option<(Vec<Area>, Vec<Area>)> {
    let here =
        |w: &&WinInfo| w.is_visible() && display_of(std::slice::from_ref(display), w).is_some();
    let area = |w: &WinInfo| (w.x, w.y, w.w, w.h);
    let front = windows
        .iter()
        .filter(here)
        .find(|w| w.pid == pid && w.layer == 0)?;
    let screen = display.width_pt * display.height_pt;
    let panel = |w: &WinInfo| {
        w.layer > *FLOATING_LAYERS.end()
            && !skip_pids.contains(&w.pid)
            && w.h > PANEL_MIN_HEIGHT
            && w.w * w.h < screen * PANEL_MAX_SHARE
    };
    let app = windows
        .iter()
        .filter(here)
        .filter(|w| w.pid == pid || panel(w))
        .map(area)
        .collect();
    let max = screen * FLOATING_MAX_SHARE;
    let floating = windows
        .iter()
        .take_while(|w| w.id != front.id)
        .filter(here)
        .filter(|w| w.pid != pid && !skip_pids.contains(&w.pid))
        .filter(|w| FLOATING_LAYERS.contains(&w.layer) && w.w * w.h <= max)
        .map(area)
        .collect();
    Some((app, floating))
}

/// macOS の認証と Gatekeeper の画面を出すプロセスの名前と、その bundle identifier。
const AUTH_OWNERS: &[(&str, &str)] = &[
    ("SecurityAgent", "com.apple.SecurityAgent"),
    ("coreautha", "com.apple.LocalAuthentication.UIAgent"),
    ("CoreServicesUIAgent", "com.apple.coreservices.uiagent"),
];

/// 見えている認証の画面の `(pid, 名前, bundle identifier)`。最前面のアプリにならずに出る
/// ことがあるので、ウィンドウの一覧から探す。
pub fn auth_prompt(windows: &[WinInfo]) -> Option<(i32, &'static str, &'static str)> {
    windows.iter().filter(|w| w.is_visible()).find_map(|w| {
        AUTH_OWNERS
            .iter()
            .find(|(owner, _)| *owner == w.owner)
            .map(|(owner, bundle)| (w.pid, *owner, *bundle))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(id: u32, pid: i32, layer: i64, x: f64, y: f64, w: f64, h: f64) -> WinInfo {
        WinInfo {
            id,
            pid,
            layer,
            x,
            y,
            w,
            h,
            owner: format!("app{pid}"),
            alpha: 1.0,
        }
    }

    #[test]
    fn frontmost_skips_overlays_and_ourselves() {
        let list = vec![
            win(1, 10, 25, 0.0, 0.0, 1440.0, 900.0), // 自分たちのオーバーレイ(高い layer)
            win(2, 99, 0, 0.0, 0.0, 500.0, 500.0),   // 自分たちの通常ウィンドウ
            win(3, 42, 0, 0.0, 0.0, 4.0, 4.0),       // 小さなヘルパー
            win(4, 42, 0, 10.0, 10.0, 800.0, 600.0),
            win(5, 7, 0, 0.0, 0.0, 800.0, 600.0),
        ];
        assert_eq!(frontmost(&list, &[99]).map(|w| w.id), Some(4));
        assert_eq!(frontmost(&[], &[1]), None);
    }

    #[test]
    fn invisible_windows_are_never_frontmost() {
        let mut clear = win(1, 50, 0, 0.0, 0.0, 1440.0, 900.0);
        clear.alpha = 0.0;
        let list = vec![clear, win(2, 42, 0, 10.0, 10.0, 800.0, 600.0)];
        assert_eq!(frontmost(&list, &[]).map(|w| w.pid), Some(42));
    }

    #[test]
    fn frontmost_can_skip_the_host_terminal() {
        let list = vec![
            win(1, 300, 0, 0.0, 0.0, 800.0, 600.0), // vsa を動かしているターミナル
            win(2, 42, 0, 10.0, 10.0, 800.0, 600.0),
        ];
        assert_eq!(frontmost(&list, &[99]).map(|w| w.pid), Some(300));
        assert_eq!(frontmost(&list, &[99, 300]).map(|w| w.pid), Some(42));
        assert_eq!(frontmost(&list, &[300, 42]), None);
    }

    #[test]
    fn window_for_prefers_the_hit_then_front() {
        let list = vec![
            win(1, 42, 0, 0.0, 0.0, 100.0, 100.0),
            win(2, 42, 0, 200.0, 0.0, 100.0, 100.0),
            win(3, 42, 3, 200.0, 0.0, 100.0, 100.0),
            win(4, 7, 0, 0.0, 0.0, 1000.0, 1000.0),
        ];
        assert_eq!(
            window_for(&list, 42, GlobalPoint::new(250.0, 50.0)),
            Some(2)
        );
        assert_eq!(
            window_for(&list, 42, GlobalPoint::new(500.0, 500.0)),
            Some(1)
        );
        assert_eq!(window_for(&list, 8, GlobalPoint::new(5.0, 5.0)), None);
    }

    #[test]
    fn own_window_count_counts_every_layer() {
        let list = vec![
            win(1, 10, 25, 0.0, 0.0, 1440.0, 900.0),
            win(2, 10, 0, 0.0, 0.0, 4.0, 4.0),
            win(3, 7, 0, 0.0, 0.0, 800.0, 600.0),
        ];
        assert_eq!(window_count(&list, 10), 2);
        assert_eq!(window_count(&list, 99), 0);
    }

    #[test]
    fn display_lookup() {
        let d = |id, x| DisplayGeometry {
            display_id: id,
            origin_x: x,
            origin_y: 0.0,
            width_pt: 1440.0,
            height_pt: 900.0,
            scale: 2.0,
        };
        let ds = vec![d(1, 0.0), d(2, -1440.0)];
        assert_eq!(
            display_at(&ds, GlobalPoint::new(-1.0, 5.0)).map(|d| d.display_id),
            Some(2)
        );
        assert_eq!(
            display_at(&ds, GlobalPoint::new(1439.9, 899.0)).map(|d| d.display_id),
            Some(1)
        );
        assert_eq!(display_at(&ds, GlobalPoint::new(1440.0, 5.0)), None);
    }

    fn two_displays() -> Vec<DisplayGeometry> {
        let d = |display_id, origin_x, width_pt| DisplayGeometry {
            display_id,
            origin_x,
            origin_y: 0.0,
            width_pt,
            height_pt: 1000.0,
            scale: 2.0,
        };
        vec![d(1, 0.0, 1500.0), d(2, 1500.0, 1900.0)]
    }

    #[test]
    fn the_working_display_is_where_the_apps_front_window_is() {
        let displays = two_displays();
        let id = |windows: &[WinInfo], pid| {
            working_display(windows, &displays, pid, &[9]).map(|d| d.display_id)
        };
        let windows = [
            win(1, 9, 0, 0.0, 0.0, 400.0, 400.0),
            win(2, 5, 25, 0.0, 0.0, 400.0, 30.0),
            win(3, 5, 0, 1600.0, 100.0, 800.0, 600.0),
            win(4, 5, 0, 10.0, 10.0, 800.0, 600.0),
            win(5, 6, 0, 10.0, 10.0, 800.0, 600.0),
        ];
        assert_eq!(id(&windows, Some(5)), Some(2), "the front normal window");
        assert_eq!(id(&windows, Some(6)), Some(1));
        assert_eq!(id(&windows, Some(7)), None, "no window: not another app's");
        assert_eq!(id(&windows, None), Some(2));
        assert_eq!(id(&[], Some(5)), None);
    }

    #[test]
    fn a_window_across_two_displays_belongs_to_the_larger_part() {
        let displays = two_displays();
        for (x, want) in [(1000.0, 1), (1300.0, 2), (-5000.0, 0)] {
            let w = [win(1, 5, 0, x, 0.0, 800.0, 600.0)];
            let got = working_display(&w, &displays, Some(5), &[]).map_or(0, |d| d.display_id);
            assert_eq!(got, want, "x = {x}");
        }
    }

    #[test]
    fn the_working_area_is_the_app_minus_small_floating_windows() {
        let d = two_displays().remove(0);
        let windows = [
            win(1, 20, 20, 0.0, 0.0, 1500.0, 1000.0),
            win(8, 21, 24, 0.0, 0.0, 1500.0, 33.0),
            win(6, 40, 23, 400.0, 200.0, 600.0, 60.0),
            win(2, 30, 3, 15.0, 726.0, 120.0, 120.0),
            win(7, 9, 3, 50.0, 50.0, 100.0, 30.0),
            win(3, 5, 101, 300.0, 30.0, 200.0, 300.0),
            win(4, 5, 0, 0.0, 33.0, 1500.0, 900.0),
            win(5, 6, 0, 0.0, 0.0, 800.0, 600.0),
        ];
        let (app, floating) = working_area(&windows, &d, 5, &[9]).expect("a window");
        assert_eq!(
            app,
            [
                (400.0, 200.0, 600.0, 60.0),
                (300.0, 30.0, 200.0, 300.0),
                (0.0, 33.0, 1500.0, 900.0)
            ],
            "with Spotlight, without the menu bar and the Dock's overlay"
        );
        // 画像に写らない自分の窓は、どちらにも入れない
        assert_eq!(floating, [(15.0, 726.0, 120.0, 120.0)]);
        assert!(working_area(&windows, &d, 77, &[9]).is_none(), "no window");
        let other = two_displays().remove(1);
        assert!(working_area(&windows, &other, 5, &[9]).is_none());
    }

    #[test]
    fn a_visible_auth_window_is_found_wherever_it_is() {
        let mut windows = [
            win(1, 5, 0, 0.0, 0.0, 800.0, 600.0),
            win(2, 88, 8, 300.0, 200.0, 260.0, 300.0),
        ];
        assert_eq!(auth_prompt(&windows), None);
        windows[1].owner = "SecurityAgent".to_owned();
        let found = auth_prompt(&windows).map(|(pid, _, bundle)| (pid, bundle));
        assert_eq!(found, Some((88, "com.apple.SecurityAgent")));
        windows[1].alpha = 0.0;
        assert_eq!(auth_prompt(&windows), None);
    }
}
