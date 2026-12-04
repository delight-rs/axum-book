//! Ch 9 数据库实战示例。
//!
//! 默认使用 `sqlite://ch09.db`；也可以用 `DATABASE_URL` 指定其他 SQLite 文件。
//! main 会连接 SQLite、运行迁移并使用 `SqliteTaskRepository`。
//! 真实 SQL 与事务逻辑都在 `sqlite.rs` 中。

pub mod error;
pub mod memory;
pub mod model;
pub mod pagination;
#[cfg(feature = "query-macro")]
pub mod query_macro;
pub mod repository;
pub mod sqlite;

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tower_http::trace::TraceLayer;
use uuid::Uuid;

use crate::{
    error::{ApiResponse, AppError},
    memory::InMemoryTaskRepository,
    model::{NewTask, Task, TaskStatus, UpdateTask, validate_new, validate_update},
    pagination::{Cursor, KeysetFilter, OffsetFilter},
    repository::TaskRepository,
};

// ANCHOR: app_state
/// 共享状态：仓库抽象 + 可选的连接池。
///
/// handler 只依赖 `Arc<dyn TaskRepository>`；连接池存在时仅用于
/// `/debug/db` 暴露容量指标，业务查询不直接使用它。
#[derive(Clone)]
pub struct AppState {
    repo: Arc<dyn TaskRepository>,
    pool: Option<SqlitePool>,
}

impl AppState {
    pub fn new(repo: Arc<dyn TaskRepository>, pool: Option<SqlitePool>) -> Self {
        Self { repo, pool }
    }

    /// 无数据库模式的构造器。
    pub fn memory() -> Self {
        Self::new(Arc::new(InMemoryTaskRepository::default()), None)
    }

    pub fn backend(&self) -> &'static str {
        self.repo.backend()
    }

    fn db_info(&self) -> DbInfo {
        let pool = self.pool.as_ref();
        DbInfo {
            backend: self.backend(),
            pool_size: pool.map(|pool| pool.size()),
            idle: pool.map(|pool| pool.num_idle()),
            max_connections: pool.map(|pool| pool.options().get_max_connections()),
        }
    }
}
// ANCHOR_END: app_state

// ANCHOR: app
pub fn app(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/debug/db", get(debug_db))
        .route("/api/v1/tasks", get(list_tasks).post(create_task))
        .route("/api/v1/tasks/keyset", get(list_tasks_keyset))
        .route("/api/v1/tasks/claim", post(claim_next))
        .route(
            "/api/v1/tasks/{id}",
            get(get_task).patch(update_task).delete(delete_task),
        )
        .with_state(state)
        .layer(TraceLayer::new_for_http())
}
// ANCHOR_END: app

#[derive(Debug, Serialize)]
struct HealthData {
    status: &'static str,
}

async fn healthz() -> Json<ApiResponse<HealthData>> {
    Json(ApiResponse::ok(HealthData { status: "ok" }))
}

#[derive(Debug, Serialize)]
struct DbInfo {
    backend: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pool_size: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idle: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_connections: Option<u32>,
}

async fn debug_db(State(state): State<AppState>) -> Json<ApiResponse<DbInfo>> {
    Json(ApiResponse::ok(state.db_info()))
}

// ANCHOR: tenant
/// 从 `X-Tenant-Id` 头读取租户 UUID。所有查询都必须带租户条件。
fn tenant_id(headers: &HeaderMap) -> Result<Uuid, AppError> {
    let raw = headers
        .get("x-tenant-id")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| AppError::InvalidParameter("missing X-Tenant-Id header".to_owned()))?;
    Uuid::parse_str(raw)
        .map_err(|_| AppError::InvalidParameter("X-Tenant-Id must be a UUID".to_owned()))
}
// ANCHOR_END: tenant

// ANCHOR: create_handler
async fn create_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<NewTask>,
) -> Result<(StatusCode, Json<ApiResponse<Task>>), AppError> {
    let tenant = tenant_id(&headers)?;
    validate_new(&input).map_err(AppError::InvalidParameter)?;
    let task = state.repo.create(tenant, input).await?;
    Ok((StatusCode::CREATED, Json(ApiResponse::ok(task))))
}
// ANCHOR_END: create_handler

async fn get_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<ApiResponse<Task>>, AppError> {
    let tenant = tenant_id(&headers)?;
    let task = state.repo.get(tenant, id).await?;
    Ok(Json(ApiResponse::ok(task)))
}

#[derive(Debug, Deserialize)]
struct OffsetQuery {
    page: Option<u32>,
    page_size: Option<u32>,
    status: Option<TaskStatus>,
}

// ANCHOR: list_offset_handler
async fn list_tasks(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<OffsetQuery>,
) -> Result<Json<ApiResponse<pagination::OffsetPage>>, AppError> {
    let tenant = tenant_id(&headers)?;
    let page = query.page.unwrap_or(1);
    let page_size = query.page_size.unwrap_or(20);

    if page == 0 || page_size == 0 || page_size > 100 {
        return Err(AppError::InvalidParameter(
            "page must be >= 1 and page_size must be between 1 and 100".to_owned(),
        ));
    }

    let page = state
        .repo
        .list_offset(
            tenant,
            OffsetFilter {
                status: query.status,
                page,
                page_size,
            },
        )
        .await?;
    Ok(Json(ApiResponse::ok(page)))
}
// ANCHOR_END: list_offset_handler

#[derive(Debug, Deserialize)]
struct KeysetQuery {
    limit: Option<u32>,
    cursor: Option<String>,
    status: Option<TaskStatus>,
}

// ANCHOR: list_keyset_handler
async fn list_tasks_keyset(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<KeysetQuery>,
) -> Result<Json<ApiResponse<pagination::KeysetPage>>, AppError> {
    let tenant = tenant_id(&headers)?;
    let limit = query.limit.unwrap_or(20);
    if limit == 0 || limit > 100 {
        return Err(AppError::InvalidParameter(
            "limit must be between 1 and 100".to_owned(),
        ));
    }

    let cursor = query.cursor.as_deref().map(Cursor::decode).transpose()?;
    let page = state
        .repo
        .list_keyset(
            tenant,
            KeysetFilter {
                status: query.status,
                limit,
                cursor,
            },
        )
        .await?;
    Ok(Json(ApiResponse::ok(page)))
}
// ANCHOR_END: list_keyset_handler

async fn update_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(input): Json<UpdateTask>,
) -> Result<Json<ApiResponse<Task>>, AppError> {
    let tenant = tenant_id(&headers)?;
    validate_update(&input).map_err(AppError::InvalidParameter)?;
    let task = state.repo.update(tenant, id, input).await?;
    Ok(Json(ApiResponse::ok(task)))
}

async fn delete_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let tenant = tenant_id(&headers)?;
    state.repo.soft_delete(tenant, id).await?;
    Ok(Json(ApiResponse::ok(
        serde_json::json!({ "deleted": true, "id": id }),
    )))
}

async fn claim_next(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ApiResponse<Option<Task>>>, AppError> {
    let tenant = tenant_id(&headers)?;
    let task = state.repo.claim_next(tenant).await?;
    Ok(Json(ApiResponse::ok(task)))
}

#[cfg(test)]
pub(crate) mod test_util {
    use axum::{
        Router,
        body::Body,
        extract::Request,
        http::{Method, StatusCode},
        response::IntoResponse,
    };
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    use uuid::Uuid;

    pub(crate) async fn send(
        app: Router,
        method: Method,
        uri: &str,
        body: &str,
    ) -> (StatusCode, Vec<u8>) {
        send_with_tenant(app, method, uri, body, None).await
    }

    pub(crate) async fn send_with_tenant(
        app: Router,
        method: Method,
        uri: &str,
        body: &str,
        tenant: Option<Uuid>,
    ) -> (StatusCode, Vec<u8>) {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json");
        if let Some(tenant) = tenant {
            builder = builder.header("x-tenant-id", tenant.to_string());
        }

        let request = builder
            .body(Body::from(body.to_owned()))
            .expect("valid request");

        let response = app
            .oneshot(request)
            .await
            .expect("router is infallible")
            .into_response();

        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("response body is collectable")
            .to_bytes();

        (status, bytes.to_vec())
    }

    pub(crate) fn parse_json(body: &[u8]) -> serde_json::Value {
        serde_json::from_slice(body).expect("valid json")
    }
}

#[cfg(test)]
mod tests {
    use axum::http::{Method, StatusCode};
    use serde_json::json;
    use uuid::Uuid;

    use super::{
        AppState, app,
        test_util::{parse_json, send, send_with_tenant},
    };

    async fn memory_app() -> (axum::Router, Uuid) {
        (app(AppState::memory()), Uuid::new_v4())
    }

    async fn create(
        app: axum::Router,
        tenant: Uuid,
        title: &str,
    ) -> (StatusCode, serde_json::Value) {
        let (status, body) = send_with_tenant(
            app,
            Method::POST,
            "/api/v1/tasks",
            &json!({ "title": title, "priority": 2 }).to_string(),
            Some(tenant),
        )
        .await;
        (status, parse_json(&body))
    }

    #[tokio::test]
    async fn healthz_returns_envelope() {
        let (app, _tenant) = memory_app().await;
        let (status, body) = send(app, Method::GET, "/healthz", "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(parse_json(&body)["data"]["status"], "ok");
    }

    #[tokio::test]
    async fn debug_db_reports_memory_backend() {
        let (app, _tenant) = memory_app().await;
        let (status, body) = send(app, Method::GET, "/debug/db", "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(parse_json(&body)["data"]["backend"], "memory");
    }

    #[tokio::test]
    async fn create_requires_tenant_header() {
        let (app, _tenant) = memory_app().await;
        let (status, body) = send(
            app,
            Method::POST,
            "/api/v1/tasks",
            &json!({ "title": "no tenant" }).to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(parse_json(&body)["code"], 10000);
    }

    #[tokio::test]
    async fn create_get_and_tenant_isolation() {
        let (app, tenant) = memory_app().await;
        let (status, data) = create(app.clone(), tenant, "write ch09").await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(data["data"]["status"], "todo");
        let id = data["data"]["id"].as_str().expect("id");

        let (status, body) = send_with_tenant(
            app.clone(),
            Method::GET,
            &format!("/api/v1/tasks/{id}"),
            "",
            Some(tenant),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(parse_json(&body)["data"]["title"], "write ch09");

        let (status, _) = send_with_tenant(
            app,
            Method::GET,
            &format!("/api/v1/tasks/{id}"),
            "",
            Some(Uuid::new_v4()),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn blank_title_is_rejected() {
        let (app, tenant) = memory_app().await;
        let (status, data) = create(app, tenant, "   ").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(data["code"], 10000);
    }

    #[tokio::test]
    async fn offset_pagination_reports_total() {
        let (app, tenant) = memory_app().await;
        for title in ["a", "b", "c"] {
            create(app.clone(), tenant, title).await;
        }

        let (status, body) = send_with_tenant(
            app.clone(),
            Method::GET,
            "/api/v1/tasks?page=1&page_size=2",
            "",
            Some(tenant),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let data = parse_json(&body);
        assert_eq!(data["data"]["items"].as_array().expect("items").len(), 2);
        assert_eq!(data["data"]["page"]["total"], 3);

        let (status, body) = send_with_tenant(
            app,
            Method::GET,
            "/api/v1/tasks?page=2&page_size=2",
            "",
            Some(tenant),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            parse_json(&body)["data"]["items"]
                .as_array()
                .expect("items")
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn keyset_pagination_uses_cursor() {
        let (app, tenant) = memory_app().await;
        for title in ["a", "b", "c", "d", "e"] {
            create(app.clone(), tenant, title).await;
        }

        let (status, body) = send_with_tenant(
            app.clone(),
            Method::GET,
            "/api/v1/tasks/keyset?limit=2",
            "",
            Some(tenant),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let first = parse_json(&body);
        assert_eq!(first["data"]["items"].as_array().expect("items").len(), 2);
        assert_eq!(first["data"]["has_more"], true);
        let cursor = first["data"]["next_cursor"].as_str().expect("cursor");

        let (status, body) = send_with_tenant(
            app,
            Method::GET,
            &format!("/api/v1/tasks/keyset?limit=2&cursor={cursor}"),
            "",
            Some(tenant),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let second = parse_json(&body);
        assert_eq!(second["data"]["items"].as_array().expect("items").len(), 2);
        let first_ids: Vec<_> = first["data"]["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| item["id"].clone())
            .collect();
        let second_ids: Vec<_> = second["data"]["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| item["id"].clone())
            .collect();
        assert!(first_ids.iter().all(|id| !second_ids.contains(id)));
    }

    #[tokio::test]
    async fn update_enforces_optimistic_version() {
        let (app, tenant) = memory_app().await;
        let (_, data) = create(app.clone(), tenant, "task").await;
        let id = data["data"]["id"].as_str().expect("id");

        let patch =
            |version: i64, title: &str| json!({ "title": title, "version": version }).to_string();
        let (status, _) = send_with_tenant(
            app.clone(),
            Method::PATCH,
            &format!("/api/v1/tasks/{id}"),
            &patch(0, "renamed"),
            Some(tenant),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, body) = send_with_tenant(
            app.clone(),
            Method::PATCH,
            &format!("/api/v1/tasks/{id}"),
            &patch(0, "stale"),
            Some(tenant),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(parse_json(&body)["code"], 20003);

        let (status, _) = send_with_tenant(
            app,
            Method::PATCH,
            &format!("/api/v1/tasks/{id}"),
            &patch(1, "fresh"),
            Some(tenant),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn soft_delete_hides_task() {
        let (app, tenant) = memory_app().await;
        let (_, data) = create(app.clone(), tenant, "task").await;
        let id = data["data"]["id"].as_str().expect("id");

        let (status, _) = send_with_tenant(
            app.clone(),
            Method::DELETE,
            &format!("/api/v1/tasks/{id}"),
            "",
            Some(tenant),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, _) = send_with_tenant(
            app,
            Method::GET,
            &format!("/api/v1/tasks/{id}"),
            "",
            Some(tenant),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn claim_next_marks_in_progress() {
        let (app, tenant) = memory_app().await;
        create(app.clone(), tenant, "task").await;

        let (status, body) = send_with_tenant(
            app.clone(),
            Method::POST,
            "/api/v1/tasks/claim",
            "",
            Some(tenant),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(parse_json(&body)["data"]["status"], "in_progress");

        let (status, body) =
            send_with_tenant(app, Method::POST, "/api/v1/tasks/claim", "", Some(tenant)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(parse_json(&body)["data"], serde_json::Value::Null);
    }

    #[tokio::test]
    async fn invalid_page_size_is_rejected() {
        let (app, tenant) = memory_app().await;
        let (status, body) = send_with_tenant(
            app,
            Method::GET,
            "/api/v1/tasks?page=1&page_size=1000",
            "",
            Some(tenant),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(parse_json(&body)["code"], 10000);
    }

    #[tokio::test]
    async fn unknown_task_is_404() {
        let (app, tenant) = memory_app().await;
        let (status, body) = send_with_tenant(
            app,
            Method::GET,
            &format!("/api/v1/tasks/{}", Uuid::new_v4()),
            "",
            Some(tenant),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(parse_json(&body)["code"], 20001);
    }
}
