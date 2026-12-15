//! Input modes.
//!
//! The mode says *how* the agent works on the computer. Whether anything
//! really reaches the OS is a separate `live` switch carried next to the mode
//! (brain config, executors, the gate's `can_ask`): a run that is not live
//! previews exactly what the same mode would do live.

use std::fmt;
use std::str::FromStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Mode {
    /// The real mouse and keyboard. The default.
    #[default]
    Drive,
    /// Act inside one target app through accessibility, else events to that
    /// process only. The real pointer never moves.
    Background,
    /// Explain, point and draw. Never acts, live or not.
    Guide,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Drive => "drive",
            Self::Background => "background",
            Self::Guide => "guide",
        }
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
            "drive" => Ok(Self::Drive),
            "background" => Ok(Self::Background),
            "guide" => Ok(Self::Guide),
            other => Err(format!(
                "unknown mode {other:?}: use drive, background or guide"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip_and_drive_is_the_default() {
        assert_eq!(Mode::default(), Mode::Drive);
        for m in [Mode::Drive, Mode::Background, Mode::Guide] {
            assert_eq!(m.name().parse::<Mode>(), Ok(m));
        }
        assert_eq!(" Guide ".parse::<Mode>(), Ok(Mode::Guide));
        assert!("dry-run".parse::<Mode>().is_err());
    }
}
