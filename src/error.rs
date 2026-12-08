use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    pub upstream_code: Option<i32>,
    pub details: Option<Box<Value>>,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            upstream_code: None,
            details: None,
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request_error", message)
    }

    pub fn upstream(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, "grok_agent_error", message)
    }

    pub fn from_protocol(code: i32, message: &str, data: Option<Value>) -> Self {
        let mut text = message.to_owned();
        if let Some(data) = data.as_ref().filter(|data| !data.is_null()) {
            let detail = data
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| data.to_string());
            if !detail.is_empty() && detail != text {
                text.push_str(": ");
                text.push_str(&detail);
            }
        }
        let mut error = if code == -32000 && message == "Authentication required" {
            Self::new(StatusCode::UNAUTHORIZED, "grok_auth_required", text)
        } else {
            Self::upstream(text)
        };
        error.upstream_code = Some(code);
        error.details = data.map(Box::new);
        error
    }

    pub fn from_agent(message: &str) -> Self {
        Self::upstream(message.chars().take(2000).collect::<String>())
    }

    pub fn body(&self) -> Value {
        let mut result =
            json!({"error": {"message": self.message, "type": self.code, "code": self.code}});
        if let Some(code) = self.upstream_code {
            result["error"]["upstream_code"] = json!(code);
        }
        if let Some(details) = &self.details {
            result["error"]["details"] = details.as_ref().clone();
        }
        result
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for ApiError {}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self.body())).into_response()
    }
}
