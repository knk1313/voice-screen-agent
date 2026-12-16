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

/// How much the agent decides on its own once a live run has started.
///
/// `Auto` (the product default): no confirmation prompts and no per-command
/// risk calls; only the hard deny rules (dangerous shell text, input to the
/// app or terminal that hosts the agent, an unknown receiver) and the kill
/// switch stand between a command and the OS. `Ask`: every safety check of
/// the gate, with a prompt for risky commands. Library configs
/// (`BrainConfig`, `GateConfig`) default to `Ask`; front ends choose.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Autonomy {
    #[default]
    Auto,
    Ask,
}

impl Autonomy {
    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Ask => "ask",
        }
    }
}

impl fmt::Display for Autonomy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Autonomy {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "ask" => Ok(Self::Ask),
            other => Err(format!("unknown autonomy {other:?}: use auto or ask")),
        }
    }
}

/// What stops a running task from the keyboard (the input tap).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum StopKey {
    /// One Escape key-down stops (the menu bar app).
    Esc,
    /// Escape twice within one second stops (the CLI default).
    #[default]
    EscTwice,
}

impl StopKey {
    pub fn name(self) -> &'static str {
        match self {
            Self::Esc => "esc",
            Self::EscTwice => "esc-twice",
        }
    }
}

impl fmt::Display for StopKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for StopKey {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "esc" | "escape" => Ok(Self::Esc),
            "esc-twice" | "escape-twice" => Ok(Self::EscTwice),
            other => Err(format!("unknown stop key {other:?}: use esc or esc-twice")),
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

    #[test]
    fn autonomy_and_stop_key_names_round_trip() {
        assert_eq!(Autonomy::default(), Autonomy::Auto);
        for a in [Autonomy::Auto, Autonomy::Ask] {
            assert_eq!(a.to_string().parse::<Autonomy>(), Ok(a));
        }
        assert_eq!(" ASK ".parse::<Autonomy>(), Ok(Autonomy::Ask));
        assert!("yolo".parse::<Autonomy>().is_err());
        assert_eq!(StopKey::default(), StopKey::EscTwice);
        for k in [StopKey::Esc, StopKey::EscTwice] {
            assert_eq!(k.to_string().parse::<StopKey>(), Ok(k));
        }
        assert_eq!("esc_twice".parse::<StopKey>(), Ok(StopKey::EscTwice));
        assert!("space".parse::<StopKey>().is_err());
    }
}
