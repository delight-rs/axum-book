//! Ch 7 使用的 `AppError` 与统一响应信封。
//!
//! 完整版见 `examples/ch05-response-and-error-handling`。
//! 本章只保留配置、状态与存储演示需要的变体，错误码分段与全书一致：
//! `1xxxx` 参数错误 / `2xxxx` 业务错误 / `3xxxx` 认证授权 / `5xxxx` 内部错误。

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use serde_json::Value;

use crate::storage::StorageError;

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
/// 裁剪版 `AppError`：配置与状态演示需要的四个变体。
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// 1xxxx 参数错误。
    #[error("invalid parameter: {0}")]
    InvalidParameter(String),

    /// 2xxxx 业务错误。
    #[error("resource not found: {0}")]
    NotFound(String),

    /// 3xxxx 认证授权。
    #[error("forbidden: {0}")]
    Forbidden(String),

    /// 5xxxx 上游依赖失败，保留原始 `StorageError` 作为错误来源。
    #[error("upstream service unavailable")]
    Upstream(#[source] StorageError),
}

impl AppError {
    /// 返回业务错误码。十位段（1/2/3/5）对应错误分类。
    fn code(&self) -> u32 {
        match self {
            Self::InvalidParameter(_) => 10000,
            Self::NotFound(_) => 20001,
            Self::Forbidden(_) => 30003,
            Self::Upstream(_) => 50001,
        }
    }

    /// 返回对外暴露的 HTTP 状态码。
    fn status(&self) -> StatusCode {
        match self {
            Self::InvalidParameter(_) => StatusCode::BAD_REQUEST,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::Upstream(_) => StatusCode::BAD_GATEWAY,
        }
    }
}
// ANCHOR_END: app_error

// ANCHOR: from_storage_error
/// 把存储层错误翻译成业务错误。
///
/// 「记录不存在」是业务结果，映射为 2xxxx 的 `NotFound`；
/// 连接失败等依赖故障映射为 5xxxx 的 `Upstream`。
impl From<StorageError> for AppError {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::NotFound(id) => Self::NotFound(format!("task {id}")),
            other => Self::Upstream(other),
        }
    }
}
// ANCHOR_END: from_storage_error

// ANCHOR: into_response
/// 沿 `source` 链把每一层错误都记进日志，避免只看最外层丢失上下文。
fn log_error(error: &AppError) {
    let mut chain = Vec::new();
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(error) = current {
        chain.push(error.to_string());
        current = error.source();
    }
    tracing::error!(error_chain = ?chain, "request failed");
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        log_error(&self);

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
    fn missing_task_maps_to_not_found() {
        let error: AppError = StorageError::NotFound(7).into();
        assert!(matches!(error, AppError::NotFound(_)));
        assert_eq!(error.code(), 20001);
        assert_eq!(error.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn unavailable_storage_maps_to_upstream() {
        let error: AppError = StorageError::Unavailable("down".to_owned()).into();
        assert!(matches!(error, AppError::Upstream(_)));
        assert_eq!(error.code(), 50001);
        assert_eq!(error.status(), StatusCode::BAD_GATEWAY);
    }
}
