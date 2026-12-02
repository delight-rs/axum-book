//! Ch 6 示例裁剪版 `AppError` 与统一响应信封。
//!
//! 完整版（错误分类、错误链、日志）见 `examples/ch05-response-and-error-handling`。
//! 本章为聚焦中间件只保留演示需要的三个变体，错误码分段约定与 Ch 5 完全一致：
//! `2xxxx` 业务错误 / `3xxxx` 认证授权 / `5xxxx` 内部错误。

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
/// 裁剪版 `AppError`：只保留本章中间件演示需要的三个变体。
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// 2xxxx 业务错误：请求触发了限流。
    #[error("rate limited: {0}")]
    RateLimited(String),

    /// 3xxxx 认证授权：请求未携带有效令牌。
    #[error("unauthorized: {0}")]
    Unauthorized(String),

    /// 5xxxx 内部错误。
    #[error("internal server error")]
    Internal,
}

impl AppError {
    /// 返回业务错误码。十位段（2/3/5）对应错误分类。
    fn code(&self) -> u32 {
        match self {
            AppError::RateLimited(_) => 20003,
            AppError::Unauthorized(_) => 30001,
            AppError::Internal => 50000,
        }
    }

    /// 返回对外暴露的 HTTP 状态码。
    fn status(&self) -> StatusCode {
        match self {
            AppError::RateLimited(_) => StatusCode::TOO_MANY_REQUESTS,
            AppError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            AppError::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}
// ANCHOR_END: app_error

// ANCHOR: into_response
impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        // 中间件拒绝请求时记一行日志，便于定位是哪一层拦下的。
        tracing::error!(error = %self, "request rejected by middleware");

        let body = Json(ApiResponse::err(self.code(), self.to_string()));
        (self.status(), body).into_response()
    }
}
// ANCHOR_END: into_response
