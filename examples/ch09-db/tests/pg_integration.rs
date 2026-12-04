//! 9.8 真实 PostgreSQL 集成测试。
//!
//! 默认 `cargo test` 不要求数据库：没有 `TEST_DATABASE_URL` 时测试直接返回。
//! 在 CI 中用 testcontainers 启动 PostgreSQL 后设置该变量即可跑真实 SQL：
//!
//! ```sh
//! TEST_DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/axum_book_test \
//!     cargo test --test pg_integration
//! ```

use ch09_db::{
    model::{NewTask, TaskStatus, UpdateTask},
    pagination::{KeysetFilter, OffsetFilter},
    postgres::{PgTaskRepository, run_migrations},
    repository::{RepoError, TaskRepository},
};
use sqlx::{PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

// ANCHOR: pg_test_setup
async fn test_repo() -> Option<(PgTaskRepository, PgPool)> {
    let url = std::env::var("TEST_DATABASE_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())?;
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect TEST_DATABASE_URL");
    run_migrations(&pool)
        .await
        .expect("run migrations on test database");
    Some((PgTaskRepository::new(pool.clone()), pool))
}
// ANCHOR_END: pg_test_setup

fn new_task(title: &str) -> NewTask {
    NewTask {
        title: title.to_owned(),
        description: Some("integration test".to_owned()),
        priority: Some(3),
    }
}

#[tokio::test]
async fn pg_repository_round_trip() {
    let Some((repo, pool)) = test_repo().await else {
        eprintln!("TEST_DATABASE_URL is not set; skipping PostgreSQL integration test");
        return;
    };

    let tenant = Uuid::new_v4();
    let task = repo
        .create(tenant, new_task("first"))
        .await
        .expect("create task");
    repo.create(tenant, new_task("second"))
        .await
        .expect("create second task");

    let fetched = repo.get(tenant, task.id).await.expect("get task");
    assert_eq!(fetched.title, "first");
    assert_eq!(fetched.status, TaskStatus::Todo);
    assert_eq!(fetched.version, 0);

    let offset = repo
        .list_offset(
            tenant,
            OffsetFilter {
                status: None,
                page: 1,
                page_size: 10,
            },
        )
        .await
        .expect("offset page");
    assert_eq!(offset.items.len(), 2);
    assert_eq!(offset.page.total, 2);

    let keyset = repo
        .list_keyset(
            tenant,
            KeysetFilter {
                status: None,
                limit: 1,
                cursor: None,
            },
        )
        .await
        .expect("keyset page");
    assert_eq!(keyset.items.len(), 1);
    assert!(keyset.has_more);
    let cursor =
        ch09_db::pagination::Cursor::decode(keyset.next_cursor.as_deref().expect("next cursor"))
            .expect("decode cursor");
    let next = repo
        .list_keyset(
            tenant,
            KeysetFilter {
                status: None,
                limit: 1,
                cursor: Some(cursor),
            },
        )
        .await
        .expect("second keyset page");
    assert_eq!(next.items.len(), 1);
    assert_ne!(keyset.items[0].id, next.items[0].id);

    let updated = repo
        .update(
            tenant,
            task.id,
            UpdateTask {
                title: Some("renamed".to_owned()),
                description: None,
                status: None,
                priority: None,
                version: 0,
            },
        )
        .await
        .expect("update with version 0");
    assert_eq!(updated.version, 1);
    assert_eq!(updated.title, "renamed");

    let stale = repo
        .update(
            tenant,
            task.id,
            UpdateTask {
                title: Some("stale".to_owned()),
                description: None,
                status: None,
                priority: None,
                version: 0,
            },
        )
        .await
        .expect_err("stale version must fail");
    assert!(matches!(stale, RepoError::Conflict(_)));

    let claimed = repo
        .claim_next(tenant)
        .await
        .expect("claim")
        .expect("a todo task");
    assert_eq!(claimed.status, TaskStatus::InProgress);

    repo.soft_delete(tenant, task.id)
        .await
        .expect("soft delete");
    assert!(matches!(
        repo.get(tenant, task.id).await,
        Err(RepoError::NotFound)
    ));

    pool.close().await;
}
