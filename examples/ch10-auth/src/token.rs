//! 10.5 刷新令牌与时间工具。
//!
//! 刷新令牌是随机不透明字符串；数据库只存 SHA-256 摘要。
//! 时间统一为固定 6 位小数的 RFC3339 UTC，保证 SQLite TEXT 的字典序。

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, SecondsFormat, Utc};
use rand::{RngCore, rngs::OsRng};
use sha2::{Digest, Sha256};

// ANCHOR: refresh_token_helpers
/// 生成 256 位随机刷新令牌，URL-safe base64 编码。
pub fn generate_refresh_token() -> String {
    let mut bytes = [0_u8; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// 数据库只保存摘要，泄露数据库也无法直接使用刷新令牌。
pub fn hash_refresh_token(token: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()))
}
// ANCHOR_END: refresh_token_helpers

pub fn sql_timestamp(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Micros, true)
}

pub fn now_timestamp() -> String {
    sql_timestamp(Utc::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_tokens_are_random_and_url_safe() {
        let first = generate_refresh_token();
        let second = generate_refresh_token();
        assert_ne!(first, second);
        assert!(!first.contains('+'));
        assert!(!first.contains('/'));
        assert!(!first.contains('='));
    }

    #[test]
    fn hash_is_stable_and_not_reversible() {
        let token = "a-refresh-token";
        let hash = hash_refresh_token(token);
        assert_eq!(hash, hash_refresh_token(token));
        assert_ne!(hash, token);
        assert_eq!(hash.len(), 43);
    }

    #[test]
    fn timestamps_are_fixed_width() {
        let value = DateTime::<Utc>::from_timestamp_micros(1_700_000_000_123_456).expect("time");
        assert_eq!(sql_timestamp(value), "2023-11-14T22:13:20.123456Z");
    }
}
