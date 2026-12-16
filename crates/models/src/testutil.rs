//! オフラインのテスト用の小さな HTTP/1.1 サーバー。用意したレスポンスを順に返し、
//! 受け取ったリクエストを記録する。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

/// サーバーから見た1つのリクエスト。ヘッダ名は小文字。
#[derive(Debug, Clone)]
pub struct Captured {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Captured {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

/// レスポンスボディを書き出す1ステップ。
#[derive(Clone)]
pub enum Piece {
    /// このバイト列を今すぐ送る(chunked のときは HTTP チャンク1つ)。
    Data(Vec<u8>),
    /// テストが `notify_one` を呼ぶまで待つ。
    Wait(Arc<Notify>),
}

impl Piece {
    pub fn text(s: &str) -> Self {
        Piece::Data(s.as_bytes().to_vec())
    }
}

#[derive(Clone)]
pub struct Canned {
    pub status: u16,
    pub content_type: &'static str,
    pub pieces: Vec<Piece>,
    pub chunked: bool,
    /// `location` ヘッダ(リダイレクト用)。
    pub location: Option<String>,
    /// レスポンスのあとも接続を開けたままにし、同じ接続の次のリクエストも受ける。
    pub keep_alive: bool,
}

impl Canned {
    /// `content-length` 付きのレスポンス。
    pub fn full(status: u16, content_type: &'static str, body: &str) -> Self {
        Self {
            status,
            content_type,
            pieces: vec![Piece::text(body)],
            chunked: false,
            location: None,
            keep_alive: false,
        }
    }

    pub fn json(status: u16, body: &str) -> Self {
        Self::full(status, "application/json", body)
    }

    /// chunked の `text/event-stream` レスポンス。1つの要素が HTTP チャンク1つになる。
    pub fn sse(pieces: Vec<Piece>) -> Self {
        Self {
            status: 200,
            content_type: "text/event-stream",
            pieces,
            chunked: true,
            location: None,
            keep_alive: false,
        }
    }

    /// `to` への、ボディのないリダイレクトのレスポンス。
    pub fn redirect(status: u16, to: &str) -> Self {
        Self {
            location: Some(to.to_owned()),
            ..Self::full(status, "text/plain", "")
        }
    }
}

pub struct TestServer {
    pub base: String,
    pub requests: Arc<Mutex<Vec<Captured>>>,
    /// 受け付けた TCP 接続の数。
    pub connections: Arc<AtomicUsize>,
}

impl TestServer {
    /// `responses` を、リクエスト1つにつき1つ、順に返す。最後のものは繰り返す。
    pub async fn start(responses: Vec<Canned>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let connections = Arc::new(AtomicUsize::new(0));
        let served = Arc::new(AtomicUsize::new(0));
        let seen = requests.clone();
        let count = connections.clone();
        let responses = Arc::new(responses);
        tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    return;
                };
                count.fetch_add(1, Ordering::SeqCst);
                let (seen, served, responses) = (seen.clone(), served.clone(), responses.clone());
                tokio::spawn(async move {
                    let _ = serve(socket, responses, served, seen).await;
                });
            }
        });
        Self {
            base,
            requests,
            connections,
        }
    }

    pub fn captured(&self) -> Vec<Captured> {
        self.requests.lock().unwrap().clone()
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

async fn read_request(socket: &mut TcpStream) -> std::io::Result<Captured> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(i) = find(&buf, b"\r\n\r\n") {
            break i;
        }
        let n = socket.read(&mut tmp).await?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split(' ');
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts.next().unwrap_or_default().to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let mut body = buf[header_end + 4..].to_vec();
    let get = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    };
    if let Some(len) = get("content-length").and_then(|v| v.parse::<usize>().ok()) {
        while body.len() < len {
            let n = socket.read(&mut tmp).await?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
        body.truncate(len);
    } else if get("transfer-encoding").is_some_and(|v| v.contains("chunked")) {
        let mut decoded = Vec::new();
        let mut raw = body;
        loop {
            let Some(i) = find(&raw, b"\r\n") else {
                let n = socket.read(&mut tmp).await?;
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&tmp[..n]);
                continue;
            };
            let size =
                usize::from_str_radix(String::from_utf8_lossy(&raw[..i]).trim(), 16).unwrap_or(0);
            if size == 0 {
                break;
            }
            while raw.len() < i + 2 + size + 2 {
                let n = socket.read(&mut tmp).await?;
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&tmp[..n]);
            }
            decoded.extend_from_slice(&raw[i + 2..i + 2 + size]);
            raw.drain(..i + 2 + size + 2);
        }
        body = decoded;
    }
    Ok(Captured {
        method,
        path,
        headers,
        body,
    })
}

async fn serve(
    mut socket: TcpStream,
    responses: Arc<Vec<Canned>>,
    served: Arc<AtomicUsize>,
    seen: Arc<Mutex<Vec<Captured>>>,
) -> std::io::Result<()> {
    loop {
        let request = read_request(&mut socket).await?;
        let head_only = request.method == "HEAD";
        seen.lock().unwrap().push(request);
        let index = served.fetch_add(1, Ordering::SeqCst);
        let canned = responses
            .get(index.min(responses.len() - 1))
            .cloned()
            .unwrap();
        let keep = canned.keep_alive;
        respond(&mut socket, canned, head_only).await?;
        if !keep {
            return socket.shutdown().await;
        }
    }
}

async fn respond(socket: &mut TcpStream, canned: Canned, head_only: bool) -> std::io::Result<()> {
    let reason = match canned.status {
        200 => "OK",
        401 => "Unauthorized",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        302 => "Found",
        _ => "Status",
    };
    let mut head = format!(
        "HTTP/1.1 {} {reason}\r\ncontent-type: {}\r\nconnection: {}\r\n",
        canned.status,
        canned.content_type,
        if canned.keep_alive {
            "keep-alive"
        } else {
            "close"
        }
    );
    if let Some(to) = &canned.location {
        head.push_str(&format!("location: {to}\r\n"));
    }
    if canned.chunked && !head_only {
        head.push_str("transfer-encoding: chunked\r\n\r\n");
        socket.write_all(head.as_bytes()).await?;
        for piece in &canned.pieces {
            match piece {
                Piece::Data(bytes) => {
                    socket
                        .write_all(format!("{:x}\r\n", bytes.len()).as_bytes())
                        .await?;
                    socket.write_all(bytes).await?;
                    socket.write_all(b"\r\n").await?;
                    socket.flush().await?;
                }
                Piece::Wait(n) => n.notified().await,
            }
        }
        socket.write_all(b"0\r\n\r\n").await?;
    } else {
        let mut body = Vec::new();
        for piece in &canned.pieces {
            if let Piece::Data(b) = piece {
                body.extend_from_slice(b);
            }
        }
        head.push_str(&format!("content-length: {}\r\n\r\n", body.len()));
        socket.write_all(head.as_bytes()).await?;
        if !head_only {
            socket.write_all(&body).await?;
        }
    }
    socket.flush().await
}
