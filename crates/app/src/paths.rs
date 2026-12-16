//! Where the app keeps run logs.

use std::path::{Path, PathBuf};

/// `~/Library/Logs/vsa`: the CLI's folder too, so `vsa replay` reads the
/// app's runs. `None` without a home folder.
pub fn log_dir(home: Option<&Path>) -> Option<PathBuf> {
    home.filter(|h| h.is_absolute())
        .map(|h| h.join("Library").join("Logs").join("vsa"))
}

/// The home folder from `HOME`.
pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_go_under_library_logs() {
        assert_eq!(
            log_dir(Some(Path::new("/Users/me"))),
            Some(PathBuf::from("/Users/me/Library/Logs/vsa"))
        );
        assert_eq!(log_dir(Some(Path::new("relative"))), None);
        assert_eq!(log_dir(None), None);
    }
}
