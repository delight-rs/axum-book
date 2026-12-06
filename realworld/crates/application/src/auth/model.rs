//! 认证用例的输入、输出与共享类型。

use domain::{Role, User};
use shared::Timestamp;
use uuid::Uuid;

pub struct RegisterInput {
    pub tenant_id: Uuid,
    pub email: String,
    pub password: String,
    pub display_name: String,
}

pub struct LoginInput {
    pub tenant_id: Uuid,
    pub email: String,
    pub password: String,
}

#[derive(Debug, Clone)]
pub struct UserProfile {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub email: String,
    pub display_name: String,
    pub role: Role,
    pub email_verified: bool,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone)]
pub struct AuthSession {
    pub user: UserProfile,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: u64,
}

/// 通过 access token 解析出的请求身份；角色来自数据库，而不是 token 快照。
// ANCHOR: auth_user
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthUser {
    pub user_id: Uuid,
    pub tenant_id: Uuid,
    pub role: Role,
}
// ANCHOR_END: auth_user

#[derive(Debug, Clone)]
pub struct AccessClaims {
    pub user_id: Uuid,
    pub tenant_id: Uuid,
    pub role: Role,
    pub token_version: u32,
    pub jti: Uuid,
    pub issued_at: i64,
    pub expires_at: i64,
}

/// 用户表 + 认证相关列的组合；领域 `User` 只承载业务字段。
// ANCHOR: stored_user
#[derive(Clone)]
pub struct StoredUser {
    pub user: User,
    pub email_verified_at: Option<Timestamp>,
    pub token_version: u32,
    pub failed_login_attempts: u32,
    pub locked_until: Option<Timestamp>,
}

impl StoredUser {
    pub fn email_verified(&self) -> bool {
        self.email_verified_at.is_some()
    }

    pub fn locked_until(&self, now: Timestamp) -> Option<Timestamp> {
        self.locked_until.filter(|until| *until > now)
    }

    pub fn profile(&self) -> UserProfile {
        UserProfile {
            id: self.user.id(),
            tenant_id: self.user.tenant_id(),
            email: self.user.email().as_str().to_owned(),
            display_name: self.user.display_name().as_str().to_owned(),
            role: self.user.role(),
            email_verified: self.email_verified(),
            created_at: self.user.created_at(),
        }
    }
}
// ANCHOR_END: stored_user

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountTokenKind {
    EmailVerification,
    PasswordReset,
}

impl AccountTokenKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EmailVerification => "email_verification",
            Self::PasswordReset => "password_reset",
        }
    }
}

pub struct AuditEntry {
    pub tenant_id: Uuid,
    pub actor_id: Option<Uuid>,
    pub action: String,
    pub target_type: Option<String>,
    pub target_id: Option<Uuid>,
    pub metadata: Option<String>,
    pub created_at: Timestamp,
}
