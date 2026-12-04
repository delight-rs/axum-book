//! 9.8 真实 SQLite 集成测试。
//!
//! SQLite 是嵌入式的，所以测试不需要 Docker 或外部服务：每个测试使用
//! 独立的 `sqlite::memory:` 数据库，运行真实迁移与 SQL，结束后连接池关闭。
//!
//! ```sh
//! cargo test --test sqlite_integration
//! ```

use std::str::FromStr;

use ch09_db::{
    model::{NewTask, TaskStatus, UpdateTask},
    pagination::{KeysetFilter, OffsetFilter},
    repository::{RepoError, TaskRepository},
    sqlite::{SqliteTaskRepository, run_migrations},
};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use uuid::Uuid;

// ANCHOR: sqlite_test_setup
async fn test_repo() -> (SqliteTaskRepository, SqlitePool) {
    // 内存数据库默认“一连接一库”，必须限制为单连接，迁移和查询才在同一个库上。
    let options = SqliteConnectOptions::from_str("sqlite::memory:")
        .expect("parse sqlite url")
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .min_connections(1)
        .connect_with(options)
        .await
        .expect("connect in-memory sqlite");
    run_migrations(&pool)
        .await
        .expect("run migrations on in-memory sqlite");
    (SqliteTaskRepository::new(pool.clone()), pool)
}
// ANCHOR_END: sqlite_test_setup

fn new_task(title: &str) -> NewTask {
    NewTask {
        title: title.to_owned(),
        description: Some("integration test".to_owned()),
        priority: Some(3),
    }
}

#[tokio::test]
async fn sqlite_repository_round_trip() {
    let (repo, pool) = test_repo().await;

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
