//! 项目相关的 HTTP handler。

use application::CreateProject;
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use uuid::Uuid;

use crate::{
    AppState, context,
    dto::{CreateProjectRequest, DeletedData, HealthData, ProjectResponse},
    error::{ApiError, ApiResponse},
};

pub async fn healthz() -> Json<ApiResponse<HealthData>> {
    Json(ApiResponse::ok(HealthData { status: "ok" }))
}

// ANCHOR: create_project_handler
pub async fn create_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<CreateProjectRequest>,
) -> Result<(StatusCode, Json<ApiResponse<ProjectResponse>>), ApiError> {
    let project = state
        .projects
        .create_project(CreateProject {
            tenant_id: context::tenant_id(&headers)?,
            owner_id: context::user_id(&headers)?,
            name: input.name,
            description: input.description,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(ApiResponse::ok(project.into()))))
}
// ANCHOR_END: create_project_handler

pub async fn list_projects(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiResponse<Vec<ProjectResponse>>>, ApiError> {
    let tenant_id = context::tenant_id(&headers)?;
    let projects = state.projects.list_projects(tenant_id, 100).await?;
    Ok(Json(ApiResponse::ok(
        projects.into_iter().map(ProjectResponse::from).collect(),
    )))
}

pub async fn get_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
) -> Result<Json<ApiResponse<ProjectResponse>>, ApiError> {
    let tenant_id = context::tenant_id(&headers)?;
    let project_id = parse_project_id(&raw_id)?;
    let project = state.projects.get_project(tenant_id, project_id).await?;
    Ok(Json(ApiResponse::ok(project.into())))
}

pub async fn delete_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
) -> Result<Json<ApiResponse<DeletedData>>, ApiError> {
    let tenant_id = context::tenant_id(&headers)?;
    let project_id = parse_project_id(&raw_id)?;
    state.projects.delete_project(tenant_id, project_id).await?;
    Ok(Json(ApiResponse::ok(DeletedData { deleted: true })))
}

fn parse_project_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| ApiError::bad_request("project id must be a UUID"))
}
