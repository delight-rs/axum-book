//! 应用错误：把领域错误与仓库错误收口为用例层可表达的类型。

use crate::ports::RepositoryError;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Domain(#[from] domain::Error),

    #[error(transparent)]
    Repository(#[from] RepositoryError),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("unauthorized: {0}")]
    Unauthorized(String),

    #[error("email not verified: {0}")]
    EmailNotVerified(String),

    #[error("too many requests: {0}")]
    TooManyRequests(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("internal error: {0}")]
    Internal(String),
}
