//! 仓库端口：应用层只依赖这些 trait，基础设施层提供实现。

use async_trait::async_trait;
use domain::Project;
use shared::Timestamp;
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum RepositoryError {
    #[error("record not found")]
    NotFound,

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("database unavailable: {0}")]
    Unavailable(String),

    #[error("unexpected repository error: {0}")]
    Unexpected(String),
}

/// 项目仓库。实现方负责 SQL、行映射与数据库错误翻译。
#[async_trait]
pub trait ProjectRepository: Send + Sync {
    async fn insert(&self, project: &Project) -> Result<(), RepositoryError>;

    async fn find(&self, tenant_id: Uuid, id: Uuid) -> Result<Option<Project>, RepositoryError>;

    async fn list(&self, tenant_id: Uuid, limit: u32) -> Result<Vec<Project>, RepositoryError>;

    /// 返回 `false` 表示目标不存在或已经删除，便于用例层区分 404。
    async fn soft_delete(
        &self,
        tenant_id: Uuid,
        id: Uuid,
        now: Timestamp,
    ) -> Result<bool, RepositoryError>;
}
