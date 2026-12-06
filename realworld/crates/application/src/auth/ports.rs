//! 认证端口：仓库、密码哈希、token 与通知器都通过 trait 注入。

use std::time::Duration;

use async_trait::async_trait;
use domain::{Role, User};
use shared::Timestamp;
use uuid::Uuid;

use super::model::{AccessClaims, AccountTokenKind, AuditEntry, StoredUser};

#[derive(Debug, thiserror::Error)]
pub enum AuthRepoError {
    #[error("record not found")]
    NotFound,

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("refresh token is invalid")]
    RefreshInvalid,

    #[error("refresh token expired")]
    RefreshExpired,

    #[error("refresh token reuse detected")]
    RefreshReused,

    #[error("account token is invalid")]
    AccountTokenInvalid,

    #[error("account token expired")]
    AccountTokenExpired,

    #[error("account locked until {until}")]
    Locked { until: Timestamp },

    #[error("database unavailable: {0}")]
    Unavailable(String),

    #[error("unexpected repository error: {0}")]
    Unexpected(String),
}

#[async_trait]
pub trait AuthRepository: Send + Sync {
    async fn insert_user(&self, user: &User) -> Result<(), AuthRepoError>;

    async fn find_by_email(
        &self,
        tenant_id: Uuid,
        email: &str,
    ) -> Result<Option<StoredUser>, AuthRepoError>;

    async fn find_by_id(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
    ) -> Result<Option<StoredUser>, AuthRepoError>;

    async fn find_by_id_any_tenant(
        &self,
        user_id: Uuid,
    ) -> Result<Option<StoredUser>, AuthRepoError>;

    async fn list_by_tenant(&self, tenant_id: Uuid) -> Result<Vec<StoredUser>, AuthRepoError>;

    async fn set_email_verified(&self, user_id: Uuid, now: Timestamp) -> Result<(), AuthRepoError>;

    async fn record_login_failure(
        &self,
        user_id: Uuid,
        attempts: u32,
        locked_until: Option<Timestamp>,
        now: Timestamp,
    ) -> Result<(), AuthRepoError>;

    async fn record_login_success(
        &self,
        user_id: Uuid,
        now: Timestamp,
    ) -> Result<(), AuthRepoError>;

    /// 更新密码、递增 `token_version`，并吊销该用户全部刷新令牌。
    async fn reset_password(
        &self,
        user_id: Uuid,
        password_hash: &str,
        now: Timestamp,
    ) -> Result<(), AuthRepoError>;

    async fn insert_refresh_token(
        &self,
        user_id: Uuid,
        family_id: Uuid,
        token_hash: &str,
        expires_at: Timestamp,
    ) -> Result<(), AuthRepoError>;

    async fn rotate_refresh_token(
        &self,
        old_hash: &str,
        new_hash: &str,
        new_expires_at: Timestamp,
    ) -> Result<StoredUser, AuthRepoError>;

    async fn revoke_refresh_family(&self, token_hash: &str) -> Result<Option<Uuid>, AuthRepoError>;

    async fn revoke_all_refresh_for_user(&self, user_id: Uuid) -> Result<(), AuthRepoError>;

    async fn insert_account_token(
        &self,
        user_id: Uuid,
        kind: AccountTokenKind,
        token_hash: &str,
        expires_at: Timestamp,
    ) -> Result<(), AuthRepoError>;

    /// 原子消费一次性 token，返回所属用户。
    async fn consume_account_token(
        &self,
        token_hash: &str,
        kind: AccountTokenKind,
        now: Timestamp,
    ) -> Result<Uuid, AuthRepoError>;

    async fn permissions_for_role(&self, role: Role) -> Result<Vec<String>, AuthRepoError>;

    async fn append_audit(&self, entry: &AuditEntry) -> Result<(), AuthRepoError>;
}

#[derive(Debug, thiserror::Error)]
pub enum TokenError {
    #[error("invalid or expired token")]
    Invalid,
}

pub trait TokenService: Send + Sync {
    fn issue_access(&self, user: &User, token_version: u32) -> Result<String, TokenError>;

    fn verify_access(&self, token: &str) -> Result<AccessClaims, TokenError>;

    fn generate_opaque(&self) -> String;

    fn hash_opaque(&self, token: &str) -> String;

    fn access_ttl_secs(&self) -> u64;
}

#[derive(Debug, thiserror::Error)]
pub enum HashError {
    #[error("password hashing failed: {0}")]
    Failed(String),
}

#[async_trait]
pub trait PasswordHasher: Send + Sync {
    async fn hash(&self, password: String) -> Result<String, HashError>;

    async fn verify(&self, password: String, hash: String) -> Result<bool, HashError>;

    /// 用户不存在时执行一次等时校验，降低通过响应时间枚举账号的可能性。
    async fn verify_dummy(&self, password: String) -> Result<(), HashError>;
}

#[derive(Debug, Clone)]
pub struct ActivationNotice {
    pub tenant_id: Uuid,
    pub user_id: Uuid,
    pub email: String,
    pub token: String,
    pub expires_at: Timestamp,
}

#[derive(Debug, Clone)]
pub struct PasswordResetNotice {
    pub tenant_id: Uuid,
    pub user_id: Uuid,
    pub email: String,
    pub token: String,
    pub expires_at: Timestamp,
}

#[derive(Debug, thiserror::Error)]
pub enum NotifyError {
    #[error("notification failed: {0}")]
    Failed(String),
}

#[async_trait]
pub trait Notifier: Send + Sync {
    async fn send_activation(&self, notice: ActivationNotice) -> Result<(), NotifyError>;

    async fn send_password_reset(&self, notice: PasswordResetNotice) -> Result<(), NotifyError>;
}

#[derive(Debug, Clone)]
pub struct AuthConfig {
    pub refresh_ttl: Duration,
    pub activation_ttl: Duration,
    pub password_reset_ttl: Duration,
    pub max_failed_attempts: u32,
    pub lockout: Duration,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            refresh_ttl: Duration::from_secs(30 * 24 * 60 * 60),
            activation_ttl: Duration::from_secs(24 * 60 * 60),
            password_reset_ttl: Duration::from_secs(60 * 60),
            max_failed_attempts: 5,
            lockout: Duration::from_secs(15 * 60),
        }
    }
}
