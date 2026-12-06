//! SQLite 认证仓库：用户、刷新令牌、一次性 token、RBAC 与审计日志。

use std::convert::TryFrom;

use application::auth::{AccountTokenKind, AuditEntry, AuthRepoError, AuthRepository, StoredUser};
use async_trait::async_trait;
use domain::{Role, User, UserSnapshot};
use shared::{Timestamp, from_rfc3339, now, to_rfc3339};
use sqlx::SqlitePool;
use uuid::Uuid;

const USER_COLUMNS: &str = "id, tenant_id, email, password_hash, display_name, role, \
     disabled, created_at, updated_at, deleted_at, email_verified_at, \
     token_version, failed_login_attempts, locked_until";

#[derive(Clone)]
pub struct SqliteAuthRepository {
    pool: SqlitePool,
}

impl SqliteAuthRepository {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }
}

#[async_trait]
impl AuthRepository for SqliteAuthRepository {
    async fn insert_user(&self, user: &User) -> Result<(), AuthRepoError> {
        let result = sqlx::query(
            r#"
            INSERT INTO users
                (id, tenant_id, email, password_hash, display_name, role, disabled,
                 created_at, updated_at, deleted_at, email_verified_at,
                 token_version, failed_login_attempts, locked_until)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, 0, 0, NULL)
            "#,
        )
        .bind(user.id())
        .bind(user.tenant_id())
        .bind(user.email().as_str())
        .bind(user.password_hash())
        .bind(user.display_name().as_str())
        .bind(user.role().as_str())
        .bind(user.is_disabled())
        .bind(to_rfc3339(user.created_at()))
        .bind(to_rfc3339(user.updated_at()))
        .bind(user.deleted_at().map(to_rfc3339))
        .execute(&self.pool)
        .await;

        match result {
            Ok(_) => Ok(()),
            Err(sqlx::Error::Database(error)) if error.is_unique_violation() => Err(
                AuthRepoError::Conflict("email is already registered for this tenant".to_owned()),
            ),
            Err(sqlx::Error::Database(error)) if error.is_foreign_key_violation() => {
                Err(AuthRepoError::Conflict("tenant does not exist".to_owned()))
            }
            Err(error) => Err(map_sqlx(error)),
        }
    }

    async fn find_by_email(
        &self,
        tenant_id: Uuid,
        email: &str,
    ) -> Result<Option<StoredUser>, AuthRepoError> {
        let query = format!(
            "SELECT {USER_COLUMNS} FROM users \
             WHERE tenant_id = ? AND email = ? AND deleted_at IS NULL"
        );
        let row = sqlx::query_as::<_, StoredUserRow>(&query)
            .bind(tenant_id)
            .bind(email)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx)?;
        row.map(row_to_stored_user).transpose()
    }

    async fn find_by_id(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
    ) -> Result<Option<StoredUser>, AuthRepoError> {
        let query = format!(
            "SELECT {USER_COLUMNS} FROM users \
             WHERE tenant_id = ? AND id = ? AND deleted_at IS NULL"
        );
        let row = sqlx::query_as::<_, StoredUserRow>(&query)
            .bind(tenant_id)
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx)?;
        row.map(row_to_stored_user).transpose()
    }

    async fn find_by_id_any_tenant(
        &self,
        user_id: Uuid,
    ) -> Result<Option<StoredUser>, AuthRepoError> {
        let query = format!("SELECT {USER_COLUMNS} FROM users WHERE id = ? AND deleted_at IS NULL");
        let row = sqlx::query_as::<_, StoredUserRow>(&query)
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx)?;
        row.map(row_to_stored_user).transpose()
    }

    async fn list_by_tenant(&self, tenant_id: Uuid) -> Result<Vec<StoredUser>, AuthRepoError> {
        let query = format!(
            "SELECT {USER_COLUMNS} FROM users \
             WHERE tenant_id = ? AND deleted_at IS NULL \
             ORDER BY created_at ASC, id ASC"
        );
        let rows = sqlx::query_as::<_, StoredUserRow>(&query)
            .bind(tenant_id)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx)?;
        rows.into_iter().map(row_to_stored_user).collect()
    }

    async fn set_email_verified(&self, user_id: Uuid, now: Timestamp) -> Result<(), AuthRepoError> {
        let result =
            sqlx::query("UPDATE users SET email_verified_at = ?, updated_at = ? WHERE id = ?")
                .bind(to_rfc3339(now))
                .bind(to_rfc3339(now))
                .bind(user_id)
                .execute(&self.pool)
                .await
                .map_err(map_sqlx)?;
        if result.rows_affected() == 0 {
            return Err(AuthRepoError::NotFound);
        }
        Ok(())
    }

    // ANCHOR: login_security
    async fn record_login_failure(
        &self,
        user_id: Uuid,
        attempts: u32,
        locked_until: Option<Timestamp>,
        now: Timestamp,
    ) -> Result<(), AuthRepoError> {
        let result = sqlx::query(
            "UPDATE users SET failed_login_attempts = ?, locked_until = ?, updated_at = ? \
             WHERE id = ?",
        )
        .bind(i64::from(attempts))
        .bind(locked_until.map(to_rfc3339))
        .bind(to_rfc3339(now))
        .bind(user_id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx)?;
        if result.rows_affected() == 0 {
            return Err(AuthRepoError::NotFound);
        }
        Ok(())
    }

    async fn record_login_success(
        &self,
        user_id: Uuid,
        now: Timestamp,
    ) -> Result<(), AuthRepoError> {
        let result = sqlx::query(
            "UPDATE users SET failed_login_attempts = 0, locked_until = NULL, updated_at = ? \
             WHERE id = ?",
        )
        .bind(to_rfc3339(now))
        .bind(user_id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx)?;
        if result.rows_affected() == 0 {
            return Err(AuthRepoError::NotFound);
        }
        Ok(())
    }
    // ANCHOR_END: login_security

    // ANCHOR: reset_password_repo
    async fn reset_password(
        &self,
        user_id: Uuid,
        password_hash: &str,
        now: Timestamp,
    ) -> Result<(), AuthRepoError> {
        let now_text = to_rfc3339(now);
        let mut tx = self.pool.begin().await.map_err(map_sqlx)?;

        let result = sqlx::query(
            "UPDATE users \
             SET password_hash = ?, token_version = token_version + 1, \
                 failed_login_attempts = 0, locked_until = NULL, \
                 email_verified_at = COALESCE(email_verified_at, ?), updated_at = ? \
             WHERE id = ?",
        )
        .bind(password_hash)
        .bind(&now_text)
        .bind(&now_text)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx)?;
        if result.rows_affected() == 0 {
            return Err(AuthRepoError::NotFound);
        }

        sqlx::query(
            "UPDATE refresh_tokens SET revoked_at = ? \
             WHERE user_id = ? AND revoked_at IS NULL",
        )
        .bind(&now_text)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx)?;

        sqlx::query(
            "UPDATE account_tokens SET consumed_at = ? \
             WHERE user_id = ? AND kind = 'password_reset' AND consumed_at IS NULL",
        )
        .bind(&now_text)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx)?;

        tx.commit().await.map_err(map_sqlx)?;
        Ok(())
    }
    // ANCHOR_END: reset_password_repo

    async fn insert_refresh_token(
        &self,
        user_id: Uuid,
        family_id: Uuid,
        token_hash: &str,
        expires_at: Timestamp,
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
        .bind(to_rfc3339(expires_at))
        .bind(to_rfc3339(now()))
        .execute(&self.pool)
        .await
        .map_err(map_sqlx)?;
        Ok(())
    }

    async fn rotate_refresh_token(
        &self,
        old_hash: &str,
        new_hash: &str,
        new_expires_at: Timestamp,
    ) -> Result<StoredUser, AuthRepoError> {
        let now_text = to_rfc3339(now());
        let new_id = Uuid::new_v4();
        let mut tx = self.pool.begin().await.map_err(map_sqlx)?;

        let old = sqlx::query_as::<_, OldRefreshRow>(
            r#"
            UPDATE refresh_tokens
            SET revoked_at = ?, replaced_by = ?
            WHERE token_hash = ? AND revoked_at IS NULL AND expires_at > ?
            RETURNING user_id, family_id
            "#,
        )
        .bind(&now_text)
        .bind(new_id)
        .bind(old_hash)
        .bind(&now_text)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_sqlx)?;

        if let Some(old) = old {
            let query =
                format!("SELECT {USER_COLUMNS} FROM users WHERE id = ? AND deleted_at IS NULL");
            let user_row = sqlx::query_as::<_, StoredUserRow>(&query)
                .bind(old.user_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_sqlx)?
                .ok_or(AuthRepoError::NotFound)?;
            let stored = row_to_stored_user(user_row)?;

            sqlx::query(
                r#"
                INSERT INTO refresh_tokens
                    (id, user_id, family_id, token_hash, expires_at, created_at)
                VALUES (?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(new_id)
            .bind(old.user_id)
            .bind(old.family_id)
            .bind(new_hash)
            .bind(to_rfc3339(new_expires_at))
            .bind(&now_text)
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx)?;

            tx.commit().await.map_err(map_sqlx)?;
            return Ok(stored);
        }

        let existing = sqlx::query_as::<_, RefreshRow>(
            "SELECT family_id, expires_at, revoked_at \
             FROM refresh_tokens WHERE token_hash = ?",
        )
        .bind(old_hash)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_sqlx)?;

        if let Some(existing) = existing {
            if existing.revoked_at.is_some() {
                revoke_family(&mut tx, existing.family_id, &now_text).await?;
                tx.commit().await.map_err(map_sqlx)?;
                return Err(AuthRepoError::RefreshReused);
            }
            if existing.expires_at <= now_text {
                revoke_family(&mut tx, existing.family_id, &now_text).await?;
                tx.commit().await.map_err(map_sqlx)?;
                return Err(AuthRepoError::RefreshExpired);
            }
        }

        tx.rollback().await.map_err(map_sqlx)?;
        Err(AuthRepoError::RefreshInvalid)
    }

    async fn revoke_refresh_family(&self, token_hash: &str) -> Result<Option<Uuid>, AuthRepoError> {
        let now_text = to_rfc3339(now());
        let mut tx = self.pool.begin().await.map_err(map_sqlx)?;
        let user_id = sqlx::query_scalar::<_, Uuid>(
            "SELECT user_id FROM refresh_tokens WHERE token_hash = ?",
        )
        .bind(token_hash)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_sqlx)?;

        let Some(user_id) = user_id else {
            tx.rollback().await.map_err(map_sqlx)?;
            return Ok(None);
        };

        sqlx::query(
            "UPDATE refresh_tokens SET revoked_at = ? \
             WHERE family_id = (SELECT family_id FROM refresh_tokens WHERE token_hash = ?) \
             AND revoked_at IS NULL",
        )
        .bind(&now_text)
        .bind(token_hash)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx)?;
        tx.commit().await.map_err(map_sqlx)?;
        Ok(Some(user_id))
    }

    async fn revoke_all_refresh_for_user(&self, user_id: Uuid) -> Result<(), AuthRepoError> {
        sqlx::query(
            "UPDATE refresh_tokens SET revoked_at = ? \
             WHERE user_id = ? AND revoked_at IS NULL",
        )
        .bind(to_rfc3339(now()))
        .bind(user_id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx)?;
        Ok(())
    }

    async fn insert_account_token(
        &self,
        user_id: Uuid,
        kind: AccountTokenKind,
        token_hash: &str,
        expires_at: Timestamp,
    ) -> Result<(), AuthRepoError> {
        sqlx::query(
            r#"
            INSERT INTO account_tokens
                (id, user_id, kind, token_hash, expires_at, created_at)
            VALUES (?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(Uuid::new_v4())
        .bind(user_id)
        .bind(kind.as_str())
        .bind(token_hash)
        .bind(to_rfc3339(expires_at))
        .bind(to_rfc3339(now()))
        .execute(&self.pool)
        .await
        .map_err(map_sqlx)?;
        Ok(())
    }

    async fn consume_account_token(
        &self,
        token_hash: &str,
        kind: AccountTokenKind,
        now: Timestamp,
    ) -> Result<Uuid, AuthRepoError> {
        let now_text = to_rfc3339(now);
        let user_id = sqlx::query_scalar::<_, Uuid>(
            r#"
            UPDATE account_tokens
            SET consumed_at = ?
            WHERE token_hash = ? AND kind = ?
              AND consumed_at IS NULL AND expires_at > ?
            RETURNING user_id
            "#,
        )
        .bind(&now_text)
        .bind(token_hash)
        .bind(kind.as_str())
        .bind(&now_text)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx)?;

        if let Some(user_id) = user_id {
            return Ok(user_id);
        }

        let existing = sqlx::query_as::<_, AccountTokenRow>(
            "SELECT expires_at, consumed_at FROM account_tokens \
             WHERE token_hash = ? AND kind = ?",
        )
        .bind(token_hash)
        .bind(kind.as_str())
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx)?;

        match existing {
            Some(row) if row.consumed_at.is_none() && row.expires_at <= now_text => {
                Err(AuthRepoError::AccountTokenExpired)
            }
            _ => Err(AuthRepoError::AccountTokenInvalid),
        }
    }

    // ANCHOR: permissions_repo
    async fn permissions_for_role(&self, role: Role) -> Result<Vec<String>, AuthRepoError> {
        let permissions = sqlx::query_scalar::<_, String>(
            "SELECT permission FROM role_permissions \
             WHERE role = ? ORDER BY permission",
        )
        .bind(role.as_str())
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx)?;
        Ok(permissions)
    }
    // ANCHOR_END: permissions_repo

    // ANCHOR: audit_repo
    async fn append_audit(&self, entry: &AuditEntry) -> Result<(), AuthRepoError> {
        sqlx::query(
            r#"
            INSERT INTO audit_logs
                (id, tenant_id, actor_id, action, target_type, target_id,
                 metadata, created_at)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(Uuid::new_v4())
        .bind(entry.tenant_id)
        .bind(entry.actor_id)
        .bind(&entry.action)
        .bind(&entry.target_type)
        .bind(entry.target_id)
        .bind(&entry.metadata)
        .bind(to_rfc3339(entry.created_at))
        .execute(&self.pool)
        .await
        .map_err(map_sqlx)?;
        Ok(())
    }
    // ANCHOR_END: audit_repo
}

#[derive(Debug, sqlx::FromRow)]
struct StoredUserRow {
    id: Uuid,
    tenant_id: Uuid,
    email: String,
    password_hash: String,
    display_name: String,
    role: String,
    disabled: bool,
    created_at: String,
    updated_at: String,
    deleted_at: Option<String>,
    email_verified_at: Option<String>,
    token_version: i64,
    failed_login_attempts: i64,
    locked_until: Option<String>,
}

#[derive(Debug, sqlx::FromRow)]
struct OldRefreshRow {
    user_id: Uuid,
    family_id: Uuid,
}

#[derive(Debug, sqlx::FromRow)]
struct RefreshRow {
    family_id: Uuid,
    expires_at: String,
    revoked_at: Option<String>,
}

#[derive(Debug, sqlx::FromRow)]
struct AccountTokenRow {
    expires_at: String,
    consumed_at: Option<String>,
}

fn row_to_stored_user(row: StoredUserRow) -> Result<StoredUser, AuthRepoError> {
    let user = User::restore(UserSnapshot {
        id: row.id,
        tenant_id: row.tenant_id,
        email: row.email,
        password_hash: row.password_hash,
        display_name: row.display_name,
        role: row.role,
        disabled: row.disabled,
        created_at: parse_timestamp(&row.created_at)?,
        updated_at: parse_timestamp(&row.updated_at)?,
        deleted_at: parse_optional_timestamp(row.deleted_at)?,
    })
    .map_err(|error| AuthRepoError::Unexpected(error.to_string()))?;

    let token_version = u32::try_from(row.token_version)
        .map_err(|_| AuthRepoError::Unexpected("token_version out of range".to_owned()))?;
    let failed_login_attempts = u32::try_from(row.failed_login_attempts)
        .map_err(|_| AuthRepoError::Unexpected("attempt count out of range".to_owned()))?;

    Ok(StoredUser {
        user,
        email_verified_at: parse_optional_timestamp(row.email_verified_at)?,
        token_version,
        failed_login_attempts,
        locked_until: parse_optional_timestamp(row.locked_until)?,
    })
}

fn parse_timestamp(raw: &str) -> Result<Timestamp, AuthRepoError> {
    from_rfc3339(raw).map_err(|error| AuthRepoError::Unexpected(error.to_string()))
}

fn parse_optional_timestamp(raw: Option<String>) -> Result<Option<Timestamp>, AuthRepoError> {
    raw.map(|value| parse_timestamp(&value)).transpose()
}

async fn revoke_family(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    family_id: Uuid,
    now_text: &str,
) -> Result<(), AuthRepoError> {
    sqlx::query(
        "UPDATE refresh_tokens SET revoked_at = ? \
         WHERE family_id = ? AND revoked_at IS NULL",
    )
    .bind(now_text)
    .bind(family_id)
    .execute(&mut **tx)
    .await
    .map_err(map_sqlx)?;
    Ok(())
}

fn map_sqlx(error: sqlx::Error) -> AuthRepoError {
    match error {
        sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed | sqlx::Error::Io(_) => {
            AuthRepoError::Unavailable(error.to_string())
        }
        other => AuthRepoError::Unexpected(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use application::auth::AuthRepository;
    use domain::{DisplayName, Email, NewUser, Role, User};
    use shared::{add_seconds, now};
    use sqlx::sqlite::SqlitePoolOptions;

    use super::*;
    use crate::sqlite::{demo_tenant_id, run_migrations, seed_demo};

    async fn test_repo() -> SqliteAuthRepository {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        run_migrations(&pool).await.expect("migrations");
        seed_demo(&pool, "!demo-user-cannot-login!")
            .await
            .expect("seed");
        SqliteAuthRepository::new(pool)
    }

    fn user(email: &str) -> User {
        User::new(
            NewUser {
                tenant_id: demo_tenant_id(),
                email: Email::parse(email).expect("email"),
                password_hash: "argon2id-hash".to_owned(),
                display_name: DisplayName::parse("Alice").expect("name"),
                role: Role::Member,
            },
            now(),
        )
        .expect("user")
    }

    #[tokio::test]
    async fn insert_find_and_verify_user() {
        let repo = test_repo().await;
        let user = user("alice@example.com");
        repo.insert_user(&user).await.expect("insert");

        let stored = repo
            .find_by_email(demo_tenant_id(), "alice@example.com")
            .await
            .expect("find")
            .expect("present");
        assert!(!stored.email_verified());
        assert_eq!(stored.token_version, 0);

        repo.set_email_verified(user.id(), now())
            .await
            .expect("verify");
        let stored = repo
            .find_by_id(demo_tenant_id(), user.id())
            .await
            .expect("find")
            .expect("present");
        assert!(stored.email_verified());
    }

    #[tokio::test]
    async fn account_tokens_are_single_use() {
        let repo = test_repo().await;
        let user = user("alice@example.com");
        repo.insert_user(&user).await.expect("insert");

        let expires = add_seconds(now(), 60);
        repo.insert_account_token(
            user.id(),
            AccountTokenKind::EmailVerification,
            "hash-1",
            expires,
        )
        .await
        .expect("insert token");

        let user_id = repo
            .consume_account_token("hash-1", AccountTokenKind::EmailVerification, now())
            .await
            .expect("consume");
        assert_eq!(user_id, user.id());

        let error = repo
            .consume_account_token("hash-1", AccountTokenKind::EmailVerification, now())
            .await
            .expect_err("second consume");
        assert!(matches!(error, AuthRepoError::AccountTokenInvalid));
    }

    #[tokio::test]
    async fn rbac_permissions_are_seeded() {
        let repo = test_repo().await;
        let admin = repo.permissions_for_role(Role::Admin).await.expect("admin");
        assert!(admin.contains(&"project:delete".to_owned()));
        assert!(admin.contains(&"user:read".to_owned()));

        let member = repo
            .permissions_for_role(Role::Member)
            .await
            .expect("member");
        assert!(member.contains(&"project:write".to_owned()));
        assert!(!member.contains(&"project:delete".to_owned()));
    }

    #[tokio::test]
    async fn refresh_rotation_detects_reuse() {
        let repo = test_repo().await;
        let user = user("alice@example.com");
        repo.insert_user(&user).await.expect("insert");
        repo.set_email_verified(user.id(), now())
            .await
            .expect("verify");

        let family = Uuid::new_v4();
        repo.insert_refresh_token(user.id(), family, "old-hash", add_seconds(now(), 3600))
            .await
            .expect("insert refresh");

        repo.rotate_refresh_token("old-hash", "new-hash", add_seconds(now(), 3600))
            .await
            .expect("rotate");

        let error = match repo
            .rotate_refresh_token("old-hash", "another-hash", add_seconds(now(), 3600))
            .await
        {
            Ok(_) => panic!("reuse must fail"),
            Err(error) => error,
        };
        assert!(matches!(error, AuthRepoError::RefreshReused));
    }
}
