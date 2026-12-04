//! 9.4 编译期校验查询（可选 feature）。
//!
//! `query!` 在编译期连接 `DATABASE_URL` 指向的数据库，或读取
//! `.sqlx/query-*.json` 离线缓存，检查 SQL 语法、表结构、列类型与 nullability。
//!
//! 因为本示例的默认构建不要求数据库，这个模块由 `query-macro` feature 控制；
//! 启用步骤见本章 9.4 与 README。

use sqlx::SqlitePool;
use uuid::Uuid;

/// 返回任务标题。`row.title` 的类型由编译期元数据确定。
pub async fn task_title(pool: &SqlitePool, id: Uuid) -> Result<String, sqlx::Error> {
    let row = sqlx::query!("SELECT title FROM tasks WHERE id = ?", id)
        .fetch_one(pool)
        .await?;
    Ok(row.title)
}
