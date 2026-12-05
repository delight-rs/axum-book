//! 项目实体：租户内的一组任务集合，名称在租户内唯一。

use shared::Timestamp;
use uuid::Uuid;

use crate::{
    error::Error,
    value::{ProjectName, normalize_optional_text},
};

// ANCHOR: project_entity
pub struct NewProject {
    pub tenant_id: Uuid,
    pub owner_id: Uuid,
    pub name: ProjectName,
    pub description: Option<String>,
}

/// 从数据库恢复项目时使用的快照；字段仍是原始文本，由 `restore` 重新校验。
pub struct ProjectSnapshot {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub owner_id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub deleted_at: Option<Timestamp>,
}

#[derive(Debug, Clone)]
pub struct Project {
    id: Uuid,
    tenant_id: Uuid,
    owner_id: Uuid,
    name: ProjectName,
    description: Option<String>,
    created_at: Timestamp,
    updated_at: Timestamp,
    deleted_at: Option<Timestamp>,
}

impl Project {
    pub fn new(input: NewProject, now: Timestamp) -> Result<Self, Error> {
        let description = normalize_optional_text("project.description", input.description, 2_000)?;
        Ok(Self {
            id: Uuid::new_v4(),
            tenant_id: input.tenant_id,
            owner_id: input.owner_id,
            name: input.name,
            description,
            created_at: now,
            updated_at: now,
            deleted_at: None,
        })
    }

    pub fn restore(snapshot: ProjectSnapshot) -> Result<Self, Error> {
        let name = ProjectName::parse(snapshot.name)?;
        let description =
            normalize_optional_text("project.description", snapshot.description, 2_000)?;
        Ok(Self {
            id: snapshot.id,
            tenant_id: snapshot.tenant_id,
            owner_id: snapshot.owner_id,
            name,
            description,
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

    pub fn owner_id(&self) -> Uuid {
        self.owner_id
    }

    pub fn name(&self) -> &ProjectName {
        &self.name
    }

    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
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

    pub fn rename(&mut self, name: ProjectName, now: Timestamp) {
        self.name = name;
        self.updated_at = now;
    }

    pub fn soft_delete(&mut self, now: Timestamp) {
        self.deleted_at = Some(now);
        self.updated_at = now;
    }
}
// ANCHOR_END: project_entity

#[cfg(test)]
mod tests {
    use super::*;
    use shared::now;

    fn new_project() -> Project {
        Project::new(
            NewProject {
                tenant_id: Uuid::new_v4(),
                owner_id: Uuid::new_v4(),
                name: ProjectName::parse("Apollo").expect("name"),
                description: Some("  launch plan  ".to_owned()),
            },
            now(),
        )
        .expect("project")
    }

    #[test]
    fn new_project_normalizes_description() {
        let project = new_project();
        assert_eq!(project.description(), Some("launch plan"));
        assert!(project.deleted_at().is_none());
    }

    #[test]
    fn restore_validates_stored_text() {
        let snapshot = ProjectSnapshot {
            id: Uuid::new_v4(),
            tenant_id: Uuid::new_v4(),
            owner_id: Uuid::new_v4(),
            name: "  ".to_owned(),
            description: None,
            created_at: now(),
            updated_at: now(),
            deleted_at: None,
        };
        assert!(Project::restore(snapshot).is_err());
    }

    #[test]
    fn rename_updates_timestamp() {
        let mut project = new_project();
        let before = project.updated_at();
        project.rename(ProjectName::parse("Apollo 2").expect("name"), now());
        assert!(project.updated_at() >= before);
        assert_eq!(project.name().as_str(), "Apollo 2");
    }
}
