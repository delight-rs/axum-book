//! 基础设施层：SQLite 连接池、迁移与仓库实现。

pub mod auth;
pub mod sqlite;

pub use auth::{Argon2PasswordHasher, JwtTokenService, LogNotifier, SqliteAuthRepository};
pub use sqlite::{
    DbSettings, SqliteProjectRepository, connect_pool, demo_tenant_id, demo_user_id,
    run_migrations, seed_demo,
};
