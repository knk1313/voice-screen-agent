//! ローカルの HTTP サーバーを相手にしたオフラインのテスト: provider、speech-to-text、
//! キーの扱いのルール。

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use tokio::sync::Notify;
use vsa_types::{
    ChatRequest, Frame, ModelError, Provider, SharedFrame, Stt, TextStream, UsageSlot,
};

use crate::anthropic::AnthropicProvider;
use crate::http::WarmState;
use crate::openai_compat::OpenAiCompatProvider;
use crate::stt::{CommandStt, HttpStt};
use crate::testutil::{Canned, Piece, TestServer};
use crate::{ModelConfig, provider, stt};

const KEY: &str = "test-secret-key-123";
const KEY_ENV: &str = "VSA_TEST_KEY";

fn cfg(vendor: &str, base: &str) -> ModelConfig {
    ModelConfig::default()
        .with_base_url(vendor, base)
        .with_key_env(vendor, KEY_ENV)
        .with_key_lookup(|name| (name == KEY_ENV).then(|| KEY.to_owned()))
}

fn frame(bytes: &[u8]) -> SharedFrame {
    Arc::new(Frame {
        jpeg: bytes::Bytes::copy_from_slice(bytes),
        width: 10,
        height: 10,
        t: 0.0,
        seq: 1,
        display: None,
        changed: true,
        diff: 0.0,
        changed_rect: None,
        changed_in_focus: true,
        label: String::new(),
    })
}

fn request(with_image: bool) -> ChatRequest {
    ChatRequest {
        system: "You are the planner.".into(),
        user: "task: open Safari".into(),
        images: if with_image {
            vec![frame(b"\xff\xd8jpeg-bytes")]
        } else {
            vec![]
        },
        max_tokens: 321,
        effort: None,
        no_thinking: false,
        usage: None,
    }
}

async fn next(stream: &mut TextStream) -> Option<Result<String, ModelError>> {
    tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("stream stalled: deltas are not delivered incrementally")
}

/// ストリームが返すものすべて: テキストと、あれば最初のエラー。
async fn drain(mut stream: TextStream) -> (String, Option<ModelError>) {
    let mut text = String::new();
    while let Some(item) = next(&mut stream).await {
        match item {
            Ok(t) => text.push_str(&t),
            Err(e) => return (text, Some(e)),
        }
    }
    (text, None)
}

async fn start_err(p: &dyn Provider, req: ChatRequest) -> ModelError {
    match p.stream(req).await {
        Err(e) => e,
        Ok(_) => panic!("expected the request to fail"),
    }
}

fn anthropic_delta(text: &str) -> String {
    format!(
        "event: content_block_delta\ndata: {}\n\n",
        serde_json::json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}})
    )
}

const MESSAGE_START: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\"}}\n\n\
event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
event: ping\ndata: {\"type\":\"ping\"}\n\n";
const MESSAGE_STOP: &str = "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

#[tokio::test]
async fn anthropic_streams_deltas_incrementally_and_sends_the_right_request() {
    let gate = Arc::new(Notify::new());
    let server = TestServer::start(vec![Canned::sse(vec![
        Piece::text(MESSAGE_START),
        Piece::text(&anthropic_delta("open \"Saf")),
        Piece::Wait(gate.clone()),
        Piece::text(&anthropic_delta("ari\"\n")),
        Piece::text(&anthropic_delta("done \"ok\"\n")),
        Piece::text(MESSAGE_STOP),
    ])])
    .await;
    let p = AnthropicProvider::new("claude-haiku-5-5", &cfg("anthropic", &server.base)).unwrap();
    assert_eq!(p.name(), "anthropic:claude-haiku-5-5");
    let mut stream = p.stream(request(true)).await.unwrap();

    // 最初の差分は、サーバーが残りを止めている間に届く。
    assert_eq!(next(&mut stream).await.unwrap().unwrap(), "open \"Saf");
    gate.notify_one();
    let (rest, err) = drain(stream).await;
    assert_eq!(rest, "ari\"\ndone \"ok\"\n");
    assert!(err.is_none());

    let seen = server.captured();
    assert_eq!(seen.len(), 1);
    let r = &seen[0];
    assert_eq!(
        (r.method.as_str(), r.path.as_str()),
        ("POST", "/v1/messages")
    );
    assert_eq!(r.header("x-api-key"), Some(KEY));
    assert_eq!(r.header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(r.header("content-type"), Some("application/json"));
    let body = r.json();
    assert_eq!(body["model"], "claude-haiku-5-5");
    assert_eq!(body["max_tokens"], 321);
    assert_eq!(body["stream"], true);
    assert_eq!(body["system"][0]["type"], "text");
    assert_eq!(body["system"][0]["text"], "You are the planner.");
    let content = &body["messages"][0]["content"];
    assert_eq!(body["messages"][0]["role"], "user");
    assert_eq!(content[0]["type"], "image");
    assert_eq!(content[0]["source"]["type"], "base64");
    assert_eq!(content[0]["source"]["media_type"], "image/jpeg");
    assert_eq!(content[0]["source"]["data"], "/9hqcGVnLWJ5dGVz");
    assert_eq!(content[1]["type"], "text");
    assert_eq!(content[1]["text"], "task: open Safari");
    assert_eq!(body["messages"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn anthropic_without_images_or_system_has_only_text() {
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text(MESSAGE_STOP)])]).await;
    let p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
    let mut req = request(false);
    req.system.clear();
    let (text, err) = drain(p.stream(req).await.unwrap()).await;
    assert!(text.is_empty() && err.is_none());
    let body = server.captured()[0].json();
    assert!(body.get("system").is_none());
    assert_eq!(body["messages"][0]["content"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn anthropic_accepts_a_base_url_that_already_ends_in_v1() {
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text(MESSAGE_STOP)])]).await;
    let c = cfg("anthropic", &format!("{}/v1/", server.base));
    let p = AnthropicProvider::new("m", &c).unwrap();
    drain(p.stream(request(false)).await.unwrap()).await;
    assert_eq!(server.captured()[0].path, "/v1/messages");
}

#[tokio::test]
async fn http_errors_map_to_scrubbed_messages() {
    for (status, body, expect) in [
        (
            401u16,
            format!(
                r#"{{"type":"error","error":{{"type":"authentication_error","message":"invalid x-api-key {KEY}"}}}}"#
            ),
            "invalid x-api-key",
        ),
        (
            429,
            format!(
                r#"{{"type":"error","error":{{"type":"rate_limit_error","message":"slow down; Authorization: Bearer {KEY}"}}}}"#
            ),
            "slow down",
        ),
        (
            500,
            format!("upstream exploded, saw key {KEY} and sk-live-ABCDEFGH123"),
            "upstream exploded",
        ),
    ] {
        let server = TestServer::start(vec![Canned::json(status, &body)]).await;
        let p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
        let e = start_err(&p, request(false)).await;
        match &e {
            ModelError::Http {
                vendor,
                status: s,
                message,
            } => {
                assert_eq!(vendor, "anthropic");
                assert_eq!(*s, status);
                assert!(message.contains(expect), "{message}");
            }
            other => panic!("wrong error {other:?}"),
        }
        let shown = format!("{e} {e:?}");
        assert!(!shown.contains(KEY), "{shown}");
        assert!(!shown.contains("ABCDEFGH123"), "{shown}");
    }
}

#[tokio::test]
async fn empty_error_body_falls_back_to_the_status_reason() {
    let server = TestServer::start(vec![Canned::full(500, "text/plain", "")]).await;
    let p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
    match start_err(&p, request(false)).await {
        ModelError::Http {
            status: 500,
            message,
            ..
        } => assert_eq!(message, "Internal Server Error"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn anthropic_error_event_mid_stream_is_an_error_item() {
    let err_event = format!(
        "event: error\ndata: {}\n\n",
        serde_json::json!({"type":"error","error":{"type":"overloaded_error","message":format!("Overloaded {KEY}")}})
    );
    let server = TestServer::start(vec![Canned::sse(vec![
        Piece::text(&anthropic_delta("partial\n")),
        Piece::text(&err_event),
        Piece::text(&anthropic_delta("never seen\n")),
    ])])
    .await;
    let p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
    let mut stream = p.stream(request(false)).await.unwrap();
    assert_eq!(next(&mut stream).await.unwrap().unwrap(), "partial\n");
    let e = next(&mut stream).await.unwrap().unwrap_err();
    let shown = e.to_string();
    assert!(matches!(e, ModelError::Protocol(_)));
    assert!(
        shown.contains("overloaded_error") && shown.contains("Overloaded"),
        "{shown}"
    );
    assert!(!shown.contains(KEY), "{shown}");
    assert!(
        next(&mut stream).await.is_none(),
        "stream must end after an error"
    );
}

#[tokio::test]
async fn anthropic_stream_cut_short_is_an_error() {
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text(&anthropic_delta(
        "half",
    ))])])
    .await;
    let p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
    let (text, err) = drain(p.stream(request(false)).await.unwrap()).await;
    assert_eq!(text, "half");
    assert!(matches!(err, Some(ModelError::Protocol(m)) if m.contains("message_stop")));
}

#[tokio::test]
async fn missing_key_names_the_variable_and_sends_nothing() {
    let server = TestServer::start(vec![Canned::json(200, "{}")]).await;
    let c = ModelConfig::default()
        .with_base_url("anthropic", &server.base)
        .with_key_env("anthropic", "VSA_TEST_DEFINITELY_UNSET_KEY");
    let p = AnthropicProvider::new("m", &c).unwrap();
    let e = start_err(&p, request(false)).await;
    assert!(matches!(&e, ModelError::MissingKey { vendor, env }
        if vendor == "anthropic" && env == "VSA_TEST_DEFINITELY_UNSET_KEY"));
    assert!(e.to_string().contains("VSA_TEST_DEFINITELY_UNSET_KEY"));
    assert!(server.captured().is_empty());

    // 空白だけの値は、未設定として扱う。
    let c = cfg("anthropic", &server.base).with_key_lookup(|_| Some("  \n".into()));
    let p = AnthropicProvider::new("m", &c).unwrap();
    assert!(matches!(
        start_err(&p, request(false)).await,
        ModelError::MissingKey { .. }
    ));
}

#[tokio::test]
async fn key_is_read_at_call_time() {
    use std::sync::Mutex;
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text(MESSAGE_STOP)])]).await;
    let slot: Arc<Mutex<Option<String>>> = Arc::default();
    let reader = slot.clone();
    let c = cfg("anthropic", &server.base).with_key_lookup(move |_| reader.lock().unwrap().clone());
    let p = AnthropicProvider::new("m", &c).unwrap();
    assert!(matches!(
        start_err(&p, request(false)).await,
        ModelError::MissingKey { .. }
    ));
    *slot.lock().unwrap() = Some("late-key-99999".into());
    drain(p.stream(request(false)).await.unwrap()).await;
    assert_eq!(
        server.captured()[0].header("x-api-key"),
        Some("late-key-99999")
    );
}

#[tokio::test]
async fn debug_output_never_contains_a_key() {
    let p = AnthropicProvider::new("m", &cfg("anthropic", "http://127.0.0.1:9")).unwrap();
    let shown = format!("{p:?} {:?}", cfg("anthropic", "http://x"));
    assert!(!shown.contains(KEY), "{shown}");
    assert!(shown.contains(KEY_ENV));
}

#[tokio::test]
async fn connection_failure_is_a_transport_error_without_the_url() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let p = AnthropicProvider::new("m", &cfg("anthropic", &base)).unwrap();
    match start_err(&p, request(false)).await {
        ModelError::Transport(m) => assert!(!m.contains("127.0.0.1"), "{m}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn stalled_stream_times_out() {
    let never = Arc::new(Notify::new());
    let server = TestServer::start(vec![Canned::sse(vec![
        Piece::text(&anthropic_delta("a")),
        Piece::Wait(never),
    ])])
    .await;
    let c = cfg("anthropic", &server.base).with_timeout(Duration::from_millis(200));
    let p = AnthropicProvider::new("m", &c).unwrap();
    let (text, err) = drain(p.stream(request(false)).await.unwrap()).await;
    assert_eq!(text, "a");
    assert!(matches!(err, Some(ModelError::Timeout(200))), "{err:?}");
}

fn chat_chunk(text: &str) -> String {
    format!(
        "data: {}\n\n",
        serde_json::json!({"choices":[{"index":0,"delta":{"content":text},"finish_reason":null}]})
    )
}

#[tokio::test]
async fn openai_streams_and_sends_chat_completions() {
    let gate = Arc::new(Notify::new());
    let server = TestServer::start(vec![Canned::sse(vec![
        Piece::text(": OPENROUTER PROCESSING\n\n"),
        Piece::text("data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n"),
        Piece::text(&chat_chunk("click 10")),
        Piece::Wait(gate.clone()),
        Piece::text(&chat_chunk(" 20\n")),
        Piece::text("data:{\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\r\n\r\n"),
        Piece::text("data: [DONE]\n\n"),
    ])])
    .await;
    let p = OpenAiCompatProvider::new(
        "openai",
        "gpt-x",
        &cfg("openai", &format!("{}/v1", server.base)),
    )
    .unwrap();
    assert_eq!(p.name(), "openai:gpt-x");
    let mut stream = p.stream(request(true)).await.unwrap();
    assert_eq!(next(&mut stream).await.unwrap().unwrap(), "click 10");
    gate.notify_one();
    let (rest, err) = drain(stream).await;
    assert_eq!(rest, " 20\n");
    assert!(err.is_none());

    let r = &server.captured()[0];
    assert_eq!(r.path, "/v1/chat/completions");
    assert_eq!(
        r.header("authorization"),
        Some(format!("Bearer {KEY}").as_str())
    );
    let body = r.json();
    assert_eq!(body["model"], "gpt-x");
    assert_eq!(body["stream"], true);
    assert_eq!(body["max_completion_tokens"], 321);
    assert!(body.get("max_tokens").is_none());
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(body["messages"][0]["content"], "You are the planner.");
    let user = &body["messages"][1];
    assert_eq!(user["role"], "user");
    assert_eq!(user["content"][0]["type"], "image_url");
    assert_eq!(
        user["content"][0]["image_url"]["url"],
        "data:image/jpeg;base64,/9hqcGVnLWJ5dGVz"
    );
    assert_eq!(user["content"][1]["type"], "text");
    assert_eq!(user["content"][1]["text"], "task: open Safari");
}

#[tokio::test]
async fn local_vendors_need_no_key_and_send_none() {
    let server = TestServer::start(vec![Canned::sse(vec![
        Piece::text(&chat_chunk("hi")),
        Piece::text("data: [DONE]\n\n"),
    ])])
    .await;
    // デフォルトの config は OLLAMA 関連の環境変数を読まないので、上書きするのは
    // base URL だけにする。
    let c = ModelConfig::default().with_base_url("ollama", &format!("{}/v1", server.base));
    let p = OpenAiCompatProvider::new("ollama", "llama3.2:3b", &c).unwrap();
    let (text, err) = drain(p.stream(request(false)).await.unwrap()).await;
    assert_eq!(text, "hi");
    assert!(err.is_none());
    let r = &server.captured()[0];
    assert!(r.header("authorization").is_none());
    let body = r.json();
    assert_eq!(body["max_tokens"], 321);
    assert_eq!(body["messages"][1]["content"], "task: open Safari");
    assert_eq!(body["model"], "llama3.2:3b");
}

#[tokio::test]
async fn openrouter_requires_a_key_and_disables_reasoning() {
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text("data: [DONE]\n\n")])]).await;
    let base = format!("{}/api/v1", server.base);
    let no_key = ModelConfig::default()
        .with_base_url("openrouter", &base)
        .with_key_env("openrouter", "VSA_TEST_DEFINITELY_UNSET_KEY");
    let p = OpenAiCompatProvider::new("openrouter", "google/gemini-x", &no_key).unwrap();
    assert!(matches!(start_err(&p, request(false)).await,
        ModelError::MissingKey { vendor, env } if vendor == "openrouter" && env == "VSA_TEST_DEFINITELY_UNSET_KEY"));

    let p = OpenAiCompatProvider::new("openrouter", "google/gemini-x", &cfg("openrouter", &base))
        .unwrap();
    drain(p.stream(request(false)).await.unwrap()).await;
    let r = &server.captured()[0];
    assert_eq!(r.path, "/api/v1/chat/completions");
    assert_eq!(r.json()["reasoning"]["enabled"], false);
    assert!(r.header("x-title").is_some());
}

#[tokio::test]
async fn openai_compatible_key_is_optional_but_used_when_present() {
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text("data: [DONE]\n\n")])]).await;
    let base = format!("{}/v1", server.base);
    let p = OpenAiCompatProvider::new("openai-compatible", "m", &cfg("openai-compatible", &base))
        .unwrap();
    drain(p.stream(request(false)).await.unwrap()).await;
    assert_eq!(
        server.captured()[0].header("authorization"),
        Some(format!("Bearer {KEY}").as_str())
    );
}

#[tokio::test]
async fn openai_http_error_and_error_chunk() {
    let server = TestServer::start(vec![Canned::json(
        429,
        &format!(r#"{{"error":{{"message":"Rate limit reached for key {KEY}.","type":"requests","code":"rate_limit"}}}}"#),
    )])
    .await;
    let p = OpenAiCompatProvider::new(
        "openai",
        "m",
        &cfg("openai", &format!("{}/v1", server.base)),
    )
    .unwrap();
    let e = start_err(&p, request(false)).await;
    match &e {
        ModelError::Http {
            vendor,
            status: 429,
            message,
        } => {
            assert_eq!(vendor, "openai");
            assert!(message.starts_with("Rate limit reached"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert!(!format!("{e}").contains(KEY));

    let server = TestServer::start(vec![Canned::sse(vec![
        Piece::text(&chat_chunk("ok\n")),
        Piece::text(&format!(
            "data: {{\"error\":{{\"message\":\"boom {KEY}\"}}}}\n\n"
        )),
    ])])
    .await;
    let p = OpenAiCompatProvider::new(
        "openai",
        "m",
        &cfg("openai", &format!("{}/v1", server.base)),
    )
    .unwrap();
    let (text, err) = drain(p.stream(request(false)).await.unwrap()).await;
    assert_eq!(text, "ok\n");
    let msg = err.unwrap().to_string();
    assert!(msg.contains("boom") && !msg.contains(KEY), "{msg}");
}

#[tokio::test]
async fn openai_stream_end_without_done() {
    let finished = format!(
        "{}data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n",
        chat_chunk("fine\n")
    );
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text(&finished)])]).await;
    let c = cfg("openai", &format!("{}/v1", server.base));
    let p = OpenAiCompatProvider::new("openai", "m", &c).unwrap();
    let (text, err) = drain(p.stream(request(false)).await.unwrap()).await;
    assert_eq!((text.as_str(), err.is_none()), ("fine\n", true));

    let server = TestServer::start(vec![Canned::sse(vec![Piece::text(&chat_chunk("cut"))])]).await;
    let c = cfg("openai", &format!("{}/v1", server.base));
    let p = OpenAiCompatProvider::new("openai", "m", &c).unwrap();
    let (text, err) = drain(p.stream(request(false)).await.unwrap()).await;
    assert_eq!(text, "cut");
    assert!(matches!(err, Some(ModelError::Protocol(_))));
}

#[tokio::test]
async fn factory_providers_reach_the_server_through_with_base_url() {
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text(MESSAGE_STOP)])]).await;
    let p = provider(
        "anthropic:claude-haiku-5-5",
        &cfg("anthropic", &server.base),
    )
    .unwrap();
    drain(p.stream(request(false)).await.unwrap()).await;
    assert_eq!(server.captured()[0].path, "/v1/messages");
}

fn wav_pcm(n: usize) -> Vec<i16> {
    (0..n).map(|i| (i % 100) as i16).collect()
}

#[tokio::test]
async fn http_stt_sends_a_multipart_wav() {
    let server = TestServer::start(vec![Canned::json(
        200,
        r#"{"text":"  open safari please \n"}"#,
    )])
    .await;
    let c = cfg("openai", &format!("{}/v1", server.base));
    let s = stt("openai:gpt-4o-mini-transcribe", &c).unwrap();
    assert_eq!(s.name(), "openai:gpt-4o-mini-transcribe");
    let text = s.transcribe(&wav_pcm(1600), 16_000).await.unwrap();
    assert_eq!(text, "open safari please");

    let r = &server.captured()[0];
    assert_eq!(
        (r.method.as_str(), r.path.as_str()),
        ("POST", "/v1/audio/transcriptions")
    );
    assert_eq!(
        r.header("authorization"),
        Some(format!("Bearer {KEY}").as_str())
    );
    let ctype = r.header("content-type").unwrap();
    assert!(
        ctype.starts_with("multipart/form-data; boundary="),
        "{ctype}"
    );
    let body = String::from_utf8_lossy(&r.body).into_owned();
    assert!(
        body.contains("name=\"model\"\r\n\r\ngpt-4o-mini-transcribe"),
        "{body}"
    );
    assert!(body.contains("name=\"response_format\"\r\n\r\njson"));
    assert!(body.contains("name=\"file\"; filename=\"audio.wav\""));
    assert!(body.contains("Content-Type: audio/wav"));
    let riff = r
        .body
        .windows(4)
        .position(|w| w == b"RIFF")
        .expect("wav payload");
    assert_eq!(&r.body[riff + 8..riff + 12], b"WAVE");
    // ヘッダに加えて、2バイトのサンプル1600個。
    let data_len = u32::from_le_bytes(r.body[riff + 40..riff + 44].try_into().unwrap());
    assert_eq!(data_len, 3200);
}

#[tokio::test]
async fn http_stt_errors_and_edge_cases() {
    let server = TestServer::start(vec![Canned::json(
        401,
        &format!(r#"{{"error":{{"message":"Incorrect API key provided: {KEY}"}}}}"#),
    )])
    .await;
    let c = cfg("groq", &format!("{}/openai/v1", server.base));
    let s = HttpStt::new("groq", "whisper-large-v3", &c).unwrap();
    let e = s.transcribe(&wav_pcm(100), 16_000).await.unwrap_err();
    assert!(matches!(&e, ModelError::Http { status: 401, vendor, .. } if vendor == "groq"));
    assert!(!e.to_string().contains(KEY));
    assert_eq!(server.captured()[0].path, "/openai/v1/audio/transcriptions");

    // 空の音声: リクエストは一切送らない。
    let before = server.captured().len();
    assert_eq!(s.transcribe(&[], 16_000).await.unwrap(), "");
    assert_eq!(server.captured().len(), before);

    // キーがない。
    let c = ModelConfig::default()
        .with_base_url("openai", &server.base)
        .with_key_env("openai", "VSA_TEST_DEFINITELY_UNSET_KEY");
    let s = HttpStt::new("openai", "m", &c).unwrap();
    let e = s.transcribe(&wav_pcm(100), 16_000).await.unwrap_err();
    assert!(
        matches!(e, ModelError::MissingKey { ref env, .. } if env == "VSA_TEST_DEFINITELY_UNSET_KEY")
    );
}

#[tokio::test]
async fn http_stt_non_json_reply_is_a_protocol_error() {
    let server = TestServer::start(vec![Canned::full(200, "text/plain", "hello")]).await;
    let c = cfg("openai-compatible", &format!("{}/v1", server.base));
    let s = HttpStt::new("openai-compatible", "m", &c).unwrap();
    assert!(matches!(
        s.transcribe(&wav_pcm(10), 16_000).await,
        Err(ModelError::Protocol(_))
    ));
}

fn finish_chunk(reason: &str) -> String {
    format!(
        "data: {}\n\n",
        serde_json::json!({"choices":[{"index":0,"delta":{},"finish_reason":reason}]})
    )
}

#[tokio::test]
async fn anthropic_max_tokens_ends_with_truncated() {
    let cut = format!(
        "{MESSAGE_START}{}event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"max_tokens\"}}}}\n\n{MESSAGE_STOP}",
        anthropic_delta("click 640 8")
    );
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text(&cut)])]).await;
    let p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
    let mut stream = p.stream(request(false)).await.unwrap();
    assert_eq!(next(&mut stream).await.unwrap().unwrap(), "click 640 8");
    assert!(matches!(
        next(&mut stream).await,
        Some(Err(ModelError::Truncated))
    ));
    assert!(
        next(&mut stream).await.is_none(),
        "Truncated is the last item"
    );

    // 通常の停止は、正常終了のままにする。
    let ok = format!(
        "{}event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}}}}\n\n{MESSAGE_STOP}",
        anthropic_delta("done\n")
    );
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text(&ok)])]).await;
    let p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
    let (text, err) = drain(p.stream(request(false)).await.unwrap()).await;
    assert_eq!((text.as_str(), err.is_none()), ("done\n", true));
}

#[tokio::test]
async fn openai_finish_reason_length_ends_with_truncated() {
    for tail in ["data: [DONE]\n\n", ""] {
        let body = format!(
            "{}{}{tail}",
            chat_chunk("press cmd"),
            finish_chunk("length")
        );
        let server = TestServer::start(vec![Canned::sse(vec![Piece::text(&body)])]).await;
        let c = cfg("ollama", &format!("{}/v1", server.base));
        let p = OpenAiCompatProvider::new("ollama", "m", &c).unwrap();
        let mut stream = p.stream(request(false)).await.unwrap();
        assert_eq!(next(&mut stream).await.unwrap().unwrap(), "press cmd");
        assert!(
            matches!(next(&mut stream).await, Some(Err(ModelError::Truncated))),
            "tail {tail:?}"
        );
        assert!(next(&mut stream).await.is_none());
    }
    // finish_reason が stop で [DONE] もあれば、正常終了である。
    let body = format!(
        "{}{}data: [DONE]\n\n",
        chat_chunk("ok"),
        finish_chunk("stop")
    );
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text(&body)])]).await;
    let c = cfg("ollama", &format!("{}/v1", server.base));
    let p = OpenAiCompatProvider::new("ollama", "m", &c).unwrap();
    let (text, err) = drain(p.stream(request(false)).await.unwrap()).await;
    assert_eq!((text.as_str(), err.is_none()), ("ok", true));
}

#[tokio::test]
async fn a_redirect_is_not_followed_and_the_key_stays_home() {
    let other = TestServer::start(vec![Canned::sse(vec![Piece::text(MESSAGE_STOP)])]).await;
    let first = TestServer::start(vec![Canned::redirect(
        302,
        &format!("{}/v1/messages", other.base),
    )])
    .await;
    let p = AnthropicProvider::new("m", &cfg("anthropic", &first.base)).unwrap();
    let e = start_err(&p, request(false)).await;
    match &e {
        ModelError::Http {
            status, message, ..
        } => {
            assert_eq!(*status, 302);
            assert!(message.contains("redirect"), "{message}");
            assert!(!message.contains(&other.base), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(first.captured().len(), 1);
    assert!(
        other.captured().is_empty(),
        "the redirect target was contacted"
    );
}

#[tokio::test]
async fn everything_from_one_config_shares_one_client() {
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text(MESSAGE_STOP)])]).await;
    let c = cfg("anthropic", &server.base);
    let clone = c.clone();
    assert!(!c.client_built(), "built lazily");
    // 別々の clone から作った provider と decider は、1つのセルを共有する。
    let _p = provider("anthropic:m", &clone).unwrap();
    assert!(c.client_built(), "the clone built the shared client");
    let _d = crate::decider("structured:anthropic:m", &c).unwrap();
    assert!(c.shares_client_with(&clone));
    // タイムアウトを変えると、専用のクライアントを持つ新しい config になる。
    let slower = c.clone().with_timeout(Duration::from_secs(5));
    assert!(!slower.client_built());
    assert!(c.client_built());
}

#[tokio::test]
async fn error_body_and_json_body_reads_are_capped() {
    let big = "x".repeat(300_000);
    let server = TestServer::start(vec![Canned::full(200, "text/plain", &big)]).await;
    let client = ModelConfig::default().client().unwrap();
    let resp = client.get(&server.base).send().await.unwrap();
    let got = crate::http::read_capped(resp, 1000, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(got.len(), 1000);

    // 巨大なボディを持つエラーステータスも、短いメッセージに変換される。
    let server = TestServer::start(vec![Canned::full(500, "text/plain", &big)]).await;
    let p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
    match start_err(&p, request(false)).await {
        ModelError::Http { message, .. } => assert!(message.chars().count() <= 301),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_reply_that_never_stops_is_cut_at_the_size_limit() {
    let chunk = anthropic_delta(&"y".repeat(1000));
    let pieces: Vec<Piece> = (0..700).map(|_| Piece::text(&chunk)).collect();
    let server = TestServer::start(vec![Canned::sse(pieces)]).await;
    let p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
    let (text, err) = drain(p.stream(request(false)).await.unwrap()).await;
    assert!(text.len() <= crate::http::MAX_REPLY_BYTES, "{}", text.len());
    assert!(matches!(err, Some(ModelError::Protocol(m)) if m.contains("longer")));
}

#[tokio::test]
async fn an_endless_line_is_rejected() {
    let junk = "z".repeat(crate::sse::MAX_LINE_BYTES + 10);
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text(&format!(
        "data: {junk}"
    ))])])
    .await;
    let p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
    let (_, err) = drain(p.stream(request(false)).await.unwrap()).await;
    assert!(matches!(err, Some(ModelError::Protocol(m)) if m.contains("line")));
}

#[cfg(unix)]
mod command_stt {
    use super::*;

    struct Dir(std::path::PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let p =
                std::env::temp_dir().join(format!("vsa-models-test-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&p).unwrap();
            Dir(p)
        }

        fn script(&self, body: &str) -> String {
            let path = self.0.join("stt.sh");
            std::fs::write(&path, body).unwrap();
            // `sh` 経由で実行するので、ファイルに実行ビットは不要。
            format!("sh {}", path.display())
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn runs_the_program_with_the_wav_path_last_and_cleans_up() {
        let dir = Dir::new("ok");
        // 出力するもの: 最初の引数、wav のマジックとサイズ、そしてパスそのもの。
        let line = dir.script(
            "for last; do :; done\n\
             printf '  %s|%s|%s|%s \\n' \"$1\" \"$(head -c 4 \"$last\")\" \"$(wc -c < \"$last\" | tr -d ' ')\" \"$last\"\n",
        );
        let s = stt(&format!("command:{line} --flag"), &ModelConfig::default()).unwrap();
        let out = s.transcribe(&wav_pcm(800), 16_000).await.unwrap();
        let parts: Vec<&str> = out.split('|').collect();
        assert_eq!(parts[0], "--flag");
        assert_eq!(parts[1], "RIFF");
        assert_eq!(parts[2], "1644");
        let tmp = std::path::Path::new(parts[3]);
        assert!(tmp.to_string_lossy().contains("vsa-stt-"));
        assert!(!tmp.exists(), "the temp WAV must be removed after the run");
    }

    #[tokio::test]
    async fn failure_timeout_and_missing_program() {
        let dir = Dir::new("fail");
        let fail = dir.script("echo 'model file missing' >&2\nexit 3\n");
        let s = stt(&format!("command:{fail}"), &ModelConfig::default()).unwrap();
        let e = s.transcribe(&wav_pcm(10), 16_000).await.unwrap_err();
        let msg = e.to_string();
        assert!(matches!(e, ModelError::Protocol(_)));
        assert!(
            msg.contains("status 3") && msg.contains("model file missing"),
            "{msg}"
        );

        let slow = dir.script("sleep 5\n");
        let c = ModelConfig::default().with_timeout(Duration::from_millis(150));
        let s = stt(&format!("command:{slow}"), &c).unwrap();
        assert!(matches!(
            s.transcribe(&wav_pcm(10), 16_000).await,
            Err(ModelError::Timeout(150))
        ));

        let s = CommandStt::new("/nonexistent/whisper-xyz", Duration::from_secs(2)).unwrap();
        assert!(matches!(
            s.transcribe(&wav_pcm(10), 16_000).await,
            Err(ModelError::Protocol(m)) if m.contains("cannot run")
        ));

        // 無音: 何も実行しない。
        assert_eq!(s.transcribe(&[], 16_000).await.unwrap(), "");
    }

    #[tokio::test]
    async fn command_output_is_bounded_and_the_child_never_blocks() {
        let dir = Dir::new("flood");
        // 各パイプに3 MB を流す。途中で読むのをやめるリーダーがあると、デッドロックする。
        let ok = dir.script(
            "head -c 3000000 /dev/zero | tr '\\0' 'a'\nhead -c 3000000 /dev/zero | tr '\\0' 'e' >&2\n",
        );
        let s = stt(&format!("command:{ok}"), &ModelConfig::default()).unwrap();
        let out = s.transcribe(&wav_pcm(10), 16_000).await.unwrap();
        assert_eq!(out.chars().count(), 4001, "cut to the transcript limit");
        let fail = dir.script("head -c 3000000 /dev/zero | tr '\\0' 'e' >&2\nexit 2\n");
        let s = stt(&format!("command:{fail}"), &ModelConfig::default()).unwrap();
        let e = s.transcribe(&wav_pcm(10), 16_000).await.unwrap_err();
        assert!(e.to_string().len() < 400, "{}", e.to_string().len());
    }
}

#[tokio::test]
async fn every_abnormal_stop_reason_is_truncated() {
    for reason in [
        "refusal",
        "pause_turn",
        "model_context_window_exceeded",
        "content_filter",
        "max_tokens",
    ] {
        let cut = format!(
            "{MESSAGE_START}{}event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"{reason}\"}}}}\n\n{MESSAGE_STOP}",
            anthropic_delta("click 640 8")
        );
        let server = TestServer::start(vec![Canned::sse(vec![Piece::text(&cut)])]).await;
        let p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
        let (text, err) = drain(p.stream(request(false)).await.unwrap()).await;
        assert_eq!(text, "click 640 8", "{reason}");
        assert!(
            matches!(err, Some(ModelError::Truncated)),
            "{reason}: {err:?}"
        );
    }
    for reason in ["stop_sequence", "end_turn"] {
        let ok = format!(
            "{MESSAGE_START}{}event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"{reason}\"}}}}\n\n{MESSAGE_STOP}",
            anthropic_delta("done\n")
        );
        let server = TestServer::start(vec![Canned::sse(vec![Piece::text(&ok)])]).await;
        let p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
        let (_, err) = drain(p.stream(request(false)).await.unwrap()).await;
        assert!(err.is_none(), "{reason}: {err:?}");
    }
    for reason in ["content_filter", "tool_calls", "length"] {
        let body = format!(
            "{}{}data: [DONE]\n\n",
            chat_chunk("press cmd"),
            finish_chunk(reason)
        );
        let server = TestServer::start(vec![Canned::sse(vec![Piece::text(&body)])]).await;
        let c = cfg("ollama", &format!("{}/v1", server.base));
        let p = OpenAiCompatProvider::new("ollama", "m", &c).unwrap();
        let (_, err) = drain(p.stream(request(false)).await.unwrap()).await;
        assert!(
            matches!(err, Some(ModelError::Truncated)),
            "{reason}: {err:?}"
        );
    }
}

fn cache_marks(body: &serde_json::Value) -> usize {
    body.to_string().matches("cache_control").count()
}

#[tokio::test]
async fn anthropic_marks_only_the_system_prompt_as_a_cache_breakpoint() {
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text(MESSAGE_STOP)])]).await;
    let p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
    drain(p.stream(request(true)).await.unwrap()).await;
    let body = server.captured()[0].json();
    assert_eq!(
        body["system"],
        serde_json::json!([{
            "type": "text",
            "text": "You are the planner.",
            "cache_control": {"type": "ephemeral"},
        }])
    );
    assert_eq!(
        cache_marks(&body),
        1,
        "nothing after the system block is marked"
    );
    let content = body["messages"][0]["content"].as_array().unwrap();
    assert!(content.iter().all(|c| c.get("cache_control").is_none()));
    assert_eq!(body["messages"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn anthropic_sends_effort_only_to_models_that_accept_it() {
    for (model, sent) in [
        ("claude-haiku-5-5", Some("low")),
        ("claude-opus-5-5", Some("low")),
        ("claude-haiku-4-5", None),
    ] {
        let server = TestServer::start(vec![Canned::sse(vec![Piece::text(MESSAGE_STOP)])]).await;
        let p = AnthropicProvider::new(model, &cfg("anthropic", &server.base)).unwrap();
        let mut req = request(false);
        req.effort = Some(vsa_types::Effort::Low);
        drain(p.stream(req).await.unwrap()).await;
        let body = server.captured()[0].json();
        assert_eq!(body["output_config"]["effort"].as_str(), sent, "{model}");
        assert!(
            body.get("thinking").is_none(),
            "{model}: thinking stays adaptive"
        );
    }
}

#[tokio::test]
async fn anthropic_turns_thinking_off_only_on_models_that_allow_it() {
    for (model, off) in [
        ("claude-haiku-5-5", true),
        ("claude-opus-5-5", false),
        ("claude-sonnet-5-5", false),
        ("claude-haiku-4-5", false),
    ] {
        let server = TestServer::start(vec![Canned::sse(vec![Piece::text(MESSAGE_STOP)])]).await;
        let p = AnthropicProvider::new(model, &cfg("anthropic", &server.base)).unwrap();
        let mut req = request(false);
        req.no_thinking = true;
        drain(p.stream(req).await.unwrap()).await;
        let body = server.captured()[0].json();
        let sent = body["thinking"] == serde_json::json!({"type": "disabled"});
        assert_eq!(sent, off, "{model}");
    }
    // 頼まなければ送らない
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text(MESSAGE_STOP)])]).await;
    let p = AnthropicProvider::new("claude-haiku-5-5", &cfg("anthropic", &server.base)).unwrap();
    drain(p.stream(request(false)).await.unwrap()).await;
    assert!(server.captured()[0].json().get("thinking").is_none());
}

#[tokio::test]
async fn anthropic_without_effort_leaves_the_model_default() {
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text(MESSAGE_STOP)])]).await;
    let p = AnthropicProvider::new("claude-haiku-5-5", &cfg("anthropic", &server.base)).unwrap();
    drain(p.stream(request(false)).await.unwrap()).await;
    assert!(server.captured()[0].json().get("output_config").is_none());
}

#[tokio::test]
async fn anthropic_without_a_system_prompt_marks_nothing() {
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text(MESSAGE_STOP)])]).await;
    let p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
    let mut req = request(true);
    req.system.clear();
    drain(p.stream(req).await.unwrap()).await;
    assert_eq!(cache_marks(&server.captured()[0].json()), 0);
}

#[tokio::test]
async fn openai_keeps_the_system_prompt_first_and_sends_no_cache_marks() {
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text("data: [DONE]\n\n")])]).await;
    let p = OpenAiCompatProvider::new("openai", "m", &cfg("openai", &server.base)).unwrap();
    drain(p.stream(request(true)).await.unwrap()).await;
    let body = server.captured()[0].json();
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(body["messages"][1]["role"], "user");
    assert_eq!(cache_marks(&body), 0);
}

fn usage_stream(start_usage: &str, delta: &str) -> String {
    format!(
        "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"m\",\"usage\":{start_usage}}}}}\n\n{}event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{delta}}}\n\n{MESSAGE_STOP}",
        anthropic_delta("done\n"),
    )
}

async fn usage_after(provider: &dyn Provider) -> vsa_types::ModelUsage {
    let slot = UsageSlot::new();
    let mut req = request(false);
    req.usage = Some(slot.clone());
    drain(provider.stream(req).await.unwrap()).await;
    slot.get()
}

#[tokio::test]
async fn anthropic_usage_and_stop_reason_are_read_from_the_stream() {
    let body = usage_stream(
        r#"{"input_tokens":12,"cache_creation_input_tokens":1300,"cache_read_input_tokens":0,"output_tokens":1}"#,
        r#"{"stop_reason":"end_turn"},"usage":{"output_tokens":42}"#,
    );
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text(&body)])]).await;
    let p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
    let usage = usage_after(&p).await;
    assert_eq!(usage.input_tokens, Some(12));
    assert_eq!(
        usage.output_tokens,
        Some(42),
        "the final output count replaces the first"
    );
    assert_eq!(usage.cache_creation_input_tokens, Some(1300));
    assert_eq!(usage.cache_read_input_tokens, Some(0));
    assert_eq!(usage.stop_reason.as_deref(), Some("end_turn"));
    assert!(usage.headers_ms.is_some_and(|ms| ms >= 0.0));
}

#[tokio::test]
async fn anthropic_missing_usage_fields_stay_unreported() {
    let body = usage_stream(r#"{"input_tokens":5}"#, r#"{"stop_reason":"max_tokens"}"#);
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text(&body)])]).await;
    let p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
    let usage = usage_after(&p).await;
    assert_eq!(usage.input_tokens, Some(5));
    assert_eq!(usage.output_tokens, None);
    assert_eq!(usage.cache_read_input_tokens, None);
    assert_eq!(usage.cache_creation_input_tokens, None);
    assert_eq!(usage.stop_reason.as_deref(), Some("max_tokens"));

    let bare = format!("{MESSAGE_START}{MESSAGE_STOP}");
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text(&bare)])]).await;
    let p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
    let usage = usage_after(&p).await;
    assert_eq!(usage.input_tokens, None);
    assert_eq!(usage.stop_reason, None);
}

#[tokio::test]
async fn anthropic_ignores_malformed_usage_values() {
    let body = usage_stream(
        r#"{"input_tokens":"many","cache_read_input_tokens":-3,"output_tokens":null}"#,
        r#"{"stop_reason":null}"#,
    );
    let server = TestServer::start(vec![Canned::sse(vec![Piece::text(&body)])]).await;
    let p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
    let usage = usage_after(&p).await;
    assert_eq!(usage.input_tokens, None);
    assert_eq!(usage.cache_read_input_tokens, None);
    assert_eq!(usage.output_tokens, None);
    assert_eq!(usage.stop_reason, None);
}

#[tokio::test]
async fn openai_and_openrouter_ask_for_the_final_usage_chunk_but_local_servers_do_not() {
    for (vendor, path, asks) in [
        ("openai", "/v1", true),
        ("openrouter", "/api/v1", true),
        ("openai-compatible", "/v1", false),
        ("ollama", "/v1", false),
    ] {
        let server =
            TestServer::start(vec![Canned::sse(vec![Piece::text("data: [DONE]\n\n")])]).await;
        let base = format!("{}{path}", server.base);
        let c = if vendor == "ollama" {
            ModelConfig::default().with_base_url("ollama", &base)
        } else {
            cfg(vendor, &base)
        };
        let p = OpenAiCompatProvider::new(vendor, "m", &c).unwrap();
        drain(p.stream(request(false)).await.unwrap()).await;
        let body = server.captured()[0].json();
        if asks {
            assert_eq!(body["stream_options"]["include_usage"], true, "{vendor}");
        } else {
            assert!(body.get("stream_options").is_none(), "{vendor}");
        }
    }
}

#[tokio::test]
async fn openai_stop_reason_and_usage_are_recorded_when_reported() {
    let usage_chunk = "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":30,\"completion_tokens\":4,\"prompt_tokens_details\":{\"cached_tokens\":20}}}\n\n";
    let server = TestServer::start(vec![Canned::sse(vec![
        Piece::text(&chat_chunk("ok\n")),
        Piece::text(&finish_chunk("stop")),
        Piece::text(usage_chunk),
        Piece::text("data: [DONE]\n\n"),
    ])])
    .await;
    let p = OpenAiCompatProvider::new("openai", "m", &cfg("openai", &server.base)).unwrap();
    let usage = usage_after(&p).await;
    assert_eq!(usage.stop_reason.as_deref(), Some("stop"));
    assert_eq!(usage.input_tokens, Some(30));
    assert_eq!(usage.output_tokens, Some(4));
    assert_eq!(usage.cache_read_input_tokens, Some(20));
    assert_eq!(usage.cache_creation_input_tokens, None);

    let server = TestServer::start(vec![Canned::sse(vec![
        Piece::text(&chat_chunk("ok\n")),
        Piece::text(&finish_chunk("stop")),
        Piece::text("data: [DONE]\n\n"),
    ])])
    .await;
    let p = OpenAiCompatProvider::new("openai", "m", &cfg("openai", &server.base)).unwrap();
    let usage = usage_after(&p).await;
    assert_eq!(usage.input_tokens, None);
    assert_eq!(usage.stop_reason.as_deref(), Some("stop"));
}

fn warm_server() -> Canned {
    Canned {
        keep_alive: true,
        ..Canned::json(404, "{}")
    }
}

#[tokio::test]
async fn warm_up_opens_a_connection_once_and_is_skipped_while_recent() {
    let server = TestServer::start(vec![warm_server()]).await;
    let p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
    let first = p.warm_up().await;
    assert!(
        first.is_some_and(|ms| ms >= 0.0),
        "the first call reports connect time"
    );
    assert_eq!(
        p.warm_up().await,
        None,
        "a second call within the window is skipped"
    );
    let seen = server.captured();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "HEAD");
    assert_eq!(
        seen[0].header("x-api-key"),
        None,
        "the key is not sent by a warm-up"
    );
    assert_eq!(
        server.connections.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[tokio::test]
async fn warm_up_runs_again_once_the_connection_may_have_gone_stale() {
    let server = TestServer::start(vec![warm_server()]).await;
    let mut p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
    p.warm = WarmState::new(Duration::ZERO);
    assert!(p.warm_up().await.is_some());
    assert!(p.warm_up().await.is_some());
    assert_eq!(server.captured().len(), 2);
}

#[tokio::test]
async fn warm_up_is_skipped_right_after_a_real_request() {
    let server = TestServer::start(vec![Canned {
        keep_alive: true,
        ..Canned::sse(vec![Piece::text(MESSAGE_STOP)])
    }])
    .await;
    let p = AnthropicProvider::new("m", &cfg("anthropic", &server.base)).unwrap();
    drain(p.stream(request(false)).await.unwrap()).await;
    assert_eq!(p.warm_up().await, None);
    assert_eq!(server.captured().len(), 1);
}

#[tokio::test]
async fn a_failed_warm_up_is_harmless_and_does_not_mark_the_connection_fresh() {
    let p = AnthropicProvider::new("m", &cfg("anthropic", "http://127.0.0.1:1")).unwrap();
    assert_eq!(p.warm_up().await, None);
    assert!(!p.warm.is_recent());
}

#[tokio::test]
async fn openai_warm_up_uses_the_same_rules() {
    let server = TestServer::start(vec![warm_server()]).await;
    let p = OpenAiCompatProvider::new("openai", "m", &cfg("openai", &server.base)).unwrap();
    assert!(p.warm_up().await.is_some());
    assert_eq!(p.warm_up().await, None);
    assert_eq!(server.captured().len(), 1);
}

#[tokio::test]
async fn warm_up_and_requests_share_one_connection_across_turns_and_providers() {
    let reply = Canned {
        keep_alive: true,
        ..Canned::sse(vec![Piece::text(MESSAGE_STOP)])
    };
    let server = TestServer::start(vec![warm_server(), reply]).await;
    let c = cfg("anthropic", &server.base);
    let first = provider("anthropic:m", &c).unwrap();
    let second = provider("anthropic:m", &c).unwrap();
    assert!(first.warm_up().await.is_some());
    for p in [&first, &second, &first] {
        drain(p.stream(request(false)).await.unwrap()).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(server.captured().len(), 4);
    assert_eq!(
        server.connections.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the warm-up and three turns ride one kept-alive connection"
    );
}

#[tokio::test]
async fn a_first_request_waits_for_an_in_flight_warm_up_and_shares_its_connection() {
    for vendor in ["anthropic", "openai"] {
        let reply = Canned {
            keep_alive: true,
            ..Canned::sse(vec![
                Piece::text(MESSAGE_STOP),
                Piece::text("data: [DONE]\n\n"),
            ])
        };
        let server = TestServer::start(vec![warm_server(), reply]).await;
        let p = provider(&format!("{vendor}:m"), &cfg(vendor, &server.base)).unwrap();
        let (warm, text) = tokio::join!(p.warm_up(), async {
            drain(p.stream(request(false)).await.unwrap()).await
        });
        assert!(warm.is_some(), "{vendor}");
        drop(text);
        let seen = server.captured();
        assert_eq!(seen.len(), 2, "{vendor}");
        assert_eq!(seen[0].method, "HEAD", "{vendor}");
        assert_eq!(
            server.connections.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "{vendor}: the warm-up and the first request share one connection"
        );
    }
}

#[tokio::test]
async fn a_request_does_not_wait_longer_than_the_bound_for_a_stuck_warm_up() {
    let p = AnthropicProvider::new("m", &cfg("anthropic", "http://127.0.0.1:1")).unwrap();
    let guard = p.warm.begin();
    let started = std::time::Instant::now();
    p.warm.settle().await;
    let waited = started.elapsed();
    assert!(waited >= Duration::from_millis(250), "{waited:?}");
    assert!(waited < Duration::from_millis(1000), "{waited:?}");
    drop(guard);
    let started = std::time::Instant::now();
    p.warm.settle().await;
    assert!(started.elapsed() < Duration::from_millis(50));
}
