//! 7.1 应用状态：`AppState` 的组成、连接池占位与 `FromRef` 子状态。

use std::sync::Arc;

use axum::extract::FromRef;

use crate::{
    config::{AppConfig, DatabaseConfig},
    mutable::{FeatureFlags, ReloadableRuntime, RuntimeSettings},
    storage::{InMemoryTaskRepository, StorageError, TaskRepository},
};

// ---- 7.1 连接池占位 ----
// ANCHOR: db_pool
/// 连接池的占位实现。Ch 9 会把它替换成 sqlx 的 `PgPool`。
///
/// 对外只暴露只读信息；内部用 `Arc` 让各请求克隆后共享同一份池。
#[derive(Debug, Clone)]
pub struct DbPool {
    inner: Arc<PoolInner>,
}

#[derive(Debug)]
struct PoolInner {
    url: String,
    max_connections: u32,
}

impl DbPool {
    /// 启动期创建连接池。真实实现是异步且可能失败的，
    /// 因此这里保留 `async` 与 `Result` 形状，方便 Ch 9 平滑替换。
    pub async fn connect(config: &DatabaseConfig) -> Result<Self, StorageError> {
        if config.url.trim().is_empty() {
            return Err(StorageError::Unavailable(
                "database.url must not be empty".to_owned(),
            ));
        }

        // Ch 9：
        // let pool = PgPoolOptions::new()
        //     .max_connections(config.max_connections)
        //     .connect(&config.url)
        //     .await?;
        Ok(Self {
            inner: Arc::new(PoolInner {
                url: config.url.clone(),
                max_connections: config.max_connections,
            }),
        })
    }

    pub fn url(&self) -> &str {
        &self.inner.url
    }

    pub fn max_connections(&self) -> u32 {
        self.inner.max_connections
    }
}
// ANCHOR_END: db_pool

// ---- 7.1 AppState ----
// ANCHOR: app_state
/// 全部请求共享的应用状态。
///
/// 每个字段克隆的代价都很小：`Arc<AppConfig>`、`DbPool`、`Arc<dyn TaskRepository>`
/// 只增加引用计数；`FeatureFlags` 与 `ReloadableRuntime` 内部同样持有 `Arc`。
#[derive(Clone)]
pub struct AppState {
    pub config: Arc<AppConfig>,
    pub pool: DbPool,
    pub tasks: Arc<dyn TaskRepository>,
    pub flags: FeatureFlags,
    pub runtime: ReloadableRuntime,
}

impl AppState {
    /// 按启动顺序创建状态：先连接池，再构造依赖它的组件。
    pub async fn new(config: AppConfig) -> Result<Self, StorageError> {
        let pool = DbPool::connect(&config.database).await?;
        let flags = FeatureFlags::new(config.flags.clone());
        let runtime = ReloadableRuntime::new(RuntimeSettings::from(&config.runtime));

        Ok(Self {
            config: Arc::new(config),
            pool,
            tasks: Arc::new(InMemoryTaskRepository::default()),
            flags,
            runtime,
        })
    }

    /// 替换存储实现：测试与 Ch 11 的依赖注入都走这里。
    pub fn with_repository(mut self, repository: Arc<dyn TaskRepository>) -> Self {
        self.tasks = repository;
        self
    }
}
// ANCHOR_END: app_state

// ---- 7.1 FromRef 子状态 ----
// ANCHOR: from_ref
/// `FromRef` 决定 handler 能从中提取哪些子状态。
///
/// 实现之后，handler 可以直接写 `State<DbPool>`、`State<Arc<dyn TaskRepository>>`，
/// 而不必总是提取整个 `AppState`。
impl FromRef<AppState> for Arc<AppConfig> {
    fn from_ref(state: &AppState) -> Self {
        Arc::clone(&state.config)
    }
}

impl FromRef<AppState> for DbPool {
    fn from_ref(state: &AppState) -> Self {
        state.pool.clone()
    }
}

impl FromRef<AppState> for Arc<dyn TaskRepository> {
    fn from_ref(state: &AppState) -> Self {
        Arc::clone(&state.tasks)
    }
}

impl FromRef<AppState> for FeatureFlags {
    fn from_ref(state: &AppState) -> Self {
        state.flags.clone()
    }
}

impl FromRef<AppState> for ReloadableRuntime {
    fn from_ref(state: &AppState) -> Self {
        state.runtime.clone()
    }
}
// ANCHOR_END: from_ref

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::config::Profile;

    async fn dev_state() -> AppState {
        let config = AppConfig::load(Profile::Dev, HashMap::new()).expect("dev config");
        AppState::new(config).await.expect("app state")
    }

    /// 7.1：克隆 `AppState` 共享同一份连接池与配置。
    #[tokio::test]
    async fn clone_shares_inner_allocations() {
        let state = dev_state().await;
        let clone = state.clone();

        assert!(Arc::ptr_eq(&state.config, &clone.config));
        assert!(Arc::ptr_eq(&state.tasks, &clone.tasks));
        assert_eq!(clone.pool.max_connections(), 10);
    }

    /// 7.1：初始特性开关来自配置。
    #[tokio::test]
    async fn flags_are_initialized_from_config() {
        let state = dev_state().await;
        assert_eq!(state.flags.get("beta_search"), Some(true));
        assert_eq!(state.flags.get("new_task_ui"), Some(false));
    }

    /// 7.1：运行期设置的初始值来自配置。
    #[tokio::test]
    async fn runtime_starts_from_config() {
        let state = dev_state().await;
        let runtime = state.runtime.snapshot().await;
        assert_eq!(runtime.greeting, "hello from dev");
        assert_eq!(runtime.page_size, 20);
    }

    /// 7.5：`with_repository` 替换存储实现，其他字段保持不变。
    #[tokio::test]
    async fn repository_can_be_replaced() {
        let state = dev_state()
            .await
            .with_repository(Arc::new(crate::storage::AlwaysFailingTaskRepository));

        assert_eq!(state.tasks.backend(), "always-failing");
        assert_eq!(state.pool.max_connections(), 10);
    }
}
