//! Ch 10 认证与会话基础示例。
//!
//! 注册、登录、JWT access token、可轮换刷新令牌、登出、改密、
//! `AuthUser` 提取器、管理员授权中间件与登录限流。

pub mod auth_user;
pub mod error;
pub mod jwt;
pub mod limiter;
pub mod model;
pub mod password;
pub mod repository;
pub mod service;
pub mod token;

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    middleware,
    routing::{get, post},
};
use serde::Serialize;
use tower_http::trace::TraceLayer;
use uuid::Uuid;

use crate::{
    auth_user::require_admin,
    error::{ApiResponse, AppError},
    model::{
        AuthResponse, AuthUser, ChangePasswordRequest, LoginRequest, PublicUser, RefreshRequest,
        RegisterRequest,
    },
    service::AuthService,
};

// ANCHOR: app_state
#[derive(Clone)]
pub struct AppState {
    service: AuthService,
}

impl AppState {
    pub fn new(service: AuthService) -> Self {
        Self { service }
    }

    pub fn service(&self) -> &AuthService {
        &self.service
    }
}
// ANCHOR_END: app_state

// ANCHOR: app
pub fn app(state: AppState) -> Router {
    let admin = Router::new()
        .route("/api/v1/admin/users", get(admin_users))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_admin));

    Router::new()
        .route("/healthz", get(healthz))
        .route("/api/v1/auth/register", post(register))
        .route("/api/v1/auth/login", post(login))
        .route("/api/v1/auth/refresh", post(refresh))
        .route("/api/v1/auth/logout", post(logout))
        .route("/api/v1/me", get(me))
        .route("/api/v1/auth/change-password", post(change_password))
        .merge(admin)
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

// ANCHOR: tenant
fn tenant_id(headers: &HeaderMap) -> Result<Uuid, AppError> {
    let raw = headers
        .get("x-tenant-id")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| AppError::InvalidParameter("missing X-Tenant-Id header".to_owned()))?;
    Uuid::parse_str(raw)
        .map_err(|_| AppError::InvalidParameter("X-Tenant-Id must be a UUID".to_owned()))
}
// ANCHOR_END: tenant

// ANCHOR: register_handler
async fn register(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<RegisterRequest>,
) -> Result<(StatusCode, Json<ApiResponse<AuthResponse>>), AppError> {
    let tenant = tenant_id(&headers)?;
    let response = state.service().register(tenant, input).await?;
    Ok((StatusCode::CREATED, Json(ApiResponse::ok(response))))
}
// ANCHOR_END: register_handler

async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<LoginRequest>,
) -> Result<Json<ApiResponse<AuthResponse>>, AppError> {
    let tenant = tenant_id(&headers)?;
    let response = state.service().login(tenant, input).await?;
    Ok(Json(ApiResponse::ok(response)))
}

async fn refresh(
    State(state): State<AppState>,
    Json(input): Json<RefreshRequest>,
) -> Result<Json<ApiResponse<AuthResponse>>, AppError> {
    let response = state.service().refresh(input.refresh_token).await?;
    Ok(Json(ApiResponse::ok(response)))
}

async fn logout(
    State(state): State<AppState>,
    Json(input): Json<RefreshRequest>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    state.service().logout(input.refresh_token).await?;
    Ok(Json(ApiResponse::ok(
        serde_json::json!({ "logged_out": true }),
    )))
}

async fn me(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<ApiResponse<PublicUser>>, AppError> {
    let user = state.service().me(auth).await?;
    Ok(Json(ApiResponse::ok(user)))
}

async fn change_password(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(input): Json<ChangePasswordRequest>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    state.service().change_password(auth, input).await?;
    Ok(Json(ApiResponse::ok(
        serde_json::json!({ "changed": true }),
    )))
}

async fn admin_users(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<ApiResponse<Vec<PublicUser>>>, AppError> {
    let users = state.service().list_users(auth).await?;
    Ok(Json(ApiResponse::ok(users)))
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

    // ANCHOR: test_send
    pub(crate) async fn send(
        app: Router,
        method: Method,
        uri: &str,
        body: &str,
        tenant: Option<Uuid>,
        token: Option<&str>,
    ) -> (StatusCode, serde_json::Value) {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json");
        if let Some(tenant) = tenant {
            builder = builder.header("x-tenant-id", tenant.to_string());
        }
        if let Some(token) = token {
            builder = builder.header("authorization", format!("Bearer {token}"));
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
            .expect("body")
            .to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
        )
    }
    // ANCHOR_END: test_send
}

#[cfg(test)]
mod tests {
    use std::{str::FromStr, time::Duration};

    use axum::{
        Router,
        http::{Method, StatusCode},
    };
    use serde_json::{Value, json};
    use sqlx::{
        SqlitePool,
        sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    };
    use uuid::Uuid;

    use super::{
        AppState, app,
        jwt::JwtKeys,
        limiter::LoginLimiter,
        model::Role,
        password::PasswordService,
        repository::{AuthRepository, run_migrations},
        service::AuthService,
        test_util::send,
    };

    struct TestApp {
        app: Router,
        repo: AuthRepository,
        passwords: PasswordService,
        tenant: Uuid,
        _pool: SqlitePool,
    }

    async fn test_app(max_attempts: u32) -> TestApp {
        // ANCHOR: test_pool
        let options = SqliteConnectOptions::from_str("sqlite::memory:")
            .expect("sqlite url")
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .connect_with(options)
            .await
            .expect("pool");
        // ANCHOR_END: test_pool
        run_migrations(&pool).await.expect("migrations");

        let repo = AuthRepository::new(pool.clone());
        let passwords = PasswordService::new().expect("password service");
        let jwt = JwtKeys::new(
            "test-kid",
            "test-secret-at-least-32-bytes-long!",
            None,
            "axum-book-test",
            "axum-book-api-test",
            900,
        );
        let limiter = LoginLimiter::new(
            max_attempts,
            Duration::from_secs(300),
            Duration::from_secs(300),
        );
        let service = AuthService::new(
            repo.clone(),
            passwords.clone(),
            jwt,
            limiter,
            Duration::from_secs(3_600),
        );
        TestApp {
            app: app(AppState::new(service)),
            repo,
            passwords,
            tenant: Uuid::new_v4(),
            _pool: pool,
        }
    }

    async fn register(
        app: &Router,
        tenant: Uuid,
        email: &str,
        password: &str,
    ) -> (StatusCode, Value) {
        send(
            app.clone(),
            Method::POST,
            "/api/v1/auth/register",
            &json!({
                "email": email,
                "password": password,
                "display_name": "Alice"
            })
            .to_string(),
            Some(tenant),
            None,
        )
        .await
    }

    async fn login(app: &Router, tenant: Uuid, email: &str, password: &str) -> (StatusCode, Value) {
        send(
            app.clone(),
            Method::POST,
            "/api/v1/auth/login",
            &json!({ "email": email, "password": password }).to_string(),
            Some(tenant),
            None,
        )
        .await
    }

    fn access(body: &Value) -> String {
        body["data"]["tokens"]["access_token"]
            .as_str()
            .expect("access token")
            .to_owned()
    }

    fn refresh(body: &Value) -> String {
        body["data"]["tokens"]["refresh_token"]
            .as_str()
            .expect("refresh token")
            .to_owned()
    }

    #[tokio::test]
    async fn register_login_and_me() {
        let t = test_app(5).await;
        let (status, body) = register(
            &t.app,
            t.tenant,
            "alice@example.com",
            "correct horse battery",
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let token = access(&body);
        assert_eq!(body["data"]["user"]["role"], "member");

        let (status, body) = send(
            t.app.clone(),
            Method::GET,
            "/api/v1/me",
            "",
            Some(t.tenant),
            Some(&token),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["email"], "alice@example.com");

        let (status, _) = login(
            &t.app,
            t.tenant,
            "alice@example.com",
            "correct horse battery",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn duplicate_email_is_conflict() {
        let t = test_app(5).await;
        assert_eq!(
            register(
                &t.app,
                t.tenant,
                "alice@example.com",
                "correct horse battery"
            )
            .await
            .0,
            StatusCode::CREATED
        );
        assert_eq!(
            register(&t.app, t.tenant, "alice@example.com", "another password")
                .await
                .0,
            StatusCode::CONFLICT
        );
    }

    #[tokio::test]
    async fn wrong_password_is_generic_401() {
        let t = test_app(5).await;
        register(
            &t.app,
            t.tenant,
            "alice@example.com",
            "correct horse battery",
        )
        .await;
        let (status, body) = login(&t.app, t.tenant, "alice@example.com", "wrong password!").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["code"], 30001);
        assert_eq!(body["message"], "unauthorized: invalid credentials");
    }

    #[tokio::test]
    async fn missing_bearer_is_401() {
        let t = test_app(5).await;
        let (status, body) = send(
            t.app.clone(),
            Method::GET,
            "/api/v1/me",
            "",
            Some(t.tenant),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["code"], 30001);
    }

    #[tokio::test]
    async fn tenant_mismatch_is_403() {
        let t = test_app(5).await;
        let (_, body) = register(
            &t.app,
            t.tenant,
            "alice@example.com",
            "correct horse battery",
        )
        .await;
        let token = access(&body);
        let (status, _) = send(
            t.app.clone(),
            Method::GET,
            "/api/v1/me",
            "",
            Some(Uuid::new_v4()),
            Some(&token),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn member_cannot_access_admin_route() {
        let t = test_app(5).await;
        let (_, body) = register(
            &t.app,
            t.tenant,
            "alice@example.com",
            "correct horse battery",
        )
        .await;
        let token = access(&body);
        let (status, body) = send(
            t.app.clone(),
            Method::GET,
            "/api/v1/admin/users",
            "",
            Some(t.tenant),
            Some(&token),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["code"], 30003);
    }

    #[tokio::test]
    async fn admin_can_list_users() {
        let t = test_app(5).await;
        let hash = t
            .passwords
            .hash("admin password".to_owned())
            .await
            .expect("hash");
        t.repo
            .create_user(t.tenant, "admin@example.com", &hash, "Admin", Role::Admin)
            .await
            .expect("admin");
        let (_, body) = login(&t.app, t.tenant, "admin@example.com", "admin password").await;
        let token = access(&body);
        let (status, body) = send(
            t.app.clone(),
            Method::GET,
            "/api/v1/admin/users",
            "",
            Some(t.tenant),
            Some(&token),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"].as_array().expect("users").len(), 1);
    }

    #[tokio::test]
    async fn refresh_rotation_and_reuse_detection() {
        let t = test_app(5).await;
        let (_, body) = register(
            &t.app,
            t.tenant,
            "alice@example.com",
            "correct horse battery",
        )
        .await;
        let old_refresh = refresh(&body);

        let (status, body) = send(
            t.app.clone(),
            Method::POST,
            "/api/v1/auth/refresh",
            &json!({ "refresh_token": old_refresh }).to_string(),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let new_refresh = refresh(&body);
        assert_ne!(old_refresh, new_refresh);

        // 旧 token 再次使用：判定为复用，整个 family 被吊销。
        let (status, _) = send(
            t.app.clone(),
            Method::POST,
            "/api/v1/auth/refresh",
            &json!({ "refresh_token": old_refresh }).to_string(),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // 新 token 也已随 family 吊销。
        let (status, _) = send(
            t.app.clone(),
            Method::POST,
            "/api/v1/auth/refresh",
            &json!({ "refresh_token": new_refresh }).to_string(),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn logout_revokes_refresh_family() {
        let t = test_app(5).await;
        let (_, body) = register(
            &t.app,
            t.tenant,
            "alice@example.com",
            "correct horse battery",
        )
        .await;
        let refresh_token = refresh(&body);

        let (status, _) = send(
            t.app.clone(),
            Method::POST,
            "/api/v1/auth/logout",
            &json!({ "refresh_token": refresh_token }).to_string(),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, _) = send(
            t.app.clone(),
            Method::POST,
            "/api/v1/auth/refresh",
            &json!({ "refresh_token": refresh_token }).to_string(),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn change_password_revokes_refresh_tokens() {
        let t = test_app(5).await;
        let (_, body) = register(
            &t.app,
            t.tenant,
            "alice@example.com",
            "correct horse battery",
        )
        .await;
        let token = access(&body);
        let refresh_token = refresh(&body);

        let (status, _) = send(
            t.app.clone(),
            Method::POST,
            "/api/v1/auth/change-password",
            &json!({
                "current_password": "correct horse battery",
                "new_password": "new correct horse battery"
            })
            .to_string(),
            Some(t.tenant),
            Some(&token),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, _) = login(
            &t.app,
            t.tenant,
            "alice@example.com",
            "correct horse battery",
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = login(
            &t.app,
            t.tenant,
            "alice@example.com",
            "new correct horse battery",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, _) = send(
            t.app.clone(),
            Method::POST,
            "/api/v1/auth/refresh",
            &json!({ "refresh_token": refresh_token }).to_string(),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn login_is_rate_limited() {
        let t = test_app(2).await;
        for _ in 0..2 {
            let (status, _) =
                login(&t.app, t.tenant, "nobody@example.com", "wrong password!").await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        let (status, body) = login(&t.app, t.tenant, "nobody@example.com", "wrong password!").await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(body["code"], 30004);
    }
}
