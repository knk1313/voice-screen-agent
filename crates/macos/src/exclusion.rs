//! How the screenshot filter keeps our own windows (the overlay) out of a
//! picture, decided from what ScreenCaptureKit lists. Platform-free.
//!
//! Review round 2, M3: the filter excluded the `SCWindow`s that list our
//! pid as owner. When ScreenCaptureKit lists fewer of our windows than the
//! window server shows (a window not listed yet right after it appeared,
//! windows with `sharingType = none` left out of the list, a nil owning
//! application), the rest stayed in the picture, and the filter was cached
//! as if it were complete.

/// Failed attempts before a grab is refused (on systems that capture
/// windows whose sharing type is `none`).
pub const MAX_UNSURE_BUILDS: u32 = 3;

/// The filter to build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExclusionForm {
    /// Exclude our windows one by one: every one of them is listed.
    Windows,
    /// Exclude our whole app (`excludingApplications:`): it is listed,
    /// some of its windows are not.
    Application,
    /// Neither covers every window we show: build the window form, do not
    /// cache it, and count the attempt.
    Unsure,
}

/// `own_windows`: our on-screen windows according to the window server;
/// `listed_mine`: how many of them ScreenCaptureKit lists as ours;
/// `app_listed`: ScreenCaptureKit lists our process among its apps.
pub fn exclusion_form(own_windows: usize, listed_mine: usize, app_listed: bool) -> ExclusionForm {
    if listed_mine >= own_windows {
        ExclusionForm::Windows
    } else if app_listed {
        ExclusionForm::Application
    } else {
        ExclusionForm::Unsure
    }
}

/// Counts filters that could not cover our windows, in a row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UnsureCount(u32);

impl UnsureCount {
    /// Record one build. Returns true when the grab should be refused: the
    /// last [`MAX_UNSURE_BUILDS`] builds were all unsure and the system
    /// captures windows marked `sharingType = none` (macOS 15.4 and
    /// later), so our windows would be in the picture. Before 15.4 those
    /// windows are not captured anyway, and the grab goes ahead.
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

    #[test]
    fn r2_m3_every_window_listed_uses_the_window_form() {
        assert_eq!(exclusion_form(0, 0, false), ExclusionForm::Windows);
        assert_eq!(exclusion_form(2, 2, false), ExclusionForm::Windows);
        assert_eq!(exclusion_form(2, 3, true), ExclusionForm::Windows);
    }

    #[test]
    fn r2_m3_missing_windows_fall_back_to_the_app_then_to_unsure() {
        assert_eq!(exclusion_form(2, 1, true), ExclusionForm::Application);
        assert_eq!(exclusion_form(2, 0, true), ExclusionForm::Application);
        assert_eq!(exclusion_form(2, 1, false), ExclusionForm::Unsure);
    }

    #[test]
    fn r2_m3_three_unsure_builds_refuse_only_where_hidden_windows_are_captured() {
        let mut c = UnsureCount::default();
        assert!(!c.record(ExclusionForm::Unsure, true));
        assert!(!c.record(ExclusionForm::Unsure, true));
        assert!(c.record(ExclusionForm::Unsure, true));
        assert!(c.record(ExclusionForm::Unsure, true));
        // A complete filter resets the count.
        assert!(!c.record(ExclusionForm::Application, true));
        assert!(!c.record(ExclusionForm::Unsure, true));
        let mut old = UnsureCount::default();
        for _ in 0..5 {
            assert!(!old.record(ExclusionForm::Unsure, false));
        }
    }
}
