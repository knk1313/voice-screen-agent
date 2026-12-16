//! スクリーンショットのフィルタが、ScreenCaptureKit が列挙するものから判断して、
//! 自分たちのウィンドウ(オーバーレイ)と、守るプロセス(`--protect-pid`。メニューバーのアプリ)の
//! ウィンドウをどう画像から除外するか。プラットフォーム非依存。
//!
//! 以前のフィルタは、所有者として自分たちの pid が列挙されている `SCWindow` を除外して
//! いた。ScreenCaptureKit が、ウィンドウサーバーが表示しているよりも少ない数の
//! 自分たちのウィンドウを列挙すると(現れた直後でまだ列挙されていないウィンドウ、
//! `sharingType = none` で一覧から外れたウィンドウ、所有アプリケーションが nil の
//! ウィンドウ)、残りは画像に写ったままになり、しかもそのフィルタは完全なものとして
//! キャッシュされていた。

/// grab を拒否するまでの失敗回数(共有タイプが `none` のウィンドウまでキャプチャする
/// システムの場合)。
pub const MAX_UNSURE_BUILDS: u32 = 3;

/// 作るフィルタ。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExclusionForm {
    /// 自分たちのウィンドウを1つずつ除外する。そのすべてが列挙されている。
    Windows,
    /// 自分たちのアプリ全体を除外する(`excludingApplications:`)。アプリは列挙されて
    /// いるが、一部のウィンドウは列挙されていない。
    Application,
    /// どちらも、表示しているすべてのウィンドウをカバーしない。ウィンドウ単位の形で
    /// 作り、キャッシュせず、その試行を数える。
    Unsure,
}

/// 画像から除くプロセス1つ(自分自身か、守るプロセス)について、ウィンドウサーバーと
/// ScreenCaptureKit が見ているもの。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OwnerWindows {
    /// ウィンドウサーバーによる、画面上のウィンドウの数。
    pub shown: usize,
    /// そのうち ScreenCaptureKit がこのプロセスのものとして列挙している数。
    pub listed: usize,
    /// ScreenCaptureKit が、アプリの一覧にこのプロセスを挙げている。
    pub app_listed: bool,
}

/// 除くプロセスがいくつかあるとき(自分自身と、`--protect-pid` のメニューバーのアプリなど)の形。
/// どのプロセスもウィンドウがすべて列挙されていればウィンドウごとに除く。そうでなければ、
/// ウィンドウを表示しているどのプロセスもアプリとして列挙されているときだけアプリごと除く
/// (アプリ単位の filter は、ほかのアプリのウィンドウを個別に除けない)。どちらでもなければ
/// 不確実とする。
pub fn exclusion_form_for(owners: &[OwnerWindows]) -> ExclusionForm {
    if owners.iter().all(|o| o.listed >= o.shown) {
        ExclusionForm::Windows
    } else if owners.iter().all(|o| o.shown == 0 || o.app_listed) {
        ExclusionForm::Application
    } else {
        ExclusionForm::Unsure
    }
}

/// 画像から除くプロセスの pid。自分自身(`own`、除くときだけ)を先に置き、重複と負の値を除く。
pub fn excluded_pids(own: Option<i32>, others: &[i32]) -> Vec<i32> {
    let mut out: Vec<i32> = own.into_iter().filter(|p| *p > 0).collect();
    for p in others {
        if *p > 0 && !out.contains(p) {
            out.push(*p);
        }
    }
    out
}

/// 自分たちのウィンドウをカバーできなかったフィルタを、連続で数える。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UnsureCount(u32);

impl UnsureCount {
    /// 作成を1回記録する。grab を拒否すべきときは true を返す。直近の
    /// [`MAX_UNSURE_BUILDS`] 回の作成がすべて不確実で、かつシステムが
    /// `sharingType = none` のウィンドウもキャプチャする(macOS 15.4 以降)ため、
    /// 自分たちのウィンドウが画像に写ってしまう場合。15.4 より前は、そうしたウィンドウは
    /// そもそもキャプチャされないので、grab はそのまま進む。
    pub fn record(&mut self, form: ExclusionForm, captures_unshared_windows: bool) -> bool {
        if form == ExclusionForm::Unsure {
            self.0 = self.0.saturating_add(1);
        } else {
            self.0 = 0;
        }
        self.0 >= MAX_UNSURE_BUILDS && captures_unshared_windows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 除くプロセスが自分だけのときの形。
    /// `own_windows`: ウィンドウサーバーによる、自分たちの画面上のウィンドウ。
    /// `listed_mine`: そのうち ScreenCaptureKit が自分たちのものとして列挙している数。
    /// `app_listed`: ScreenCaptureKit が、アプリの一覧に自分たちのプロセスを挙げている。
    fn exclusion_form(own_windows: usize, listed_mine: usize, app_listed: bool) -> ExclusionForm {
        exclusion_form_for(&[owner(own_windows, listed_mine, app_listed)])
    }

    #[test]
    fn every_window_listed_uses_the_window_form() {
        assert_eq!(exclusion_form(0, 0, false), ExclusionForm::Windows);
        assert_eq!(exclusion_form(2, 2, false), ExclusionForm::Windows);
        assert_eq!(exclusion_form(2, 3, true), ExclusionForm::Windows);
    }

    #[test]
    fn missing_windows_fall_back_to_the_app_then_to_unsure() {
        assert_eq!(exclusion_form(2, 1, true), ExclusionForm::Application);
        assert_eq!(exclusion_form(2, 0, true), ExclusionForm::Application);
        assert_eq!(exclusion_form(2, 1, false), ExclusionForm::Unsure);
    }

    fn owner(shown: usize, listed: usize, app_listed: bool) -> OwnerWindows {
        OwnerWindows {
            shown,
            listed,
            app_listed,
        }
    }

    #[test]
    fn protected_apps_are_excluded_with_our_own_windows() {
        // 自分(ウィンドウなし)と、すべて列挙されたメニューバーのアプリ。
        assert_eq!(
            exclusion_form_for(&[owner(0, 0, false), owner(3, 3, true)]),
            ExclusionForm::Windows
        );
        // メニューバーのアプリの一部が列挙されない(共有しない設定のウィンドウ)。アプリごと除く。
        assert_eq!(
            exclusion_form_for(&[owner(0, 0, false), owner(3, 1, true)]),
            ExclusionForm::Application
        );
        // ウィンドウのある自分がアプリとして列挙されないと、アプリ単位では自分を除けない。
        assert_eq!(
            exclusion_form_for(&[owner(1, 1, false), owner(3, 1, true)]),
            ExclusionForm::Unsure
        );
        // 守るプロセスがアプリとしても列挙されない。
        assert_eq!(
            exclusion_form_for(&[owner(0, 0, false), owner(2, 0, false)]),
            ExclusionForm::Unsure
        );
        // 守るプロセスにウィンドウがなければ、何も変わらない。
        assert_eq!(
            exclusion_form_for(&[owner(2, 1, true), owner(0, 0, false)]),
            ExclusionForm::Application
        );
        assert_eq!(exclusion_form_for(&[]), ExclusionForm::Windows);
    }

    #[test]
    fn excluded_pids_put_ours_first_without_duplicates() {
        assert_eq!(excluded_pids(Some(10), &[20, 10, 20, 30]), vec![10, 20, 30]);
        assert_eq!(excluded_pids(None, &[20, 0, -1]), vec![20]);
        assert_eq!(excluded_pids(Some(-1), &[]), Vec::<i32>::new());
    }

    #[test]
    fn three_unsure_builds_refuse_only_where_hidden_windows_are_captured() {
        let mut c = UnsureCount::default();
        assert!(!c.record(ExclusionForm::Unsure, true));
        assert!(!c.record(ExclusionForm::Unsure, true));
        assert!(c.record(ExclusionForm::Unsure, true));
        assert!(c.record(ExclusionForm::Unsure, true));
        // 完全なフィルタは、カウントをリセットする。
        assert!(!c.record(ExclusionForm::Application, true));
        assert!(!c.record(ExclusionForm::Unsure, true));
        let mut old = UnsureCount::default();
        for _ in 0..5 {
            assert!(!old.record(ExclusionForm::Unsure, false));
        }
    }
}
