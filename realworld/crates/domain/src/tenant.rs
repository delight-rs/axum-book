//! 租户实体。租户是数据隔离的根，其他实体都带 `tenant_id`。

use shared::Timestamp;
use uuid::Uuid;

use crate::value::TenantName;

#[derive(Debug, Clone)]
pub struct Tenant {
    id: Uuid,
    name: TenantName,
    created_at: Timestamp,
    updated_at: Timestamp,
    deleted_at: Option<Timestamp>,
}

impl Tenant {
    pub fn new(name: TenantName, now: Timestamp) -> Self {
        Self {
            id: Uuid::new_v4(),
            name,
            created_at: now,
            updated_at: now,
            deleted_at: None,
        }
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn name(&self) -> &TenantName {
        &self.name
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

    pub fn rename(&mut self, name: TenantName, now: Timestamp) {
        self.name = name;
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

    #[test]
    fn new_tenant_starts_active() {
        let tenant = Tenant::new(TenantName::parse("Acme").expect("name"), now());
        assert!(tenant.deleted_at().is_none());
        assert_eq!(tenant.name().as_str(), "Acme");
    }
}
