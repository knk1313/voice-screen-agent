//! Speech-to-text backends.
//!
//! - [`HttpStt`]: OpenAI-style `audio/transcriptions` (OpenAI, Groq, any
//!   compatible server), uploading an in-memory WAV as multipart.
//! - [`CommandStt`]: runs a local program (for example a whisper binary) on a
//!   temporary WAV file and reads the transcript from its stdout.
//! - [`FakeStt`]: a fixed transcript, for tests and demos.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use reqwest::multipart::{Form, Part};
use vsa_types::{ModelError, Stt};

use crate::config::{KeySource, ModelConfig};
use crate::http::{MAX_JSON_BODY, check_status, map_error, read_capped};
use crate::redact::{error_text, truncate_chars};
use crate::wav::encode_wav;

/// Multipart transcription over HTTP.
#[derive(Debug)]
pub(crate) struct HttpStt {
    name: String,
    vendor: String,
    model: String,
    url: String,
    key_env: Option<String>,
    key_required: bool,
    keys: KeySource,
    client: reqwest::Client,
    timeout: Duration,
}

impl HttpStt {
    /// `vendor` is `openai`, `groq` or `openai-compatible`.
    pub(crate) fn new(vendor: &str, model: &str, cfg: &ModelConfig) -> Result<Self, ModelError> {
        let base = cfg.base_url(vendor).ok_or_else(|| {
            ModelError::Unsupported(format!(
                "{vendor} needs a base URL: use ModelConfig::with_base_url(\"{vendor}\", \"http://host:port/v1\")"
            ))
        })?;
        Ok(Self {
            name: format!("{vendor}:{model}"),
            vendor: vendor.to_owned(),
            model: model.to_owned(),
            url: format!("{}/audio/transcriptions", base.trim_end_matches('/')),
            key_env: cfg.key_env(vendor),
            key_required: vendor != "openai-compatible",
            keys: cfg.key_source(),
            client: cfg.client()?,
            timeout: cfg.timeout(),
        })
    }
}

#[async_trait]
impl Stt for HttpStt {
    fn name(&self) -> &str {
        &self.name
    }

    async fn transcribe(&self, pcm: &[i16], rate: u32) -> Result<String, ModelError> {
        if pcm.is_empty() {
            return Ok(String::new());
        }
        let key = self.key_env.as_deref().and_then(|env| self.keys.get(env));
        if key.is_none() && self.key_required {
            return Err(ModelError::MissingKey {
                vendor: self.vendor.clone(),
                env: self.key_env.clone().unwrap_or_default(),
            });
        }
        let secrets: Vec<&str> = key.as_deref().into_iter().collect();
        let file = Part::bytes(encode_wav(pcm, rate))
            .file_name("audio.wav")
            .mime_str("audio/wav")
            .map_err(|e| ModelError::Protocol(format!("bad audio part: {e}")))?;
        let form = Form::new()
            .text("model", self.model.clone())
            .text("response_format", "json")
            .part("file", file);
        let mut req = self.client.post(&self.url).multipart(form);
        if let Some(key) = &key {
            req = req.bearer_auth(key);
        }
        let ms = u64::try_from(self.timeout.as_millis()).unwrap_or(u64::MAX);
        let resp = tokio::time::timeout(self.timeout, req.send())
            .await
            .map_err(|_| ModelError::Timeout(ms))?
            .map_err(|e| map_error(&e, self.timeout, &secrets))?;
        let resp = check_status(&self.vendor, resp, self.timeout, &secrets).await?;
        let body = read_capped(resp, MAX_JSON_BODY, self.timeout)
            .await
            .map_err(|()| ModelError::Timeout(ms))?;
        let value: serde_json::Value = serde_json::from_slice(&body).map_err(|_| {
            ModelError::Protocol(format!("{} returned a non-JSON transcript", self.vendor))
        })?;
        Ok(value
            .get("text")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned())
    }
}

/// Split a command line into words. Understands single quotes, double quotes
/// and backslash escapes; there is no variable or glob expansion.
pub(crate) fn split_command(line: &str) -> Result<Vec<String>, ModelError> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => current.push(c),
                        None => return Err(unterminated()),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(e @ ('"' | '\\')) => current.push(e),
                            Some(other) => {
                                current.push('\\');
                                current.push(other);
                            }
                            None => return Err(unterminated()),
                        },
                        Some(c) => current.push(c),
                        None => return Err(unterminated()),
                    }
                }
            }
            '\\' => {
                in_word = true;
                match chars.next() {
                    Some(e) => current.push(e),
                    None => current.push('\\'),
                }
            }
            c => {
                in_word = true;
                current.push(c);
            }
        }
    }
    if in_word {
        words.push(current);
    }
    Ok(words)
}

fn unterminated() -> ModelError {
    ModelError::Unsupported("unterminated quote in command: spec".into())
}

/// Most stdout bytes kept from a transcription program (the transcript is cut
/// to 4000 characters anyway).
const MAX_STDOUT_BYTES: usize = 64 * 1024;
/// Most stderr bytes kept, for the failure message.
const MAX_STDERR_BYTES: usize = 8 * 1024;

/// Read a child's pipe to the end, keeping the first `cap` bytes and
/// discarding the rest.
async fn read_pipe<R: tokio::io::AsyncRead + Unpin>(pipe: Option<R>, cap: usize) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let Some(mut pipe) = pipe else {
        return Vec::new();
    };
    let mut kept = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match pipe.read(&mut buf).await {
            Ok(0) | Err(_) => return kept,
            Ok(n) => {
                let room = cap.saturating_sub(kept.len());
                kept.extend_from_slice(buf.get(..n.min(room)).unwrap_or_default());
            }
        }
    }
}

/// Runs a local program on a temporary WAV file.
///
/// The program gets the WAV path as its last argument and prints the
/// transcript on stdout. A non-zero exit is an error.
#[derive(Debug, Clone)]
pub(crate) struct CommandStt {
    name: String,
    program: String,
    args: Vec<String>,
    timeout: Duration,
}

impl CommandStt {
    /// `command_line` is the program and its arguments, e.g. `whisper-cli -m model.bin -nt -f`.
    pub(crate) fn new(command_line: &str, timeout: Duration) -> Result<Self, ModelError> {
        let mut words = split_command(command_line)?.into_iter();
        let program = words
            .next()
            .ok_or_else(|| ModelError::Unsupported("command: spec needs a program".into()))?;
        Ok(Self {
            name: format!("command:{}", command_line.trim()),
            program,
            args: words.collect(),
            timeout,
        })
    }
}

/// A temp file that is removed when dropped, including when the future that
/// owns it is cancelled.
struct TempWav(PathBuf);

impl Drop for TempWav {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

async fn write_temp_wav(wav: &[u8]) -> Result<TempWav, ModelError> {
    use tokio::io::AsyncWriteExt;
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or_default();
    let path = std::env::temp_dir().join(format!("vsa-stt-{}-{n}-{nanos}.wav", std::process::id()));
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(&path)
        .await
        .map_err(|e| ModelError::Protocol(format!("cannot create temp audio file: {e}")))?;
    let guard = TempWav(path);
    file.write_all(wav)
        .await
        .map_err(|e| ModelError::Protocol(format!("cannot write temp audio file: {e}")))?;
    file.flush()
        .await
        .map_err(|e| ModelError::Protocol(format!("cannot write temp audio file: {e}")))?;
    Ok(guard)
}

#[async_trait]
impl Stt for CommandStt {
    fn name(&self) -> &str {
        &self.name
    }

    async fn transcribe(&self, pcm: &[i16], rate: u32) -> Result<String, ModelError> {
        if pcm.is_empty() {
            return Ok(String::new());
        }
        let wav = write_temp_wav(&encode_wav(pcm, rate)).await?;
        let mut child = tokio::process::Command::new(&self.program)
            .args(&self.args)
            .arg(&wav.0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| ModelError::Protocol(format!("cannot run '{}': {e}", self.program)))?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        // Read both pipes while waiting, keeping only a bounded prefix, so a
        // chatty program neither fills memory nor blocks on a full pipe.
        let run = async {
            let (status, out, err) = futures_util::future::join3(
                child.wait(),
                read_pipe(stdout, MAX_STDOUT_BYTES),
                read_pipe(stderr, MAX_STDERR_BYTES),
            )
            .await;
            status.map(|s| (s, out, err))
        };
        let (status, stdout, stderr) = tokio::time::timeout(self.timeout, run)
            .await
            .map_err(|_| {
                ModelError::Timeout(u64::try_from(self.timeout.as_millis()).unwrap_or(u64::MAX))
            })?
            .map_err(|e| ModelError::Protocol(format!("cannot run '{}': {e}", self.program)))?;
        drop(wav);
        if !status.success() {
            let detail = error_text(&stderr, &[], 200);
            let code = status
                .code()
                .map_or_else(|| "a signal".to_owned(), |c| format!("status {c}"));
            return Err(ModelError::Protocol(format!(
                "'{}' failed with {code}: {detail}",
                self.program
            )));
        }
        let text = String::from_utf8_lossy(&stdout);
        Ok(truncate_chars(text.trim(), 4000))
    }
}

/// Returns a fixed transcript that grows with the audio length, like a real
/// recognizer producing partials: about three words per second, at least one
/// word, at most all of them. Empty audio gives an empty transcript.
#[derive(Debug, Clone)]
pub struct FakeStt {
    name: String,
    text: String,
    calls: Arc<AtomicUsize>,
}

impl FakeStt {
    pub fn new(text: &str) -> Self {
        Self {
            name: format!("fake:{text}"),
            text: text.to_owned(),
            calls: Arc::default(),
        }
    }

    /// How many times [`Stt::transcribe`] was called.
    pub fn call_count(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }
}

#[async_trait]
impl Stt for FakeStt {
    fn name(&self) -> &str {
        &self.name
    }

    async fn transcribe(&self, pcm: &[i16], rate: u32) -> Result<String, ModelError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if pcm.is_empty() || rate == 0 {
            return Ok(String::new());
        }
        let words: Vec<&str> = self.text.split_whitespace().collect();
        let seconds = pcm.len() as f64 / f64::from(rate);
        let wanted = ((seconds * 3.0) as usize).clamp(1, words.len().max(1));
        Ok(words.into_iter().take(wanted).collect::<Vec<_>>().join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_command_handles_quotes_and_escapes() {
        let w = |s: &str| split_command(s).unwrap();
        assert_eq!(w("whisper -m  model.bin"), ["whisper", "-m", "model.bin"]);
        assert_eq!(w(r#"run "a b" 'c d' e\ f"#), ["run", "a b", "c d", "e f"]);
        assert_eq!(w(r#"x "say \"hi\"""#), ["x", "say \"hi\""]);
        assert_eq!(w("x ''"), ["x", ""]);
        assert!(w("   ").is_empty());
        assert!(split_command("x 'open").is_err());
        assert!(split_command("x \"open").is_err());
    }

    #[test]
    fn command_spec_needs_a_program() {
        assert!(CommandStt::new("  ", Duration::from_secs(1)).is_err());
        let c = CommandStt::new("whisper -nt", Duration::from_secs(1)).unwrap();
        assert_eq!(c.name(), "command:whisper -nt");
    }

    #[tokio::test]
    async fn fake_stt_grows_with_audio() {
        let stt = FakeStt::new("one two three four five six");
        let rate = 16_000u32;
        let secs = |s: f64| vec![0i16; (f64::from(rate) * s) as usize];
        assert_eq!(stt.transcribe(&secs(0.1), rate).await.unwrap(), "one");
        assert_eq!(
            stt.transcribe(&secs(1.0), rate).await.unwrap(),
            "one two three"
        );
        assert_eq!(
            stt.transcribe(&secs(10.0), rate).await.unwrap(),
            "one two three four five six"
        );
        assert_eq!(stt.transcribe(&[], rate).await.unwrap(), "");
        assert_eq!(stt.call_count(), 4);
        assert_eq!(
            FakeStt::new("").transcribe(&secs(1.0), rate).await.unwrap(),
            ""
        );
    }
}
