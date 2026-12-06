//! 项目相关的 HTTP handler。

use application::{CreateProject, auth::AuthUser};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use uuid::Uuid;

use crate::{
    AppState,
    dto::{CreateProjectRequest, DeletedData, HealthData, ProjectResponse},
    error::{ApiError, ApiResponse},
};

pub async fn healthz() -> Json<ApiResponse<HealthData>> {
    Json(ApiResponse::ok(HealthData { status: "ok" }))
}

// ANCHOR: create_project_handler
pub async fn create_project(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(input): Json<CreateProjectRequest>,
) -> Result<(StatusCode, Json<ApiResponse<ProjectResponse>>), ApiError> {
    let project = state
        .projects
        .create_project(CreateProject {
            tenant_id: auth.tenant_id,
            owner_id: auth.user_id,
            name: input.name,
            description: input.description,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(ApiResponse::ok(project.into()))))
}
// ANCHOR_END: create_project_handler

pub async fn list_projects(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<ApiResponse<Vec<ProjectResponse>>>, ApiError> {
    let projects = state.projects.list_projects(auth.tenant_id, 100).await?;
    Ok(Json(ApiResponse::ok(
        projects.into_iter().map(ProjectResponse::from).collect(),
    )))
}

pub async fn get_project(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(raw_id): Path<String>,
) -> Result<Json<ApiResponse<ProjectResponse>>, ApiError> {
    let project_id = parse_project_id(&raw_id)?;
    let project = state
        .projects
        .get_project(auth.tenant_id, project_id)
        .await?;
    Ok(Json(ApiResponse::ok(project.into())))
}

pub async fn delete_project(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(raw_id): Path<String>,
) -> Result<Json<ApiResponse<DeletedData>>, ApiError> {
    let project_id = parse_project_id(&raw_id)?;
    state
        .projects
        .delete_project(auth.tenant_id, project_id)
        .await?;
    Ok(Json(ApiResponse::ok(DeletedData { deleted: true })))
}

fn parse_project_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| ApiError::bad_request("project id must be a UUID"))
}
