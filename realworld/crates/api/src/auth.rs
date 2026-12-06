//! `AuthUser` 提取器与权限中间件。

use std::sync::Arc;

use application::auth::{AuthService, AuthUser};
use axum::{
    extract::{FromRequestParts, Request, State},
    http::{HeaderMap, header::AUTHORIZATION, request::Parts},
    middleware::Next,
    response::Response,
};

use crate::{AppState, error::ApiError};

pub async fn authenticate_headers(
    auth: &AuthService,
    headers: &HeaderMap,
) -> Result<AuthUser, ApiError> {
    let raw = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| ApiError::unauthorized("missing Authorization header"))?;
    let token = raw
        .strip_prefix("Bearer ")
        .ok_or_else(|| ApiError::unauthorized("expected Bearer token"))?;
    auth.authenticate(token).await.map_err(Into::into)
}

// ANCHOR: auth_user_extractor
impl FromRequestParts<AppState> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if let Some(auth) = parts.extensions.get::<AuthUser>() {
            return Ok(*auth);
        }
        authenticate_headers(&state.auth, &parts.headers).await
    }
}
// ANCHOR_END: auth_user_extractor

/// 权限中间件的独立状态；与 `AppState` 分开，便于复用同一中间件。
#[derive(Clone)]
pub struct PermissionState {
    pub auth: Arc<AuthService>,
    pub permission: &'static str,
}

impl PermissionState {
    pub fn new(auth: Arc<AuthService>, permission: &'static str) -> Self {
        Self { auth, permission }
    }
}

// ANCHOR: require_permission
pub async fn require_permission(
    State(state): State<PermissionState>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let auth = authenticate_headers(&state.auth, request.headers()).await?;
    if !state
        .auth
        .has_permission(auth.role, state.permission)
        .await?
    {
        return Err(ApiError::forbidden(format!(
            "missing permission: {}",
            state.permission
        )));
    }
    request.extensions_mut().insert(auth);
    Ok(next.run(request).await)
}
// ANCHOR_END: require_permission
