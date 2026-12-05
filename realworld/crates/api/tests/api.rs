use std::sync::Arc;

use api::{AppState, app};
use application::{ProjectRepository, ProjectService};
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode},
};
use http_body_util::BodyExt;
use infra::{SqliteProjectRepository, demo_tenant_id, demo_user_id, run_migrations, seed_demo};
use serde_json::{Value, json};
use sqlx::sqlite::SqlitePoolOptions;
use tower::ServiceExt;
use uuid::Uuid;

async fn test_app() -> Router {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("pool");
    run_migrations(&pool).await.expect("migrations");
    seed_demo(&pool).await.expect("seed");

    let repository: Arc<dyn ProjectRepository> = Arc::new(SqliteProjectRepository::new(pool));
    let projects = Arc::new(ProjectService::new(repository));
    app(AppState { projects })
}

async fn send(
    app: Router,
    method: Method,
    uri: &str,
    tenant: Option<Uuid>,
    user: Option<Uuid>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    if let Some(tenant) = tenant {
        builder = builder.header("x-tenant-id", tenant.to_string());
    }
    if let Some(user) = user {
        builder = builder.header("x-user-id", user.to_string());
    }
    let request = builder
        .body(body.map_or_else(Body::empty, |value| Body::from(value.to_string())))
        .expect("request");
    let response = app.oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test]
async fn healthz_returns_envelope() {
    let (status, body) = send(test_app().await, Method::GET, "/healthz", None, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["code"], 0);
    assert_eq!(body["data"]["status"], "ok");
}

#[tokio::test]
async fn create_then_list_project() {
    let app = test_app().await;
    let tenant = demo_tenant_id();
    let user = demo_user_id();

    let (status, body) = send(
        app.clone(),
        Method::POST,
        "/api/v1/projects",
        Some(tenant),
        Some(user),
        Some(json!({"name": "Apollo", "description": "launch plan"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["code"], 0);
    assert_eq!(body["data"]["name"], "Apollo");
    assert_eq!(body["data"]["tenant_id"], tenant.to_string());

    let (status, body) = send(
        app,
        Method::GET,
        "/api/v1/projects",
        Some(tenant),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"].as_array().expect("array").len(), 1);
}

#[tokio::test]
async fn missing_tenant_header_is_400() {
    let (status, body) = send(
        test_app().await,
        Method::GET,
        "/api/v1/projects",
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], 10000);
}

#[tokio::test]
async fn invalid_project_name_is_400() {
    let (status, body) = send(
        test_app().await,
        Method::POST,
        "/api/v1/projects",
        Some(demo_tenant_id()),
        Some(demo_user_id()),
        Some(json!({"name": "  "})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], 10000);
}

#[tokio::test]
async fn duplicate_project_name_is_conflict() {
    let app = test_app().await;
    let tenant = demo_tenant_id();
    let user = demo_user_id();
    let payload = json!({"name": "Apollo"});

    for expected in [StatusCode::CREATED, StatusCode::CONFLICT] {
        let (status, body) = send(
            app.clone(),
            Method::POST,
            "/api/v1/projects",
            Some(tenant),
            Some(user),
            Some(payload.clone()),
        )
        .await;
        assert_eq!(status, expected);
        if expected == StatusCode::CONFLICT {
            assert_eq!(body["code"], 20003);
        }
    }
}

#[tokio::test]
async fn get_and_soft_delete_project() {
    let app = test_app().await;
    let tenant = demo_tenant_id();
    let user = demo_user_id();

    let (_, created) = send(
        app.clone(),
        Method::POST,
        "/api/v1/projects",
        Some(tenant),
        Some(user),
        Some(json!({"name": "Apollo"})),
    )
    .await;
    let id = created["data"]["id"].as_str().expect("id").to_owned();
    let uri = format!("/api/v1/projects/{id}");

    let (status, body) = send(app.clone(), Method::GET, &uri, Some(tenant), None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["name"], "Apollo");

    let (status, body) = send(app.clone(), Method::DELETE, &uri, Some(tenant), None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["deleted"], true);

    let (status, body) = send(app, Method::GET, &uri, Some(tenant), None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], 20001);
}

#[tokio::test]
async fn malformed_project_id_is_400() {
    let (status, body) = send(
        test_app().await,
        Method::GET,
        "/api/v1/projects/not-a-uuid",
        Some(demo_tenant_id()),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], 10000);
}
