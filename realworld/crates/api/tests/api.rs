use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use api::{AppState, app};
use application::{
    AuthService, ProjectRepository, ProjectService,
    auth::{
        ActivationNotice, AuthConfig, AuthRepository, Notifier, NotifyError, PasswordHasher,
        PasswordResetNotice, TokenService,
    },
};
use async_trait::async_trait;
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode},
};
use http_body_util::BodyExt;
use infra::{
    Argon2PasswordHasher, JwtTokenService, SqliteAuthRepository, SqliteProjectRepository,
    demo_tenant_id, run_migrations, seed_demo,
};
use serde_json::{Value, json};
use shared::to_rfc3339;
use sqlx::{SqlitePool, sqlite::SqlitePoolOptions};
use tower::ServiceExt;
use uuid::Uuid;

#[derive(Clone, Default)]
struct CapturingNotifier {
    activations: Arc<Mutex<Vec<ActivationNotice>>>,
    resets: Arc<Mutex<Vec<PasswordResetNotice>>>,
}

impl CapturingNotifier {
    fn last_activation(&self) -> String {
        self.activations
            .lock()
            .expect("activations")
            .last()
            .expect("activation notice")
            .token
            .clone()
    }

    fn last_reset(&self) -> String {
        self.resets
            .lock()
            .expect("resets")
            .last()
            .expect("reset notice")
            .token
            .clone()
    }
}

#[async_trait]
impl Notifier for CapturingNotifier {
    async fn send_activation(&self, notice: ActivationNotice) -> Result<(), NotifyError> {
        self.activations.lock().expect("activations").push(notice);
        Ok(())
    }

    async fn send_password_reset(&self, notice: PasswordResetNotice) -> Result<(), NotifyError> {
        self.resets.lock().expect("resets").push(notice);
        Ok(())
    }
}

struct TestApp {
    app: Router,
    notifier: CapturingNotifier,
    pool: SqlitePool,
}

async fn test_app() -> TestApp {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("pool");
    run_migrations(&pool).await.expect("migrations");
    seed_demo(&pool, "!demo-user-cannot-login!")
        .await
        .expect("seed");

    let auth_repository: Arc<dyn AuthRepository> =
        Arc::new(SqliteAuthRepository::new(pool.clone()));
    let passwords: Arc<dyn PasswordHasher> =
        Arc::new(Argon2PasswordHasher::new().expect("password hasher"));
    let tokens: Arc<dyn TokenService> = Arc::new(JwtTokenService::new(
        "test-kid",
        "test-secret-at-least-32-bytes-long!",
        "axum-book-test",
        "axum-book-api-test",
        900,
    ));
    let notifier = CapturingNotifier::default();
    let notifier_port: Arc<dyn Notifier> = Arc::new(notifier.clone());
    let auth = Arc::new(AuthService::new(
        auth_repository,
        passwords,
        tokens,
        notifier_port,
        AuthConfig {
            max_failed_attempts: 3,
            lockout: Duration::from_secs(60),
            ..AuthConfig::default()
        },
    ));

    let project_repository: Arc<dyn ProjectRepository> =
        Arc::new(SqliteProjectRepository::new(pool.clone()));
    let projects = Arc::new(ProjectService::new(project_repository));

    TestApp {
        app: app(AppState { auth, projects }),
        notifier,
        pool,
    }
}

async fn send(
    app: Router,
    method: Method,
    uri: &str,
    tenant: Option<Uuid>,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    if let Some(tenant) = tenant {
        builder = builder.header("x-tenant-id", tenant.to_string());
    }
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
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

struct Account {
    user_id: Uuid,
    access_token: String,
    refresh_token: String,
}

async fn login_account(test: &TestApp, tenant: Uuid, email: &str, password: &str) -> Account {
    let (status, body) = send(
        test.app.clone(),
        Method::POST,
        "/api/v1/auth/login",
        Some(tenant),
        None,
        Some(json!({"email": email, "password": password})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "login: {body}");
    Account {
        user_id: Uuid::parse_str(body["data"]["user"]["id"].as_str().expect("user id"))
            .expect("uuid"),
        access_token: body["data"]["tokens"]["access_token"]
            .as_str()
            .expect("access")
            .to_owned(),
        refresh_token: body["data"]["tokens"]["refresh_token"]
            .as_str()
            .expect("refresh")
            .to_owned(),
    }
}

async fn signup(test: &TestApp, tenant: Uuid, email: &str, password: &str) -> Account {
    let (status, body) = send(
        test.app.clone(),
        Method::POST,
        "/api/v1/auth/register",
        Some(tenant),
        None,
        Some(json!({"email": email, "password": password, "display_name": "Alice"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "register: {body}");
    assert_eq!(body["data"]["email_verified"], false);

    let activation = test.notifier.last_activation();
    let (status, body) = send(
        test.app.clone(),
        Method::POST,
        "/api/v1/auth/activate",
        None,
        None,
        Some(json!({"token": activation})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "activate: {body}");

    login_account(test, tenant, email, password).await
}

async fn create_tenant(pool: &SqlitePool, tenant_id: Uuid, name: &str) {
    let now = to_rfc3339(shared::now());
    sqlx::query("INSERT INTO tenants (id, name, created_at, updated_at) VALUES (?, ?, ?, ?)")
        .bind(tenant_id)
        .bind(name)
        .bind(&now)
        .bind(&now)
        .execute(pool)
        .await
        .expect("tenant");
}

#[tokio::test]
async fn healthz_returns_envelope() {
    let test = test_app().await;
    let (status, body) = send(test.app, Method::GET, "/healthz", None, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["code"], 0);
    assert_eq!(body["data"]["status"], "ok");
}

#[tokio::test]
async fn register_activate_login_and_me() {
    let test = test_app().await;
    let tenant = demo_tenant_id();
    let email = format!("alice-{}@example.com", Uuid::new_v4());

    let (status, body) = send(
        test.app.clone(),
        Method::POST,
        "/api/v1/auth/register",
        Some(tenant),
        None,
        Some(json!({"email": email, "password": "correct horse battery", "display_name": "Alice"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["data"]["email_verified"], false);

    let (status, body) = send(
        test.app.clone(),
        Method::POST,
        "/api/v1/auth/login",
        Some(tenant),
        None,
        Some(json!({"email": email, "password": "correct horse battery"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], 30002);

    let activation = test.notifier.last_activation();
    let (status, _) = send(
        test.app.clone(),
        Method::POST,
        "/api/v1/auth/activate",
        None,
        None,
        Some(json!({"token": activation})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let account = login_account(&test, tenant, &email, "correct horse battery").await;
    let (status, body) = send(
        test.app.clone(),
        Method::GET,
        "/api/v1/me",
        None,
        Some(&account.access_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["email"], email);
    assert_eq!(body["data"]["email_verified"], true);

    let (status, _) = send(
        test.app.clone(),
        Method::POST,
        "/api/v1/auth/logout",
        None,
        None,
        Some(json!({"refresh_token": account.refresh_token})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = send(
        test.app,
        Method::POST,
        "/api/v1/auth/refresh",
        None,
        None,
        Some(json!({"refresh_token": account.refresh_token})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn duplicate_email_is_conflict() {
    let test = test_app().await;
    let tenant = demo_tenant_id();
    let email = format!("dup-{}@example.com", Uuid::new_v4());
    let payload =
        json!({"email": email, "password": "correct horse battery", "display_name": "Alice"});

    let (status, _) = send(
        test.app.clone(),
        Method::POST,
        "/api/v1/auth/register",
        Some(tenant),
        None,
        Some(payload.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, body) = send(
        test.app,
        Method::POST,
        "/api/v1/auth/register",
        Some(tenant),
        None,
        Some(payload),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], 20003);
}

#[tokio::test]
async fn wrong_password_locks_account() {
    let test = test_app().await;
    let tenant = demo_tenant_id();
    let email = format!("lock-{}@example.com", Uuid::new_v4());
    let _account = signup(&test, tenant, &email, "correct horse battery").await;

    for _ in 0..3 {
        let (status, _) = send(
            test.app.clone(),
            Method::POST,
            "/api/v1/auth/login",
            Some(tenant),
            None,
            Some(json!({"email": email, "password": "wrong password!"})),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    let (status, body) = send(
        test.app,
        Method::POST,
        "/api/v1/auth/login",
        Some(tenant),
        None,
        Some(json!({"email": email, "password": "correct horse battery"})),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["code"], 30004);
}

#[tokio::test]
async fn refresh_rotation_and_reuse_detection() {
    let test = test_app().await;
    let tenant = demo_tenant_id();
    let email = format!("refresh-{}@example.com", Uuid::new_v4());
    let account = signup(&test, tenant, &email, "correct horse battery").await;

    let (status, body) = send(
        test.app.clone(),
        Method::POST,
        "/api/v1/auth/refresh",
        None,
        None,
        Some(json!({"refresh_token": account.refresh_token})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let new_refresh = body["data"]["tokens"]["refresh_token"]
        .as_str()
        .expect("new refresh")
        .to_owned();

    let (status, _) = send(
        test.app.clone(),
        Method::POST,
        "/api/v1/auth/refresh",
        None,
        None,
        Some(json!({"refresh_token": account.refresh_token})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _) = send(
        test.app,
        Method::POST,
        "/api/v1/auth/refresh",
        None,
        None,
        Some(json!({"refresh_token": new_refresh})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn password_reset_invalidates_old_credentials() {
    let test = test_app().await;
    let tenant = demo_tenant_id();
    let email = format!("reset-{}@example.com", Uuid::new_v4());
    let account = signup(&test, tenant, &email, "correct horse battery").await;

    let (status, _) = send(
        test.app.clone(),
        Method::POST,
        "/api/v1/auth/password-reset/request",
        Some(tenant),
        None,
        Some(json!({"email": email})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let reset_token = test.notifier.last_reset();
    let (status, _) = send(
        test.app.clone(),
        Method::POST,
        "/api/v1/auth/password-reset/confirm",
        None,
        None,
        Some(json!({"token": reset_token, "new_password": "new correct horse battery"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = send(
        test.app.clone(),
        Method::GET,
        "/api/v1/me",
        None,
        Some(&account.access_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _) = send(
        test.app.clone(),
        Method::POST,
        "/api/v1/auth/login",
        Some(tenant),
        None,
        Some(json!({"email": email, "password": "correct horse battery"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _) = send(
        test.app.clone(),
        Method::POST,
        "/api/v1/auth/login",
        Some(tenant),
        None,
        Some(json!({"email": email, "password": "new correct horse battery"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = send(
        test.app,
        Method::POST,
        "/api/v1/auth/refresh",
        None,
        None,
        Some(json!({"refresh_token": account.refresh_token})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn member_can_write_but_not_delete_projects() {
    let test = test_app().await;
    let tenant = demo_tenant_id();
    let email = format!("member-{}@example.com", Uuid::new_v4());
    let account = signup(&test, tenant, &email, "correct horse battery").await;

    let (status, body) = send(
        test.app.clone(),
        Method::POST,
        "/api/v1/projects",
        None,
        Some(&account.access_token),
        Some(json!({"name": "Apollo"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let project_id = body["data"]["id"].as_str().expect("project id").to_owned();

    let (status, _) = send(
        test.app.clone(),
        Method::GET,
        "/api/v1/projects",
        None,
        Some(&account.access_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = send(
        test.app,
        Method::DELETE,
        &format!("/api/v1/projects/{project_id}"),
        None,
        Some(&account.access_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], 30003);
}

#[tokio::test]
async fn promoted_admin_can_delete_and_list_users() {
    let test = test_app().await;
    let tenant = demo_tenant_id();
    let email = format!("admin-{}@example.com", Uuid::new_v4());
    let account = signup(&test, tenant, &email, "correct horse battery").await;

    sqlx::query("UPDATE users SET role = 'admin' WHERE id = ?")
        .bind(account.user_id)
        .execute(&test.pool)
        .await
        .expect("promote");

    let (status, body) = send(
        test.app.clone(),
        Method::POST,
        "/api/v1/projects",
        None,
        Some(&account.access_token),
        Some(json!({"name": "Admin Project"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let project_id = body["data"]["id"].as_str().expect("project id").to_owned();

    let (status, _) = send(
        test.app.clone(),
        Method::DELETE,
        &format!("/api/v1/projects/{project_id}"),
        None,
        Some(&account.access_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = send(
        test.app,
        Method::GET,
        "/api/v1/users",
        None,
        Some(&account.access_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body["data"].as_array().expect("users").is_empty());
}

#[tokio::test]
async fn cross_tenant_project_is_not_visible() {
    let test = test_app().await;
    let tenant_a = demo_tenant_id();
    let account_a = signup(
        &test,
        tenant_a,
        &format!("tenant-a-{}@example.com", Uuid::new_v4()),
        "correct horse battery",
    )
    .await;

    let (status, body) = send(
        test.app.clone(),
        Method::POST,
        "/api/v1/projects",
        None,
        Some(&account_a.access_token),
        Some(json!({"name": "Secret"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let project_id = body["data"]["id"].as_str().expect("project id").to_owned();

    let tenant_b = Uuid::new_v4();
    create_tenant(&test.pool, tenant_b, "Tenant B").await;
    let account_b = signup(
        &test,
        tenant_b,
        &format!("tenant-b-{}@example.com", Uuid::new_v4()),
        "correct horse battery",
    )
    .await;

    let (status, body) = send(
        test.app,
        Method::GET,
        &format!("/api/v1/projects/{project_id}"),
        None,
        Some(&account_b.access_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], 20001);
}

#[tokio::test]
async fn missing_bearer_and_invalid_input_are_mapped() {
    let test = test_app().await;

    let (status, body) = send(
        test.app.clone(),
        Method::GET,
        "/api/v1/me",
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], 30001);

    let (status, body) = send(
        test.app.clone(),
        Method::POST,
        "/api/v1/auth/login",
        None,
        None,
        Some(json!({"email": "alice@example.com", "password": "correct horse battery"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], 10000);

    let tenant = demo_tenant_id();
    let account = signup(
        &test,
        tenant,
        &format!("invalid-{}@example.com", Uuid::new_v4()),
        "correct horse battery",
    )
    .await;

    let (status, body) = send(
        test.app.clone(),
        Method::POST,
        "/api/v1/projects",
        None,
        Some(&account.access_token),
        Some(json!({"name": "  "})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], 10000);

    let (status, body) = send(
        test.app,
        Method::GET,
        "/api/v1/projects/not-a-uuid",
        None,
        Some(&account.access_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], 10000);
}
