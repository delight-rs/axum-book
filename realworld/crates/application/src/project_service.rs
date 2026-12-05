//! 项目用例：创建、查询、列表与软删除。
//!
//! 服务只接受命令对象与仓库 trait，不感知 SQLite 或 HTTP。

use std::sync::Arc;

use domain::{NewProject, Project, ProjectName};
use shared::now;
use uuid::Uuid;

use crate::{error::Error, ports::ProjectRepository};

// ANCHOR: project_service
pub struct CreateProject {
    pub tenant_id: Uuid,
    pub owner_id: Uuid,
    pub name: String,
    pub description: Option<String>,
}

#[derive(Clone)]
pub struct ProjectService {
    repo: Arc<dyn ProjectRepository>,
}

impl ProjectService {
    pub fn new(repo: Arc<dyn ProjectRepository>) -> Self {
        Self { repo }
    }

    pub async fn create_project(&self, command: CreateProject) -> Result<Project, Error> {
        let name = ProjectName::parse(command.name)?;
        let project = Project::new(
            NewProject {
                tenant_id: command.tenant_id,
                owner_id: command.owner_id,
                name,
                description: command.description,
            },
            now(),
        )?;
        self.repo.insert(&project).await?;
        Ok(project)
    }

    pub async fn get_project(&self, tenant_id: Uuid, id: Uuid) -> Result<Project, Error> {
        self.repo
            .find(tenant_id, id)
            .await?
            .ok_or_else(|| Error::NotFound(format!("project {id}")))
    }

    pub async fn list_projects(&self, tenant_id: Uuid, limit: u32) -> Result<Vec<Project>, Error> {
        let limit = limit.clamp(1, 100);
        self.repo.list(tenant_id, limit).await.map_err(Into::into)
    }

    pub async fn delete_project(&self, tenant_id: Uuid, id: Uuid) -> Result<(), Error> {
        let deleted = self.repo.soft_delete(tenant_id, id, now()).await?;
        if !deleted {
            return Err(Error::NotFound(format!("project {id}")));
        }
        Ok(())
    }
}
// ANCHOR_END: project_service

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use shared::Timestamp;

    use super::*;
    use crate::ports::RepositoryError;

    #[derive(Default)]
    struct InMemoryProjectRepository {
        projects: Mutex<Vec<Project>>,
    }

    #[async_trait]
    impl ProjectRepository for InMemoryProjectRepository {
        async fn insert(&self, project: &Project) -> Result<(), RepositoryError> {
            let mut projects = self.projects.lock().expect("projects");
            if projects.iter().any(|existing| {
                existing.tenant_id() == project.tenant_id()
                    && existing.name() == project.name()
                    && existing.deleted_at().is_none()
            }) {
                return Err(RepositoryError::Conflict(
                    "project name already exists".to_owned(),
                ));
            }
            projects.push(project.clone());
            Ok(())
        }

        async fn find(
            &self,
            tenant_id: Uuid,
            id: Uuid,
        ) -> Result<Option<Project>, RepositoryError> {
            let projects = self.projects.lock().expect("projects");
            Ok(projects
                .iter()
                .find(|project| {
                    project.tenant_id() == tenant_id
                        && project.id() == id
                        && project.deleted_at().is_none()
                })
                .cloned())
        }

        async fn list(&self, tenant_id: Uuid, limit: u32) -> Result<Vec<Project>, RepositoryError> {
            let projects = self.projects.lock().expect("projects");
            Ok(projects
                .iter()
                .filter(|project| {
                    project.tenant_id() == tenant_id && project.deleted_at().is_none()
                })
                .take(limit as usize)
                .cloned()
                .collect())
        }

        async fn soft_delete(
            &self,
            tenant_id: Uuid,
            id: Uuid,
            now: Timestamp,
        ) -> Result<bool, RepositoryError> {
            let mut projects = self.projects.lock().expect("projects");
            let Some(project) = projects.iter_mut().find(|project| {
                project.tenant_id() == tenant_id
                    && project.id() == id
                    && project.deleted_at().is_none()
            }) else {
                return Ok(false);
            };
            project.soft_delete(now);
            Ok(true)
        }
    }

    fn command(tenant_id: Uuid, name: &str) -> CreateProject {
        CreateProject {
            tenant_id,
            owner_id: Uuid::new_v4(),
            name: name.to_owned(),
            description: None,
        }
    }

    fn service() -> ProjectService {
        ProjectService::new(Arc::new(InMemoryProjectRepository::default()))
    }

    #[tokio::test]
    async fn create_then_list() {
        let service = service();
        let tenant_id = Uuid::new_v4();
        service
            .create_project(command(tenant_id, "Apollo"))
            .await
            .expect("create");
        let projects = service.list_projects(tenant_id, 20).await.expect("list");
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].name().as_str(), "Apollo");
    }

    #[tokio::test]
    async fn duplicate_name_is_a_conflict() {
        let service = service();
        let tenant_id = Uuid::new_v4();
        service
            .create_project(command(tenant_id, "Apollo"))
            .await
            .expect("first");
        let error = service
            .create_project(command(tenant_id, "Apollo"))
            .await
            .expect_err("second must fail");
        assert!(matches!(
            error,
            Error::Repository(RepositoryError::Conflict(_))
        ));
    }

    #[tokio::test]
    async fn missing_project_is_not_found() {
        let service = service();
        let error = service
            .get_project(Uuid::new_v4(), Uuid::new_v4())
            .await
            .expect_err("missing");
        assert!(matches!(error, Error::NotFound(_)));
    }

    #[tokio::test]
    async fn soft_deleted_project_disappears_from_list() {
        let service = service();
        let tenant_id = Uuid::new_v4();
        let project = service
            .create_project(command(tenant_id, "Apollo"))
            .await
            .expect("create");
        service
            .delete_project(tenant_id, project.id())
            .await
            .expect("delete");
        assert!(
            service
                .list_projects(tenant_id, 20)
                .await
                .expect("list")
                .is_empty()
        );
        assert!(service.get_project(tenant_id, project.id()).await.is_err());
    }
}
