//! 10.4 HTTP 错误与响应信封。
//!
//! 认证失败统一返回 401 与 `30001`，授权失败返回 403 与 `30003`；
//! 对外不区分“用户不存在”和“密码错误”，避免账号枚举。

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use serde_json::Value;

use crate::repository::AuthRepoError;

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

    #[error("unauthorized: {0}")]
    Unauthorized(String),

    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("resource not found: {0}")]
    NotFound(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("too many requests: {0}")]
    TooManyRequests(String),

    #[error("database unavailable")]
    Database(#[source] sqlx::Error),

    #[error("internal error: {0}")]
    Internal(String),
}

impl AppError {
    fn code(&self) -> u32 {
        match self {
            Self::InvalidParameter(_) => 10000,
            Self::Unauthorized(_) => 30001,
            Self::Forbidden(_) => 30003,
            Self::NotFound(_) => 20001,
            Self::Conflict(_) => 20003,
            Self::TooManyRequests(_) => 30004,
            Self::Database(_) => 50002,
            Self::Internal(_) => 50000,
        }
    }

    fn status(&self) -> StatusCode {
        match self {
            Self::InvalidParameter(_) => StatusCode::BAD_REQUEST,
            Self::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::TooManyRequests(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::Database(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl From<AuthRepoError> for AppError {
    fn from(error: AuthRepoError) -> Self {
        match error {
            AuthRepoError::NotFound => Self::NotFound("user".to_owned()),
            AuthRepoError::Conflict(message) => Self::Conflict(message),
            AuthRepoError::RefreshInvalid
            | AuthRepoError::RefreshExpired
            | AuthRepoError::RefreshReused => {
                Self::Unauthorized("invalid or expired refresh token".to_owned())
            }
            AuthRepoError::Database(error) => Self::Database(error),
        }
    }
}

impl From<sqlx::Error> for AppError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

impl From<tokio::task::JoinError> for AppError {
    fn from(error: tokio::task::JoinError) -> Self {
        Self::Internal(format!("blocking task failed: {error}"))
    }
}
// ANCHOR_END: app_error

// ANCHOR: into_response
impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let status = self.status();
        if status.is_server_error() {
            tracing::error!(error = %self, "request failed");
        } else {
            tracing::warn!(error = %self, "request rejected");
        }

        let body = Json(ApiResponse::err(self.code(), self.to_string()));
        (status, body).into_response()
    }
}
// ANCHOR_END: into_response

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unauthorized_maps_to_401() {
        let error = AppError::Unauthorized("missing token".to_owned());
        assert_eq!(error.code(), 30001);
        assert_eq!(error.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn forbidden_maps_to_403() {
        let error = AppError::Forbidden("admin required".to_owned());
        assert_eq!(error.code(), 30003);
        assert_eq!(error.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn rate_limit_maps_to_429() {
        let error = AppError::TooManyRequests("locked".to_owned());
        assert_eq!(error.code(), 30004);
        assert_eq!(error.status(), StatusCode::TOO_MANY_REQUESTS);
    }
}
