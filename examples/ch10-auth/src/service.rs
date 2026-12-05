//! 10.2 / 10.3 / 10.5 认证服务：注册、登录、刷新、登出、改密。
//!
//! 服务层负责编排：密码校验、JWT 签发、刷新令牌轮换、限流与错误收口。
//! handler 只做参数提取与响应包装。

use std::time::Duration;

use chrono::{Duration as ChronoDuration, Utc};
use uuid::Uuid;

use crate::{
    error::AppError,
    jwt::JwtKeys,
    limiter::LoginLimiter,
    model::{
        AuthResponse, AuthUser, ChangePasswordRequest, LoginRequest, PublicUser, RegisterRequest,
        Role, TokenPair, User, normalize_login, normalize_register,
    },
    password::PasswordService,
    repository::{AuthRepoError, AuthRepository},
    token::{generate_refresh_token, hash_refresh_token, sql_timestamp},
};

#[derive(Clone)]
pub struct AuthService {
    repo: AuthRepository,
    passwords: PasswordService,
    jwt: JwtKeys,
    limiter: LoginLimiter,
    refresh_ttl: Duration,
}

impl AuthService {
    pub fn new(
        repo: AuthRepository,
        passwords: PasswordService,
        jwt: JwtKeys,
        limiter: LoginLimiter,
        refresh_ttl: Duration,
    ) -> Self {
        Self {
            repo,
            passwords,
            jwt,
            limiter,
            refresh_ttl,
        }
    }

    pub fn jwt(&self) -> &JwtKeys {
        &self.jwt
    }

    pub async fn register(
        &self,
        tenant_id: Uuid,
        input: RegisterRequest,
    ) -> Result<AuthResponse, AppError> {
        let (email, password, display_name) =
            normalize_register(&input).map_err(AppError::InvalidParameter)?;
        let password_hash = self.passwords.hash(password).await?;
        let user = self
            .repo
            .create_user(
                tenant_id,
                &email,
                &password_hash,
                &display_name,
                Role::Member,
            )
            .await?;
        let tokens = self.issue_tokens(&user).await?;
        Ok(AuthResponse {
            user: PublicUser::from(&user),
            tokens,
        })
    }

    // ANCHOR: login
    pub async fn login(
        &self,
        tenant_id: Uuid,
        input: LoginRequest,
    ) -> Result<AuthResponse, AppError> {
        let (email, password) = normalize_login(&input).map_err(AppError::InvalidParameter)?;
        let key = format!("{tenant_id}:{email}");
        self.limiter.check(&key)?;

        let Some(user) = self.repo.find_by_email(tenant_id, &email).await? else {
            // 用户不存在也做一次等时校验，避免通过响应时间枚举账号。
            self.passwords.verify_dummy(password).await?;
            self.limiter.record_failure(&key);
            return Err(AppError::Unauthorized("invalid credentials".to_owned()));
        };

        let password_ok = self
            .passwords
            .verify(password, user.password_hash.clone())
            .await?;
        if user.disabled || !password_ok {
            self.limiter.record_failure(&key);
            return Err(AppError::Unauthorized("invalid credentials".to_owned()));
        }

        self.limiter.clear(&key);
        let tokens = self.issue_tokens(&user).await?;
        Ok(AuthResponse {
            user: PublicUser::from(&user),
            tokens,
        })
    }
    // ANCHOR_END: login

    // ANCHOR: refresh
    pub async fn refresh(&self, refresh_token: String) -> Result<AuthResponse, AppError> {
        let old_hash = hash_refresh_token(&refresh_token);
        let new_token = generate_refresh_token();
        let new_hash = hash_refresh_token(&new_token);
        let new_expires =
            sql_timestamp(Utc::now() + ChronoDuration::seconds(self.refresh_ttl.as_secs() as i64));

        let (user, _family_id) = match self
            .repo
            .rotate_refresh_token(&old_hash, &new_hash, &new_expires)
            .await
        {
            Ok(result) => result,
            Err(AuthRepoError::RefreshReused) => {
                tracing::warn!("refresh token reuse detected; family revoked");
                return Err(AppError::Unauthorized(
                    "invalid or expired refresh token".to_owned(),
                ));
            }
            Err(
                AuthRepoError::RefreshInvalid
                | AuthRepoError::RefreshExpired
                | AuthRepoError::NotFound,
            ) => {
                return Err(AppError::Unauthorized(
                    "invalid or expired refresh token".to_owned(),
                ));
            }
            Err(other) => return Err(other.into()),
        };

        let access_token = self.jwt.issue_access_token(&user)?;
        Ok(AuthResponse {
            user: PublicUser::from(&user),
            tokens: TokenPair {
                access_token,
                refresh_token: new_token,
                token_type: "Bearer",
                expires_in: self.jwt.access_ttl_secs(),
            },
        })
    }
    // ANCHOR_END: refresh

    pub async fn logout(&self, refresh_token: String) -> Result<(), AppError> {
        self.repo
            .revoke_family_by_token(&hash_refresh_token(&refresh_token))
            .await?;
        Ok(())
    }

    pub async fn change_password(
        &self,
        auth: AuthUser,
        input: ChangePasswordRequest,
    ) -> Result<(), AppError> {
        crate::model::validate_password(&input.new_password).map_err(AppError::InvalidParameter)?;
        let user = self
            .repo
            .find_by_id(auth.tenant_id, auth.user_id)
            .await?
            .ok_or_else(|| AppError::Unauthorized("user is no longer active".to_owned()))?;

        if !self
            .passwords
            .verify(input.current_password, user.password_hash.clone())
            .await?
        {
            return Err(AppError::Unauthorized(
                "current password is incorrect".to_owned(),
            ));
        }

        let new_hash = self.passwords.hash(input.new_password).await?;
        self.repo.update_password(user.id, &new_hash).await?;
        self.repo.revoke_all_for_user(user.id).await?;
        Ok(())
    }

    pub async fn me(&self, auth: AuthUser) -> Result<PublicUser, AppError> {
        self.repo
            .public_user(auth.tenant_id, auth.user_id)
            .await
            .map_err(Into::into)
    }

    pub async fn list_users(&self, auth: AuthUser) -> Result<Vec<PublicUser>, AppError> {
        self.repo
            .list_users(auth.tenant_id)
            .await
            .map_err(Into::into)
    }

    async fn issue_tokens(&self, user: &User) -> Result<TokenPair, AppError> {
        let access_token = self.jwt.issue_access_token(user)?;
        let refresh_token = generate_refresh_token();
        let refresh_hash = hash_refresh_token(&refresh_token);
        let expires_at =
            sql_timestamp(Utc::now() + ChronoDuration::seconds(self.refresh_ttl.as_secs() as i64));
        self.repo
            .insert_refresh_token(user.id, Uuid::new_v4(), &refresh_hash, &expires_at)
            .await?;
        Ok(TokenPair {
            access_token,
            refresh_token,
            token_type: "Bearer",
            expires_in: self.jwt.access_ttl_secs(),
        })
    }
}
