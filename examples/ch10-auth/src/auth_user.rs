//! 10.4 认证提取器与授权中间件。
//!
//! `AuthUser` 从 `Authorization: Bearer <JWT>` 解析身份；
//! `require_admin` 在路由层做角色检查，避免每个 handler 重复写判断。

use axum::{
    extract::{FromRequestParts, Request},
    http::{header::AUTHORIZATION, request::Parts},
    middleware::Next,
    response::Response,
};
use uuid::Uuid;

use crate::{
    AppState,
    error::AppError,
    model::{AuthUser, Claims},
};

// ANCHOR: auth_user_extractor
impl FromRequestParts<AppState> for AuthUser {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let header = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| AppError::Unauthorized("missing Authorization header".to_owned()))?;
        let token = header
            .strip_prefix("Bearer ")
            .ok_or_else(|| AppError::Unauthorized("expected Bearer token".to_owned()))?;

        let claims: Claims = state
            .service()
            .jwt()
            .verify_access_token(token)
            .map_err(|_| AppError::Unauthorized("invalid or expired token".to_owned()))?;

        // 如果客户端同时带了 X-Tenant-Id，必须与 token 中的租户一致。
        if let Some(tenant) = parts
            .headers
            .get("x-tenant-id")
            .and_then(|value| value.to_str().ok())
        {
            let tenant = Uuid::parse_str(tenant)
                .map_err(|_| AppError::InvalidParameter("X-Tenant-Id must be a UUID".to_owned()))?;
            if tenant != claims.tenant_id {
                return Err(AppError::Forbidden(
                    "tenant header does not match token".to_owned(),
                ));
            }
        }

        Ok(AuthUser {
            user_id: claims.sub,
            tenant_id: claims.tenant_id,
            role: claims.role,
        })
    }
}
// ANCHOR_END: auth_user_extractor

// ANCHOR: require_admin
/// 路由级管理员校验：认证失败由 `AuthUser` 返回 401，角色不足返回 403。
pub async fn require_admin(
    auth: AuthUser,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    if !auth.is_admin() {
        return Err(AppError::Forbidden("admin role required".to_owned()));
    }
    Ok(next.run(request).await)
}
// ANCHOR_END: require_admin
