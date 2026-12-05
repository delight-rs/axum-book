//! 10.2 / 10.5 用户与刷新令牌仓库：SQLite 实现。
//!
//! 密码哈希与 token 哈希只在这里落库；上层拿不到明文密码或明文刷新令牌。

use std::{str::FromStr, time::Duration};

use chrono::Utc;
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};
use uuid::Uuid;

use crate::{
    model::{PublicUser, Role, User},
    token::{now_timestamp, sql_timestamp},
};

// ANCHOR: repo_error
#[derive(Debug, thiserror::Error)]
pub enum AuthRepoError {
    #[error("user not found")]
    NotFound,
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("refresh token is invalid")]
    RefreshInvalid,
    #[error("refresh token expired")]
    RefreshExpired,
    #[error("refresh token reuse detected")]
    RefreshReused,
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}
// ANCHOR_END: repo_error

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

// ANCHOR: connect_pool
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

pub async fn run_migrations(pool: &SqlitePool) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!("./migrations").run(pool).await
}

#[derive(Clone)]
pub struct AuthRepository {
    pool: SqlitePool,
}

impl AuthRepository {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    // ANCHOR: create_user
    /// 创建用户；`(tenant_id, email)` 唯一，冲突返回 409 语义。
    pub async fn create_user(
        &self,
        tenant_id: Uuid,
        email: &str,
        password_hash: &str,
        display_name: &str,
        role: Role,
    ) -> Result<User, AuthRepoError> {
        let now = now_timestamp();
        let result = sqlx::query_as::<_, User>(
            r#"
            INSERT INTO users
                (id, tenant_id, email, password_hash, display_name, role,
                 disabled, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?, 0, ?, ?)
            RETURNING id, tenant_id, email, password_hash, display_name, role,
                      disabled, created_at, updated_at
            "#,
        )
        .bind(Uuid::new_v4())
        .bind(tenant_id)
        .bind(email)
        .bind(password_hash)
        .bind(display_name)
        .bind(role)
        .bind(&now)
        .bind(&now)
        .fetch_one(&self.pool)
        .await;

        match result {
            Ok(user) => Ok(user),
            Err(sqlx::Error::Database(error)) if error.is_unique_violation() => Err(
                AuthRepoError::Conflict("email is already registered for this tenant".to_owned()),
            ),
            Err(error) => Err(AuthRepoError::Database(error)),
        }
    }
    // ANCHOR_END: create_user

    pub async fn find_by_email(
        &self,
        tenant_id: Uuid,
        email: &str,
    ) -> Result<Option<User>, AuthRepoError> {
        sqlx::query_as::<_, User>(
            r#"
            SELECT id, tenant_id, email, password_hash, display_name, role,
                   disabled, created_at, updated_at
            FROM users
            WHERE tenant_id = ? AND email = ?
            "#,
        )
        .bind(tenant_id)
        .bind(email)
        .fetch_optional(&self.pool)
        .await
        .map_err(Into::into)
    }

    pub async fn find_by_id(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
    ) -> Result<Option<User>, AuthRepoError> {
        sqlx::query_as::<_, User>(
            r#"
            SELECT id, tenant_id, email, password_hash, display_name, role,
                   disabled, created_at, updated_at
            FROM users
            WHERE tenant_id = ? AND id = ? AND disabled = 0
            "#,
        )
        .bind(tenant_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(Into::into)
    }

    pub async fn public_user(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
    ) -> Result<PublicUser, AuthRepoError> {
        let user = sqlx::query_as::<_, User>(
            r#"
            SELECT id, tenant_id, email, password_hash, display_name, role,
                   disabled, created_at, updated_at
            FROM users
            WHERE tenant_id = ? AND id = ? AND disabled = 0
            "#,
        )
        .bind(tenant_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(AuthRepoError::NotFound)?;
        Ok(PublicUser::from(&user))
    }

    pub async fn list_users(&self, tenant_id: Uuid) -> Result<Vec<PublicUser>, AuthRepoError> {
        let users = sqlx::query_as::<_, User>(
            r#"
            SELECT id, tenant_id, email, password_hash, display_name, role,
                   disabled, created_at, updated_at
            FROM users
            WHERE tenant_id = ? AND disabled = 0
            ORDER BY created_at ASC, id ASC
            "#,
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(users.iter().map(PublicUser::from).collect())
    }

    pub async fn update_password(
        &self,
        user_id: Uuid,
        password_hash: &str,
    ) -> Result<(), AuthRepoError> {
        let result = sqlx::query("UPDATE users SET password_hash = ?, updated_at = ? WHERE id = ?")
            .bind(password_hash)
            .bind(now_timestamp())
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        if result.rows_affected() == 0 {
            return Err(AuthRepoError::NotFound);
        }
        Ok(())
    }

    // ANCHOR: insert_refresh
    pub async fn insert_refresh_token(
        &self,
        user_id: Uuid,
        family_id: Uuid,
        token_hash: &str,
        expires_at: &str,
    ) -> Result<(), AuthRepoError> {
        sqlx::query(
            r#"
            INSERT INTO refresh_tokens
                (id, user_id, family_id, token_hash, expires_at, created_at)
            VALUES (?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(Uuid::new_v4())
        .bind(user_id)
        .bind(family_id)
        .bind(token_hash)
        .bind(expires_at)
        .bind(now_timestamp())
        .execute(&self.pool)
        .await?;
        Ok(())
    }
    // ANCHOR_END: insert_refresh

    // ANCHOR: rotate_refresh
    /// 原子轮换刷新令牌：
    /// - 旧 token 未撤销且未过期：标记撤销并插入同 family 的新 token；
    /// - 旧 token 已撤销：判定为复用，吊销整个 family；
    /// - 过期/不存在：返回统一错误。
    pub async fn rotate_refresh_token(
        &self,
        old_hash: &str,
        new_hash: &str,
        new_expires_at: &str,
    ) -> Result<(User, Uuid), AuthRepoError> {
        let now = now_timestamp();
        let new_id = Uuid::new_v4();

        // 先执行写语句拿到写锁，避免“先读后升级写锁”的 SQLITE_BUSY。
        let mut tx = self.pool.begin().await?;
        let old = sqlx::query_as::<_, RefreshRow>(
            r#"
            UPDATE refresh_tokens
            SET revoked_at = ?, replaced_by = ?
            WHERE token_hash = ? AND revoked_at IS NULL AND expires_at > ?
            RETURNING user_id, family_id, expires_at, revoked_at
            "#,
        )
        .bind(&now)
        .bind(new_id)
        .bind(old_hash)
        .bind(&now)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(old) = old {
            let user = sqlx::query_as::<_, User>(
                r#"
                SELECT id, tenant_id, email, password_hash, display_name, role,
                       disabled, created_at, updated_at
                FROM users
                WHERE id = ? AND disabled = 0
                "#,
            )
            .bind(old.user_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(AuthRepoError::NotFound)?;

            sqlx::query(
                r#"
                INSERT INTO refresh_tokens
                    (id, user_id, family_id, token_hash, expires_at, created_at)
                VALUES (?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(new_id)
            .bind(user.id)
            .bind(old.family_id)
            .bind(new_hash)
            .bind(new_expires_at)
            .bind(&now)
            .execute(&mut *tx)
            .await?;

            tx.commit().await?;
            return Ok((user, old.family_id));
        }

        let existing = sqlx::query_as::<_, RefreshRow>(
            r#"
            SELECT user_id, family_id, expires_at, revoked_at
            FROM refresh_tokens
            WHERE token_hash = ?
            "#,
        )
        .bind(old_hash)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(existing) = existing {
            if existing.revoked_at.is_some() {
                sqlx::query(
                    "UPDATE refresh_tokens SET revoked_at = ? \
                     WHERE family_id = ? AND revoked_at IS NULL",
                )
                .bind(&now)
                .bind(existing.family_id)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                return Err(AuthRepoError::RefreshReused);
            }
            if existing.expires_at <= now {
                sqlx::query(
                    "UPDATE refresh_tokens SET revoked_at = ? \
                     WHERE family_id = ? AND revoked_at IS NULL",
                )
                .bind(&now)
                .bind(existing.family_id)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                return Err(AuthRepoError::RefreshExpired);
            }
        }

        tx.rollback().await?;
        Err(AuthRepoError::RefreshInvalid)
    }
    // ANCHOR_END: rotate_refresh

    // ANCHOR: revoke_family
    /// 登出：按 token 找到 family，吊销该 family 的所有刷新令牌。
    /// token 不存在时保持幂等，不向调用方泄露信息。
    pub async fn revoke_family_by_token(&self, token_hash: &str) -> Result<(), AuthRepoError> {
        sqlx::query(
            "UPDATE refresh_tokens SET revoked_at = ? \
             WHERE family_id = (SELECT family_id FROM refresh_tokens WHERE token_hash = ?) \
             AND revoked_at IS NULL",
        )
        .bind(now_timestamp())
        .bind(token_hash)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
    // ANCHOR_END: revoke_family

    pub async fn revoke_all_for_user(&self, user_id: Uuid) -> Result<(), AuthRepoError> {
        sqlx::query(
            "UPDATE refresh_tokens SET revoked_at = ? \
             WHERE user_id = ? AND revoked_at IS NULL",
        )
        .bind(now_timestamp())
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn count_active_refresh_tokens(&self, user_id: Uuid) -> Result<i64, AuthRepoError> {
        let count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM refresh_tokens \
             WHERE user_id = ? AND revoked_at IS NULL AND expires_at > ?",
        )
        .bind(user_id)
        .bind(sql_timestamp(Utc::now()))
        .fetch_one(&self.pool)
        .await?;
        Ok(count)
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct RefreshRow {
    user_id: Uuid,
    family_id: Uuid,
    expires_at: String,
    revoked_at: Option<String>,
}
