//! 跨层共享的纯工具：时间戳格式与基础类型。
//!
//! 这个 crate 不依赖业务模块，避免 `shared` 变成新的上帝模块。

pub mod time;

pub use time::{TimeError, Timestamp, add_seconds, from_rfc3339, now, to_rfc3339};
