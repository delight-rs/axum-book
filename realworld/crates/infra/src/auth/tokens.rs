//! JWT access token 与不透明 token 工具。
//!
//! access token 使用 HS256；多服务场景可替换为 RS256/EdDSA，
//! 应用层只依赖 `TokenService` trait。

use application::auth::{AccessClaims, TokenError, TokenService};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use domain::{Role, User};
use jsonwebtoken::{
    Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, decode_header, encode,
};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[derive(Clone)]
pub struct JwtTokenService {
    kid: String,
    secret: Vec<u8>,
    issuer: String,
    audience: String,
    access_ttl_secs: u64,
}

impl JwtTokenService {
    pub fn new(
        kid: impl Into<String>,
        secret: impl Into<Vec<u8>>,
        issuer: impl Into<String>,
        audience: impl Into<String>,
        access_ttl_secs: u64,
    ) -> Self {
        Self {
            kid: kid.into(),
            secret: secret.into(),
            issuer: issuer.into(),
            audience: audience.into(),
            access_ttl_secs,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Claims {
    sub: Uuid,
    tenant_id: Uuid,
    role: String,
    ver: u32,
    jti: Uuid,
    iat: usize,
    exp: usize,
    iss: String,
    aud: String,
}

impl TokenService for JwtTokenService {
    // ANCHOR: issue_access
    fn issue_access(&self, user: &User, token_version: u32) -> Result<String, TokenError> {
        let now = shared::now().timestamp();
        let exp = now.saturating_add(self.access_ttl_secs as i64);
        let claims = Claims {
            sub: user.id(),
            tenant_id: user.tenant_id(),
            role: user.role().as_str().to_owned(),
            ver: token_version,
            jti: Uuid::new_v4(),
            iat: now as usize,
            exp: exp as usize,
            iss: self.issuer.clone(),
            aud: self.audience.clone(),
        };
        let mut header = Header::new(Algorithm::HS256);
        header.kid = Some(self.kid.clone());
        encode(&header, &claims, &EncodingKey::from_secret(&self.secret))
            .map_err(|_| TokenError::Invalid)
    }
    // ANCHOR_END: issue_access

    // ANCHOR: verify_access
    fn verify_access(&self, token: &str) -> Result<AccessClaims, TokenError> {
        let header = decode_header(token).map_err(|_| TokenError::Invalid)?;
        if header.kid.as_deref() != Some(self.kid.as_str()) {
            return Err(TokenError::Invalid);
        }

        let mut validation = Validation::new(Algorithm::HS256);
        validation.set_issuer(&[self.issuer.as_str()]);
        validation.set_audience(&[self.audience.as_str()]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        validation.leeway = 5;
        validation.validate_exp = true;

        let data = decode::<Claims>(token, &DecodingKey::from_secret(&self.secret), &validation)
            .map_err(|_| TokenError::Invalid)?;

        Ok(AccessClaims {
            user_id: data.claims.sub,
            tenant_id: data.claims.tenant_id,
            role: Role::parse(&data.claims.role).map_err(|_| TokenError::Invalid)?,
            token_version: data.claims.ver,
            jti: data.claims.jti,
            issued_at: data.claims.iat as i64,
            expires_at: data.claims.exp as i64,
        })
    }
    // ANCHOR_END: verify_access

    fn generate_opaque(&self) -> String {
        let mut bytes = [0_u8; 32];
        OsRng.fill_bytes(&mut bytes);
        URL_SAFE_NO_PAD.encode(bytes)
    }

    fn hash_opaque(&self, token: &str) -> String {
        URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()))
    }

    fn access_ttl_secs(&self) -> u64 {
        self.access_ttl_secs
    }
}

#[cfg(test)]
mod tests {
    use domain::{DisplayName, Email, NewUser, User};
    use shared::now;

    use super::*;

    fn user() -> User {
        User::new(
            NewUser {
                tenant_id: Uuid::new_v4(),
                email: Email::parse("alice@example.com").expect("email"),
                password_hash: "argon2id-hash".to_owned(),
                display_name: DisplayName::parse("Alice").expect("name"),
                role: Role::Member,
            },
            now(),
        )
        .expect("user")
    }

    fn service() -> JwtTokenService {
        JwtTokenService::new(
            "k1",
            "test-secret-at-least-32-bytes-long!",
            "axum-book-test",
            "axum-book-api-test",
            900,
        )
    }

    #[test]
    fn issue_and_verify_round_trip() {
        let user = user();
        let token = service().issue_access(&user, 3).expect("issue");
        let claims = service().verify_access(&token).expect("verify");
        assert_eq!(claims.user_id, user.id());
        assert_eq!(claims.tenant_id, user.tenant_id());
        assert_eq!(claims.role, Role::Member);
        assert_eq!(claims.token_version, 3);
    }

    #[test]
    fn unknown_kid_is_rejected() {
        let user = user();
        let token = service().issue_access(&user, 0).expect("issue");
        let other = JwtTokenService::new(
            "k2",
            "another-secret-at-least-32-bytes!",
            "axum-book-test",
            "axum-book-api-test",
            900,
        );
        assert!(other.verify_access(&token).is_err());
    }

    #[test]
    fn opaque_tokens_are_random_and_hashed() {
        let service = service();
        let first = service.generate_opaque();
        let second = service.generate_opaque();
        assert_ne!(first, second);
        assert_eq!(service.hash_opaque(&first), service.hash_opaque(&first));
        assert_ne!(service.hash_opaque(&first), first);
    }
}
