//! `/usr/bin/say` による音声合成。テキストは stdin で渡し(引数にしないので、
//! オプションと読まれることはない)、新しい発話または [`SpeechPresenter::stop`] が
//! 前の発話を打ち切る。

use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

use vsa_types::present::{AgentState, Presenter};

use vsa_types::text::is_hidden_or_control;

const SAY_BIN: &str = "/usr/bin/say";
/// `say` に渡す発話の最大長。stdin への書き込みがパイプのバッファより十分小さく
/// 収まり、`say()` がブロックしないようにする意味もある。
const MAX_SAY_CHARS: usize = 1000;

/// `say` に渡すべき形のテキスト。表示可能な1行で、長さを制限する。制御文字と不可視の
/// 書式文字(エスケープシーケンス、bidi override)は空白にする。テキストはモデルから来る
/// ので、画面に誘導されうるため。
pub fn speakable(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| if is_hidden_or_control(c) { ' ' } else { c })
        .take(MAX_SAY_CHARS)
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `say` の引数。声と速さは任意で、テキストは stdin から渡す。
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

/// `say` の返答を読み上げる [`Presenter`]。それ以外の呼び出しは何もしないが、
/// `clear()` と `Listening` に入ったときは、現在の発話を止める(ユーザーが Esc を
/// 押した、または話し始めた)。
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

    /// 特定の `say -v` の声や、1分あたりの語数での速さを使う。
    pub fn with_voice(voice: Option<String>, rate_wpm: Option<u32>) -> Self {
        Self {
            voice,
            rate_wpm,
            current: Mutex::new(None),
        }
    }

    /// 今すぐ読み上げを止める。
    pub fn stop(&self) {
        let mut slot = self.current.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut child) = slot.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// 発話がまだ再生中の間は true。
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
            // stdin を drop すると閉じられ、それが `say` にテキストの終わりを伝える。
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
    fn escape_sequences_and_bidi_never_reach_say() {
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
        // Linux には /usr/bin/say がない。Mac では実際に読み上げる。
        if !std::path::Path::new(SAY_BIN).exists() {
            let s = SpeechPresenter::new();
            s.say("hello");
            assert!(!s.is_speaking());
            s.clear();
        }
    }
}
