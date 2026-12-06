//! 认证相关 HTTP handler。

use application::auth::{AuthUser, LoginInput, RegisterInput};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};

use crate::{
    AppState, context,
    dto::{
        ActivateRequest, AuthResponse, LoginRequest, MessageData, PasswordResetConfirmRequest,
        PasswordResetRequest, RefreshRequest, RegisterRequest, UserResponse,
    },
    error::{ApiError, ApiResponse},
};

// ANCHOR: register_handler
pub async fn register(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<RegisterRequest>,
) -> Result<(StatusCode, Json<ApiResponse<UserResponse>>), ApiError> {
    let user = state
        .auth
        .register(RegisterInput {
            tenant_id: context::tenant_id(&headers)?,
            email: input.email,
            password: input.password,
            display_name: input.display_name,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(ApiResponse::ok(user.into()))))
}
// ANCHOR_END: register_handler

pub async fn activate(
    State(state): State<AppState>,
    Json(input): Json<ActivateRequest>,
) -> Result<Json<ApiResponse<MessageData>>, ApiError> {
    state.auth.activate(input.token).await?;
    Ok(Json(ApiResponse::ok(MessageData {
        message: "email verified",
    })))
}

// ANCHOR: login_handler
pub async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<LoginRequest>,
) -> Result<Json<ApiResponse<AuthResponse>>, ApiError> {
    let session = state
        .auth
        .login(LoginInput {
            tenant_id: context::tenant_id(&headers)?,
            email: input.email,
            password: input.password,
        })
        .await?;
    Ok(Json(ApiResponse::ok(session.into())))
}
// ANCHOR_END: login_handler

pub async fn refresh(
    State(state): State<AppState>,
    Json(input): Json<RefreshRequest>,
) -> Result<Json<ApiResponse<AuthResponse>>, ApiError> {
    let session = state.auth.refresh(input.refresh_token).await?;
    Ok(Json(ApiResponse::ok(session.into())))
}

pub async fn logout(
    State(state): State<AppState>,
    Json(input): Json<RefreshRequest>,
) -> Result<Json<ApiResponse<MessageData>>, ApiError> {
    state.auth.logout(input.refresh_token).await?;
    Ok(Json(ApiResponse::ok(MessageData {
        message: "logged out",
    })))
}

pub async fn request_password_reset(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<PasswordResetRequest>,
) -> Result<Json<ApiResponse<MessageData>>, ApiError> {
    state
        .auth
        .request_password_reset(context::tenant_id(&headers)?, input.email)
        .await?;
    Ok(Json(ApiResponse::ok(MessageData {
        message: "if the account exists, a reset email has been sent",
    })))
}

pub async fn reset_password(
    State(state): State<AppState>,
    Json(input): Json<PasswordResetConfirmRequest>,
) -> Result<Json<ApiResponse<MessageData>>, ApiError> {
    state
        .auth
        .reset_password(input.token, input.new_password)
        .await?;
    Ok(Json(ApiResponse::ok(MessageData {
        message: "password updated",
    })))
}

pub async fn me(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<ApiResponse<UserResponse>>, ApiError> {
    let user = state.auth.me(auth).await?;
    Ok(Json(ApiResponse::ok(user.into())))
}

pub async fn list_users(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<ApiResponse<Vec<UserResponse>>>, ApiError> {
    let users = state.auth.list_users(auth).await?;
    Ok(Json(ApiResponse::ok(
        users.into_iter().map(UserResponse::from).collect(),
    )))
}
