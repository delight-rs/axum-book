//! 10.2 / 10.3 / 10.4 用户、角色、请求与 JWT claims。
//!
//! 数据库里的 `User` 包含 `password_hash`，绝不直接序列化给客户端；
//! 对外统一使用 `PublicUser`。

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// 角色。JWT 中作为 claim 携带，数据库中以 snake_case 文本存储。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum Role {
    Admin,
    Member,
}

/// 数据库中的完整用户记录，只在仓库层与认证服务内部使用。
#[derive(Clone, sqlx::FromRow)]
pub struct User {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub email: String,
    pub password_hash: String,
    pub display_name: String,
    pub role: Role,
    pub disabled: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// 对外返回的用户视图。
#[derive(Debug, Clone, Serialize)]
pub struct PublicUser {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub email: String,
    pub display_name: String,
    pub role: Role,
    pub created_at: DateTime<Utc>,
}

impl From<&User> for PublicUser {
    fn from(user: &User) -> Self {
        Self {
            id: user.id,
            tenant_id: user.tenant_id,
            email: user.email.clone(),
            display_name: user.display_name.clone(),
            role: user.role,
            created_at: user.created_at,
        }
    }
}

#[derive(Deserialize)]
pub struct RegisterRequest {
    pub email: String,
    pub password: String,
    pub display_name: String,
}

#[derive(Deserialize)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
}

#[derive(Deserialize)]
pub struct RefreshRequest {
    pub refresh_token: String,
}

#[derive(Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

#[derive(Serialize)]
pub struct TokenPair {
    pub access_token: String,
    pub refresh_token: String,
    pub token_type: &'static str,
    /// access token 的剩余秒数。
    pub expires_in: u64,
}

#[derive(Serialize)]
pub struct AuthResponse {
    pub user: PublicUser,
    pub tokens: TokenPair,
}

// ANCHOR: claims
/// JWT 中携带的最小信息：身份、租户、角色与有效期。
/// 不要放密码、邮箱等可以变化或敏感的数据。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claims {
    /// 用户 ID。
    pub sub: Uuid,
    pub tenant_id: Uuid,
    pub role: Role,
    /// token 唯一 ID，便于审计与将来的撤销列表。
    pub jti: Uuid,
    pub iat: usize,
    pub exp: usize,
    pub iss: String,
    pub aud: String,
}
// ANCHOR_END: claims

/// 通过 `AuthUser` 提取器得到的已认证上下文。
#[derive(Debug, Clone, Copy)]
pub struct AuthUser {
    pub user_id: Uuid,
    pub tenant_id: Uuid,
    pub role: Role,
}

impl AuthUser {
    pub fn is_admin(&self) -> bool {
        self.role == Role::Admin
    }
}

/// 校验并规范化注册参数。
pub fn normalize_register(input: &RegisterRequest) -> Result<(String, String, String), String> {
    let email = normalize_email(&input.email)?;
    validate_password(&input.password)?;
    let display_name = input.display_name.trim().to_owned();
    if display_name.is_empty() || display_name.chars().count() > 50 {
        return Err("display_name must be between 1 and 50 characters".to_owned());
    }
    Ok((email, input.password.clone(), display_name))
}

pub fn normalize_login(input: &LoginRequest) -> Result<(String, String), String> {
    let email = normalize_email(&input.email)?;
    if input.password.is_empty() {
        return Err("password must not be empty".to_owned());
    }
    Ok((email, input.password.clone()))
}

pub fn validate_password(password: &str) -> Result<(), String> {
    let length = password.chars().count();
    if !(10..=128).contains(&length) {
        return Err("password must be between 10 and 128 characters".to_owned());
    }
    Ok(())
}

fn normalize_email(email: &str) -> Result<String, String> {
    let email = email.trim().to_lowercase();
    let valid = email.len() <= 254
        && email.contains('@')
        && !email.contains(char::is_whitespace)
        && !email.starts_with('@')
        && !email.ends_with('@');
    if !valid {
        return Err("email is not a valid address".to_owned());
    }
    Ok(email)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_is_normalized() {
        let input = RegisterRequest {
            email: "  Alice@Example.COM ".to_owned(),
            password: "correct horse battery".to_owned(),
            display_name: "Alice".to_owned(),
        };
        let (email, _, _) = normalize_register(&input).expect("valid");
        assert_eq!(email, "alice@example.com");
    }

    #[test]
    fn short_password_is_rejected() {
        assert!(validate_password("short").is_err());
        assert!(validate_password("long enough password").is_ok());
    }
}
