//! 7.5 可替换抽象：用 trait 解耦存储层。
//!
//! handler 只依赖 [`TaskRepository`] 行为，不依赖具体存储。
//! `AppState` 持有 `Arc<dyn TaskRepository>`，因此可以在启动或测试时替换实现。

use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

// ---- 7.5 领域对象与存储错误 ----
// ANCHOR: task_types
/// 任务记录。字段与 API 的 JSON 结构一致，示例直接复用为响应类型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: u64,
    pub title: String,
    pub done: bool,
}

/// 存储层错误。它只描述“存储发生了什么”，
/// 到 HTTP 错误码的翻译由 `AppError` 统一完成（见 `error.rs`）。
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("task {0} not found")]
    NotFound(u64),
    #[error("storage unavailable: {0}")]
    Unavailable(String),
}
// ANCHOR_END: task_types

// ---- 7.5 存储抽象 ----
// ANCHOR: repository_trait
/// 存储层抽象。方法使用 `&self`，内部可变性由具体实现负责。
///
/// `#[async_trait]` 把 `async fn` 改写成返回装箱 `Future` 的方法，
/// 使 trait 可以作为 `dyn TaskRepository` 使用。
#[async_trait]
pub trait TaskRepository: Send + Sync {
    /// 实现名称，用于日志与 `/state` 展示。
    fn backend(&self) -> &'static str;

    /// 按 id 升序列出全部任务。
    async fn list(&self) -> Result<Vec<Task>, StorageError>;

    /// 追加一个任务，返回带新 id 的记录。
    async fn create(&self, title: String) -> Result<Task, StorageError>;

    /// 更新完成状态；任务不存在时返回 [`StorageError::NotFound`]。
    async fn set_done(&self, id: u64, done: bool) -> Result<Task, StorageError>;
}
// ANCHOR_END: repository_trait

// ---- 7.5 内存实现 ----
// ANCHOR: in_memory_repository
/// 内存实现：进程退出即丢失，用于示例与测试。
///
/// 内部使用 `std::sync::Mutex`：临界区内没有 `.await`，
/// 因此 guard 不会跨 await 点存活，`Future` 仍然是 `Send` 的。
#[derive(Debug, Clone, Default)]
pub struct InMemoryTaskRepository {
    inner: Arc<Mutex<Store>>,
}

#[derive(Debug, Default)]
struct Store {
    next_id: u64,
    tasks: Vec<Task>,
}

impl InMemoryTaskRepository {
    fn lock(&self) -> Result<MutexGuard<'_, Store>, StorageError> {
        self.inner
            .lock()
            .map_err(|_| StorageError::Unavailable("task store lock poisoned".to_owned()))
    }
}

#[async_trait]
impl TaskRepository for InMemoryTaskRepository {
    fn backend(&self) -> &'static str {
        "in-memory"
    }

    async fn list(&self) -> Result<Vec<Task>, StorageError> {
        Ok(self.lock()?.tasks.clone())
    }

    async fn create(&self, title: String) -> Result<Task, StorageError> {
        let mut store = self.lock()?;
        store.next_id += 1;
        let task = Task {
            id: store.next_id,
            title,
            done: false,
        };
        store.tasks.push(task.clone());
        Ok(task)
    }

    async fn set_done(&self, id: u64, done: bool) -> Result<Task, StorageError> {
        let mut store = self.lock()?;
        let task = store
            .tasks
            .iter_mut()
            .find(|task| task.id == id)
            .ok_or(StorageError::NotFound(id))?;
        task.done = done;
        Ok(task.clone())
    }
}
// ANCHOR_END: in_memory_repository

// ---- 7.5 测试替身 ----
// ANCHOR: failing_repository
/// 始终失败的实现，用来验证 `AppState` 确实可以在运行时替换存储。
#[derive(Debug, Clone, Copy, Default)]
pub struct AlwaysFailingTaskRepository;

#[async_trait]
impl TaskRepository for AlwaysFailingTaskRepository {
    fn backend(&self) -> &'static str {
        "always-failing"
    }

    async fn list(&self) -> Result<Vec<Task>, StorageError> {
        Err(StorageError::Unavailable("database is down".to_owned()))
    }

    async fn create(&self, _title: String) -> Result<Task, StorageError> {
        Err(StorageError::Unavailable("database is down".to_owned()))
    }

    async fn set_done(&self, _id: u64, _done: bool) -> Result<Task, StorageError> {
        Err(StorageError::Unavailable("database is down".to_owned()))
    }
}
// ANCHOR_END: failing_repository

#[cfg(test)]
mod tests {
    use super::*;

    /// 7.5：创建后可以按 id 升序列出。
    #[tokio::test]
    async fn create_and_list_round_trip() {
        let repository = InMemoryTaskRepository::default();

        let first = repository.create("write ch07".to_owned()).await.unwrap();
        let second = repository.create("review ch07".to_owned()).await.unwrap();
        assert_eq!((first.id, second.id), (1, 2));
        assert!(!first.done);

        let tasks = repository.list().await.unwrap();
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].title, "write ch07");
        assert_eq!(tasks[1].title, "review ch07");
    }

    /// 7.5：更新完成状态对后续读取可见。
    #[tokio::test]
    async fn set_done_updates_task() {
        let repository = InMemoryTaskRepository::default();
        let task = repository.create("ship ch07".to_owned()).await.unwrap();

        let updated = repository.set_done(task.id, true).await.unwrap();
        assert!(updated.done);

        let tasks = repository.list().await.unwrap();
        assert!(tasks[0].done);
    }

    /// 7.5：不存在的 id 返回 `StorageError::NotFound`。
    #[tokio::test]
    async fn set_done_missing_id_returns_not_found() {
        let repository = InMemoryTaskRepository::default();
        let error = repository.set_done(99, true).await.expect_err("missing id");
        assert!(matches!(error, StorageError::NotFound(99)));
    }

    /// 7.5：测试替身按约定返回 `Unavailable`。
    #[tokio::test]
    async fn failing_repository_reports_unavailable() {
        let repository = AlwaysFailingTaskRepository;
        let error = repository.list().await.expect_err("always fails");
        assert!(matches!(error, StorageError::Unavailable(_)));
    }
}
