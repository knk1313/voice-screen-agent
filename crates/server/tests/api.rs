//! APIを端から端まで、プロセスの中で試す。空いているポートのサーバー、台本どおりのプランナー
//! (`fake:demo`、または止めるまで動く `fake:slow`)、再生する2枚の画面、そしてヘッダーを
//! テストの書いたとおりに送る生の HTTP/1.1 のクライアント。オフラインで動く。

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use vsa_runtime::RuntimeOptions;
use vsa_server::{Server, ServerConfig, ServerError, Shutdown};

const WAIT: Duration = Duration::from_secs(20);

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vsa-server-api-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn frames(dir: &Path) -> Vec<PathBuf> {
    let a = dir.join("a.png");
    let b = dir.join("b.png");
    image::RgbaImage::from_pixel(1280, 800, image::Rgba([240, 240, 240, 255]))
        .save(&a)
        .expect("a.png");
    image::RgbaImage::from_pixel(1280, 800, image::Rgba([20, 30, 90, 255]))
        .save(&b)
        .expect("b.png");
    vec![a, b]
}

struct Running {
    port: u16,
    token: String,
    state: PathBuf,
    stop: Shutdown,
    task: JoinHandle<()>,
    dir: PathBuf,
}

impl Running {
    async fn shut(self) -> PathBuf {
        self.stop.trigger();
        tokio::time::timeout(WAIT, self.task)
            .await
            .expect("server ends")
            .expect("join");
        self.dir
    }
}

fn config(dir: &Path, provider: &str) -> ServerConfig {
    let runtime = RuntimeOptions {
        provider: provider.to_owned(),
        frames: frames(dir),
        log_dir: Some(dir.join("runs")),
        max_turns: 200,
        ..RuntimeOptions::default()
    };
    let mut cfg = ServerConfig::new(dir.join("state"), runtime);
    cfg.port = 0;
    cfg
}

async fn start_with(dir: PathBuf, cfg: ServerConfig) -> Running {
    let server = Server::bind(cfg).await.expect("bind");
    let port = server.port();
    let token = std::fs::read_to_string(server.token_path()).expect("token");
    let state = dir.join("state");
    let stop = server.shutdown_handle();
    let task = tokio::spawn(server.run());
    Running {
        port,
        token,
        state,
        stop,
        task,
        dir,
    }
}

async fn start(name: &str, provider: &str) -> Running {
    let dir = temp_dir(name);
    let cfg = config(&dir, provider);
    start_with(dir, cfg).await
}

#[derive(Debug)]
struct Resp {
    status: u16,
    head: String,
    body: String,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("{e}: {}", self.body))
    }

    fn code(&self) -> String {
        self.json()["error"]["code"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }
}

/// このヘッダーの行そのままのリクエスト(`Connection: close` を足す)。
fn raw(method: &str, path: &str, headers: &[String], body: &str) -> String {
    let mut s = format!("{method} {path} HTTP/1.1\r\n");
    for h in headers {
        s.push_str(h);
        s.push_str("\r\n");
    }
    if !body.is_empty() {
        s.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    s.push_str("Connection: close\r\n\r\n");
    s.push_str(body);
    s
}

async fn send_raw(port: u16, request: String) -> Resp {
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let (mut rd, mut wr) = s.split();
    let write = async {
        // サーバーは全部を読む前に答えることがある(413)。
        let _ = wr.write_all(request.as_bytes()).await;
    };
    let mut buf = Vec::new();
    let read = rd.read_to_end(&mut buf);
    let ((), r) = tokio::time::timeout(WAIT, async { tokio::join!(write, read) })
        .await
        .expect("answer in time");
    let _ = r;
    let text = String::from_utf8_lossy(&buf).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    Resp {
        status,
        head: head.to_owned(),
        body: body.to_owned(),
    }
}

impl Running {
    fn host(&self) -> String {
        format!("Host: 127.0.0.1:{}", self.port)
    }

    fn auth(&self) -> String {
        format!("Authorization: Bearer {}", self.token)
    }

    async fn get(&self, path: &str) -> Resp {
        send_raw(self.port, raw("GET", path, &[self.host(), self.auth()], "")).await
    }

    async fn post(&self, path: &str, body: &str) -> Resp {
        let headers = [
            self.host(),
            self.auth(),
            "Content-Type: application/json".to_owned(),
        ];
        send_raw(self.port, raw("POST", path, &headers, body)).await
    }

    /// 指示が終わるまで問い合わせ続ける。
    async fn finished(&self, id: &str) -> Value {
        tokio::time::timeout(WAIT, async {
            loop {
                let v = self.get(&format!("/v1/tasks/{id}")).await.json();
                if v["state"] == "finished" {
                    return v;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .expect("task ends")
    }

    async fn status(&self) -> Value {
        self.get("/v1/status").await.json()
    }
}

fn no_cors(r: &Resp) {
    assert!(
        !r.head.to_ascii_lowercase().contains("access-control-"),
        "{}",
        r.head
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn health_and_status_of_an_idle_dry_run() {
    let s = start("health", "fake:demo").await;
    let h = s.get("/v1/health").await;
    assert_eq!(h.status, 200);
    assert_eq!(h.json()["ok"], true);
    assert_eq!(h.json()["version"], vsa_server::VERSION);
    assert!(
        h.head
            .to_ascii_lowercase()
            .contains("content-type: application/json")
    );
    no_cors(&h);
    let st = s.status().await;
    assert_eq!(st["state"], "idle");
    assert_eq!(st["task"], Value::Null);
    assert_eq!(st["last"], Value::Null);
    assert_eq!(st["model"], "fake:demo");
    assert_eq!(st["mode"], "drive");
    assert_eq!(st["live"], false);
    assert_eq!(st["autonomy"], "auto");
    assert_eq!(st["ready"], true);
    assert_eq!(st["problems"], serde_json::json!([]));
    let r = s.get("/v1/nothing").await;
    assert_eq!((r.status, r.code()), (404, "not_found".to_owned()));
    let r = s.post("/v1/health", "{}").await;
    assert_eq!(r.status, 404);
    let dir = s.shut().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_guards_refuse_in_order_without_cors_headers() {
    let s = start("guards", "fake:demo").await;
    let host = s.host();
    let auth = s.auth();
    let json_ct = "Content-Type: application/json".to_owned();
    let cases: Vec<(Vec<String>, &str, u16, &str)> = vec![
        // トークンなし、次に違うトークン。
        (vec![host.clone()], "GET", 401, "unauthorized"),
        (
            vec![host.clone(), "Authorization: Bearer nope".into()],
            "GET",
            401,
            "unauthorized",
        ),
        // 正しいトークンがあっても、よその Host が先に断られる。
        (
            vec!["Host: evil.example:80".into(), auth.clone()],
            "GET",
            403,
            "forbidden",
        ),
        (
            vec![
                format!("Host: 127.0.0.1:{}", s.port.wrapping_add(1)),
                auth.clone(),
            ],
            "GET",
            403,
            "forbidden",
        ),
        // ブラウザー。
        (
            vec![
                host.clone(),
                auth.clone(),
                "Origin: https://example.com".into(),
            ],
            "GET",
            403,
            "forbidden",
        ),
        (
            vec![
                host.clone(),
                auth.clone(),
                "Sec-Fetch-Site: cross-site".into(),
            ],
            "GET",
            403,
            "forbidden",
        ),
        // トークンのないブラウザーも、401 ではなく 403。
        (
            vec![host.clone(), "Origin: null".into()],
            "GET",
            403,
            "forbidden",
        ),
        (
            vec![host.clone(), auth.clone()],
            "OPTIONS",
            403,
            "forbidden",
        ),
    ];
    for (headers, method, status, code) in cases {
        let r = send_raw(s.port, raw(method, "/v1/health", &headers, "")).await;
        assert_eq!(r.status, status, "{method} {headers:?}: {}", r.body);
        assert_eq!(r.code(), code);
        no_cors(&r);
        assert!(!r.body.contains(&s.token), "the token is never echoed");
    }
    // `localhost` でもよい。
    let r = send_raw(
        s.port,
        raw(
            "GET",
            "/v1/health",
            &[format!("Host: LOCALHOST:{}", s.port), auth.clone()],
            "",
        ),
    )
    .await;
    assert_eq!(r.status, 200);

    // フォームは JSON ではない。
    let r = send_raw(
        s.port,
        raw(
            "POST",
            "/v1/tasks",
            &[
                host.clone(),
                auth.clone(),
                "Content-Type: application/x-www-form-urlencoded".into(),
            ],
            "text=hi",
        ),
    )
    .await;
    assert_eq!(
        (r.status, r.code()),
        (415, "unsupported_media_type".to_owned())
    );
    no_cors(&r);

    // 64KiBを超える長さの宣言と、読みながら上限を超えるチャンク形式の本文。
    let big = format!("{{\"text\":\"{}\"}}", "a".repeat(70 * 1024));
    let r = s.post("/v1/tasks", &big).await;
    assert_eq!((r.status, r.code()), (413, "too_large".to_owned()));
    let mut chunked = format!(
        "POST /v1/tasks HTTP/1.1\r\n{host}\r\n{auth}\r\n{json_ct}\r\n\
         Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
    );
    for _ in 0..70 {
        chunked.push_str(&format!("400\r\n{}\r\n", "a".repeat(1024)));
    }
    chunked.push_str("0\r\n\r\n");
    let r = send_raw(s.port, chunked).await;
    assert_eq!((r.status, r.code()), (413, "too_large".to_owned()));

    // 空の文、長すぎる文、壊れた本文。
    for body in [
        r#"{"text":"   "}"#.to_owned(),
        format!("{{\"text\":\"{}\"}}", "あ".repeat(4001)),
        "{".to_owned(),
        r#"{"text":"x","if_busy":"later"}"#.to_owned(),
    ] {
        let r = s.post("/v1/tasks", &body).await;
        assert_eq!(
            (r.status, r.code()),
            (422, "invalid".to_owned()),
            "{body:.40}"
        );
        assert!(
            !r.json()["error"]["message"]
                .as_str()
                .unwrap_or("")
                .is_empty()
        );
    }
    let dir = s.shut().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repeated_wrong_tokens_are_slowed_down() {
    let s = start("slowdown", "fake:demo").await;
    let bad = [s.host(), "Authorization: Bearer wrong".to_owned()];
    for _ in 0..5 {
        let started = std::time::Instant::now();
        let r = send_raw(s.port, raw("GET", "/v1/health", &bad, "")).await;
        assert_eq!(r.status, 401);
        assert!(started.elapsed() < Duration::from_millis(900));
    }
    let started = std::time::Instant::now();
    let r = send_raw(s.port, raw("GET", "/v1/health", &bad, "")).await;
    assert_eq!(r.status, 401);
    assert!(started.elapsed() >= Duration::from_secs(1));
    // 正しいトークンは遅らせない。
    let started = std::time::Instant::now();
    assert_eq!(s.get("/v1/health").await.status, 200);
    assert!(started.elapsed() < Duration::from_millis(900));
    let dir = s.shut().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_runs_end_to_end_and_waits_for_its_result() {
    let s = start("task", "fake:demo").await;
    let r = s
        .post("/v1/tasks", r#"{"text":"search for Jev","wait":true}"#)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let mut v = r.json();
    assert_eq!(v["id"], "t_1");
    assert_eq!(v["state"], "finished");
    assert_eq!(v["disposition"], "started");
    assert_eq!(v["replaced_by"], Value::Null);
    assert_eq!(v["status"], "done");
    assert_eq!(
        v["summary"],
        "dry run finished, nothing was sent to your apps"
    );
    assert_eq!(v["error"], Value::Null);
    assert!(v["commands"].as_u64().unwrap_or(0) >= 4, "{v}");
    assert!(v["turns"].as_u64().unwrap_or(0) >= 1, "{v}");
    let same = s.get("/v1/tasks/t_1").await;
    assert_eq!(same.status, 200);
    if let Some(map) = v.as_object_mut() {
        map.remove("disposition");
    }
    assert_eq!(same.json(), v);
    let st = s.status().await;
    assert_eq!(st["state"], "idle");
    assert_eq!(st["last"]["id"], "t_1");
    assert_eq!(st["last"]["status"], "done");
    assert!(
        st["last"]["finished_at"]
            .as_str()
            .is_some_and(|t| t.ends_with('Z'))
    );
    // wait なしでは 202 とID。ランタイムは使い回す(1.5秒以内の同じ文は二度押しなので、別の文)。
    let r = s.post("/v1/tasks", r#"{"text":"again"}"#).await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(
        r.json(),
        serde_json::json!({ "id": "t_2", "state": "running", "disposition": "started", "replaces": null })
    );
    assert_eq!(s.finished("t_2").await["status"], "done");
    let r = s.get("/v1/tasks/t_99").await;
    assert_eq!((r.status, r.code()), (404, "not_found".to_owned()));
    let dir = s.shut().await;
    let logs = std::fs::read_dir(dir.join("runs")).expect("logs").count();
    assert_eq!(logs, 2, "a log per task");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_follow_reject_replace_duplicates_and_stop_over_http() {
    let s = start("busy", "fake:slow").await;
    let r = s
        .post("/v1/tasks", r#"{"text":"first","request_id":"k-1"}"#)
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(
        r.json(),
        serde_json::json!({ "id": "t_1", "state": "running", "disposition": "started", "replaces": null })
    );
    let st = s.status().await;
    assert_eq!(st["state"], "running");
    assert_eq!(st["task"]["id"], "t_1");
    assert_eq!(st["task"]["text"], "first");
    assert!(st["task"]["started_at"].is_string());
    assert_eq!(st["next"], Value::Null);
    // 同じ request_id の再送は、新しい指示にならない。
    let r = s
        .post("/v1/tasks", r#"{"text":"first","request_id":"k-1"}"#)
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(r.json()["disposition"], "duplicate");
    assert_eq!(r.json()["id"], "t_1");
    // reject は、まだ使える。
    let r = s
        .post("/v1/tasks", r#"{"text":"second","if_busy":"reject"}"#)
        .await;
    assert_eq!((r.status, r.code()), (409, "busy".to_owned()));
    assert_eq!(r.json()["error"]["message"], "ほかの指示を実行中");
    // 既定(follow): 前が区切りで終わるのを待つ。fake:slow は終わらないので、猶予のあと止まる。
    let r = s.post("/v1/tasks", r#"{"text":"second"}"#).await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(
        r.json(),
        serde_json::json!({ "id": "t_2", "state": "queued", "disposition": "queued", "replaces": "t_1" })
    );
    assert_eq!(
        s.status().await["next"],
        serde_json::json!({ "id": "t_2", "text": "second" })
    );
    // 順番待ちの間に replace: t_2 は始まらずに終わり、t_1 はすぐ止まる。
    let r = s
        .post("/v1/tasks", r#"{"text":"third","if_busy":"replace"}"#)
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(r.json()["id"], "t_3");
    let second = s.get("/v1/tasks/t_2").await.json();
    assert_eq!(second["status"], "stopped");
    assert_eq!(second["replaced_by"], "t_3");
    let first = s.finished("t_1").await;
    assert_eq!(first["status"], "stopped", "{first}");
    assert_eq!(first["replaced_by"], "t_3");
    let running = tokio::time::timeout(WAIT, async {
        loop {
            let st = s.status().await;
            if st["task"]["id"] == "t_3" && st["next"].is_null() {
                return st;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("t_3 runs");
    assert_eq!(running["state"], "running");
    // 待っているリクエストは、停止の言葉で指示が止まると終わる。
    let waiter = {
        let (port, req) = (
            s.port,
            raw(
                "POST",
                "/v1/tasks",
                &[s.host(), s.auth(), "Content-Type: application/json".into()],
                r#"{"text":"third","wait":true}"#,
            ),
        );
        tokio::spawn(send_raw(port, req))
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    let r = s.post("/v1/tasks", r#"{"text":"ストップ"}"#).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        r.json(),
        serde_json::json!({ "id": "t_3", "stopped": true, "disposition": "stopped" })
    );
    let waited = tokio::time::timeout(WAIT, waiter)
        .await
        .expect("wait ends")
        .expect("join");
    assert_eq!(waited.status, 200, "{}", waited.body);
    assert_eq!(waited.json()["id"], "t_3");
    assert_eq!(waited.json()["status"], "stopped");
    assert_eq!(waited.json()["disposition"], "duplicate");
    assert_eq!(s.status().await["state"], "idle");
    // 先回りも、本文も Content-Type も要らないが、トークンは要る。
    let r = send_raw(
        s.port,
        raw("POST", "/v1/prepare", &[s.host(), s.auth()], ""),
    )
    .await;
    assert_eq!(
        (r.status, r.json()["preparing"].as_bool()),
        (200, Some(true))
    );
    let r = send_raw(s.port, raw("POST", "/v1/prepare", &[s.host()], "")).await;
    assert_eq!(r.status, 401);
    // 止めるものはもうない。/v1/stop には本文も Content-Type も要らない。
    let r = send_raw(s.port, raw("POST", "/v1/stop", &[s.host(), s.auth()], "")).await;
    assert_eq!(r.json(), serde_json::json!({ "stopped": false }));
    let dir = s.shut().await;
    let _ = std::fs::remove_dir_all(dir);
}

/// SSE で届いたものの `(event, data)` の組(チャンク形式の長さの行は `event:` でも `data:` でも
/// ないので飛ばす)。
fn sse_events(text: &str) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    let mut name = None;
    for line in text.lines() {
        if let Some(n) = line.strip_prefix("event: ") {
            name = Some(n.to_owned());
        } else if let (Some(d), Some(n)) = (line.strip_prefix("data: "), name.take()) {
            out.push((n, serde_json::from_str(d).expect("data is JSON")));
        }
    }
    out
}

/// SSE を `needle` が現れるまで読む。読んだものはすべて `seen` に足す。
async fn read_until(stream: &mut TcpStream, seen: &mut String, needle: &str) {
    tokio::time::timeout(WAIT, async {
        let mut buf = [0u8; 4096];
        while !seen.contains(needle) {
            let n = stream.read(&mut buf).await.expect("read");
            assert!(n > 0, "the stream ended before {needle:?}: {seen}");
            seen.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {needle:?} in {seen}"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn events_stream_progress_and_heartbeats() {
    let dir = temp_dir("events");
    let mut cfg = config(&dir, "fake:demo");
    cfg.heartbeat = Duration::from_millis(200);
    cfg.max_subscribers = 1;
    let s = start_with(dir, cfg).await;
    let mut stream = TcpStream::connect(("127.0.0.1", s.port))
        .await
        .expect("connect");
    let req = format!(
        "GET /v1/events HTTP/1.1\r\n{}\r\n{}\r\n\r\n",
        s.host(),
        s.auth()
    );
    stream.write_all(req.as_bytes()).await.expect("write");
    let mut seen = String::new();
    read_until(&mut stream, &mut seen, ": ping\n\n").await;
    assert!(seen.starts_with("HTTP/1.1 200"), "{seen}");
    assert!(
        seen.to_ascii_lowercase()
            .contains("content-type: text/event-stream")
    );
    assert!(!seen.to_ascii_lowercase().contains("access-control-"));
    // このテストでは購読者は1人まで。
    let r = s.get("/v1/events").await;
    assert_eq!((r.status, r.code()), (429, "too_many".to_owned()));

    let r = s
        .post("/v1/tasks", r#"{"text":"search for Jev","wait":true}"#)
        .await;
    assert_eq!(r.status, 200);
    read_until(&mut stream, &mut seen, "event: result\n").await;
    read_until(&mut stream, &mut seen, "\n\n").await;
    let events = sse_events(&seen);
    let find = |name: &str| -> Vec<&Value> {
        events
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, v)| v)
            .collect()
    };
    let states: Vec<&str> = find("state")
        .iter()
        .filter_map(|v| v["state"].as_str())
        .collect();
    assert!(
        states.contains(&"thinking") && states.contains(&"done"),
        "{states:?}"
    );
    assert!(find("state").iter().all(|v| v["task"] == "t_1"));
    assert!(
        find("say")[0]["text"]
            .as_str()
            .is_some_and(|t| t.starts_with("This is a dry run."))
    );
    assert!(find("command").contains(&&serde_json::json!({
        "task": "t_1", "line": "click 640 360 left", "verdict": "allow", "error": null
    })));
    let result = find("result")[0].clone();
    assert_eq!(result, s.get("/v1/tasks/t_1").await.json());
    // 待機中もハートビートは届き続ける。
    let pings_before = seen.matches(": ping").count();
    let mut more = String::new();
    read_until(&mut stream, &mut more, ": ping\n\n").await;
    assert!(pings_before >= 1);
    // 終了するとストリームも終わる。
    let stop = s.stop.clone();
    stop.trigger();
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(WAIT, stream.read_to_end(&mut rest))
        .await
        .expect("the stream closes on shutdown");
    let dir = s.shut().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_are_owner_only_and_server_json_lives_as_long_as_the_server() {
    let s = start("files", "fake:demo").await;
    let info: Value = serde_json::from_str(
        &std::fs::read_to_string(s.state.join("server.json")).expect("server.json"),
    )
    .expect("json");
    assert_eq!(info["version"], 1);
    assert_eq!(info["port"], s.port);
    assert_eq!(info["pid"], std::process::id());
    assert!(
        info["started_at"]
            .as_str()
            .is_some_and(|t| t.ends_with('Z'))
    );
    assert_eq!(s.token.len(), 43);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(&s.state.join("api-token")), 0o600);
        assert_eq!(mode(&s.state.join("server.json")), 0o600);
        assert_eq!(mode(&s.state), 0o700);
    }
    let state = s.state.clone();
    let token = s.token.clone();
    let dir = s.shut().await;
    assert!(!state.join("server.json").exists(), "removed at exit");
    assert_eq!(
        std::fs::read_to_string(state.join("api-token")).expect("kept"),
        token,
        "the token stays for the next start"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_server_is_refused_and_a_taken_port_is_named() {
    let s = start("twice", "fake:demo").await;
    // 同じ状態のフォルダー。動いているサーバーが health に答える。
    let mut cfg = config(&s.dir, "fake:demo");
    cfg.port = 0;
    match Server::bind(cfg).await {
        Err(ServerError::AlreadyRunning { port, pid }) => {
            assert_eq!(port, s.port);
            assert_eq!(pid, std::process::id());
        }
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("a second server started"),
    }
    // 別のフォルダーで、同じポート。
    let other = temp_dir("twice-other");
    let mut cfg = config(&other, "fake:demo");
    cfg.port = s.port;
    match Server::bind(cfg).await {
        Err(e @ ServerError::PortInUse(p)) => {
            assert_eq!(p, s.port);
            assert!(e.to_string().contains(&s.port.to_string()));
        }
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("bound a taken port"),
    }
    assert!(!other.join("state").join("server.json").exists());
    let _ = std::fs::remove_dir_all(other);
    let dir = s.shut().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_missing_key_is_reported_and_tasks_get_503() {
    let dir = temp_dir("not-ready");
    let mut cfg = config(&dir, "anthropic:claude-haiku-5-5");
    cfg.runtime.key_lookup = Some(std::sync::Arc::new(|_: &str| None));
    let s = start_with(dir, cfg).await;
    let st = s.status().await;
    assert_eq!(st["ready"], false);
    assert_eq!(st["problems"][0]["code"], "missing_key");
    assert!(
        st["problems"][0]["message"]
            .as_str()
            .is_some_and(|m| m.contains("ANTHROPIC_API_KEY"))
    );
    let r = s.post("/v1/tasks", r#"{"text":"hi"}"#).await;
    assert_eq!((r.status, r.code()), (503, "not_ready".to_owned()));
    assert_eq!(r.json()["error"]["problems"][0]["code"], "missing_key");
    let dir = s.shut().await;
    let _ = std::fs::remove_dir_all(dir);
}
