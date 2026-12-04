//! 9.4 / 9.5 领域模型：任务、状态与写入参数。
//!
//! `Task` 同时实现 `Serialize`（响应）与 `sqlx::FromRow`（查询结果映射）。
//! `TaskStatus` 映射到 PostgreSQL 的 `TEXT` 列，数据库再用 CHECK 约束兜底。

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

// ANCHOR: task_model
/// 任务状态。数据库中以 snake_case 文本存储。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum TaskStatus {
    Todo,
    InProgress,
    Done,
}

/// 对外返回的任务。`deleted_at` 不进入响应：软删除对调用方等价于不存在。
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Task {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub title: String,
    pub description: Option<String>,
    pub status: TaskStatus,
    pub priority: i32,
    pub version: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}
// ANCHOR_END: task_model

// ANCHOR: write_params
/// 创建任务请求。
#[derive(Debug, Deserialize)]
pub struct NewTask {
    pub title: String,
    pub description: Option<String>,
    pub priority: Option<i32>,
}

/// 更新任务请求。`version` 用于乐观锁。
#[derive(Debug, Deserialize)]
pub struct UpdateTask {
    pub title: Option<String>,
    pub description: Option<String>,
    pub status: Option<TaskStatus>,
    pub priority: Option<i32>,
    pub version: i64,
}
// ANCHOR_END: write_params

/// 创建参数校验。数据库 CHECK 是最后防线，应用层先给出可读错误。
pub fn validate_new(input: &NewTask) -> Result<(), String> {
    validate_title(&input.title)?;
    validate_priority(input.priority)
}

/// 更新参数校验。
pub fn validate_update(input: &UpdateTask) -> Result<(), String> {
    if let Some(title) = &input.title {
        validate_title(title)?;
    }
    validate_priority(input.priority)?;
    if input.version < 0 {
        return Err("version must be >= 0".to_owned());
    }
    Ok(())
}

fn validate_title(title: &str) -> Result<(), String> {
    let length = title.trim().chars().count();
    if length == 0 {
        return Err("title must not be blank".to_owned());
    }
    if length > 200 {
        return Err("title must be at most 200 characters".to_owned());
    }
    Ok(())
}

fn validate_priority(priority: Option<i32>) -> Result<(), String> {
    if let Some(priority) = priority
        && !(0..=5).contains(&priority)
    {
        return Err("priority must be between 0 and 5".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_title_is_rejected() {
        let input = NewTask {
            title: "   ".to_owned(),
            description: None,
            priority: None,
        };
        assert!(validate_new(&input).is_err());
    }

    #[test]
    fn priority_range_is_enforced() {
        let input = NewTask {
            title: "write ch09".to_owned(),
            description: None,
            priority: Some(6),
        };
        assert!(validate_new(&input).is_err());
    }

    #[test]
    fn status_serializes_as_snake_case() {
        let json = serde_json::to_string(&TaskStatus::InProgress).expect("serialize status");
        assert_eq!(json, "\"in_progress\"");
    }
}
