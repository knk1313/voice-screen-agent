//! 断ったリクエストの本文 `{ "error": { "code", "message" } }`。メッセージは docs/API.md の
//! 短い日本語。`not_ready` には `problems` も付く。

use hyper::StatusCode;
use serde_json::{Value, json};

use crate::agent::Problem;

/// docs/API.md のエラーコード。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCode {
    Unauthorized,
    Forbidden,
    NotFound,
    Timeout,
    Busy,
    TooLarge,
    UnsupportedMediaType,
    Invalid,
    TooMany,
    NotReady,
}

impl ErrorCode {
    pub fn status(self) -> StatusCode {
        match self {
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::Forbidden => StatusCode::FORBIDDEN,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::Timeout => StatusCode::REQUEST_TIMEOUT,
            Self::Busy => StatusCode::CONFLICT,
            Self::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::UnsupportedMediaType => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Self::Invalid => StatusCode::UNPROCESSABLE_ENTITY,
            Self::TooMany => StatusCode::TOO_MANY_REQUESTS,
            Self::NotReady => StatusCode::SERVICE_UNAVAILABLE,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Unauthorized => "unauthorized",
            Self::Forbidden => "forbidden",
            Self::NotFound => "not_found",
            Self::Timeout => "timeout",
            Self::Busy => "busy",
            Self::TooLarge => "too_large",
            Self::UnsupportedMediaType => "unsupported_media_type",
            Self::Invalid => "invalid",
            Self::TooMany => "too_many",
            Self::NotReady => "not_ready",
        }
    }

    /// 人に見せる既定のメッセージ。
    pub fn message(self) -> &'static str {
        match self {
            Self::Unauthorized => "トークンがないか、違います",
            Self::Forbidden => "この呼び出しは受け付けません",
            Self::NotFound => "見つかりません",
            Self::Timeout => "時間内に読み終えられませんでした",
            Self::Busy => "ほかの指示を実行中です",
            Self::TooLarge => "本文が大きすぎます",
            Self::UnsupportedMediaType => "Content-Type は application/json にしてください",
            Self::Invalid => "本文の形が違います",
            Self::TooMany => "接続が多すぎます",
            Self::NotReady => "指示を受けられる状態ではありません",
        }
    }
}

/// 断ったリクエスト。トークンもキーも持たない。メッセージは決まった文か、本文の形の説明。
#[derive(Clone, Debug, PartialEq)]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
    pub problems: Vec<Problem>,
}

impl ApiError {
    pub fn new(code: ErrorCode) -> Self {
        Self {
            code,
            message: code.message().to_owned(),
            problems: Vec::new(),
        }
    }

    /// 独自のメッセージを持つ `invalid`。
    pub fn invalid(message: &str) -> Self {
        Self {
            message: message.to_owned(),
            ..Self::new(ErrorCode::Invalid)
        }
    }

    pub fn not_ready(problems: Vec<Problem>) -> Self {
        Self {
            problems,
            ..Self::new(ErrorCode::NotReady)
        }
    }

    pub fn status(&self) -> StatusCode {
        self.code.status()
    }

    pub fn body(&self) -> Value {
        let mut error = json!({ "code": self.code.code(), "message": self.message });
        if !self.problems.is_empty()
            && let Some(map) = error.as_object_mut()
        {
            map.insert(
                "problems".to_owned(),
                Value::Array(self.problems.iter().map(Problem::json).collect()),
            );
        }
        json!({ "error": error })
    }
}

impl From<ErrorCode> for ApiError {
    fn from(code: ErrorCode) -> Self {
        Self::new(code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_code_has_its_status_and_a_japanese_message() {
        let table = [
            (ErrorCode::Unauthorized, 401, "unauthorized"),
            (ErrorCode::Forbidden, 403, "forbidden"),
            (ErrorCode::NotFound, 404, "not_found"),
            (ErrorCode::Timeout, 408, "timeout"),
            (ErrorCode::Busy, 409, "busy"),
            (ErrorCode::TooLarge, 413, "too_large"),
            (
                ErrorCode::UnsupportedMediaType,
                415,
                "unsupported_media_type",
            ),
            (ErrorCode::Invalid, 422, "invalid"),
            (ErrorCode::TooMany, 429, "too_many"),
            (ErrorCode::NotReady, 503, "not_ready"),
        ];
        for (code, status, name) in table {
            assert_eq!(code.status().as_u16(), status);
            assert_eq!(code.code(), name);
            assert!(!code.message().is_ascii(), "{name}");
        }
        assert_eq!(ErrorCode::Busy.message(), "ほかの指示を実行中です");
    }

    #[test]
    fn the_body_has_code_and_message_and_problems_only_when_set() {
        let e = ApiError::new(ErrorCode::Busy);
        assert_eq!(
            e.body(),
            json!({ "error": { "code": "busy", "message": "ほかの指示を実行中です" } })
        );
        let p = Problem {
            code: "missing_key",
            message: "APIキーが設定されていません".into(),
            fix: None,
        };
        let body = ApiError::not_ready(vec![p]).body();
        assert_eq!(body["error"]["code"], "not_ready");
        assert_eq!(body["error"]["problems"][0]["code"], "missing_key");
    }
}
