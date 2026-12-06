//! HTTP 请求与响应 DTO。

use application::auth::{AuthSession, UserProfile};
use domain::Project;
use serde::{Deserialize, Serialize};
use shared::to_rfc3339;
use uuid::Uuid;

#[derive(Debug, Deserialize)]
pub struct RegisterRequest {
    pub email: String,
    pub password: String,
    pub display_name: String,
}

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
}

#[derive(Debug, Deserialize)]
pub struct ActivateRequest {
    pub token: String,
}

#[derive(Debug, Deserialize)]
pub struct RefreshRequest {
    pub refresh_token: String,
}

#[derive(Debug, Deserialize)]
pub struct PasswordResetRequest {
    pub email: String,
}

#[derive(Debug, Deserialize)]
pub struct PasswordResetConfirmRequest {
    pub token: String,
    pub new_password: String,
}

#[derive(Debug, Serialize)]
pub struct UserResponse {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub email: String,
    pub display_name: String,
    pub role: &'static str,
    pub email_verified: bool,
    pub created_at: String,
}

impl From<UserProfile> for UserResponse {
    fn from(user: UserProfile) -> Self {
        Self {
            id: user.id,
            tenant_id: user.tenant_id,
            email: user.email,
            display_name: user.display_name,
            role: user.role.as_str(),
            email_verified: user.email_verified,
            created_at: to_rfc3339(user.created_at),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct TokenResponse {
    pub access_token: String,
    pub refresh_token: String,
    pub token_type: &'static str,
    pub expires_in: u64,
}

#[derive(Debug, Serialize)]
pub struct AuthResponse {
    pub user: UserResponse,
    pub tokens: TokenResponse,
}

impl From<AuthSession> for AuthResponse {
    fn from(session: AuthSession) -> Self {
        Self {
            user: session.user.into(),
            tokens: TokenResponse {
                access_token: session.access_token,
                refresh_token: session.refresh_token,
                token_type: "Bearer",
                expires_in: session.expires_in,
            },
        }
    }
}

#[derive(Debug, Serialize)]
pub struct MessageData {
    pub message: &'static str,
}

#[derive(Debug, Deserialize)]
pub struct CreateProjectRequest {
    pub name: String,
    pub description: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ProjectResponse {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub owner_id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl From<Project> for ProjectResponse {
    fn from(project: Project) -> Self {
        Self {
            id: project.id(),
            tenant_id: project.tenant_id(),
            owner_id: project.owner_id(),
            name: project.name().as_str().to_owned(),
            description: project.description().map(str::to_owned),
            created_at: to_rfc3339(project.created_at()),
            updated_at: to_rfc3339(project.updated_at()),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct HealthData {
    pub status: &'static str,
}

#[derive(Debug, Serialize)]
pub struct DeletedData {
    pub deleted: bool,
}
