//! 9.6 分页：offset 分页与 keyset 分页的公共类型。
//!
//! cursor 对客户端是不透明字符串；示例用 `created_at 微秒:uuid` 编码，
//! 生产可以换成 base64 或签名后的 token，但不要改变排序键的语义。

use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

use crate::{model::Task, repository::RepoError};

// ANCHOR: cursor
/// keyset 分页的游标：上一次结果的最后一个 `(created_at, id)`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub created_at: DateTime<Utc>,
    pub id: Uuid,
}

impl Cursor {
    pub fn new(created_at: DateTime<Utc>, id: Uuid) -> Self {
        let created_at = DateTime::<Utc>::from_timestamp_micros(created_at.timestamp_micros())
            .unwrap_or(created_at);
        Self { created_at, id }
    }

    pub fn encode(&self) -> String {
        format!("{}:{}", self.created_at.timestamp_micros(), self.id)
    }

    pub fn decode(raw: &str) -> Result<Self, RepoError> {
        let (micros, id) = raw
            .split_once(':')
            .ok_or_else(|| RepoError::InvalidCursor("expected '<micros>:<uuid>'".to_owned()))?;
        let micros = micros
            .parse::<i64>()
            .map_err(|_| RepoError::InvalidCursor("timestamp is not an integer".to_owned()))?;
        let created_at = DateTime::<Utc>::from_timestamp_micros(micros).ok_or_else(|| {
            RepoError::InvalidCursor("timestamp is outside the supported range".to_owned())
        })?;
        let id = Uuid::parse_str(id)
            .map_err(|_| RepoError::InvalidCursor("id is not a UUID".to_owned()))?;
        Ok(Self { created_at, id })
    }
}
// ANCHOR_END: cursor

// ANCHOR: page_types
/// offset 分页参数。
#[derive(Debug, Clone, Copy)]
pub struct OffsetFilter {
    pub status: Option<crate::model::TaskStatus>,
    pub page: u32,
    pub page_size: u32,
}

impl OffsetFilter {
    /// 已校验 `page >= 1` 与 `page_size >= 1`。
    pub fn offset(&self) -> i64 {
        i64::from(self.page.saturating_sub(1)) * i64::from(self.page_size)
    }
}

/// keyset 分页参数。
#[derive(Debug, Clone, Copy)]
pub struct KeysetFilter {
    pub status: Option<crate::model::TaskStatus>,
    pub limit: u32,
    pub cursor: Option<Cursor>,
}

#[derive(Debug, Serialize)]
pub struct OffsetPage {
    pub items: Vec<Task>,
    pub page: OffsetMeta,
}

#[derive(Debug, Serialize)]
pub struct OffsetMeta {
    pub page: u32,
    pub page_size: u32,
    pub total: u64,
}

#[derive(Debug, Serialize)]
pub struct KeysetPage {
    pub items: Vec<Task>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}
// ANCHOR_END: page_types

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_round_trip() {
        let cursor = Cursor::new(Utc::now(), Uuid::new_v4());
        let encoded = cursor.encode();
        assert_eq!(Cursor::decode(&encoded).expect("decode"), cursor);
    }

    #[test]
    fn invalid_cursor_is_rejected() {
        assert!(matches!(
            Cursor::decode("not-a-cursor"),
            Err(RepoError::InvalidCursor(_))
        ));
        assert!(matches!(
            Cursor::decode("123:not-a-uuid"),
            Err(RepoError::InvalidCursor(_))
        ));
    }
}
