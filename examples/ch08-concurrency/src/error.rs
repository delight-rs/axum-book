//! Ch 8 使用的 `AppError` 与统一响应信封。
//!
//! 完整版见 `examples/ch05-response-and-error-handling`。
//! 本章只保留并发、限流与优雅停机演示需要的变体，错误码分段与全书一致：
//! `1xxxx` 参数错误 / `2xxxx` 业务错误 / `3xxxx` 认证授权 / `5xxxx` 内部错误。

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use serde_json::Value;

// ANCHOR: envelope
/// 全书统一的响应信封：`code` 业务码、`message` 人类可读信息、`data` 载荷。
#[derive(Debug, Serialize)]
pub struct ApiResponse<T> {
    pub code: u32,
    pub message: String,
    pub data: T,
}

impl<T> ApiResponse<T> {
    pub fn ok(data: T) -> Self {
        Self {
            code: 0,
            message: "ok".to_owned(),
            data,
        }
    }
}

impl ApiResponse<Value> {
    /// 构造错误信封，`data` 固定为 `null`。
    pub fn err(code: u32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: Value::Null,
        }
    }
}
// ANCHOR_END: envelope

// ANCHOR: app_error
/// 裁剪版 `AppError`：并发演示需要的四个变体。
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// 1xxxx 参数错误。
    #[error("invalid parameter: {0}")]
    InvalidParameter(String),

    /// 2xxxx 业务错误：客户端请求过于频繁。
    #[error("too many requests: {0}")]
    TooManyRequests(String),

    /// 5xxxx 内部错误：下游容量不足或依赖关闭。
    #[error("service overloaded: {0}")]
    Overloaded(String),

    /// 5xxxx 内部错误：任务失败、panic 等不可恢复问题。
    #[error("internal error: {0}")]
    Internal(String),
}

impl AppError {
    /// 返回业务错误码。十位段（1/2/5）对应错误分类。
    fn code(&self) -> u32 {
        match self {
            Self::InvalidParameter(_) => 10000,
            Self::TooManyRequests(_) => 20002,
            Self::Overloaded(_) => 50002,
            Self::Internal(_) => 50000,
        }
    }

    /// 返回对外暴露的 HTTP 状态码。
    fn status(&self) -> StatusCode {
        match self {
            Self::InvalidParameter(_) => StatusCode::BAD_REQUEST,
            Self::TooManyRequests(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::Overloaded(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}
// ANCHOR_END: app_error

// ANCHOR: from_join_error
/// `spawn_blocking` 的任务 panic 或运行时关闭都会返回 `JoinError`。
/// 对外的响应只说明内部失败，具体原因保留在日志里。
impl From<tokio::task::JoinError> for AppError {
    fn from(error: tokio::task::JoinError) -> Self {
        Self::Internal(format!("blocking task failed: {error}"))
    }
}
// ANCHOR_END: from_join_error

// ANCHOR: into_response
impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        tracing::error!(error = %self, "request failed");

        // 对外只暴露安全的 message；内部细节只出现在日志里。
        let body = Json(ApiResponse::err(self.code(), self.to_string()));
        (self.status(), body).into_response()
    }
}
// ANCHOR_END: into_response

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limit_maps_to_429() {
        let error = AppError::TooManyRequests("busy".to_owned());
        assert_eq!(error.code(), 20002);
        assert_eq!(error.status(), StatusCode::TOO_MANY_REQUESTS);
    }

    #[test]
    fn overload_maps_to_503() {
        let error = AppError::Overloaded("pool exhausted".to_owned());
        assert_eq!(error.code(), 50002);
        assert_eq!(error.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}
