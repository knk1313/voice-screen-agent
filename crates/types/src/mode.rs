//! Input modes.

use std::fmt;
use std::str::FromStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Mode {
    /// Plan every event, post nothing. The default everywhere.
    #[default]
    DryRun,
    /// Act inside one target app through accessibility, else events to that
    /// process only. The real pointer never moves.
    Background,
    /// The real mouse and keyboard.
    Drive,
    /// Explain, point and draw. Never acts.
    Guide,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Self::DryRun => "dry-run",
            Self::Background => "background",
            Self::Drive => "drive",
            Self::Guide => "guide",
        }
    }

    /// True when commands can reach the OS.
    pub fn acts(self) -> bool {
        matches!(self, Self::Background | Self::Drive)
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Mode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "dry-run" | "dryrun" | "dry_run" => Ok(Self::DryRun),
            "background" => Ok(Self::Background),
            "drive" => Ok(Self::Drive),
            "guide" => Ok(Self::Guide),
            other => Err(format!(
                "unknown mode {other:?}: use dry-run, background, drive or guide"
            )),
        }
    }
}
