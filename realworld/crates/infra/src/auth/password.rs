//! Argon2id 密码哈希。CPU/内存密集计算放到 blocking 线程池。

use application::auth::{HashError, PasswordHasher};
use argon2::{
    Argon2,
    password_hash::{
        PasswordHash, PasswordHasher as _, PasswordVerifier, SaltString, rand_core::OsRng,
    },
};
use async_trait::async_trait;

#[derive(Clone)]
pub struct Argon2PasswordHasher {
    dummy_hash: String,
}

impl Argon2PasswordHasher {
    pub fn new() -> Result<Self, HashError> {
        Ok(Self {
            dummy_hash: hash_sync("dummy-password-for-timing")?,
        })
    }
}

#[async_trait]
impl PasswordHasher for Argon2PasswordHasher {
    async fn hash(&self, password: String) -> Result<String, HashError> {
        tokio::task::spawn_blocking(move || hash_sync(&password))
            .await
            .map_err(|error| HashError::Failed(error.to_string()))?
    }

    async fn verify(&self, password: String, hash: String) -> Result<bool, HashError> {
        tokio::task::spawn_blocking(move || verify_sync(&password, &hash))
            .await
            .map_err(|error| HashError::Failed(error.to_string()))?
    }

    async fn verify_dummy(&self, password: String) -> Result<(), HashError> {
        let _ = self.verify(password, self.dummy_hash.clone()).await?;
        Ok(())
    }
}

fn hash_sync(password: &str) -> Result<String, HashError> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|error| HashError::Failed(error.to_string()))
}

fn verify_sync(password: &str, hash: &str) -> Result<bool, HashError> {
    let parsed = PasswordHash::new(hash)
        .map_err(|error| HashError::Failed(format!("invalid stored hash: {error}")))?;
    match Argon2::default().verify_password(password.as_bytes(), &parsed) {
        Ok(()) => Ok(true),
        Err(argon2::password_hash::Error::Password) => Ok(false),
        Err(error) => Err(HashError::Failed(error.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn hash_and_verify_round_trip() {
        let hasher = Argon2PasswordHasher::new().expect("hasher");
        let hash = hasher
            .hash("correct horse battery".to_owned())
            .await
            .expect("hash");
        assert!(hash.starts_with("$argon2id$"));
        assert!(
            hasher
                .verify("correct horse battery".to_owned(), hash)
                .await
                .expect("verify")
        );
    }

    #[tokio::test]
    async fn wrong_password_is_rejected() {
        let hasher = Argon2PasswordHasher::new().expect("hasher");
        let hash = hasher
            .hash("correct horse battery".to_owned())
            .await
            .expect("hash");
        assert!(
            !hasher
                .verify("wrong password".to_owned(), hash)
                .await
                .expect("verify")
        );
    }
}
