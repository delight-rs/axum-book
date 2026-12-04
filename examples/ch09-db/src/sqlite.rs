//! 9.2 / 9.5 / 9.6 SQLite 实现：连接池、迁移、事务、乐观锁与分页。
//!
//! SQLite 是嵌入式数据库：没有独立的数据库进程，写入串行化。
//! 因此这里的并发策略与 PostgreSQL 不同：
//! - 用 `busy_timeout` 等待写锁，而不是 `FOR UPDATE SKIP LOCKED`；
//! - 用单条 `UPDATE ... WHERE id = (SELECT ...)` 原子领取任务；
//! - 用 `(created_at, id)` 的 keyset 游标做稳定分页。

use std::{env, str::FromStr, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};
use uuid::Uuid;

use crate::{
    model::{NewTask, Task, TaskStatus, UpdateTask},
    pagination::{Cursor, KeysetFilter, KeysetPage, OffsetFilter, OffsetMeta, OffsetPage},
    repository::{RepoError, TaskRepository},
};

// ANCHOR: db_settings
/// SQLite 的连接池参数。`max_connections` 主要限制并发读者；
/// 写入仍然由 SQLite 的单个写锁串行化。
#[derive(Debug, Clone)]
pub struct DbSettings {
    pub max_connections: u32,
    pub min_connections: u32,
    pub acquire_timeout: Duration,
    pub idle_timeout: Duration,
    pub max_lifetime: Duration,
    /// 遇到 `SQLITE_BUSY` 时等待写锁的最长时间。
    pub busy_timeout: Duration,
}

impl Default for DbSettings {
    fn default() -> Self {
        Self {
            max_connections: 5,
            min_connections: 1,
            acquire_timeout: Duration::from_secs(5),
            idle_timeout: Duration::from_secs(600),
            max_lifetime: Duration::from_secs(1_800),
            busy_timeout: Duration::from_secs(5),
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
            busy_timeout: Duration::from_millis(env_u64(
                "DB_BUSY_TIMEOUT_MS",
                defaults.busy_timeout.as_millis() as u64,
            )),
        }
    }
}
// ANCHOR_END: db_settings

// ANCHOR: connect_pool
/// 建立 SQLite 连接池。
///
/// - `create_if_missing(true)`：文件不存在时自动创建；
/// - WAL 模式：读写可以并发，写仍然是串行的；
/// - `busy_timeout`：写锁被占用时等待，而不是立刻返回 `SQLITE_BUSY`；
/// - `foreign_keys(true)`：SQLite 默认不启用外键，必须显式打开。
pub async fn connect_pool(url: &str, settings: &DbSettings) -> Result<SqlitePool, sqlx::Error> {
    let options = SqliteConnectOptions::from_str(url)?
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(settings.busy_timeout);

    SqlitePoolOptions::new()
        .max_connections(settings.max_connections)
        .min_connections(settings.min_connections)
        .acquire_timeout(settings.acquire_timeout)
        .idle_timeout(settings.idle_timeout)
        .max_lifetime(settings.max_lifetime)
        .connect_with(options)
        .await
}
// ANCHOR_END: connect_pool

// ANCHOR: run_migrations
/// `migrate!` 在编译期把 `migrations/` 嵌入二进制；
/// 运行期只执行尚未应用的版本，并校验已应用文件的 checksum。
pub async fn run_migrations(pool: &SqlitePool) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!("./migrations").run(pool).await
}
// ANCHOR_END: run_migrations

/// SQLite 仓库。`SqlitePool` 内部是 `Arc`，克隆只增加引用计数。
#[derive(Clone)]
pub struct SqliteTaskRepository {
    pool: SqlitePool,
}

impl SqliteTaskRepository {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    async fn insert_event(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        task_id: Uuid,
        event_type: &str,
        payload: serde_json::Value,
        created_at: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO task_events (task_id, event_type, payload, created_at) \
             VALUES (?, ?, ?, ?)",
        )
        .bind(task_id)
        .bind(event_type)
        .bind(payload.to_string())
        .bind(created_at)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }
}

#[async_trait]
impl TaskRepository for SqliteTaskRepository {
    fn backend(&self) -> &'static str {
        "sqlite"
    }

    // ANCHOR: create
    async fn create(&self, tenant_id: Uuid, input: NewTask) -> Result<Task, RepoError> {
        let id = Uuid::new_v4();
        let status = TaskStatus::Todo;
        let priority = input.priority.unwrap_or(0);
        let now = sql_timestamp(Utc::now());

        let mut tx = self.pool.begin().await?;
        let task = sqlx::query_as::<_, Task>(
            r#"
            INSERT INTO tasks
                (id, tenant_id, title, description, status, priority, version,
                 created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?, 0, ?, ?)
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
        .bind(&now)
        .bind(&now)
        .fetch_one(&mut *tx)
        .await?;

        Self::insert_event(
            &mut tx,
            task.id,
            "created",
            serde_json::json!({ "title": task.title }),
            &now,
        )
        .await?;
        tx.commit().await?;
        Ok(task)
    }
    // ANCHOR_END: create

    // ANCHOR: sqlite_get
    async fn get(&self, tenant_id: Uuid, id: Uuid) -> Result<Task, RepoError> {
        sqlx::query_as::<_, Task>(
            r#"
            SELECT id, tenant_id, title, description, status, priority,
                   version, created_at, updated_at
            FROM tasks
            WHERE tenant_id = ? AND id = ? AND deleted_at IS NULL
            "#,
        )
        .bind(tenant_id)
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(RepoError::NotFound)
    }
    // ANCHOR_END: sqlite_get

    // ANCHOR: list_offset
    async fn list_offset(
        &self,
        tenant_id: Uuid,
        filter: OffsetFilter,
    ) -> Result<OffsetPage, RepoError> {
        let mut count = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
            "SELECT COUNT(*) FROM tasks WHERE tenant_id = ",
        );
        count.push_bind(tenant_id).push(" AND deleted_at IS NULL");
        if let Some(status) = filter.status {
            count.push(" AND status = ").push_bind(status);
        }
        let total: i64 = count.build_query_scalar().fetch_one(&self.pool).await?;

        let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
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
        let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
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
                .push_bind(sql_timestamp(cursor.created_at))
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

    // ANCHOR: sqlite_update
    async fn update(
        &self,
        tenant_id: Uuid,
        id: Uuid,
        input: UpdateTask,
    ) -> Result<Task, RepoError> {
        let expected_version = input.version;
        let now = sql_timestamp(Utc::now());
        let mut tx = self.pool.begin().await?;

        let task = sqlx::query_as::<_, Task>(
            r#"
            UPDATE tasks
            SET title = COALESCE(?, title),
                description = COALESCE(?, description),
                status = COALESCE(?, status),
                priority = COALESCE(?, priority),
                version = version + 1,
                updated_at = ?
            WHERE tenant_id = ? AND id = ?
              AND deleted_at IS NULL AND version = ?
            RETURNING id, tenant_id, title, description, status, priority,
                      version, created_at, updated_at
            "#,
        )
        .bind(input.title)
        .bind(input.description)
        .bind(input.status)
        .bind(input.priority)
        .bind(&now)
        .bind(tenant_id)
        .bind(id)
        .bind(expected_version)
        .fetch_optional(&mut *tx)
        .await?;

        let Some(task) = task else {
            let current = sqlx::query_scalar::<_, i64>(
                "SELECT version FROM tasks \
                 WHERE tenant_id = ? AND id = ? AND deleted_at IS NULL",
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
            &now,
        )
        .await?;
        tx.commit().await?;
        Ok(task)
    }
    // ANCHOR_END: sqlite_update

    // ANCHOR: soft_delete
    async fn soft_delete(&self, tenant_id: Uuid, id: Uuid) -> Result<(), RepoError> {
        let now = sql_timestamp(Utc::now());
        let mut tx = self.pool.begin().await?;
        let deleted = sqlx::query_scalar::<_, Uuid>(
            "UPDATE tasks \
             SET deleted_at = ?, updated_at = ?, version = version + 1 \
             WHERE tenant_id = ? AND id = ? AND deleted_at IS NULL \
             RETURNING id",
        )
        .bind(&now)
        .bind(&now)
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
            serde_json::json!({ "at": now }),
            &now,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
    // ANCHOR_END: soft_delete

    // ANCHOR: claim_next
    async fn claim_next(&self, tenant_id: Uuid) -> Result<Option<Task>, RepoError> {
        let now = sql_timestamp(Utc::now());
        let mut tx = self.pool.begin().await?;

        // 单条 UPDATE 的 WHERE 子查询与更新在同一个原子语句中完成；
        // SQLite 没有行级 FOR UPDATE，写入本身由数据库写锁串行化。
        let task = sqlx::query_as::<_, Task>(
            r#"
            UPDATE tasks
            SET status = 'in_progress', version = version + 1, updated_at = ?
            WHERE id = (
                SELECT id FROM tasks
                WHERE tenant_id = ? AND status = 'todo' AND deleted_at IS NULL
                ORDER BY priority DESC, created_at ASC
                LIMIT 1
            )
            RETURNING id, tenant_id, title, description, status, priority,
                      version, created_at, updated_at
            "#,
        )
        .bind(&now)
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await?;

        let Some(task) = task else {
            tx.rollback().await?;
            return Ok(None);
        };

        Self::insert_event(
            &mut tx,
            task.id,
            "claimed",
            serde_json::json!({ "version": task.version }),
            &now,
        )
        .await?;
        tx.commit().await?;
        Ok(Some(task))
    }
    // ANCHOR_END: claim_next
}

fn sql_timestamp(value: DateTime<Utc>) -> String {
    // 固定 6 位小数，保证 TEXT 的字典序与时间顺序一致。
    value.to_rfc3339_opts(SecondsFormat::Micros, true)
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
    fn settings_have_sane_defaults() {
        let settings = DbSettings::default();
        assert!(settings.max_connections >= 1);
        assert!(settings.min_connections <= settings.max_connections);
        assert!(settings.busy_timeout > Duration::ZERO);
    }

    #[test]
    fn timestamps_are_fixed_width_utc() {
        let value = DateTime::<Utc>::from_timestamp_micros(1_700_000_000_123_456).expect("time");
        assert_eq!(sql_timestamp(value), "2023-11-14T22:13:20.123456Z");
    }
}
