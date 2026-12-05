//! 10.2 密码存储：Argon2id + 随机 salt + 常时间校验。
//!
//! 两个关键点：
//! - 数据库只存 PHC 字符串（包含算法、参数、salt、hash），不存明文；
//! - 用户不存在时也校验一次 dummy hash，避免通过响应时间枚举账号。

use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString, rand_core::OsRng},
};

use crate::error::AppError;

// ANCHOR: password_service
/// 密码哈希服务。`dummy_hash` 用于用户不存在时的等时校验。
#[derive(Clone)]
pub struct PasswordService {
    dummy_hash: String,
}

impl PasswordService {
    pub fn new() -> Result<Self, AppError> {
        Ok(Self {
            dummy_hash: hash_sync("dummy-password-for-timing")?,
        })
    }

    /// 计算 Argon2id PHC 字符串。哈希本身是 CPU/内存密集操作，放到 blocking 池。
    pub async fn hash(&self, password: String) -> Result<String, AppError> {
        tokio::task::spawn_blocking(move || hash_sync(&password)).await?
    }

    /// 校验密码。返回 `false` 表示密码错误，不区分“用户不存在”。
    pub async fn verify(&self, password: String, hash: String) -> Result<bool, AppError> {
        tokio::task::spawn_blocking(move || verify_sync(&password, &hash)).await?
    }

    /// 用户不存在时调用，耗时与真实校验接近。
    pub async fn verify_dummy(&self, password: String) -> Result<(), AppError> {
        let dummy_hash = self.dummy_hash.clone();
        let valid = self.verify(password, dummy_hash).await?;
        let _ = valid;
        Ok(())
    }
}
// ANCHOR_END: password_service

// ANCHOR: password_sync_helpers
fn hash_sync(password: &str) -> Result<String, AppError> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|error| AppError::Internal(format!("password hashing failed: {error}")))
}

fn verify_sync(password: &str, hash: &str) -> Result<bool, AppError> {
    let parsed = PasswordHash::new(hash)
        .map_err(|error| AppError::Internal(format!("stored password hash is invalid: {error}")))?;
    match Argon2::default().verify_password(password.as_bytes(), &parsed) {
        Ok(()) => Ok(true),
        Err(argon2::password_hash::Error::Password) => Ok(false),
        Err(error) => Err(AppError::Internal(format!(
            "password verification failed: {error}"
        ))),
    }
}
// ANCHOR_END: password_sync_helpers

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn hash_and_verify_round_trip() {
        let service = PasswordService::new().expect("service");
        let hash = service
            .hash("correct horse battery".to_owned())
            .await
            .expect("hash");
        assert!(hash.starts_with("$argon2id$"));
        assert!(
            service
                .verify("correct horse battery".to_owned(), hash)
                .await
                .expect("verify")
        );
    }

    #[tokio::test]
    async fn wrong_password_is_rejected() {
        let service = PasswordService::new().expect("service");
        let hash = service
            .hash("correct horse battery".to_owned())
            .await
            .expect("hash");
        assert!(
            !service
                .verify("wrong password".to_owned(), hash)
                .await
                .expect("verify")
        );
    }

    #[tokio::test]
    async fn same_password_gets_different_salts() {
        let service = PasswordService::new().expect("service");
        let first = service
            .hash("correct horse battery".to_owned())
            .await
            .expect("hash");
        let second = service
            .hash("correct horse battery".to_owned())
            .await
            .expect("hash");
        assert_ne!(first, second);
    }
}
