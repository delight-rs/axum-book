//! HTTP 请求与响应 DTO。

use domain::Project;
use serde::{Deserialize, Serialize};
use shared::to_rfc3339;
use uuid::Uuid;

#[derive(Debug, Deserialize)]
pub struct CreateProjectRequest {
    pub name: String,
    pub description: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ProjectResponse {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub owner_id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl From<Project> for ProjectResponse {
    fn from(project: Project) -> Self {
        Self {
            id: project.id(),
            tenant_id: project.tenant_id(),
            owner_id: project.owner_id(),
            name: project.name().as_str().to_owned(),
            description: project.description().map(str::to_owned),
            created_at: to_rfc3339(project.created_at()),
            updated_at: to_rfc3339(project.updated_at()),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct HealthData {
    pub status: &'static str,
}

#[derive(Debug, Serialize)]
pub struct DeletedData {
    pub deleted: bool,
}
