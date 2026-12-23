//! vsa-server: docs/API.md のローカルAPIを `vsa-runtime` の上に作る。
//!
//! [`Server::bind`] は状態のフォルダーとトークンを用意し、ほかのサーバーが動いていれば
//! 始めず、`127.0.0.1:<port>` で待ち受け(ループバックのみ。ほかのアドレスにする手段はない)、
//! `server.json` を書く。[`Server::run`] は [`Shutdown`] が来るまで答え、そのあと指示を止め、
//! 押したままの入力を離し、ランタイムを閉じ、`server.json` を消す。
//!
//! 規則はそれぞれテスト付きの素の関数にしてある。[`guards`](5つの決まり)、[`token`] と
//! [`state`](ファイル)、[`tasks`](指示の記録)、[`agent`](ランタイム、`if_busy`、`ready`)、
//! [`events`](SSE)。[`http`] はそれらを hyper につなぐだけ。

pub mod agent;
#[cfg(test)]
mod busy_tests;
pub mod confirm;
pub mod errors;
pub mod events;
pub mod guards;
pub mod http;
pub mod rules;
pub mod state;
pub mod tasks;
pub mod token;

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, watch};
use vsa_runtime::RuntimeOptions;

use crate::agent::Agent;
use crate::events::EventHub;
use crate::guards::BadTokens;
use crate::http::Ctx;
use crate::state::{ServerFile, ServerInfo};
use crate::token::Token;

/// `/v1/health` の版。
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// 既定のポート。
pub const DEFAULT_PORT: u16 = 47821;

/// サーバーの設定。
#[derive(Clone)]
pub struct ServerConfig {
    /// 0 なら空いているポート(テスト用)。
    pub port: u16,
    /// `api-token` と `server.json` を置くフォルダー。
    pub state_dir: PathBuf,
    /// 起動時にトークンを作り直す。
    pub rotate_token: bool,
    /// どの指示も動かすセッション(最初の指示で起動する)。
    pub runtime: RuntimeOptions,
    /// エージェントが入力を送ってはいけないプロセス(メニューバーのアプリ)。
    /// このプロセス自身はいつも加わる。
    pub protect_pids: Vec<i32>,
    /// SSEのハートビートの間隔(15秒)。
    pub heartbeat: Duration,
    /// 同時に受ける接続の数(32)。
    pub max_connections: usize,
    /// `GET /v1/events` を同時に購読できる数(8)。
    pub max_subscribers: usize,
    /// リクエストのヘッダーを読み終えるまでの時間(10秒)。
    pub header_timeout: Duration,
    /// 1回のリクエストの時間。`wait: true` と `/v1/events` は除く(30秒)。
    pub request_timeout: Duration,
    /// 終了時に、実行中の指示が終わるのを待つ時間(3秒)。
    pub stop_wait: Duration,
    /// 次の指示が来て前の指示に区切りフラグを立ててから、今の停止に切り替えるまでの時間(2.0秒)。
    pub wrap_up_grace: Duration,
}

impl ServerConfig {
    pub fn new(state_dir: PathBuf, runtime: RuntimeOptions) -> Self {
        Self {
            port: DEFAULT_PORT,
            state_dir,
            rotate_token: false,
            runtime,
            protect_pids: Vec::new(),
            heartbeat: Duration::from_secs(15),
            max_connections: 32,
            max_subscribers: 8,
            header_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(30),
            stop_wait: Duration::from_secs(3),
            wrap_up_grace: agent::WRAP_UP_GRACE,
        }
    }
}

/// サーバーが始まらなかった理由。文は人に見せる日本語。
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("ポート {port} では、すでに vsa serve が動いている(プロセスID {pid})")]
    AlreadyRunning { port: u16, pid: u32 },
    #[error("ポート {0} はほかのプログラムが使っている。--port で別のポートを選ぶ")]
    PortInUse(u16),
    #[error("{what}: {source}")]
    Io { what: String, source: io::Error },
}

fn io_err(what: impl Into<String>) -> impl FnOnce(io::Error) -> ServerError {
    let what = what.into();
    move |source| ServerError::Io { what, source }
}

/// [`Server::run`] を終わらせる(自由に複製でき、どのスレッドからでも使える)。
#[derive(Clone)]
pub struct Shutdown(Arc<watch::Sender<bool>>);

impl Shutdown {
    pub fn trigger(&self) {
        self.0.send_replace(true);
    }

    pub fn is_triggered(&self) -> bool {
        *self.0.borrow()
    }
}

/// 待ち受けを始めたサーバー。
pub struct Server {
    cfg: ServerConfig,
    listener: TcpListener,
    port: u16,
    token: Token,
    file: ServerFile,
    agent: Arc<Agent>,
    shutdown: Arc<watch::Sender<bool>>,
}

impl Server {
    /// ファイルを用意して待ち受ける。クレートの説明を参照。
    pub async fn bind(cfg: ServerConfig) -> Result<Self, ServerError> {
        let dir = cfg.state_dir.clone();
        state::ensure_dir(&dir).map_err(io_err(format!(
            "状態のフォルダー {} を作れない",
            dir.display()
        )))?;
        let other = running_server(&dir).await;
        if let Some(info) = &other {
            return Err(ServerError::AlreadyRunning {
                port: info.port,
                pid: info.pid,
            });
        }
        let token = if cfg.rotate_token {
            token::rotate(&dir)
        } else {
            token::load_or_create(&dir)
        }
        .map_err(io_err("トークンを用意できない"))?;
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, cfg.port));
        let listener = match TcpListener::bind(addr).await {
            Ok(l) => l,
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                return Err(ServerError::PortInUse(cfg.port));
            }
            Err(e) => {
                return Err(io_err(format!("ポート {} で待ち受けられない", cfg.port))(
                    e,
                ));
            }
        };
        let port = listener
            .local_addr()
            .map_err(io_err("待ち受けのアドレスを読めない"))?
            .port();
        let info = ServerInfo {
            port,
            pid: std::process::id(),
            started_at: state::now_rfc3339(),
        };
        let file = ServerFile::write(&dir, &info).map_err(io_err("server.json を書けない"))?;
        let hub = Arc::new(EventHub::new(cfg.max_subscribers));
        let agent = Arc::new(
            Agent::new(cfg.runtime.clone(), cfg.protect_pids.clone(), hub)
                .with_grace(cfg.wrap_up_grace)
                .with_rules_dir(dir),
        );
        let (tx, _) = watch::channel(false);
        Ok(Self {
            cfg,
            listener,
            port,
            token,
            file,
            agent,
            shutdown: Arc::new(tx),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn token_path(&self) -> PathBuf {
        self.cfg.state_dir.join(token::TOKEN_FILE)
    }

    pub fn server_file_path(&self) -> PathBuf {
        self.file.path()
    }

    /// [`Server::run`] を終わらせるハンドル。
    pub fn shutdown_handle(&self) -> Shutdown {
        Shutdown(Arc::clone(&self.shutdown))
    }

    /// 終了のハンドルが来るまで答える。そのあと指示を止め、入力を離し、ランタイムを閉じ、
    /// `server.json` を消す。
    pub async fn run(self) {
        let Self {
            cfg,
            listener,
            port,
            token,
            file,
            agent,
            shutdown,
        } = self;
        let ctx = Arc::new(Ctx {
            port,
            token,
            agent: Arc::clone(&agent),
            bad_tokens: Mutex::new(BadTokens::default()),
            heartbeat: cfg.heartbeat,
            request_timeout: cfg.request_timeout,
            shutdown: shutdown.subscribe(),
        });
        let slots = Arc::new(Semaphore::new(cfg.max_connections.max(1)));
        let mut down = shutdown.subscribe();
        loop {
            let permit = tokio::select! {
                () = until_down(&mut down) => break,
                p = Arc::clone(&slots).acquire_owned() => match p {
                    Ok(p) => p,
                    Err(_) => break,
                },
            };
            let (stream, peer) = tokio::select! {
                () = until_down(&mut down) => break,
                a = listener.accept() => match a {
                    Ok(a) => a,
                    // accept の失敗(開けるファイルが多すぎるなど)で空回りしないよう、少し待つ。
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                },
            };
            let ctx = Arc::clone(&ctx);
            let mut conn_down = shutdown.subscribe();
            let header_timeout = cfg.header_timeout;
            tokio::spawn(async move {
                let _permit = permit;
                let service = service_fn(move |req| http::handle(Arc::clone(&ctx), peer, req));
                let mut builder = http1::Builder::new();
                builder
                    .timer(TokioTimer::new())
                    .header_read_timeout(header_timeout)
                    .max_buf_size(64 * 1024);
                let conn = builder.serve_connection(TokioIo::new(stream), service);
                let mut conn = std::pin::pin!(conn);
                tokio::select! {
                    _ = conn.as_mut() => {}
                    () = until_down(&mut conn_down) => {
                        conn.as_mut().graceful_shutdown();
                        let _ = tokio::time::timeout(Duration::from_secs(2), conn.as_mut()).await;
                    }
                }
            });
        }
        drop(listener);
        shutdown.send_replace(true);
        agent.shutdown(cfg.stop_wait).await;
        // 開いている接続に、最後の応答を返し終える時間をあげる。
        let all = u32::try_from(cfg.max_connections.max(1)).unwrap_or(u32::MAX);
        let _ = tokio::time::timeout(Duration::from_secs(3), slots.acquire_many(all)).await;
        file.remove();
    }
}

/// `rx` がサーバーの終わりを告げる(または送り手が消える)まで待つ。
pub(crate) async fn until_down(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|d| *d).await;
}

/// `dir` の `server.json` が指すサーバーが、サーバーとして答えるならその情報。
async fn running_server(dir: &Path) -> Option<ServerInfo> {
    let info = state::read_server_file(dir)?;
    probe_health(info.port).await.then_some(info)
}

/// 起動時の確認のリクエスト。トークンは付けない(強制終了のあと、そのポートを別の
/// プログラムが使っていることがある。指摘4)。
fn health_request(port: u16) -> String {
    format!("GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")
}

/// 確認の応答が vsa のサーバーのものか。トークンのない呼び出しには `401` と
/// `"code":"unauthorized"` を返す。
fn is_vsa_answer(text: &str) -> bool {
    text.starts_with("HTTP/1.1 401") && text.contains("\"code\":\"unauthorized\"")
}

/// 起動時の確認の上限。トークンのない確認にも、失敗が続いた接続元への遅れ
/// ([`BadTokens::DELAY`])が付くので、それより長くする。
const PROBE_LIMIT: Duration = Duration::from_secs(2);
const _: () = assert!(PROBE_LIMIT.as_millis() > BadTokens::DELAY.as_millis());

/// `port` で vsa のサーバーが `GET /v1/health` に答えれば true。
async fn probe_health(port: u16) -> bool {
    let attempt = async {
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.ok()?;
        s.write_all(health_request(port).as_bytes()).await.ok()?;
        let mut buf = Vec::new();
        let _ = s.take(4096).read_to_end(&mut buf).await;
        Some(is_vsa_answer(&String::from_utf8_lossy(&buf)))
    };
    tokio::time::timeout(PROBE_LIMIT, attempt)
        .await
        .ok()
        .flatten()
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_start_probe_sends_no_token_and_knows_a_vsa_401() {
        let req = health_request(47821);
        assert!(!req.to_ascii_lowercase().contains("authorization"), "{req}");
        assert!(req.starts_with("GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1:47821\r\n"));
        let vsa = "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\n\r\n\
                   {\"error\":{\"code\":\"unauthorized\",\"message\":\"x\"}}";
        assert!(is_vsa_answer(vsa));
        assert!(!is_vsa_answer("HTTP/1.1 401 Unauthorized\r\n\r\nno"));
        assert!(!is_vsa_answer("HTTP/1.1 200 OK\r\n\r\n{\"ok\":true}"));
    }
}
