//! 9.2 HTTP 错误映射：把仓库错误与 sqlx 错误收口成统一信封。
//!
//! 业务码沿用全书约定：`1xxxx` 参数错误 / `2xxxx` 业务错误 /
//! `5xxxx` 内部或依赖错误。数据库细节只进日志，不返回给客户端。

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use serde_json::Value;

use crate::repository::RepoError;

// ANCHOR: envelope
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
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("invalid parameter: {0}")]
    InvalidParameter(String),

    #[error("resource not found: {0}")]
    NotFound(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("database unavailable")]
    Database(#[source] sqlx::Error),

    #[error("internal error: {0}")]
    Internal(String),
}

impl AppError {
    fn code(&self) -> u32 {
        match self {
            Self::InvalidParameter(_) => 10000,
            Self::NotFound(_) => 20001,
            Self::Conflict(_) => 20003,
            Self::Database(_) => 50002,
            Self::Internal(_) => 50000,
        }
    }

    fn status(&self) -> StatusCode {
        match self {
            Self::InvalidParameter(_) => StatusCode::BAD_REQUEST,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::Database(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl From<RepoError> for AppError {
    fn from(error: RepoError) -> Self {
        match error {
            RepoError::NotFound => Self::NotFound("task".to_owned()),
            RepoError::Conflict(message) => Self::Conflict(message),
            RepoError::InvalidCursor(message) => {
                Self::InvalidParameter(format!("invalid cursor: {message}"))
            }
            RepoError::Database(error) => Self::Database(error),
        }
    }
}
// ANCHOR_END: app_error

// ANCHOR: into_response
fn log_error_chain(error: &AppError) {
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
        log_error_chain(&self);
        let body = Json(ApiResponse::err(self.code(), self.to_string()));
        (self.status(), body).into_response()
    }
}
// ANCHOR_END: into_response

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_found_maps_to_404() {
        let error = AppError::from(RepoError::NotFound);
        assert_eq!(error.code(), 20001);
        assert_eq!(error.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn conflict_maps_to_409() {
        let error = AppError::from(RepoError::Conflict("version mismatch".to_owned()));
        assert_eq!(error.code(), 20003);
        assert_eq!(error.status(), StatusCode::CONFLICT);
    }

    #[test]
    fn invalid_cursor_maps_to_400() {
        let error = AppError::from(RepoError::InvalidCursor("bad".to_owned()));
        assert_eq!(error.code(), 10000);
        assert_eq!(error.status(), StatusCode::BAD_REQUEST);
    }
}
