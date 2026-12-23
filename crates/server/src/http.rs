//! 薄いHTTPの層。守り、振り分け、本文、時間の上限。決まりはすべて [`crate::guards`]、
//! [`crate::tasks`]、[`crate::agent`] にある。

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, Limited, StreamBody};
use hyper::body::Incoming;
use hyper::header::{self, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::agent::Agent;
use crate::errors::{ApiError, ErrorCode};
use crate::events::sse_stream;
use crate::guards::{self, BadTokens, MAX_BODY};
use crate::tasks::parse_task_request;
use crate::token::Token;

pub type Body = BoxBody<Bytes, Infallible>;

/// どのリクエストの処理も共有するもの。
pub struct Ctx {
    pub port: u16,
    pub token: Token,
    pub agent: Arc<Agent>,
    pub bad_tokens: Mutex<BadTokens>,
    pub heartbeat: Duration,
    pub request_timeout: Duration,
    pub shutdown: watch::Receiver<bool>,
}

fn json_response(status: StatusCode, body: &Value) -> Response<Body> {
    let mut r = Response::new(Full::new(Bytes::from(body.to_string())).boxed());
    *r.status_mut() = status;
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn error_response(e: &ApiError) -> Response<Body> {
    json_response(e.status(), &e.body())
}

/// 1つのリクエスト。守りを通してから振り分ける。
pub async fn handle(
    ctx: Arc<Ctx>,
    peer: SocketAddr,
    req: Request<Incoming>,
) -> Result<Response<Body>, Infallible> {
    if let Err(e) = guards::check_head(&req, ctx.port, &ctx.token) {
        if e.code == ErrorCode::Unauthorized {
            let delay = ctx
                .bad_tokens
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .failed(peer.ip(), Instant::now());
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
        }
        return Ok(error_response(&e));
    }
    let path = req.uri().path().to_owned();
    let method = req.method().clone();
    if method == Method::GET && path == "/v1/events" {
        return Ok(events(&ctx));
    }
    // 待つ指示は指示と同じだけかかりうる。ほかはリクエストの時間の上限に従う(本文を読む時間も含む)。
    let limit = ctx.request_timeout;
    let routed = tokio::time::timeout(limit, route(&ctx, method, &path, req)).await;
    let response = match routed {
        Ok(Ok(Routed::Done(r))) => r,
        Ok(Ok(Routed::Wait(fut))) => fut.await,
        Ok(Err(e)) => error_response(&e),
        Err(_) => error_response(&ApiError::new(ErrorCode::Timeout)),
    };
    Ok(response)
}

type WaitFuture = std::pin::Pin<Box<dyn std::future::Future<Output = Response<Body>> + Send>>;

/// 応答か、終わったときに答える `wait: true` の指示(リクエストの時間の上限の外)。
enum Routed {
    Done(Response<Body>),
    Wait(WaitFuture),
}

async fn route(
    ctx: &Arc<Ctx>,
    method: Method,
    path: &str,
    req: Request<Incoming>,
) -> Result<Routed, ApiError> {
    let ok = |v: Value| Ok(Routed::Done(json_response(StatusCode::OK, &v)));
    match (&method, path) {
        (&Method::GET, "/v1/health") => ok(json!({ "ok": true, "version": crate::VERSION })),
        (&Method::GET, "/v1/status") => ok(ctx.agent.status()),
        (&Method::POST, "/v1/stop") => {
            read_body(req).await?;
            ok(json!({ "stopped": ctx.agent.stop() }))
        }
        (&Method::POST, "/v1/heard/cancel") => {
            read_body(req).await?;
            ctx.agent.forget_heard();
            ok(json!({ "ok": true }))
        }
        (&Method::POST, "/v1/heard/preview") => {
            let body = read_body(req).await?;
            ok(json!({ "judging": ctx.agent.preview_heard(&parse_preview(&body)?) }))
        }
        (&Method::POST, "/v1/prepare") => {
            read_body(req).await?;
            ok(json!({ "preparing": ctx.agent.prepare() }))
        }
        (&Method::POST, "/v1/confirm") => {
            let body = read_body(req).await?;
            let (id, approve) = parse_confirm(&body)?;
            ok(json!({ "answered": ctx.agent.answer_confirm(id, approve) }))
        }
        (&Method::POST, "/v1/tasks") => {
            let body = read_body(req).await?;
            let task = parse_task_request(&body)?;
            if task.wait {
                let agent = Arc::clone(&ctx.agent);
                return Ok(Routed::Wait(Box::pin(async move {
                    match agent.submit(task).await {
                        Ok((status, v)) => json_response(status, &v),
                        Err(e) => error_response(&e),
                    }
                })));
            }
            let (status, v) = ctx.agent.submit(task).await?;
            Ok(Routed::Done(json_response(status, &v)))
        }
        (&Method::GET, p) if p.starts_with("/v1/tasks/") => {
            let id = p.trim_start_matches("/v1/tasks/");
            match ctx.agent.task(id) {
                Some(v) => ok(v),
                None => Err(ApiError::new(ErrorCode::NotFound)),
            }
        }
        _ => Err(ApiError::new(ErrorCode::NotFound)),
    }
}

/// `POST /v1/heard/preview` の本文 `{"text": "…"}`。文の決まりは `POST /v1/tasks` と同じ。
fn parse_preview(body: &[u8]) -> Result<String, ApiError> {
    Ok(parse_task_request(body)?.text)
}

/// `POST /v1/confirm` の本文 `{"id": 1, "approve": true}`。`approve` は真偽値だけを認める。
fn parse_confirm(body: &[u8]) -> Result<(u64, bool), ApiError> {
    let v: Value =
        serde_json::from_slice(body).map_err(|_| ApiError::invalid("本文がJSONとして読めない"))?;
    let id = v
        .get("id")
        .and_then(Value::as_u64)
        .ok_or_else(|| ApiError::invalid("id が数ではない"))?;
    let approve = v
        .get("approve")
        .and_then(Value::as_bool)
        .ok_or_else(|| ApiError::invalid("approve が true でも false でもない"))?;
    Ok((id, approve))
}

/// 本文。[`MAX_BODY`] バイトまで(読みながら数える)。
async fn read_body(req: Request<Incoming>) -> Result<Bytes, ApiError> {
    match Limited::new(req.into_body(), MAX_BODY).collect().await {
        Ok(c) => Ok(c.to_bytes()),
        Err(e) if e.is::<http_body_util::LengthLimitError>() => {
            Err(ApiError::new(ErrorCode::TooLarge))
        }
        Err(_) => Err(ApiError::invalid("本文を読めなかった")),
    }
}

/// `GET /v1/events`。
fn events(ctx: &Ctx) -> Response<Body> {
    let Some(sub) = ctx.agent.hub().subscribe() else {
        return error_response(&ApiError::new(ErrorCode::TooMany));
    };
    let stream = sse_stream(sub, ctx.heartbeat, ctx.shutdown.clone());
    let mut r = Response::new(BodyExt::boxed(StreamBody::new(stream)));
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}
