//! 用户实体。`password_hash` 是认证层写入的不透明字符串，领域层只检查非空。

use shared::Timestamp;
use uuid::Uuid;

use crate::{
    error::Error,
    value::{DisplayName, Email, Role},
};

pub struct NewUser {
    pub tenant_id: Uuid,
    pub email: Email,
    pub password_hash: String,
    pub display_name: DisplayName,
    pub role: Role,
}

/// 从数据库恢复用户时使用的快照；角色以原始文本传入，由 `restore` 重新解析。
pub struct UserSnapshot {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub email: String,
    pub password_hash: String,
    pub display_name: String,
    pub role: String,
    pub disabled: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub deleted_at: Option<Timestamp>,
}

/// 数据库中的完整用户记录。刻意不派生 `Debug`，避免哈希进入日志。
#[derive(Clone)]
pub struct User {
    id: Uuid,
    tenant_id: Uuid,
    email: Email,
    password_hash: String,
    display_name: DisplayName,
    role: Role,
    disabled: bool,
    created_at: Timestamp,
    updated_at: Timestamp,
    deleted_at: Option<Timestamp>,
}

impl User {
    pub fn new(input: NewUser, now: Timestamp) -> Result<Self, Error> {
        if input.password_hash.trim().is_empty() {
            return Err(Error::validation("user.password_hash", "must not be empty"));
        }
        Ok(Self {
            id: Uuid::new_v4(),
            tenant_id: input.tenant_id,
            email: input.email,
            password_hash: input.password_hash,
            display_name: input.display_name,
            role: input.role,
            disabled: false,
            created_at: now,
            updated_at: now,
            deleted_at: None,
        })
    }

    pub fn restore(snapshot: UserSnapshot) -> Result<Self, Error> {
        let email = Email::parse(snapshot.email)?;
        let display_name = DisplayName::parse(snapshot.display_name)?;
        let role = Role::parse(&snapshot.role)?;
        if snapshot.password_hash.trim().is_empty() {
            return Err(Error::validation("user.password_hash", "must not be empty"));
        }
        Ok(Self {
            id: snapshot.id,
            tenant_id: snapshot.tenant_id,
            email,
            password_hash: snapshot.password_hash,
            display_name,
            role,
            disabled: snapshot.disabled,
            created_at: snapshot.created_at,
            updated_at: snapshot.updated_at,
            deleted_at: snapshot.deleted_at,
        })
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn tenant_id(&self) -> Uuid {
        self.tenant_id
    }

    pub fn email(&self) -> &Email {
        &self.email
    }

    pub fn password_hash(&self) -> &str {
        &self.password_hash
    }

    pub fn display_name(&self) -> &DisplayName {
        &self.display_name
    }

    pub fn role(&self) -> Role {
        self.role
    }

    pub fn is_disabled(&self) -> bool {
        self.disabled
    }

    pub fn created_at(&self) -> Timestamp {
        self.created_at
    }

    pub fn updated_at(&self) -> Timestamp {
        self.updated_at
    }

    pub fn deleted_at(&self) -> Option<Timestamp> {
        self.deleted_at
    }

    pub fn disable(&mut self, now: Timestamp) {
        self.disabled = true;
        self.updated_at = now;
    }

    pub fn enable(&mut self, now: Timestamp) {
        self.disabled = false;
        self.updated_at = now;
    }

    pub fn soft_delete(&mut self, now: Timestamp) {
        self.deleted_at = Some(now);
        self.updated_at = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::now;

    fn new_user() -> User {
        User::new(
            NewUser {
                tenant_id: Uuid::new_v4(),
                email: Email::parse("alice@example.com").expect("email"),
                password_hash: "argon2id-hash".to_owned(),
                display_name: DisplayName::parse("Alice").expect("name"),
                role: Role::Member,
            },
            now(),
        )
        .expect("user")
    }

    #[test]
    fn new_user_starts_active_and_enabled() {
        let user = new_user();
        assert!(!user.is_disabled());
        assert!(user.deleted_at().is_none());
        assert_eq!(user.role(), Role::Member);
    }

    #[test]
    fn empty_password_hash_is_rejected() {
        let result = User::new(
            NewUser {
                tenant_id: Uuid::new_v4(),
                email: Email::parse("alice@example.com").expect("email"),
                password_hash: "  ".to_owned(),
                display_name: DisplayName::parse("Alice").expect("name"),
                role: Role::Member,
            },
            now(),
        );
        assert!(result.is_err());
    }
}
