//! 9.2 / 9.5 / 9.6 存储抽象：handler 只依赖 `TaskRepository`，不直接依赖 `PgPool`。
//!
//! 生产实现是 `PgTaskRepository`；内存实现用于无数据库的单元测试与本地演示。
//! 错误类型在这里收口，避免 `sqlx::Error` 泄漏到 HTTP 层。

use async_trait::async_trait;
use uuid::Uuid;

use crate::{
    model::{NewTask, Task, UpdateTask},
    pagination::{KeysetFilter, KeysetPage, OffsetFilter, OffsetPage},
};

// ANCHOR: repository
#[derive(Debug, thiserror::Error)]
pub enum RepoError {
    #[error("task not found")]
    NotFound,
    #[error("version conflict: {0}")]
    Conflict(String),
    #[error("invalid cursor: {0}")]
    InvalidCursor(String),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

#[async_trait]
pub trait TaskRepository: Send + Sync {
    /// 当前实现名称，用于 `/debug/db` 与测试断言。
    fn backend(&self) -> &'static str;

    async fn create(&self, tenant_id: Uuid, input: NewTask) -> Result<Task, RepoError>;

    async fn get(&self, tenant_id: Uuid, id: Uuid) -> Result<Task, RepoError>;

    async fn list_offset(
        &self,
        tenant_id: Uuid,
        filter: OffsetFilter,
    ) -> Result<OffsetPage, RepoError>;

    async fn list_keyset(
        &self,
        tenant_id: Uuid,
        filter: KeysetFilter,
    ) -> Result<KeysetPage, RepoError>;

    async fn update(&self, tenant_id: Uuid, id: Uuid, input: UpdateTask)
    -> Result<Task, RepoError>;

    async fn soft_delete(&self, tenant_id: Uuid, id: Uuid) -> Result<(), RepoError>;

    /// 原子领取下一个待办任务；`FOR UPDATE SKIP LOCKED` 的语义由实现保证。
    async fn claim_next(&self, tenant_id: Uuid) -> Result<Option<Task>, RepoError>;
}
// ANCHOR_END: repository
