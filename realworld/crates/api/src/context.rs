//! 临时请求上下文：从请求头读取租户与用户。
//!
//! Ch 12 会把这里替换成经过认证的 `AuthUser` 提取器；当前实现只用于
//! Ch 11 的骨架联调，不能作为生产安全边界。

use axum::http::HeaderMap;
use uuid::Uuid;

use crate::error::ApiError;

pub fn tenant_id(headers: &HeaderMap) -> Result<Uuid, ApiError> {
    parse_uuid_header(headers, "x-tenant-id")
}

pub fn user_id(headers: &HeaderMap) -> Result<Uuid, ApiError> {
    parse_uuid_header(headers, "x-user-id")
}

fn parse_uuid_header(headers: &HeaderMap, name: &'static str) -> Result<Uuid, ApiError> {
    let raw = headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| ApiError::bad_request(format!("missing {name} header")))?;
    Uuid::parse_str(raw).map_err(|_| ApiError::bad_request(format!("{name} must be a UUID")))
}
