//! 基础设施层：SQLite 连接池、迁移与仓库实现。

pub mod sqlite;

pub use sqlite::{
    DbSettings, SqliteProjectRepository, connect_pool, demo_tenant_id, demo_user_id,
    run_migrations, seed_demo,
};
