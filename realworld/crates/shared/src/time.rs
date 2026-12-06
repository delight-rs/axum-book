//! 时间戳统一入口。
//!
//! 数据库中的 `created_at` / `updated_at` 使用固定 6 位小数的 RFC3339 UTC
//! 文本，保证字符串字典序与时间顺序一致（沿用 Ch 9 / Ch 10 的约定）。

use chrono::{DateTime, SecondsFormat, Utc};

/// 领域层与基础设施层共用的时间类型。
pub type Timestamp = DateTime<Utc>;

/// 当前时刻。
pub fn now() -> Timestamp {
    Utc::now()
}

/// 在时间戳上增加秒数，用于 token 过期时间。
pub fn add_seconds(value: Timestamp, seconds: i64) -> Timestamp {
    value + chrono::Duration::seconds(seconds)
}

/// 格式化为固定 6 位小数的 RFC3339 UTC 文本。
pub fn to_rfc3339(value: Timestamp) -> String {
    value.to_rfc3339_opts(SecondsFormat::Micros, true)
}

#[derive(Debug, thiserror::Error)]
pub enum TimeError {
    #[error("invalid RFC3339 timestamp: {0}")]
    Invalid(String),
}

/// 解析数据库或外部输入中的 RFC3339 时间。
pub fn from_rfc3339(raw: &str) -> Result<Timestamp, TimeError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|value| value.with_timezone(&Utc))
        .map_err(|error| TimeError::Invalid(format!("{raw}: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_fixed_width() {
        let value = DateTime::<Utc>::from_timestamp_micros(1_700_000_000_123_456).expect("time");
        assert_eq!(to_rfc3339(value), "2023-11-14T22:13:20.123456Z");
    }

    #[test]
    fn round_trip_keeps_microseconds() {
        let value = DateTime::<Utc>::from_timestamp_micros(1_700_000_000_123_456).expect("time");
        let parsed = from_rfc3339(&to_rfc3339(value)).expect("parse");
        assert_eq!(parsed, value);
    }
}
