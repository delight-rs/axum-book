//! 9.2 / 9.5 / 9.6 PostgreSQL 实现：连接池、事务、乐观锁、`FOR UPDATE` 与分页。
//!
//! 所有查询使用运行时 `query_as` + `QueryBuilder`，因此 `cargo build`
//! 不需要数据库。9.4 的 `query!` 编译期校验见 `query_macro.rs`（feature 开关）。

use std::{env, time::Duration};

use async_trait::async_trait;
use chrono::Utc;
use sqlx::{PgPool, Postgres, QueryBuilder, postgres::PgPoolOptions};
use uuid::Uuid;

use crate::{
    model::{NewTask, Task, TaskStatus, UpdateTask},
    pagination::{Cursor, KeysetFilter, KeysetPage, OffsetFilter, OffsetMeta, OffsetPage},
    repository::{RepoError, TaskRepository},
};

// ANCHOR: db_settings
/// 与 Ch 8 的池参数一一对应；main 从环境变量构造。
#[derive(Debug, Clone)]
pub struct DbSettings {
    pub max_connections: u32,
    pub min_connections: u32,
    pub acquire_timeout: Duration,
    pub idle_timeout: Duration,
    pub max_lifetime: Duration,
}

impl Default for DbSettings {
    fn default() -> Self {
        Self {
            max_connections: 10,
            min_connections: 2,
            acquire_timeout: Duration::from_secs(3),
            idle_timeout: Duration::from_secs(600),
            max_lifetime: Duration::from_secs(1_800),
        }
    }
}

impl DbSettings {
    pub fn from_env() -> Self {
        let defaults = Self::default();
        let max_connections = env_u32("DB_MAX_CONNECTIONS", defaults.max_connections).max(1);
        let min_connections = env_u32("DB_MIN_CONNECTIONS", defaults.min_connections);
        Self {
            max_connections,
            min_connections: min_connections.min(max_connections),
            acquire_timeout: Duration::from_millis(env_u64(
                "DB_ACQUIRE_TIMEOUT_MS",
                defaults.acquire_timeout.as_millis() as u64,
            )),
            idle_timeout: Duration::from_secs(env_u64(
                "DB_IDLE_TIMEOUT_SECS",
                defaults.idle_timeout.as_secs(),
            )),
            max_lifetime: Duration::from_secs(env_u64(
                "DB_MAX_LIFETIME_SECS",
                defaults.max_lifetime.as_secs(),
            )),
        }
    }
}
// ANCHOR_END: db_settings

// ANCHOR: connect_pool
/// 建立连接池。`connect` 会立即建立至少 `min_connections` 条连接，
/// 失败时返回错误，启动流程不会带病运行。
pub async fn connect_pool(url: &str, settings: &DbSettings) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(settings.max_connections)
        .min_connections(settings.min_connections)
        .acquire_timeout(settings.acquire_timeout)
        .idle_timeout(settings.idle_timeout)
        .max_lifetime(settings.max_lifetime)
        .connect(url)
        .await
}
// ANCHOR_END: connect_pool

// ANCHOR: run_migrations
/// `migrate!` 在编译期把 `migrations/` 嵌入二进制；
/// 运行期只执行尚未应用的版本，并校验已应用文件的 checksum。
pub async fn run_migrations(pool: &PgPool) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!("./migrations").run(pool).await
}
// ANCHOR_END: run_migrations

/// PostgreSQL 仓库。`PgPool` 内部是 `Arc`，克隆只增加引用计数。
#[derive(Clone)]
pub struct PgTaskRepository {
    pool: PgPool,
}

impl PgTaskRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    async fn insert_event(
        tx: &mut sqlx::Transaction<'_, Postgres>,
        task_id: Uuid,
        event_type: &str,
        payload: serde_json::Value,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("INSERT INTO task_events (task_id, event_type, payload) VALUES ($1, $2, $3)")
            .bind(task_id)
            .bind(event_type)
            .bind(payload)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }
}

#[async_trait]
impl TaskRepository for PgTaskRepository {
    fn backend(&self) -> &'static str {
        "postgres"
    }

    // ANCHOR: pg_create
    async fn create(&self, tenant_id: Uuid, input: NewTask) -> Result<Task, RepoError> {
        let id = Uuid::new_v4();
        let status = TaskStatus::Todo;
        let priority = input.priority.unwrap_or(0);

        let mut tx = self.pool.begin().await?;
        let task = sqlx::query_as::<_, Task>(
            r#"
            INSERT INTO tasks
                (id, tenant_id, title, description, status, priority, version)
            VALUES ($1, $2, $3, $4, $5, $6, 0)
            RETURNING id, tenant_id, title, description, status, priority,
                      version, created_at, updated_at
            "#,
        )
        .bind(id)
        .bind(tenant_id)
        .bind(input.title.trim())
        .bind(input.description)
        .bind(status)
        .bind(priority)
        .fetch_one(&mut *tx)
        .await?;

        Self::insert_event(
            &mut tx,
            task.id,
            "created",
            serde_json::json!({ "title": task.title }),
        )
        .await?;
        tx.commit().await?;
        Ok(task)
    }
    // ANCHOR_END: pg_create

    // ANCHOR: pg_get
    async fn get(&self, tenant_id: Uuid, id: Uuid) -> Result<Task, RepoError> {
        sqlx::query_as::<_, Task>(
            r#"
            SELECT id, tenant_id, title, description, status, priority,
                   version, created_at, updated_at
            FROM tasks
            WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL
            "#,
        )
        .bind(tenant_id)
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(RepoError::NotFound)
    }
    // ANCHOR_END: pg_get

    // ANCHOR: list_offset
    async fn list_offset(
        &self,
        tenant_id: Uuid,
        filter: OffsetFilter,
    ) -> Result<OffsetPage, RepoError> {
        let mut count =
            QueryBuilder::<Postgres>::new("SELECT COUNT(*) FROM tasks WHERE tenant_id = ");
        count.push_bind(tenant_id).push(" AND deleted_at IS NULL");
        if let Some(status) = filter.status {
            count.push(" AND status = ").push_bind(status);
        }
        let total: i64 = count.build_query_scalar().fetch_one(&self.pool).await?;

        let mut query = QueryBuilder::<Postgres>::new(
            "SELECT id, tenant_id, title, description, status, priority, \
             version, created_at, updated_at FROM tasks WHERE tenant_id = ",
        );
        query.push_bind(tenant_id).push(" AND deleted_at IS NULL");
        if let Some(status) = filter.status {
            query.push(" AND status = ").push_bind(status);
        }
        query
            .push(" ORDER BY created_at DESC, id DESC LIMIT ")
            .push_bind(i64::from(filter.page_size))
            .push(" OFFSET ")
            .push_bind(filter.offset());

        let items = query.build_query_as::<Task>().fetch_all(&self.pool).await?;
        Ok(OffsetPage {
            items,
            page: OffsetMeta {
                page: filter.page,
                page_size: filter.page_size,
                total: total.max(0) as u64,
            },
        })
    }
    // ANCHOR_END: list_offset

    // ANCHOR: list_keyset
    async fn list_keyset(
        &self,
        tenant_id: Uuid,
        filter: KeysetFilter,
    ) -> Result<KeysetPage, RepoError> {
        let mut query = QueryBuilder::<Postgres>::new(
            "SELECT id, tenant_id, title, description, status, priority, \
             version, created_at, updated_at FROM tasks WHERE tenant_id = ",
        );
        query.push_bind(tenant_id).push(" AND deleted_at IS NULL");
        if let Some(status) = filter.status {
            query.push(" AND status = ").push_bind(status);
        }
        if let Some(cursor) = filter.cursor {
            query
                .push(" AND (created_at, id) < (")
                .push_bind(cursor.created_at)
                .push(", ")
                .push_bind(cursor.id)
                .push(")");
        }
        query
            .push(" ORDER BY created_at DESC, id DESC LIMIT ")
            .push_bind(i64::from(filter.limit) + 1);

        let mut items = query.build_query_as::<Task>().fetch_all(&self.pool).await?;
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
    // ANCHOR_END: list_keyset

    // ANCHOR: pg_update
    async fn update(
        &self,
        tenant_id: Uuid,
        id: Uuid,
        input: UpdateTask,
    ) -> Result<Task, RepoError> {
        let expected_version = input.version;
        let mut tx = self.pool.begin().await?;

        let task = sqlx::query_as::<_, Task>(
            r#"
            UPDATE tasks
            SET title = COALESCE($3, title),
                description = COALESCE($4, description),
                status = COALESCE($5, status),
                priority = COALESCE($6, priority),
                version = version + 1,
                updated_at = now()
            WHERE tenant_id = $1 AND id = $2
              AND deleted_at IS NULL AND version = $7
            RETURNING id, tenant_id, title, description, status, priority,
                      version, created_at, updated_at
            "#,
        )
        .bind(tenant_id)
        .bind(id)
        .bind(input.title)
        .bind(input.description)
        .bind(input.status)
        .bind(input.priority)
        .bind(expected_version)
        .fetch_optional(&mut *tx)
        .await?;

        let Some(task) = task else {
            let current = sqlx::query_scalar::<_, i64>(
                "SELECT version FROM tasks \
                 WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
            )
            .bind(tenant_id)
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
            tx.rollback().await?;
            return match current {
                Some(current) => Err(RepoError::Conflict(format!(
                    "expected version {expected_version}, found {current}"
                ))),
                None => Err(RepoError::NotFound),
            };
        };

        Self::insert_event(
            &mut tx,
            task.id,
            "updated",
            serde_json::json!({
                "before_version": expected_version,
                "after_version": task.version,
                "status": task.status,
            }),
        )
        .await?;
        tx.commit().await?;
        Ok(task)
    }
    // ANCHOR_END: pg_update

    // ANCHOR: soft_delete
    async fn soft_delete(&self, tenant_id: Uuid, id: Uuid) -> Result<(), RepoError> {
        let mut tx = self.pool.begin().await?;
        let deleted = sqlx::query_scalar::<_, Uuid>(
            "UPDATE tasks SET deleted_at = now(), updated_at = now(), version = version + 1 \
             WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL \
             RETURNING id",
        )
        .bind(tenant_id)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;

        let Some(id) = deleted else {
            tx.rollback().await?;
            return Err(RepoError::NotFound);
        };

        Self::insert_event(
            &mut tx,
            id,
            "deleted",
            serde_json::json!({ "at": Utc::now() }),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
    // ANCHOR_END: soft_delete

    // ANCHOR: claim_next
    async fn claim_next(&self, tenant_id: Uuid) -> Result<Option<Task>, RepoError> {
        let mut tx = self.pool.begin().await?;

        let task = sqlx::query_as::<_, Task>(
            r#"
            SELECT id, tenant_id, title, description, status, priority,
                   version, created_at, updated_at
            FROM tasks
            WHERE tenant_id = $1 AND status = 'todo' AND deleted_at IS NULL
            ORDER BY priority DESC, created_at ASC
            LIMIT 1
            FOR UPDATE SKIP LOCKED
            "#,
        )
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await?;

        let Some(task) = task else {
            tx.rollback().await?;
            return Ok(None);
        };

        let task = sqlx::query_as::<_, Task>(
            r#"
            UPDATE tasks
            SET status = 'in_progress', version = version + 1, updated_at = now()
            WHERE id = $1
            RETURNING id, tenant_id, title, description, status, priority,
                      version, created_at, updated_at
            "#,
        )
        .bind(task.id)
        .fetch_one(&mut *tx)
        .await?;

        Self::insert_event(
            &mut tx,
            task.id,
            "claimed",
            serde_json::json!({ "version": task.version }),
        )
        .await?;
        tx.commit().await?;
        Ok(Some(task))
    }
    // ANCHOR_END: claim_next
}

fn env_u32(key: &str, default: u32) -> u32 {
    env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn env_u64(key: &str, default: u64) -> u64 {
    env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_from_env_have_sane_defaults() {
        let settings = DbSettings::default();
        assert_eq!(settings.max_connections, 10);
        assert!(settings.min_connections <= settings.max_connections);
        assert!(settings.acquire_timeout > Duration::ZERO);
    }
}
