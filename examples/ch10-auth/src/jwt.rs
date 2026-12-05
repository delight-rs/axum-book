//! 10.3 JWT：签发、校验、过期、issuer/audience 与 `kid` 轮换。
//!
//! 示例使用 HS256 对称密钥：适合单服务；多服务/公开验签场景应换成
//! RS256/EdDSA，并把公钥分发给验证方。

use std::env;

use chrono::Utc;
use jsonwebtoken::{
    Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, decode_header, encode,
};
use uuid::Uuid;

use crate::{
    error::AppError,
    model::{Claims, User},
};

// ANCHOR: jwt_keys
// ANCHOR: jwt_key_material
#[derive(Clone)]
struct KeyMaterial {
    kid: String,
    secret: Vec<u8>,
}

/// 当前签名密钥 + 可选的上一把密钥。
///
/// 轮换时把旧密钥放进 `previous`，新 token 用 `current` 签；
/// 旧 token 在过期前仍能用 `previous` 验证，避免全量用户立刻掉线。
#[derive(Clone)]
pub struct JwtKeys {
    current: KeyMaterial,
    previous: Option<KeyMaterial>,
    issuer: String,
    audience: String,
    access_ttl_secs: u64,
}
// ANCHOR_END: jwt_key_material

impl JwtKeys {
    pub fn new(
        current_kid: impl Into<String>,
        current_secret: impl Into<Vec<u8>>,
        previous: Option<(String, Vec<u8>)>,
        issuer: impl Into<String>,
        audience: impl Into<String>,
        access_ttl_secs: u64,
    ) -> Self {
        Self {
            current: KeyMaterial {
                kid: current_kid.into(),
                secret: current_secret.into(),
            },
            previous: previous.map(|(kid, secret)| KeyMaterial { kid, secret }),
            issuer: issuer.into(),
            audience: audience.into(),
            access_ttl_secs,
        }
    }

    pub fn from_env() -> Self {
        let current_kid = env::var("JWT_CURRENT_KID").unwrap_or_else(|_| "k1".to_owned());
        let current_secret = env::var("JWT_CURRENT_SECRET")
            .unwrap_or_else(|_| "dev-only-secret-change-me-32-bytes!".to_owned())
            .into_bytes();
        let previous = match (
            env::var("JWT_PREVIOUS_KID").ok(),
            env::var("JWT_PREVIOUS_SECRET").ok(),
        ) {
            (Some(kid), Some(secret)) => Some((kid, secret.into_bytes())),
            _ => None,
        };
        Self::new(
            current_kid,
            current_secret,
            previous,
            env::var("JWT_ISSUER").unwrap_or_else(|_| "axum-book".to_owned()),
            env::var("JWT_AUDIENCE").unwrap_or_else(|_| "axum-book-api".to_owned()),
            env::var("JWT_ACCESS_TTL_SECS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(900),
        )
    }

    pub fn access_ttl_secs(&self) -> u64 {
        self.access_ttl_secs
    }

    /// 轮换：当前密钥变成上一把，新密钥开始签发。
    // ANCHOR: jwt_rotation
    pub fn rotated(&self, new_kid: impl Into<String>, new_secret: impl Into<Vec<u8>>) -> Self {
        Self {
            current: KeyMaterial {
                kid: new_kid.into(),
                secret: new_secret.into(),
            },
            previous: Some(self.current.clone()),
            issuer: self.issuer.clone(),
            audience: self.audience.clone(),
            access_ttl_secs: self.access_ttl_secs,
        }
    }
    // ANCHOR_END: jwt_rotation

    /// 签发 access token。`kid` 放在 header，验证方据此选择密钥。
    // ANCHOR: jwt_issue
    pub fn issue_access_token(&self, user: &User) -> Result<String, AppError> {
        let now = Utc::now().timestamp();
        let exp = now.saturating_add(self.access_ttl_secs as i64);
        let claims = Claims {
            sub: user.id,
            tenant_id: user.tenant_id,
            role: user.role,
            jti: Uuid::new_v4(),
            iat: now as usize,
            exp: exp as usize,
            iss: self.issuer.clone(),
            aud: self.audience.clone(),
        };

        let mut header = Header::new(Algorithm::HS256);
        header.kid = Some(self.current.kid.clone());
        encode(
            &header,
            &claims,
            &EncodingKey::from_secret(&self.current.secret),
        )
        .map_err(|_| AppError::Internal("failed to sign access token".to_owned()))
    }
    // ANCHOR_END: jwt_issue

    /// 校验 access token：签名、算法、issuer、audience、exp 与 kid。
    // ANCHOR: jwt_verify
    pub fn verify_access_token(&self, token: &str) -> Result<Claims, AppError> {
        let header = decode_header(token)
            .map_err(|_| AppError::Unauthorized("invalid or expired token".to_owned()))?;
        let kid = header
            .kid
            .as_deref()
            .ok_or_else(|| AppError::Unauthorized("token has no kid".to_owned()))?;
        let key = self
            .key_for(kid)
            .ok_or_else(|| AppError::Unauthorized("unknown signing key".to_owned()))?;

        let mut validation = Validation::new(Algorithm::HS256);
        validation.set_issuer(&[self.issuer.as_str()]);
        validation.set_audience(&[self.audience.as_str()]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        validation.leeway = 5;
        validation.validate_exp = true;

        decode::<Claims>(token, &DecodingKey::from_secret(&key.secret), &validation)
            .map(|data| data.claims)
            .map_err(|_| AppError::Unauthorized("invalid or expired token".to_owned()))
    }
    // ANCHOR_END: jwt_verify

    fn key_for(&self, kid: &str) -> Option<&KeyMaterial> {
        if self.current.kid == kid {
            return Some(&self.current);
        }
        self.previous.as_ref().filter(|key| key.kid == kid)
    }
}
// ANCHOR_END: jwt_keys

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::model::Role;

    fn user() -> User {
        let now = Utc::now();
        User {
            id: Uuid::new_v4(),
            tenant_id: Uuid::new_v4(),
            email: "alice@example.com".to_owned(),
            password_hash: "$argon2id$dummy".to_owned(),
            display_name: "Alice".to_owned(),
            role: Role::Member,
            disabled: false,
            created_at: now,
            updated_at: now,
        }
    }

    fn keys() -> JwtKeys {
        JwtKeys::new(
            "k1",
            "test-secret-at-least-32-bytes-long!",
            None,
            "axum-book-test",
            "axum-book-api-test",
            900,
        )
    }

    #[test]
    fn issue_and_verify_round_trip() {
        let user = user();
        let token = keys().issue_access_token(&user).expect("issue");
        let claims = keys().verify_access_token(&token).expect("verify");
        assert_eq!(claims.sub, user.id);
        assert_eq!(claims.tenant_id, user.tenant_id);
        assert_eq!(claims.role, Role::Member);
    }

    #[test]
    fn previous_key_still_verifies_after_rotation() {
        let user = user();
        let old_keys = keys();
        let old_token = old_keys.issue_access_token(&user).expect("issue");
        let new_keys = old_keys.rotated("k2", "new-secret-at-least-32-bytes-long!");
        assert!(new_keys.verify_access_token(&old_token).is_ok());
    }

    #[test]
    fn unknown_kid_is_rejected() {
        let user = user();
        let keys = keys();
        let claims = Claims {
            sub: user.id,
            tenant_id: user.tenant_id,
            role: user.role,
            jti: Uuid::new_v4(),
            iat: Utc::now().timestamp() as usize,
            exp: (Utc::now().timestamp() + 60) as usize,
            iss: "axum-book-test".to_owned(),
            aud: "axum-book-api-test".to_owned(),
        };
        let mut header = Header::new(Algorithm::HS256);
        header.kid = Some("unknown".to_owned());
        let token = encode(
            &header,
            &claims,
            &EncodingKey::from_secret(b"test-secret-at-least-32-bytes-long!"),
        )
        .expect("encode");
        assert!(keys.verify_access_token(&token).is_err());
    }
}
