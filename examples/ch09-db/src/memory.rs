//! 9.8 无数据库测试替身：内存仓库实现同一套 `TaskRepository` 语义。
//!
//! 它让 API、分页、乐观锁和领取逻辑可以在 `cargo test` 中快速验证；
//! PostgreSQL 的真实行为由 `tests/pg_integration.rs` 在提供
//! `TEST_DATABASE_URL` 时验证，不用 mock 数据库驱动。

use std::{collections::HashMap, sync::Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::json;
use uuid::Uuid;

use crate::{
    model::{NewTask, Task, TaskStatus, UpdateTask},
    pagination::{Cursor, KeysetFilter, KeysetPage, OffsetFilter, OffsetMeta, OffsetPage},
    repository::{RepoError, TaskRepository},
};

#[derive(Debug, Clone)]
struct TaskEventRecord {
    task_id: Uuid,
    event_type: String,
    payload: serde_json::Value,
}

/// 内存实现：`Mutex` 保护任务表；临界区不含 `.await`，不会阻塞 worker。
#[derive(Default)]
pub struct InMemoryTaskRepository {
    tasks: Mutex<HashMap<Uuid, Task>>,
    events: Mutex<Vec<TaskEventRecord>>,
}

impl InMemoryTaskRepository {
    pub fn event_count(&self) -> usize {
        self.events.lock().expect("events mutex").len()
    }

    pub fn last_event(&self) -> Option<(Uuid, String, serde_json::Value)> {
        self.events
            .lock()
            .expect("events mutex")
            .last()
            .map(|event| {
                (
                    event.task_id,
                    event.event_type.clone(),
                    event.payload.clone(),
                )
            })
    }

    fn push_event(&self, task_id: Uuid, event_type: &str, payload: serde_json::Value) {
        self.events
            .lock()
            .expect("events mutex")
            .push(TaskEventRecord {
                task_id,
                event_type: event_type.to_owned(),
                payload,
            });
    }
}

#[async_trait]
impl TaskRepository for InMemoryTaskRepository {
    fn backend(&self) -> &'static str {
        "memory"
    }

    async fn create(&self, tenant_id: Uuid, input: NewTask) -> Result<Task, RepoError> {
        let now = now_micros();
        let task = Task {
            id: Uuid::new_v4(),
            tenant_id,
            title: input.title.trim().to_owned(),
            description: input.description,
            status: TaskStatus::Todo,
            priority: input.priority.unwrap_or(0),
            version: 0,
            created_at: now,
            updated_at: now,
        };

        self.tasks
            .lock()
            .expect("tasks mutex")
            .insert(task.id, task.clone());
        self.push_event(task.id, "created", json!({ "title": task.title }));
        Ok(task)
    }

    async fn get(&self, tenant_id: Uuid, id: Uuid) -> Result<Task, RepoError> {
        self.tasks
            .lock()
            .expect("tasks mutex")
            .get(&id)
            .filter(|task| task.tenant_id == tenant_id)
            .cloned()
            .ok_or(RepoError::NotFound)
    }

    async fn list_offset(
        &self,
        tenant_id: Uuid,
        filter: OffsetFilter,
    ) -> Result<OffsetPage, RepoError> {
        let tasks = self.tasks.lock().expect("tasks mutex");
        let mut items: Vec<Task> = tasks
            .values()
            .filter(|task| task.tenant_id == tenant_id)
            .filter(|task| filter.status.is_none_or(|status| task.status == status))
            .cloned()
            .collect();

        items.sort_by(descending_order);
        let total = items.len() as u64;
        let page_items = items
            .into_iter()
            .skip(filter.offset() as usize)
            .take(filter.page_size as usize)
            .collect();

        Ok(OffsetPage {
            items: page_items,
            page: OffsetMeta {
                page: filter.page,
                page_size: filter.page_size,
                total,
            },
        })
    }

    async fn list_keyset(
        &self,
        tenant_id: Uuid,
        filter: KeysetFilter,
    ) -> Result<KeysetPage, RepoError> {
        let tasks = self.tasks.lock().expect("tasks mutex");
        let mut items: Vec<Task> = tasks
            .values()
            .filter(|task| task.tenant_id == tenant_id)
            .filter(|task| filter.status.is_none_or(|status| task.status == status))
            .filter(|task| filter.cursor.is_none_or(|cursor| is_before(task, cursor)))
            .cloned()
            .collect();

        items.sort_by(descending_order);
        let has_more = items.len() > filter.limit as usize;
        items.truncate(filter.limit as usize);
        let next_cursor = items
            .last()
            .map(|task| Cursor::new(task.created_at, task.id).encode());

        Ok(KeysetPage {
            items,
            next_cursor,
            has_more,
        })
    }

    async fn update(
        &self,
        tenant_id: Uuid,
        id: Uuid,
        input: UpdateTask,
    ) -> Result<Task, RepoError> {
        let task = {
            let mut tasks = self.tasks.lock().expect("tasks mutex");
            let task = tasks
                .get_mut(&id)
                .filter(|task| task.tenant_id == tenant_id)
                .ok_or(RepoError::NotFound)?;

            if task.version != input.version {
                return Err(RepoError::Conflict(format!(
                    "expected version {}, found {}",
                    input.version, task.version
                )));
            }

            if let Some(title) = input.title {
                task.title = title.trim().to_owned();
            }
            if let Some(description) = input.description {
                task.description = Some(description);
            }
            if let Some(status) = input.status {
                task.status = status;
            }
            if let Some(priority) = input.priority {
                task.priority = priority;
            }
            task.version += 1;
            task.updated_at = now_micros();
            task.clone()
        };

        self.push_event(
            task.id,
            "updated",
            json!({ "version": task.version, "status": task.status }),
        );
        Ok(task)
    }

    async fn soft_delete(&self, tenant_id: Uuid, id: Uuid) -> Result<(), RepoError> {
        let removed = self
            .tasks
            .lock()
            .expect("tasks mutex")
            .remove(&id)
            .filter(|task| task.tenant_id == tenant_id)
            .ok_or(RepoError::NotFound)?;
        self.push_event(removed.id, "deleted", json!({ "title": removed.title }));
        Ok(())
    }

    async fn claim_next(&self, tenant_id: Uuid) -> Result<Option<Task>, RepoError> {
        let task = {
            let mut tasks = self.tasks.lock().expect("tasks mutex");
            let candidate = tasks
                .values()
                .filter(|task| task.tenant_id == tenant_id && task.status == TaskStatus::Todo)
                .min_by(|left, right| {
                    right
                        .priority
                        .cmp(&left.priority)
                        .then_with(|| left.created_at.cmp(&right.created_at))
                        .then_with(|| left.id.cmp(&right.id))
                })
                .map(|task| task.id);

            let Some(id) = candidate else {
                return Ok(None);
            };

            let task = tasks.get_mut(&id).expect("candidate still exists");
            task.status = TaskStatus::InProgress;
            task.version += 1;
            task.updated_at = now_micros();
            task.clone()
        };

        self.push_event(
            task.id,
            "claimed",
            json!({ "version": task.version, "status": task.status }),
        );
        Ok(Some(task))
    }
}

fn now_micros() -> DateTime<Utc> {
    let now = Utc::now();
    DateTime::<Utc>::from_timestamp_micros(now.timestamp_micros()).unwrap_or(now)
}

fn descending_order(left: &Task, right: &Task) -> std::cmp::Ordering {
    right
        .created_at
        .cmp(&left.created_at)
        .then_with(|| right.id.cmp(&left.id))
}

fn is_before(task: &Task, cursor: Cursor) -> bool {
    (task.created_at, task.id) < (cursor.created_at, cursor.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_task(title: &str) -> NewTask {
        NewTask {
            title: title.to_owned(),
            description: None,
            priority: Some(1),
        }
    }

    #[tokio::test]
    async fn create_get_and_event() {
        let repo = InMemoryTaskRepository::default();
        let tenant = Uuid::new_v4();
        let task = repo
            .create(tenant, new_task("write ch09"))
            .await
            .expect("create");

        assert_eq!(
            repo.get(tenant, task.id).await.expect("get").title,
            "write ch09"
        );
        assert_eq!(repo.event_count(), 1);
        let (event_task, event_type, payload) = repo.last_event().expect("event");
        assert_eq!(event_task, task.id);
        assert_eq!(event_type, "created");
        assert_eq!(payload["title"], "write ch09");
        assert_eq!(repo.backend(), "memory");
    }

    #[tokio::test]
    async fn optimistic_lock_rejects_stale_version() {
        let repo = InMemoryTaskRepository::default();
        let tenant = Uuid::new_v4();
        let task = repo.create(tenant, new_task("task")).await.expect("create");

        let update = |version| UpdateTask {
            title: Some("renamed".to_owned()),
            description: None,
            status: None,
            priority: None,
            version,
        };
        let updated = repo
            .update(tenant, task.id, update(0))
            .await
            .expect("update");
        assert_eq!(updated.version, 1);

        let error = repo
            .update(tenant, task.id, update(0))
            .await
            .expect_err("stale version must fail");
        assert!(matches!(error, RepoError::Conflict(_)));
    }

    #[tokio::test]
    async fn claim_next_marks_task_in_progress() {
        let repo = InMemoryTaskRepository::default();
        let tenant = Uuid::new_v4();
        let task = repo.create(tenant, new_task("task")).await.expect("create");

        let claimed = repo.claim_next(tenant).await.expect("claim").expect("some");
        assert_eq!(claimed.id, task.id);
        assert_eq!(claimed.status, TaskStatus::InProgress);

        assert!(repo.claim_next(tenant).await.expect("claim").is_none());
    }

    #[tokio::test]
    async fn soft_delete_hides_task() {
        let repo = InMemoryTaskRepository::default();
        let tenant = Uuid::new_v4();
        let task = repo.create(tenant, new_task("task")).await.expect("create");

        repo.soft_delete(tenant, task.id).await.expect("delete");
        assert!(matches!(
            repo.get(tenant, task.id).await,
            Err(RepoError::NotFound)
        ));
    }

    #[tokio::test]
    async fn keyset_pagination_walks_pages() {
        let repo = InMemoryTaskRepository::default();
        let tenant = Uuid::new_v4();
        for title in ["a", "b", "c"] {
            repo.create(tenant, new_task(title)).await.expect("create");
        }

        let first = repo
            .list_keyset(
                tenant,
                KeysetFilter {
                    status: None,
                    limit: 2,
                    cursor: None,
                },
            )
            .await
            .expect("first page");
        assert_eq!(first.items.len(), 2);
        assert!(first.has_more);

        let cursor = Cursor::decode(first.next_cursor.as_deref().expect("cursor")).expect("decode");
        let second = repo
            .list_keyset(
                tenant,
                KeysetFilter {
                    status: None,
                    limit: 2,
                    cursor: Some(cursor),
                },
            )
            .await
            .expect("second page");
        assert_eq!(second.items.len(), 1);
        assert!(!second.has_more);
        assert_ne!(first.items[0].id, second.items[0].id);
    }
}
