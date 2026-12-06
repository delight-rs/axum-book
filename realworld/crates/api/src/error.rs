//! 响应信封与 HTTP 错误映射。

use application::{Error as ApplicationError, RepositoryError};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use domain::Error as DomainError;
use serde::Serialize;
use serde_json::Value;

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

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct ApiError(#[from] ApplicationError);

// ANCHOR: api_error_mapping
impl ApiError {
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self(ApplicationError::Domain(DomainError::validation(
            "request", message,
        )))
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self(ApplicationError::Forbidden(message.into()))
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self(ApplicationError::Unauthorized(message.into()))
    }

    fn code(&self) -> u32 {
        match &self.0 {
            ApplicationError::Domain(DomainError::Validation { .. }) => 10000,
            ApplicationError::Domain(DomainError::Invariant(_)) => 20002,
            ApplicationError::NotFound(_) => 20001,
            ApplicationError::Unauthorized(_) => 30001,
            ApplicationError::EmailNotVerified(_) => 30002,
            ApplicationError::Forbidden(_) => 30003,
            ApplicationError::TooManyRequests(_) => 30004,
            ApplicationError::Conflict(_) => 20003,
            ApplicationError::Repository(RepositoryError::NotFound) => 20001,
            ApplicationError::Repository(RepositoryError::Conflict(_)) => 20003,
            ApplicationError::Repository(RepositoryError::Unavailable(_)) => 50002,
            ApplicationError::Repository(RepositoryError::Unexpected(_)) => 50000,
            ApplicationError::Internal(_) => 50000,
        }
    }

    fn status(&self) -> StatusCode {
        match &self.0 {
            ApplicationError::Domain(DomainError::Validation { .. }) => StatusCode::BAD_REQUEST,
            ApplicationError::Domain(DomainError::Invariant(_)) => StatusCode::UNPROCESSABLE_ENTITY,
            ApplicationError::NotFound(_) => StatusCode::NOT_FOUND,
            ApplicationError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            ApplicationError::EmailNotVerified(_) => StatusCode::FORBIDDEN,
            ApplicationError::Forbidden(_) => StatusCode::FORBIDDEN,
            ApplicationError::TooManyRequests(_) => StatusCode::TOO_MANY_REQUESTS,
            ApplicationError::Conflict(_) => StatusCode::CONFLICT,
            ApplicationError::Repository(RepositoryError::NotFound) => StatusCode::NOT_FOUND,
            ApplicationError::Repository(RepositoryError::Conflict(_)) => StatusCode::CONFLICT,
            ApplicationError::Repository(RepositoryError::Unavailable(_)) => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            ApplicationError::Repository(RepositoryError::Unexpected(_)) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
            ApplicationError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    fn public_message(&self) -> String {
        match &self.0 {
            ApplicationError::Domain(DomainError::Validation { .. })
            | ApplicationError::Domain(DomainError::Invariant(_)) => self.0.to_string(),
            ApplicationError::NotFound(message)
            | ApplicationError::Conflict(message)
            | ApplicationError::Forbidden(message)
            | ApplicationError::Unauthorized(message)
            | ApplicationError::EmailNotVerified(message)
            | ApplicationError::TooManyRequests(message) => message.clone(),
            ApplicationError::Repository(RepositoryError::NotFound) => {
                "resource not found".to_owned()
            }
            ApplicationError::Repository(RepositoryError::Conflict(message)) => message.clone(),
            ApplicationError::Repository(RepositoryError::Unavailable(_)) => {
                "service unavailable".to_owned()
            }
            _ => "internal server error".to_owned(),
        }
    }
}
// ANCHOR_END: api_error_mapping

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status();
        if status.is_server_error() {
            tracing::error!(error = %self.0, "request failed");
        } else {
            tracing::warn!(error = %self.0, "request rejected");
        }

        let body = Json(ApiResponse::err(self.code(), self.public_message()));
        (status, body).into_response()
    }
}
