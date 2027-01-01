//! `vsa serve`: ローカルAPI(`vsa-server`)をプロセスとして動かす。
//!
//! 起動では、標準入力からAPIキーを読み(`--keys-stdin`)、127.0.0.1 で待ち受け、標準エラーに
//! 数行を出す(トークンもキーも出さない)。そのあと、SIGINT、SIGTERM、SIGHUP が来るか、
//! `--keys-stdin` で標準入力が閉じる(親のアプリがいなくなった)まで答える。どれでも、指示を止め、
//! 押したままの入力を離し、server.json を消し、終了コード0で終わる。ランタイムは最初の指示で
//! 起動する(`vsa_server::agent` を参照)。

use std::collections::HashMap;
use std::fmt;
use std::io::BufRead;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::oneshot;
use vsa_runtime::{KeyLookup, RuntimeOptions};
use vsa_server::{Server, ServerConfig, state};
use vsa_types::Mode;

use crate::args::{ServeArgs, parse_base_url, parse_key_env, validate_serve};
use crate::run::{EXIT_DONE, EXIT_ERROR};
use crate::term::{errln, shown};

/// 起動時に、標準入力のキーの行を待つ時間。
const KEYS_WAIT: Duration = Duration::from_secs(10);
/// 読むキーの行の最大の長さ。
const MAX_KEYS_LINE: u64 = 64 * 1024;

/// 環境変数の名前ごとのAPIキー。`Debug` は値を隠す。
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Keys(HashMap<String, String>);

impl fmt::Debug for Keys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names: Vec<&String> = self.0.keys().collect();
        names.sort();
        write!(f, "Keys({names:?}, values hidden)")
    }
}

fn env_name_ok(n: &str) -> bool {
    !n.is_empty()
        && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !n.starts_with(|c: char| c.is_ascii_digit())
}

impl Keys {
    /// 1行の JSON。環境変数の名前から文字列へのオブジェクト。エラーは行を引用しない(キーを含むため)。
    pub fn parse(line: &str) -> Result<Self, String> {
        let v: serde_json::Value = serde_json::from_str(line.trim())
            .map_err(|_| "the keys line on stdin is not JSON".to_owned())?;
        let obj = v
            .as_object()
            .ok_or_else(|| "the keys line on stdin must be a JSON object".to_owned())?;
        let mut keys = HashMap::new();
        for (name, value) in obj {
            if !env_name_ok(name) {
                return Err(format!(
                    "{} is not an environment variable name",
                    shown(name)
                ));
            }
            let value = value
                .as_str()
                .ok_or_else(|| format!("the value of {name} must be a string"))?;
            if !value.trim().is_empty() {
                keys.insert(name.clone(), value.trim().to_owned());
            }
        }
        Ok(Self(keys))
    }

    /// このキーを先に、なければプロセスの環境変数を使う。
    pub fn lookup(self) -> KeyLookup {
        Arc::new(move |name: &str| {
            self.0
                .get(name)
                .cloned()
                .or_else(|| std::env::var(name).ok())
        })
    }
}

/// キーの行を読み、そのあと標準入力が閉じるまで読み続ける。閉じたら `closed` を送る。
/// 専用のスレッドで動く(標準入力の読み取りは止まるため)。
fn watch_stdin(first: std::sync::mpsc::Sender<Option<String>>, closed: oneshot::Sender<()>) {
    let spawned = std::thread::Builder::new()
        .name("vsa-stdin".into())
        .spawn(move || {
            let stdin = std::io::stdin();
            let mut lock = stdin.lock();
            let mut line = String::new();
            let got = std::io::Read::take(&mut lock, MAX_KEYS_LINE)
                .read_line(&mut line)
                .ok()
                .filter(|n| *n > 0)
                .map(|_| line);
            let _ = first.send(got);
            let mut sink = Vec::new();
            loop {
                sink.clear();
                match lock.read_until(b'\n', &mut sink) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            let _ = closed.send(());
        });
    if spawned.is_err() {
        errln!("vsa: cannot watch stdin");
    }
}

/// `serve` が求めるランタイムの設定。
fn options(a: &ServeArgs, keys: Option<KeyLookup>) -> Result<RuntimeOptions, String> {
    let key_envs = a
        .key_env
        .iter()
        .map(|p| parse_key_env(p))
        .collect::<Result<Vec<_>, _>>()?;
    let base_urls = a
        .base_url
        .iter()
        .map(|p| parse_base_url(p))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(RuntimeOptions {
        provider: a.provider.clone(),
        decider: a.decider.clone(),
        stt: None,
        mode: a.mode,
        live: a.live,
        autonomy: a.autonomy,
        stop_key: a.stop_key,
        target_app: a.target_app.clone(),
        max_turns: a.max_turns,
        max_seconds: a.max_seconds,
        auto_pause: Duration::from_secs_f64(a.auto_pause),
        effort: a.effort.0,
        quick_turns: a.quick_turns,
        loop_check: a.loop_check,
        key_lookup: keys,
        key_envs,
        base_urls,
        log_dir: Some(crate::args::log_dir(a.log_dir.as_deref())),
        // サーバーが、ランタイムの起動のあとに、アプリに尋ねる confirmer を入れる。
        confirmer: None,
        host_app_pid: None,
        capture_hidden_pids: Vec::new(),
        coords: None,
        frames: a.frames.clone(),
        capture: a.capture.runtime(),
        fake_replies: a.fake_reply.clone(),
        allow_fake_live: a.allow_fake_live,
        microphone: false,
        notice: Some(Arc::new(|line: &str| errln!("vsa: {line}"))),
        invalidator: None,
        models: None,
    })
}

/// 何がOSに届くかを言う、起動時の1行。
pub fn live_line(live: bool, mode: Mode) -> &'static str {
    match (live, mode) {
        (_, Mode::Guide) => "ガイドモード: 指し示すだけで、操作はしない",
        (true, _) => "ライブ: 指示はマウスとキーボードを実際に動かす",
        (false, _) => "ドライラン: 入力は送らない(--live で実際に操作する)",
    }
}

/// SIGINT、SIGTERM、SIGHUP の受け手をいま入れる。フューチャーは最初に来たシグナルの名前を返す。
#[cfg(unix)]
fn signals() -> impl std::future::Future<Output = &'static str> + Send + 'static {
    use tokio::signal::unix::{Signal, SignalKind, signal};
    let mut int = signal(SignalKind::interrupt()).ok();
    let mut term = signal(SignalKind::terminate()).ok();
    let mut hup = signal(SignalKind::hangup()).ok();
    async fn recv(s: &mut Option<Signal>) {
        match s {
            Some(s) => {
                s.recv().await;
            }
            None => std::future::pending::<()>().await,
        }
    }
    async move {
        tokio::select! {
            () = recv(&mut int) => "SIGINT",
            () = recv(&mut term) => "SIGTERM",
            () = recv(&mut hup) => "SIGHUP",
        }
    }
}

#[cfg(not(unix))]
fn signals() -> impl std::future::Future<Output = &'static str> + Send + 'static {
    async {
        match tokio::signal::ctrl_c().await {
            Ok(()) => "Ctrl-C",
            Err(_) => std::future::pending().await,
        }
    }
}

/// `vsa serve`。終了コードを返す。
pub async fn run(a: ServeArgs) -> u8 {
    if let Err(msg) = validate_serve(&a, cfg!(target_os = "macos")) {
        errln!("vsa: {msg}");
        return EXIT_ERROR;
    }
    // シグナルを先に用意し、早く来た SIGTERM でもそのまま落ちないようにする。
    let signals = signals();
    let (closed_tx, closed_rx) = oneshot::channel();
    let keys = if a.keys_stdin {
        let (first_tx, first_rx) = std::sync::mpsc::channel();
        watch_stdin(first_tx, closed_tx);
        let line = tokio::task::spawn_blocking(move || first_rx.recv_timeout(KEYS_WAIT))
            .await
            .ok()
            .and_then(Result::ok)
            .flatten();
        let Some(line) = line else {
            errln!("vsa: --keys-stdin: no keys line on stdin");
            return EXIT_ERROR;
        };
        match Keys::parse(&line) {
            Ok(k) => Some(k.lookup()),
            Err(msg) => {
                errln!("vsa: --keys-stdin: {msg}");
                return EXIT_ERROR;
            }
        }
    } else {
        drop(closed_tx);
        None
    };
    let runtime = match options(&a, keys) {
        Ok(o) => o,
        Err(msg) => {
            errln!("vsa: {msg}");
            return EXIT_ERROR;
        }
    };
    let Some(dir) = state::state_dir(a.state_dir.as_deref()) else {
        errln!("vsa: 状態のフォルダーがわからない(HOME がない)。--state-dir で指定する");
        return EXIT_ERROR;
    };
    let mut cfg = ServerConfig::new(dir, runtime);
    cfg.port = a.port;
    cfg.rotate_token = a.rotate_token;
    cfg.protect_pids = a.protect_pid.clone();
    let server = match Server::bind(cfg).await {
        Ok(s) => s,
        Err(e) => {
            errln!("vsa: {e}");
            return EXIT_ERROR;
        }
    };
    errln!(
        "vsa serve: http://127.0.0.1:{} で待ち受けている",
        server.port()
    );
    errln!(
        "トークン: {} にある(値は表示しない)",
        server.token_path().display()
    );
    errln!("{}", live_line(a.live, a.mode));
    errln!(
        "モデル: {}(判定: {})",
        shown(a.provider.trim()),
        a.decider
            .as_deref()
            .map_or_else(|| "既定".to_owned(), |d| shown(d.trim()))
    );
    let stop = server.shutdown_handle();
    let mut serving = tokio::spawn(server.run());
    let parent_gone = async {
        if a.keys_stdin {
            let _ = closed_rx.await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        r = &mut serving => {
            if r.is_err() {
                errln!("vsa: the server stopped unexpectedly");
                return EXIT_ERROR;
            }
            return EXIT_DONE;
        }
        s = signals => {
            errln!("vsa serve: {s} を受け取った。止めて終了する");
        }
        () = parent_gone => {
            errln!("vsa serve: 標準入力が閉じた。止めて終了する");
        }
    }
    stop.trigger();
    match serving.await {
        Ok(()) => EXIT_DONE,
        Err(_) => EXIT_ERROR,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_parse_from_one_json_object_and_hide_their_values() {
        let k =
            Keys::parse(r#"{"ANTHROPIC_API_KEY":"sk-secret","OPENAI_API_KEY":" "}"#).expect("keys");
        let shown = format!("{k:?}");
        assert!(shown.contains("ANTHROPIC_API_KEY"), "{shown}");
        assert!(!shown.contains("sk-secret"), "{shown}");
        let lookup = k.lookup();
        assert_eq!(lookup("ANTHROPIC_API_KEY").as_deref(), Some("sk-secret"));
        // 空の値はキーではない。環境変数に任せる。
        assert_eq!(
            lookup("OPENAI_API_KEY"),
            std::env::var("OPENAI_API_KEY").ok()
        );
        assert_eq!(Keys::parse("{}").expect("empty"), Keys::default());
    }

    #[test]
    fn bad_keys_lines_are_refused_without_quoting_them() {
        for bad in [
            "sk-secret",
            "[\"sk-secret\"]",
            r#"{"ANTHROPIC_API_KEY":1}"#,
            r#"{"1BAD":"sk-secret"}"#,
            r#"{"A B":"sk-secret"}"#,
        ] {
            let e = Keys::parse(bad).expect_err(bad);
            assert!(!e.contains("sk-secret"), "{e}");
        }
    }

    #[test]
    fn the_start_up_line_says_what_reaches_the_os() {
        assert!(live_line(true, Mode::Drive).starts_with("ライブ"));
        assert!(live_line(false, Mode::Background).starts_with("ドライラン"));
        assert!(live_line(true, Mode::Guide).starts_with("ガイド"));
    }
}
