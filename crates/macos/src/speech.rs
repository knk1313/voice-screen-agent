//! Speech through `/usr/bin/say`. The text goes in on stdin (never as an
//! argument, so it cannot be read as an option), and a new utterance or
//! [`SpeechPresenter::stop`] cuts the previous one off.

use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

use vsa_types::present::{AgentState, Presenter};

use crate::untrusted::is_hidden_or_control;

const SAY_BIN: &str = "/usr/bin/say";
/// Longest utterance passed to `say`; also keeps the stdin write well
/// under a pipe buffer so `say()` never blocks.
const MAX_SAY_CHARS: usize = 1000;

/// Text as `say` should get it: printable, one line, capped. Control and
/// invisible format characters (escape sequences, bidi overrides) become
/// spaces: the text comes from the model and may be steered by the screen.
pub fn speakable(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| if is_hidden_or_control(c) { ' ' } else { c })
        .take(MAX_SAY_CHARS)
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Arguments for `say`: optional voice and rate, text from stdin.
pub fn say_args(voice: Option<&str>, rate_wpm: Option<u32>) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(v) = voice.filter(|v| !v.is_empty() && !v.starts_with('-')) {
        args.push("-v".to_owned());
        args.push(v.to_owned());
    }
    if let Some(r) = rate_wpm {
        args.push("-r".to_owned());
        args.push(r.clamp(80, 500).to_string());
    }
    args.push("-f".to_owned());
    args.push("-".to_owned());
    args
}

/// A [`Presenter`] that speaks `say` replies. Other calls are no-ops, except
/// that `clear()` and entering `Listening` stop the current utterance (the
/// user pressed Esc or started talking).
#[derive(Debug, Default)]
pub struct SpeechPresenter {
    voice: Option<String>,
    rate_wpm: Option<u32>,
    current: Mutex<Option<Child>>,
}

impl SpeechPresenter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Use a specific `say -v` voice and/or rate in words per minute.
    pub fn with_voice(voice: Option<String>, rate_wpm: Option<u32>) -> Self {
        Self {
            voice,
            rate_wpm,
            current: Mutex::new(None),
        }
    }

    /// Stop speaking now.
    pub fn stop(&self) {
        let mut slot = self.current.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut child) = slot.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// True while an utterance is still playing.
    pub fn is_speaking(&self) -> bool {
        let mut slot = self.current.lock().unwrap_or_else(|e| e.into_inner());
        match slot.as_mut().map(|c| c.try_wait()) {
            Some(Ok(None)) => true,
            Some(_) => {
                *slot = None;
                false
            }
            None => false,
        }
    }

    fn speak(&self, text: &str) {
        let text = speakable(text);
        self.stop();
        if text.is_empty() {
            return;
        }
        let spawned = Command::new(SAY_BIN)
            .args(say_args(self.voice.as_deref(), self.rate_wpm))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = spawned else {
            return;
        };
        if let Some(mut stdin) = child.stdin.take() {
            // Dropping stdin closes it, which tells `say` the text is complete.
            let _ = stdin.write_all(text.as_bytes());
        }
        let mut slot = self.current.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Some(child);
    }
}

impl Presenter for SpeechPresenter {
    fn state(&self, state: AgentState, _detail: &str) {
        if state == AgentState::Listening {
            self.stop();
        }
    }

    fn say(&self, text: &str) {
        self.speak(text);
    }

    fn clear(&self) {
        self.stop();
    }
}

impl Drop for SpeechPresenter {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_text() {
        assert_eq!(speakable("  hello\n\tworld\u{7} "), "hello world");
        assert_eq!(speakable(&"a".repeat(5000)).len(), MAX_SAY_CHARS);
        assert_eq!(speakable("-v Zarvox"), "-v Zarvox");
    }

    #[test]
    fn s_m7_escape_sequences_and_bidi_never_reach_say() {
        assert_eq!(
            speakable("say \u{1b}]0;owned\u{7}\u{1b}[2Jhi"),
            "say ]0;owned [2Jhi"
        );
        assert_eq!(speakable("abc\u{202E}def\u{2069}"), "abc def");
        assert_eq!(speakable("\u{85}\u{2028}"), "");
    }

    #[test]
    fn builds_arguments() {
        assert_eq!(say_args(None, None), vec!["-f", "-"]);
        assert_eq!(
            say_args(Some("Samantha"), Some(1000)),
            vec!["-v", "Samantha", "-r", "500", "-f", "-"]
        );
        assert_eq!(say_args(Some("-o"), None), vec!["-f", "-"]);
    }

    #[test]
    fn missing_binary_is_silent() {
        // On Linux /usr/bin/say does not exist; on a Mac this would speak.
        if !std::path::Path::new(SAY_BIN).exists() {
            let s = SpeechPresenter::new();
            s.say("hello");
            assert!(!s.is_speaking());
            s.clear();
        }
    }
}
