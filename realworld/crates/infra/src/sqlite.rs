//! SQLite 实现：连接池、迁移与 `ProjectRepository`。
//!
//! 行映射在 `row_to_project` 中完成；`sqlx::Error` 在这里翻译成
//! `RepositoryError`，不会泄漏到应用层或 HTTP 层。

use std::{str::FromStr, time::Duration};

use application::{ProjectRepository, RepositoryError};
use async_trait::async_trait;
use domain::{Project, ProjectSnapshot};
use shared::{
    Timestamp,
    time::{from_rfc3339, to_rfc3339},
};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct DbSettings {
    pub max_connections: u32,
    pub min_connections: u32,
    pub acquire_timeout: Duration,
    pub idle_timeout: Duration,
    pub max_lifetime: Duration,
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

// ANCHOR: sqlite_pool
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
// ANCHOR_END: sqlite_pool

// ANCHOR: migrations
pub async fn run_migrations(pool: &SqlitePool) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!("../../migrations").run(pool).await
}
// ANCHOR_END: migrations

/// Ch 11 的本地演示租户与用户；Ch 12 接入注册后移除。
pub fn demo_tenant_id() -> Uuid {
    Uuid::from_u128(0x1111_1111_1111_1111_1111_1111_1111_1111)
}

pub fn demo_user_id() -> Uuid {
    Uuid::from_u128(0x2222_2222_2222_2222_2222_2222_2222_2222)
}

/// 插入演示租户与管理员用户（幂等）。仅用于本地联调。
pub async fn seed_demo(pool: &SqlitePool, password_hash: &str) -> Result<(), sqlx::Error> {
    let now = to_rfc3339(shared::now());
    let mut tx = pool.begin().await?;
    sqlx::query(
        r#"
        INSERT OR IGNORE INTO tenants (id, name, created_at, updated_at)
        VALUES (?, ?, ?, ?)
        "#,
    )
    .bind(demo_tenant_id())
    .bind("Demo Tenant")
    .bind(&now)
    .bind(&now)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        r#"
        INSERT OR IGNORE INTO users
            (id, tenant_id, email, password_hash, display_name, role,
             disabled, created_at, updated_at, email_verified_at)
        VALUES (?, ?, ?, ?, ?, 'admin', 0, ?, ?, ?)
        "#,
    )
    .bind(demo_user_id())
    .bind(demo_tenant_id())
    .bind("demo@example.com")
    .bind(password_hash)
    .bind("Demo Admin")
    .bind(&now)
    .bind(&now)
    .bind(&now)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(())
}

#[derive(Clone)]
pub struct SqliteProjectRepository {
    pool: SqlitePool,
}

impl SqliteProjectRepository {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }
}

#[async_trait]
impl ProjectRepository for SqliteProjectRepository {
    // ANCHOR: project_insert
    async fn insert(&self, project: &Project) -> Result<(), RepositoryError> {
        let result = sqlx::query(
            r#"
            INSERT INTO projects
                (id, tenant_id, owner_id, name, description,
                 created_at, updated_at, deleted_at)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(project.id())
        .bind(project.tenant_id())
        .bind(project.owner_id())
        .bind(project.name().as_str())
        .bind(project.description())
        .bind(to_rfc3339(project.created_at()))
        .bind(to_rfc3339(project.updated_at()))
        .bind(project.deleted_at().map(to_rfc3339))
        .execute(&self.pool)
        .await;

        match result {
            Ok(_) => Ok(()),
            Err(sqlx::Error::Database(error)) if error.is_unique_violation() => Err(
                RepositoryError::Conflict("project name already exists for this tenant".to_owned()),
            ),
            Err(sqlx::Error::Database(error)) if error.is_foreign_key_violation() => {
                Err(RepositoryError::Conflict(
                    "referenced record does not exist or belongs to another tenant".to_owned(),
                ))
            }
            Err(error) => Err(map_sqlx(error)),
        }
    }
    // ANCHOR_END: project_insert

    async fn find(&self, tenant_id: Uuid, id: Uuid) -> Result<Option<Project>, RepositoryError> {
        let row = sqlx::query_as::<_, ProjectRow>(
            r#"
            SELECT id, tenant_id, owner_id, name, description,
                   created_at, updated_at, deleted_at
            FROM projects
            WHERE tenant_id = ? AND id = ? AND deleted_at IS NULL
            "#,
        )
        .bind(tenant_id)
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx)?;

        row.map(row_to_project).transpose()
    }

    async fn list(&self, tenant_id: Uuid, limit: u32) -> Result<Vec<Project>, RepositoryError> {
        let rows = sqlx::query_as::<_, ProjectRow>(
            r#"
            SELECT id, tenant_id, owner_id, name, description,
                   created_at, updated_at, deleted_at
            FROM projects
            WHERE tenant_id = ? AND deleted_at IS NULL
            ORDER BY created_at ASC, id ASC
            LIMIT ?
            "#,
        )
        .bind(tenant_id)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx)?;

        rows.into_iter().map(row_to_project).collect()
    }

    // ANCHOR: project_soft_delete
    async fn soft_delete(
        &self,
        tenant_id: Uuid,
        id: Uuid,
        now: Timestamp,
    ) -> Result<bool, RepositoryError> {
        let result = sqlx::query(
            r#"
            UPDATE projects
            SET deleted_at = ?, updated_at = ?
            WHERE tenant_id = ? AND id = ? AND deleted_at IS NULL
            "#,
        )
        .bind(to_rfc3339(now))
        .bind(to_rfc3339(now))
        .bind(tenant_id)
        .bind(id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx)?;

        Ok(result.rows_affected() > 0)
    }
    // ANCHOR_END: project_soft_delete
}

#[derive(Debug, sqlx::FromRow)]
struct ProjectRow {
    id: Uuid,
    tenant_id: Uuid,
    owner_id: Uuid,
    name: String,
    description: Option<String>,
    created_at: String,
    updated_at: String,
    deleted_at: Option<String>,
}

// ANCHOR: project_row_mapping
fn row_to_project(row: ProjectRow) -> Result<Project, RepositoryError> {
    let created_at = from_rfc3339(&row.created_at)
        .map_err(|error| RepositoryError::Unexpected(error.to_string()))?;
    let updated_at = from_rfc3339(&row.updated_at)
        .map_err(|error| RepositoryError::Unexpected(error.to_string()))?;
    let deleted_at = row
        .deleted_at
        .map(|value| from_rfc3339(&value))
        .transpose()
        .map_err(|error| RepositoryError::Unexpected(error.to_string()))?;

    Project::restore(ProjectSnapshot {
        id: row.id,
        tenant_id: row.tenant_id,
        owner_id: row.owner_id,
        name: row.name,
        description: row.description,
        created_at,
        updated_at,
        deleted_at,
    })
    .map_err(|error| RepositoryError::Unexpected(error.to_string()))
}
// ANCHOR_END: project_row_mapping

fn map_sqlx(error: sqlx::Error) -> RepositoryError {
    match error {
        sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed | sqlx::Error::Io(_) => {
            RepositoryError::Unavailable(error.to_string())
        }
        other => RepositoryError::Unexpected(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use domain::{NewProject, ProjectName};
    use shared::now;

    use super::*;

    async fn test_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        run_migrations(&pool).await.expect("migrations");
        seed_demo(&pool, "!demo-user-cannot-login!")
            .await
            .expect("seed");
        pool
    }

    fn sample_project(tenant_id: Uuid) -> Project {
        Project::new(
            NewProject {
                tenant_id,
                owner_id: demo_user_id(),
                name: ProjectName::parse("Apollo").expect("name"),
                description: Some("launch plan".to_owned()),
            },
            now(),
        )
        .expect("project")
    }

    #[tokio::test]
    async fn insert_find_and_list() {
        let repo = SqliteProjectRepository::new(test_pool().await);
        let project = sample_project(demo_tenant_id());

        repo.insert(&project).await.expect("insert");
        let found = repo
            .find(project.tenant_id(), project.id())
            .await
            .expect("find")
            .expect("present");
        assert_eq!(found.id(), project.id());
        assert_eq!(found.name().as_str(), "Apollo");

        let listed = repo.list(project.tenant_id(), 20).await.expect("list");
        assert_eq!(listed.len(), 1);
    }

    #[tokio::test]
    async fn duplicate_name_is_conflict() {
        let repo = SqliteProjectRepository::new(test_pool().await);
        let tenant_id = demo_tenant_id();
        repo.insert(&sample_project(tenant_id))
            .await
            .expect("first");

        let error = repo
            .insert(&sample_project(tenant_id))
            .await
            .expect_err("duplicate");
        assert!(matches!(error, RepositoryError::Conflict(_)));
    }

    #[tokio::test]
    async fn soft_delete_hides_project() {
        let repo = SqliteProjectRepository::new(test_pool().await);
        let project = sample_project(demo_tenant_id());
        repo.insert(&project).await.expect("insert");

        assert!(
            repo.soft_delete(project.tenant_id(), project.id(), now())
                .await
                .expect("delete")
        );
        assert!(
            !repo
                .soft_delete(project.tenant_id(), project.id(), now())
                .await
                .expect("second delete")
        );
        assert!(
            repo.find(project.tenant_id(), project.id())
                .await
                .expect("find")
                .is_none()
        );
        assert!(
            repo.list(project.tenant_id(), 20)
                .await
                .expect("list")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn migration_creates_updated_at_trigger() {
        let pool = test_pool().await;
        let trigger: Option<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master \
             WHERE type = 'trigger' AND name = 'trg_projects_updated_at'",
        )
        .fetch_optional(&pool)
        .await
        .expect("query");
        assert_eq!(trigger.as_deref(), Some("trg_projects_updated_at"));
    }

    #[tokio::test]
    async fn updated_at_trigger_fires_on_direct_update() {
        let pool = test_pool().await;
        let repo = SqliteProjectRepository::new(pool.clone());
        let project = sample_project(demo_tenant_id());
        repo.insert(&project).await.expect("insert");

        let before = project.updated_at();
        tokio::time::sleep(Duration::from_millis(5)).await;
        sqlx::query("UPDATE projects SET name = ? WHERE id = ?")
            .bind("Apollo 2")
            .bind(project.id())
            .execute(&pool)
            .await
            .expect("update");

        let found = repo
            .find(project.tenant_id(), project.id())
            .await
            .expect("find")
            .expect("present");
        assert!(found.updated_at() > before);
        assert_eq!(found.name().as_str(), "Apollo 2");
    }
}
