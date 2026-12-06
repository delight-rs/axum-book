//! 未认证端点的租户上下文。
//!
//! 注册、登录、密码重置请求需要租户 ID 定位数据；已认证端点一律从
//! `AuthUser` 获取租户，不再信任请求头。
//!
//! `user_id` 保留给 Ch 11 的临时头示例；Ch 12 及之后的已认证路由不再使用它。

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
