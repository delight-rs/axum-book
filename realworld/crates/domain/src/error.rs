//! 领域错误：只表达业务语义，不依赖 HTTP 状态码或数据库错误。

/// 领域校验或不变量失败。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// 输入字段不满足格式或长度要求。
    #[error("validation failed for {field}: {message}")]
    Validation {
        field: &'static str,
        message: String,
    },

    /// 输入格式合法，但违反业务规则。
    #[error("business rule violated: {0}")]
    Invariant(String),
}

impl Error {
    pub fn validation(field: &'static str, message: impl Into<String>) -> Self {
        Self::Validation {
            field,
            message: message.into(),
        }
    }

    pub fn invariant(message: impl Into<String>) -> Self {
        Self::Invariant(message.into())
    }
}
