//! The app's settings: what they may hold, how the Settings window's text
//! becomes [`Settings`], and how they are stored as user-defaults strings.
//!
//! The API key is not a setting: it lives in the Keychain under the account
//! [`key_account`] names, never in the defaults.

use std::fmt;
use std::str::FromStr;

use vsa_models::ModelConfig;

/// How the agent treats risky commands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Autonomy {
    /// Acts without asking (hard deny rules and the stop key still apply).
    #[default]
    Auto,
    /// Asks before risky commands (an alert in the app).
    Ask,
}

impl Autonomy {
    pub const ALL: [Autonomy; 2] = [Autonomy::Auto, Autonomy::Ask];

    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Ask => "ask",
        }
    }

    /// The Settings window's menu title.
    pub fn title(self) -> &'static str {
        match self {
            Self::Auto => "Auto: act without asking",
            Self::Ask => "Ask before risky steps",
        }
    }

    /// Position in [`Autonomy::ALL`] (the popup's item index).
    pub fn index(self) -> usize {
        match self {
            Self::Auto => 0,
            Self::Ask => 1,
        }
    }

    pub fn from_index(i: isize) -> Option<Self> {
        usize::try_from(i)
            .ok()
            .and_then(|i| Self::ALL.get(i).copied())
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

pub const DEFAULT_MAX_TURNS: u32 = 30;
pub const DEFAULT_MAX_SECONDS: f64 = 300.0;
pub const MIN_TURNS: u32 = 1;
pub const MAX_TURNS: u32 = 200;
pub const MIN_SECONDS: f64 = 10.0;
pub const MAX_SECONDS: f64 = 3600.0;
/// Longest model spec accepted.
pub const MAX_SPEC_CHARS: usize = 200;

/// User-defaults keys. Values are stored as strings.
pub mod keys {
    pub const MODEL: &str = "model";
    pub const AUTONOMY: &str = "autonomy";
    pub const MAX_TURNS: &str = "maxTurns";
    pub const MAX_SECONDS: &str = "maxSeconds";
}

/// The non-secret settings.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Planner spec, `vendor:model`.
    pub model: String,
    pub autonomy: Autonomy,
    pub max_turns: u32,
    pub max_seconds: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            model: vsa_models::DEFAULT_PROVIDER.to_owned(),
            autonomy: Autonomy::Auto,
            max_turns: DEFAULT_MAX_TURNS,
            max_seconds: DEFAULT_MAX_SECONDS,
        }
    }
}

/// What the Settings window holds, as typed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SettingsForm {
    pub model: String,
    pub autonomy_index: isize,
    pub max_turns: String,
    pub max_seconds: String,
}

impl SettingsForm {
    pub fn from_settings(s: &Settings) -> Self {
        Self {
            model: s.model.clone(),
            autonomy_index: isize::try_from(s.autonomy.index()).unwrap_or(0),
            max_turns: s.max_turns.to_string(),
            max_seconds: format_seconds(s.max_seconds),
        }
    }
}

/// Seconds without a needless `.0`.
pub fn format_seconds(s: f64) -> String {
    if s.fract() == 0.0 && s.abs() < 1e12 {
        format!("{s:.0}")
    } else {
        s.to_string()
    }
}

/// A model spec the app can run: one line, a known vendor with a model,
/// not a test double. The message says what is wrong in plain words.
pub fn validate_model(spec: &str) -> Result<String, String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err("Enter a model, for example anthropic:claude-haiku-5-5.".into());
    }
    if spec.chars().count() > MAX_SPEC_CHARS || spec.chars().any(char::is_control) {
        return Err("The model must be one short line, like anthropic:claude-haiku-5-5.".into());
    }
    if vsa_models::is_fake_spec(spec) {
        return Err("Test models (fake:) cannot drive the computer.".into());
    }
    match vsa_models::provider(spec, &ModelConfig::default()) {
        Ok(_) => Ok(spec.to_owned()),
        Err(e) => Err(format!(
            "Unknown model: {}",
            crate::text::one_line(&e.to_string(), 160)
        )),
    }
}

fn parse_turns(text: &str) -> Result<u32, String> {
    match text.trim().parse::<u32>() {
        Ok(n) if (MIN_TURNS..=MAX_TURNS).contains(&n) => Ok(n),
        _ => Err(format!(
            "Max turns must be a whole number from {MIN_TURNS} to {MAX_TURNS}."
        )),
    }
}

fn parse_seconds(text: &str) -> Result<f64, String> {
    match text.trim().parse::<f64>() {
        Ok(s) if s.is_finite() && (MIN_SECONDS..=MAX_SECONDS).contains(&s) => Ok(s),
        _ => Err(format!(
            "Max seconds must be a number from {} to {}.",
            format_seconds(MIN_SECONDS),
            format_seconds(MAX_SECONDS)
        )),
    }
}

/// Turn the form into settings, or every problem in it (in form order).
pub fn validate(form: &SettingsForm) -> Result<Settings, Vec<String>> {
    let model = validate_model(&form.model);
    let autonomy = Autonomy::from_index(form.autonomy_index)
        .ok_or_else(|| "Choose how autonomous the agent is.".to_owned());
    let turns = parse_turns(&form.max_turns);
    let seconds = parse_seconds(&form.max_seconds);
    match (model, autonomy, turns, seconds) {
        (Ok(model), Ok(autonomy), Ok(max_turns), Ok(max_seconds)) => Ok(Settings {
            model,
            autonomy,
            max_turns,
            max_seconds,
        }),
        (m, a, t, s) => Err([m.err(), a.err(), t.err(), s.err()]
            .into_iter()
            .flatten()
            .collect()),
    }
}

impl Settings {
    /// `(key, value)` pairs for the user defaults.
    pub fn to_defaults(&self) -> Vec<(&'static str, String)> {
        vec![
            (keys::MODEL, self.model.clone()),
            (keys::AUTONOMY, self.autonomy.name().to_owned()),
            (keys::MAX_TURNS, self.max_turns.to_string()),
            (keys::MAX_SECONDS, format_seconds(self.max_seconds)),
        ]
    }

    /// Settings from stored strings. A missing or invalid value (an old
    /// version, a hand edit) falls back to that field's default, so a bad
    /// value never stops the app from starting.
    pub fn from_defaults(get: impl Fn(&str) -> Option<String>) -> Self {
        let d = Settings::default();
        let model = get(keys::MODEL)
            .and_then(|m| validate_model(&m).ok())
            .unwrap_or(d.model);
        let autonomy = get(keys::AUTONOMY)
            .and_then(|a| a.parse().ok())
            .unwrap_or(d.autonomy);
        let max_turns = get(keys::MAX_TURNS)
            .and_then(|t| parse_turns(&t).ok())
            .unwrap_or(d.max_turns);
        let max_seconds = get(keys::MAX_SECONDS)
            .and_then(|s| parse_seconds(&s).ok())
            .unwrap_or(d.max_seconds);
        Self {
            model,
            autonomy,
            max_turns,
            max_seconds,
        }
    }
}

/// The Keychain account (an environment-variable name such as
/// `ANTHROPIC_API_KEY`) whose secret `model` needs, or `None` when the model
/// needs no key (a local server).
pub fn key_account(model: &str) -> Option<String> {
    vsa_models::required_key_env(model, &ModelConfig::default())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn form(model: &str, autonomy: isize, turns: &str, seconds: &str) -> SettingsForm {
        SettingsForm {
            model: model.into(),
            autonomy_index: autonomy,
            max_turns: turns.into(),
            max_seconds: seconds.into(),
        }
    }

    #[test]
    fn defaults_are_haiku_auto_30_turns_300_seconds() {
        let s = Settings::default();
        assert_eq!(s.model, "anthropic:claude-haiku-5-5");
        assert_eq!(s.autonomy, Autonomy::Auto);
        assert_eq!((s.max_turns, s.max_seconds), (30, 300.0));
    }

    #[test]
    fn a_good_form_validates() {
        let s = validate(&form(" anthropic:claude-haiku-5-5 ", 1, "12", "90.5"));
        assert_eq!(
            s,
            Ok(Settings {
                model: "anthropic:claude-haiku-5-5".into(),
                autonomy: Autonomy::Ask,
                max_turns: 12,
                max_seconds: 90.5,
            })
        );
    }

    #[test]
    fn every_problem_is_reported_in_form_order() {
        let errs = validate(&form("", 5, "0", "abc")).err().unwrap_or_default();
        assert_eq!(errs.len(), 4, "{errs:?}");
        assert!(errs[0].contains("Enter a model"));
        assert!(errs[1].contains("autonomous"));
        assert!(errs[2].contains("Max turns"));
        assert!(errs[3].contains("Max seconds"));
    }

    #[test]
    fn limits_are_checked_at_both_ends() {
        for (turns, ok) in [
            ("1", true),
            ("200", true),
            ("201", false),
            ("-1", false),
            ("2.5", false),
        ] {
            assert_eq!(
                validate(&form("anthropic:x", 0, turns, "60")).is_ok(),
                ok,
                "{turns}"
            );
        }
        for (secs, ok) in [
            ("10", true),
            ("3600", true),
            ("9.9", false),
            ("3601", false),
            ("NaN", false),
            ("inf", false),
        ] {
            assert_eq!(
                validate(&form("anthropic:x", 0, "5", secs)).is_ok(),
                ok,
                "{secs}"
            );
        }
    }

    #[test]
    fn bad_model_specs_are_refused_in_plain_words() {
        assert!(validate_model("fake:scripted").is_err_and(|e| e.contains("Test models")));
        assert!(validate_model("structured:fake:x").is_err());
        assert!(
            validate_model("nosuchvendor:model").is_err_and(|e| e.starts_with("Unknown model"))
        );
        assert!(validate_model("anthropic:a\nb").is_err());
        assert!(validate_model(&format!("anthropic:{}", "x".repeat(300))).is_err());
        assert!(validate_model("ollama:llama3.2:3b").is_ok());
    }

    #[test]
    fn settings_round_trip_through_the_defaults() {
        let s = Settings {
            model: "openai:gpt-5-mini".into(),
            autonomy: Autonomy::Ask,
            max_turns: 7,
            max_seconds: 45.0,
        };
        let stored: HashMap<&str, String> = s.to_defaults().into_iter().collect();
        assert_eq!(
            stored.get(keys::MAX_SECONDS).map(String::as_str),
            Some("45")
        );
        let back = Settings::from_defaults(|k| stored.get(k).cloned());
        assert_eq!(back, s);
    }

    #[test]
    fn missing_or_bad_stored_values_fall_back_per_field() {
        assert_eq!(Settings::from_defaults(|_| None), Settings::default());
        let stored: HashMap<&str, &str> = [
            (keys::MODEL, "fake:x"),
            (keys::AUTONOMY, "ask"),
            (keys::MAX_TURNS, "9999"),
            (keys::MAX_SECONDS, "60"),
        ]
        .into_iter()
        .collect();
        let s = Settings::from_defaults(|k| stored.get(k).map(|v| (*v).to_owned()));
        assert_eq!(s.model, Settings::default().model);
        assert_eq!(s.autonomy, Autonomy::Ask);
        assert_eq!(s.max_turns, DEFAULT_MAX_TURNS);
        assert_eq!(s.max_seconds, 60.0);
    }

    #[test]
    fn the_form_shows_the_settings() {
        let f = SettingsForm::from_settings(&Settings::default());
        assert_eq!(f.max_turns, "30");
        assert_eq!(f.max_seconds, "300");
        assert_eq!(f.autonomy_index, 0);
        assert_eq!(validate(&f), Ok(Settings::default()));
    }

    #[test]
    fn autonomy_parses_and_prints() {
        for a in Autonomy::ALL {
            assert_eq!(a.to_string().parse::<Autonomy>(), Ok(a));
            assert_eq!(
                Autonomy::from_index(isize::try_from(a.index()).unwrap_or(-1)),
                Some(a)
            );
        }
        assert!("sometimes".parse::<Autonomy>().is_err());
        assert_eq!(Autonomy::from_index(-1), None);
    }

    #[test]
    fn the_keychain_account_is_the_key_variable_of_the_model() {
        assert_eq!(
            key_account("anthropic:claude-haiku-5-5").as_deref(),
            Some("ANTHROPIC_API_KEY")
        );
        assert_eq!(key_account("ollama:llama3.2").as_deref(), None);
        assert_eq!(
            key_account("structured:anthropic:x").as_deref(),
            Some("ANTHROPIC_API_KEY")
        );
    }
}
