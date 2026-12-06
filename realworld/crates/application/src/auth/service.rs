//! 认证用例：注册、激活、登录、刷新、登出、改密与鉴权查询。

use std::sync::Arc;

use domain::{DisplayName, Email, NewUser, Role, User};
use shared::{add_seconds, now};
use uuid::Uuid;

use crate::{
    Error,
    auth::{
        model::{
            AccountTokenKind, AuditEntry, AuthSession, AuthUser, LoginInput, RegisterInput,
            StoredUser, UserProfile,
        },
        ports::{
            ActivationNotice, AuthConfig, AuthRepoError, AuthRepository, HashError, Notifier,
            NotifyError, PasswordHasher, PasswordResetNotice, TokenError, TokenService,
        },
    },
    ports::RepositoryError,
};

#[derive(Clone)]
pub struct AuthService {
    repo: Arc<dyn AuthRepository>,
    passwords: Arc<dyn PasswordHasher>,
    tokens: Arc<dyn TokenService>,
    notifier: Arc<dyn Notifier>,
    config: AuthConfig,
}

impl AuthService {
    pub fn new(
        repo: Arc<dyn AuthRepository>,
        passwords: Arc<dyn PasswordHasher>,
        tokens: Arc<dyn TokenService>,
        notifier: Arc<dyn Notifier>,
        config: AuthConfig,
    ) -> Self {
        Self {
            repo,
            passwords,
            tokens,
            notifier,
            config,
        }
    }

    // ANCHOR: register
    pub async fn register(&self, input: RegisterInput) -> Result<UserProfile, Error> {
        let email = Email::parse(input.email)?;
        let display_name = DisplayName::parse(input.display_name)?;
        validate_password(&input.password)?;

        let password_hash = self
            .passwords
            .hash(input.password)
            .await
            .map_err(map_hash)?;
        let user = User::new(
            NewUser {
                tenant_id: input.tenant_id,
                email,
                password_hash,
                display_name,
                role: Role::Member,
            },
            now(),
        )?;
        self.repo.insert_user(&user).await?;

        let token = self.tokens.generate_opaque();
        let expires_at = add_seconds(now(), self.config.activation_ttl.as_secs() as i64);
        self.repo
            .insert_account_token(
                user.id(),
                AccountTokenKind::EmailVerification,
                &self.tokens.hash_opaque(&token),
                expires_at,
            )
            .await?;
        self.notifier
            .send_activation(ActivationNotice {
                tenant_id: user.tenant_id(),
                user_id: user.id(),
                email: user.email().as_str().to_owned(),
                token,
                expires_at,
            })
            .await
            .map_err(map_notify)?;
        self.audit(
            user.tenant_id(),
            Some(user.id()),
            "auth.register",
            user.id(),
        )
        .await;

        Ok(profile_of(&user, false))
    }
    // ANCHOR_END: register

    pub async fn activate(&self, token: String) -> Result<(), Error> {
        let now = now();
        let user_id = self
            .repo
            .consume_account_token(
                &self.tokens.hash_opaque(&token),
                AccountTokenKind::EmailVerification,
                now,
            )
            .await?;
        self.repo.set_email_verified(user_id, now).await?;
        self.audit_for_user(user_id, "auth.activate").await;
        Ok(())
    }

    // ANCHOR: login
    pub async fn login(&self, input: LoginInput) -> Result<AuthSession, Error> {
        let email = Email::parse(input.email)?;
        let now = now();
        let Some(stored) = self
            .repo
            .find_by_email(input.tenant_id, email.as_str())
            .await?
        else {
            self.passwords
                .verify_dummy(input.password)
                .await
                .map_err(map_hash)?;
            self.audit(input.tenant_id, None, "auth.login.failed", Uuid::nil())
                .await;
            return Err(Error::Unauthorized("invalid credentials".to_owned()));
        };

        if let Some(until) = stored.locked_until(now) {
            let retry = (until - now).num_seconds().max(1);
            return Err(Error::TooManyRequests(format!(
                "account locked; retry in {retry}s"
            )));
        }

        let password_ok = self
            .passwords
            .verify(input.password, stored.user.password_hash().to_owned())
            .await
            .map_err(map_hash)?;

        if stored.user.is_disabled() || stored.user.deleted_at().is_some() || !password_ok {
            self.record_failure(&stored, now).await?;
            return Err(Error::Unauthorized("invalid credentials".to_owned()));
        }

        if !stored.email_verified() {
            return Err(Error::EmailNotVerified(
                "please activate your email before logging in".to_owned(),
            ));
        }

        self.repo
            .record_login_success(stored.user.id(), now)
            .await?;
        self.audit(
            stored.user.tenant_id(),
            Some(stored.user.id()),
            "auth.login.success",
            stored.user.id(),
        )
        .await;
        self.issue_session(&stored, now).await
    }
    // ANCHOR_END: login

    // ANCHOR: refresh
    pub async fn refresh(&self, refresh_token: String) -> Result<AuthSession, Error> {
        let now = now();
        let new_token = self.tokens.generate_opaque();
        let expires_at = add_seconds(now, self.config.refresh_ttl.as_secs() as i64);
        let stored = self
            .repo
            .rotate_refresh_token(
                &self.tokens.hash_opaque(&refresh_token),
                &self.tokens.hash_opaque(&new_token),
                expires_at,
            )
            .await?;
        if stored.user.is_disabled()
            || stored.user.deleted_at().is_some()
            || !stored.email_verified()
        {
            return Err(Error::Unauthorized("user is no longer active".to_owned()));
        }
        self.audit(
            stored.user.tenant_id(),
            Some(stored.user.id()),
            "auth.refresh",
            stored.user.id(),
        )
        .await;
        self.build_session(&stored, new_token)
    }
    // ANCHOR_END: refresh

    pub async fn logout(&self, refresh_token: String) -> Result<(), Error> {
        let user_id = self
            .repo
            .revoke_refresh_family(&self.tokens.hash_opaque(&refresh_token))
            .await?;
        if let Some(user_id) = user_id {
            self.audit_for_user(user_id, "auth.logout").await;
        }
        Ok(())
    }

    /// 校验 access token，并读取数据库中的最新角色、token 版本与账号状态。
    // ANCHOR: authenticate
    pub async fn authenticate(&self, access_token: &str) -> Result<AuthUser, Error> {
        let claims = self
            .tokens
            .verify_access(access_token)
            .map_err(|_| Error::Unauthorized("invalid or expired token".to_owned()))?;
        let stored = self
            .repo
            .find_by_id(claims.tenant_id, claims.user_id)
            .await?
            .ok_or_else(|| Error::Unauthorized("user is no longer active".to_owned()))?;

        if stored.token_version != claims.token_version
            || stored.user.is_disabled()
            || stored.user.deleted_at().is_some()
            || !stored.email_verified()
        {
            return Err(Error::Unauthorized(
                "token has been revoked or account is inactive".to_owned(),
            ));
        }

        Ok(AuthUser {
            user_id: stored.user.id(),
            tenant_id: stored.user.tenant_id(),
            role: stored.user.role(),
        })
    }
    // ANCHOR_END: authenticate

    pub async fn me(&self, auth: AuthUser) -> Result<UserProfile, Error> {
        let stored = self
            .repo
            .find_by_id(auth.tenant_id, auth.user_id)
            .await?
            .ok_or_else(|| Error::Unauthorized("user is no longer active".to_owned()))?;
        Ok(stored.profile())
    }

    pub async fn list_users(&self, auth: AuthUser) -> Result<Vec<UserProfile>, Error> {
        let users = self.repo.list_by_tenant(auth.tenant_id).await?;
        Ok(users.iter().map(StoredUser::profile).collect())
    }

    pub async fn has_permission(&self, role: Role, permission: &str) -> Result<bool, Error> {
        let permissions = self.repo.permissions_for_role(role).await?;
        Ok(permissions.iter().any(|item| item == permission))
    }

    // ANCHOR: request_password_reset
    pub async fn request_password_reset(
        &self,
        tenant_id: Uuid,
        email: String,
    ) -> Result<(), Error> {
        let email = Email::parse(email)?;
        let Some(stored) = self.repo.find_by_email(tenant_id, email.as_str()).await? else {
            return Ok(());
        };
        if stored.user.is_disabled() || stored.user.deleted_at().is_some() {
            return Ok(());
        }

        let token = self.tokens.generate_opaque();
        let expires_at = add_seconds(now(), self.config.password_reset_ttl.as_secs() as i64);
        self.repo
            .insert_account_token(
                stored.user.id(),
                AccountTokenKind::PasswordReset,
                &self.tokens.hash_opaque(&token),
                expires_at,
            )
            .await?;
        self.notifier
            .send_password_reset(PasswordResetNotice {
                tenant_id: stored.user.tenant_id(),
                user_id: stored.user.id(),
                email: stored.user.email().as_str().to_owned(),
                token,
                expires_at,
            })
            .await
            .map_err(map_notify)?;
        self.audit(
            stored.user.tenant_id(),
            Some(stored.user.id()),
            "auth.password_reset.requested",
            stored.user.id(),
        )
        .await;
        Ok(())
    }
    // ANCHOR_END: request_password_reset

    // ANCHOR: reset_password
    pub async fn reset_password(&self, token: String, new_password: String) -> Result<(), Error> {
        validate_password(&new_password)?;
        let password_hash = self.passwords.hash(new_password).await.map_err(map_hash)?;
        let now = now();
        let user_id = self
            .repo
            .consume_account_token(
                &self.tokens.hash_opaque(&token),
                AccountTokenKind::PasswordReset,
                now,
            )
            .await?;
        self.repo
            .reset_password(user_id, &password_hash, now)
            .await?;
        self.audit_for_user(user_id, "auth.password_reset.completed")
            .await;
        Ok(())
    }
    // ANCHOR_END: reset_password

    // ANCHOR: record_failure
    async fn record_failure(
        &self,
        stored: &StoredUser,
        now: shared::Timestamp,
    ) -> Result<(), Error> {
        let attempts = stored.failed_login_attempts.saturating_add(1);
        let locked_until = if attempts >= self.config.max_failed_attempts {
            Some(add_seconds(now, self.config.lockout.as_secs() as i64))
        } else {
            None
        };
        self.repo
            .record_login_failure(stored.user.id(), attempts, locked_until, now)
            .await?;
        self.audit(
            stored.user.tenant_id(),
            Some(stored.user.id()),
            "auth.login.failed",
            stored.user.id(),
        )
        .await;
        Ok(())
    }
    // ANCHOR_END: record_failure

    async fn issue_session(
        &self,
        stored: &StoredUser,
        now: shared::Timestamp,
    ) -> Result<AuthSession, Error> {
        let refresh_token = self.tokens.generate_opaque();
        let family_id = Uuid::new_v4();
        let expires_at = add_seconds(now, self.config.refresh_ttl.as_secs() as i64);
        self.repo
            .insert_refresh_token(
                stored.user.id(),
                family_id,
                &self.tokens.hash_opaque(&refresh_token),
                expires_at,
            )
            .await?;
        self.build_session(stored, refresh_token)
    }

    fn build_session(
        &self,
        stored: &StoredUser,
        refresh_token: String,
    ) -> Result<AuthSession, Error> {
        let access_token = self
            .tokens
            .issue_access(&stored.user, stored.token_version)
            .map_err(|_| Error::Internal("failed to issue access token".to_owned()))?;
        Ok(AuthSession {
            user: stored.profile(),
            access_token,
            refresh_token,
            expires_in: self.tokens.access_ttl_secs(),
        })
    }

    async fn audit(&self, tenant_id: Uuid, actor_id: Option<Uuid>, action: &str, target_id: Uuid) {
        let _ = self
            .repo
            .append_audit(&AuditEntry {
                tenant_id,
                actor_id,
                action: action.to_owned(),
                target_type: Some("user".to_owned()),
                target_id: Some(target_id),
                metadata: None,
                created_at: now(),
            })
            .await;
    }

    async fn audit_for_user(&self, user_id: Uuid, action: &str) {
        if let Ok(Some(stored)) = self.repo.find_by_id_any_tenant(user_id).await {
            self.audit(stored.user.tenant_id(), Some(user_id), action, user_id)
                .await;
        }
    }
}

fn profile_of(user: &User, email_verified: bool) -> UserProfile {
    UserProfile {
        id: user.id(),
        tenant_id: user.tenant_id(),
        email: user.email().as_str().to_owned(),
        display_name: user.display_name().as_str().to_owned(),
        role: user.role(),
        email_verified,
        created_at: user.created_at(),
    }
}

fn validate_password(password: &str) -> Result<(), Error> {
    let length = password.chars().count();
    if !(10..=128).contains(&length) {
        return Err(Error::Domain(domain::Error::validation(
            "password",
            "must be between 10 and 128 characters",
        )));
    }
    Ok(())
}

fn map_hash(error: HashError) -> Error {
    Error::Internal(error.to_string())
}

fn map_notify(error: NotifyError) -> Error {
    Error::Internal(error.to_string())
}

impl From<AuthRepoError> for Error {
    fn from(error: AuthRepoError) -> Self {
        match error {
            AuthRepoError::NotFound => Self::NotFound("user".to_owned()),
            AuthRepoError::Conflict(message) => Self::Conflict(message),
            AuthRepoError::RefreshInvalid
            | AuthRepoError::RefreshExpired
            | AuthRepoError::RefreshReused
            | AuthRepoError::AccountTokenInvalid
            | AuthRepoError::AccountTokenExpired => {
                Self::Unauthorized("invalid or expired token".to_owned())
            }
            AuthRepoError::Locked { until } => {
                Self::TooManyRequests(format!("account locked until {until}"))
            }
            AuthRepoError::Unavailable(message) => {
                Self::Repository(RepositoryError::Unavailable(message))
            }
            AuthRepoError::Unexpected(message) => {
                Self::Repository(RepositoryError::Unexpected(message))
            }
        }
    }
}

impl From<TokenError> for Error {
    fn from(_: TokenError) -> Self {
        Self::Unauthorized("invalid or expired token".to_owned())
    }
}
