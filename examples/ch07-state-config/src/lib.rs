//! Ch 7 应用状态与配置管理示例。
//!
//! 本模块把第 7 章讲到的 `State<T>` 注入、内部可变性、分层配置、
//! 多环境切换、trait 抽象与启动流程集中在一个可运行的服务里。
//! 每一条行为都有对应的测试断言，书稿中的结论以这些测试的通过为准。
//!
//! 文中 `// ANCHOR:` / `// ANCHOR_END:` 注释是 mdBook 的引用锚点，
//! 书稿通过 `{{#include ...}}` 直接引用本文件，保证书与代码不漂移。

pub mod config;
pub mod error;
pub mod mutable;
pub mod state;
pub mod storage;

use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, patch, put},
};
use serde::{Deserialize, Serialize};
use tower_http::trace::{DefaultMakeSpan, TraceLayer};
use tracing::Level;

use crate::{
    config::AppConfig,
    error::{ApiResponse, AppError},
    mutable::{FeatureFlags, ReloadableRuntime, RuntimeSettings},
    state::{AppState, DbPool},
    storage::{Task, TaskRepository},
};

// ---- 7.1 / 7.4 路由组装 ----
// ANCHOR: app
/// 组装演示用路由表。管理路由是否挂载由配置决定：
/// `features.enable_admin` 在启动时读取一次，运行期不再变化。
pub fn app(state: AppState) -> Router {
    let mut api = Router::new()
        .route("/state", get(show_state))
        .route("/runtime", get(show_runtime))
        .route("/flags", get(list_flags))
        .route("/tasks", get(list_tasks).post(create_task))
        .route("/tasks/{id}", patch(update_task));

    if state.config.features.enable_admin {
        api = api.merge(admin_routes());
    }

    let trace = TraceLayer::new_for_http()
        .make_span_with(DefaultMakeSpan::new().level(Level::INFO))
        .on_response(
            |response: &axum::response::Response,
             latency: std::time::Duration,
             span: &tracing::Span| {
                span.in_scope(|| {
                    tracing::info!(
                        status = %response.status(),
                        latency_ms = latency.as_millis(),
                        "request finished",
                    );
                });
            },
        );

    Router::new()
        .route("/healthz", get(healthz))
        .nest("/api/v1", api)
        .with_state(state)
        .layer(trace)
}
// ANCHOR_END: app

// ANCHOR: admin_routes
/// 只在 `enable_admin = true` 的环境挂载。
fn admin_routes() -> Router<AppState> {
    Router::new()
        .route("/admin/config", get(admin_config))
        .route("/admin/runtime", put(reload_runtime))
        .route("/admin/flags/{name}", put(set_flag))
}
// ANCHOR_END: admin_routes

// ---- 7.1 State 子状态提取 ----
// ANCHOR: show_state
#[derive(Debug, Serialize)]
struct StateData {
    profile: &'static str,
    bind: String,
    db_url: String,
    db_max_connections: u32,
    repository: &'static str,
    flags: BTreeMap<String, bool>,
    greeting: String,
}

/// 一次请求同时提取五种子状态；每个 `State<T>` 由 `FromRef<AppState>` 提供。
async fn show_state(
    State(config): State<Arc<AppConfig>>,
    State(pool): State<DbPool>,
    State(repository): State<Arc<dyn TaskRepository>>,
    State(flags): State<FeatureFlags>,
    State(runtime): State<ReloadableRuntime>,
) -> Json<ApiResponse<StateData>> {
    let runtime = runtime.snapshot().await;

    Json(ApiResponse::ok(StateData {
        profile: config.profile.as_str(),
        bind: config.bind_addr(),
        db_url: pool.url().to_owned(),
        db_max_connections: pool.max_connections(),
        repository: repository.backend(),
        flags: (*flags.snapshot()).clone(),
        greeting: runtime.greeting,
    }))
}
// ANCHOR_END: show_state

// ---- 7.2 运行期设置 ----
// ANCHOR: runtime_handlers
async fn show_runtime(
    State(runtime): State<ReloadableRuntime>,
) -> Json<ApiResponse<RuntimeSettings>> {
    Json(ApiResponse::ok(runtime.snapshot().await))
}

/// 校验通过后再获取写锁，避免把校验失败的路径也串行化。
async fn reload_runtime(
    State(runtime): State<ReloadableRuntime>,
    Json(next): Json<RuntimeSettings>,
) -> Result<Json<ApiResponse<RuntimeSettings>>, AppError> {
    if next.greeting.trim().is_empty() {
        return Err(AppError::InvalidParameter(
            "greeting must not be empty".to_owned(),
        ));
    }
    if !(1..=100).contains(&next.page_size) {
        return Err(AppError::InvalidParameter(
            "page_size must be within 1..=100".to_owned(),
        ));
    }

    runtime.replace(next.clone()).await;
    Ok(Json(ApiResponse::ok(next)))
}
// ANCHOR_END: runtime_handlers

// ---- 7.2 特性开关 ----
// ANCHOR: flag_handlers
#[derive(Debug, Deserialize)]
struct SetFlag {
    enabled: bool,
}

#[derive(Debug, Serialize)]
struct FlagData {
    name: String,
    enabled: bool,
    flags: BTreeMap<String, bool>,
}

async fn list_flags(
    State(flags): State<FeatureFlags>,
) -> Json<ApiResponse<BTreeMap<String, bool>>> {
    Json(ApiResponse::ok((*flags.snapshot()).clone()))
}

async fn set_flag(
    State(flags): State<FeatureFlags>,
    Path(name): Path<String>,
    Json(payload): Json<SetFlag>,
) -> Result<Json<ApiResponse<FlagData>>, AppError> {
    if name.trim().is_empty() {
        return Err(AppError::InvalidParameter(
            "flag name must not be empty".to_owned(),
        ));
    }

    let snapshot = flags.set(&name, payload.enabled);
    Ok(Json(ApiResponse::ok(FlagData {
        name,
        enabled: payload.enabled,
        flags: (*snapshot).clone(),
    })))
}
// ANCHOR_END: flag_handlers

// ---- 7.5 任务 CRUD：只依赖 TaskRepository ----
// ANCHOR: task_handlers
#[derive(Debug, Deserialize)]
struct CreateTask {
    title: String,
}

#[derive(Debug, Deserialize)]
struct UpdateTask {
    done: bool,
}

async fn list_tasks(
    State(repository): State<Arc<dyn TaskRepository>>,
) -> Result<Json<ApiResponse<Vec<Task>>>, AppError> {
    Ok(Json(ApiResponse::ok(repository.list().await?)))
}

async fn create_task(
    State(repository): State<Arc<dyn TaskRepository>>,
    Json(payload): Json<CreateTask>,
) -> Result<Json<ApiResponse<Task>>, AppError> {
    let title = payload.title.trim();
    if title.is_empty() {
        return Err(AppError::InvalidParameter(
            "title must not be empty".to_owned(),
        ));
    }

    Ok(Json(ApiResponse::ok(
        repository.create(title.to_owned()).await?,
    )))
}

async fn update_task(
    State(repository): State<Arc<dyn TaskRepository>>,
    Path(id): Path<u64>,
    Json(payload): Json<UpdateTask>,
) -> Result<Json<ApiResponse<Task>>, AppError> {
    Ok(Json(ApiResponse::ok(
        repository.set_done(id, payload.done).await?,
    )))
}
// ANCHOR_END: task_handlers

// ---- 7.3 管理接口：返回脱敏后的配置 ----
// ANCHOR: admin_config
async fn admin_config(
    State(config): State<Arc<AppConfig>>,
) -> Json<ApiResponse<serde_json::Value>> {
    // `Secret` 的 Serialize 输出 `***`，因此可以直接序列化整个配置。
    let data = serde_json::json!({
        "profile": config.profile.as_str(),
        "config": &*config,
    });
    Json(ApiResponse::ok(data))
}
// ANCHOR_END: admin_config

// ---- 健康检查 ----
#[derive(Debug, Serialize)]
struct HealthData {
    status: &'static str,
}

async fn healthz() -> Json<ApiResponse<HealthData>> {
    Json(ApiResponse::ok(HealthData { status: "ok" }))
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

    /// 向路由表发送一个内存请求，返回 (状态码, 响应体字节)。
    pub(crate) async fn send(
        app: Router,
        method: Method,
        uri: &str,
        body: &str,
    ) -> (StatusCode, Vec<u8>) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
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
    use std::{collections::HashMap, sync::Arc};

    use axum::http::{Method, StatusCode};
    use serde_json::json;

    use super::{
        Router, app,
        config::{AppConfig, Profile},
        state::AppState,
        storage::{AlwaysFailingTaskRepository, Task},
        test_util::{parse_json, send},
    };

    async fn dev_app() -> Router {
        let config = AppConfig::load(Profile::Dev, HashMap::new()).expect("dev config");
        app(AppState::new(config).await.expect("app state"))
    }

    async fn prod_app() -> Router {
        let config = AppConfig::load(
            Profile::Prod,
            HashMap::from([(
                "APP_DATABASE__PASSWORD".to_owned(),
                "prod-secret".to_owned(),
            )]),
        )
        .expect("prod config");
        app(AppState::new(config).await.expect("app state"))
    }

    // ---- 7.1 State 注入 ----

    /// 7.1：五种子状态分别由 `FromRef` 提取，组合成同一个响应。
    #[tokio::test]
    async fn state_endpoint_reports_injected_substates() {
        let (status, body) = send(dev_app().await, Method::GET, "/api/v1/state", "").await;
        assert_eq!(status, StatusCode::OK);

        let body = parse_json(&body);
        assert_eq!(body["code"], 0);
        assert_eq!(body["data"]["profile"], "dev");
        assert_eq!(body["data"]["bind"], "127.0.0.1:3000");
        assert_eq!(body["data"]["db_max_connections"], 10);
        assert_eq!(body["data"]["repository"], "in-memory");
        assert_eq!(body["data"]["flags"]["beta_search"], true);
        assert_eq!(body["data"]["greeting"], "hello from dev");
    }

    #[tokio::test]
    async fn healthz_returns_envelope() {
        let (status, body) = send(dev_app().await, Method::GET, "/healthz", "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(parse_json(&body)["data"]["status"], "ok");
    }

    // ---- 7.2 内部可变性 ----

    /// 7.2：写锁更新后，后续请求读到新值。
    #[tokio::test]
    async fn runtime_reload_updates_subsequent_reads() {
        let app = dev_app().await;

        let (status, body) = send(
            app.clone(),
            Method::PUT,
            "/api/v1/admin/runtime",
            r#"{"greeting":"hello after reload","page_size":50}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(parse_json(&body)["data"]["page_size"], 50);

        let (status, body) = send(app, Method::GET, "/api/v1/runtime", "").await;
        assert_eq!(status, StatusCode::OK);
        let body = parse_json(&body);
        assert_eq!(body["data"]["greeting"], "hello after reload");
        assert_eq!(body["data"]["page_size"], 50);
    }

    /// 7.2：校验失败时不写入，旧值保持不变。
    #[tokio::test]
    async fn invalid_runtime_reload_is_rejected() {
        let app = dev_app().await;

        let (status, body) = send(
            app.clone(),
            Method::PUT,
            "/api/v1/admin/runtime",
            r#"{"greeting":"bad","page_size":0}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(parse_json(&body)["code"], 10000);

        let (_, body) = send(app, Method::GET, "/api/v1/runtime", "").await;
        assert_eq!(parse_json(&body)["data"]["page_size"], 20);
    }

    /// 7.2：`ArcSwap` 写入后，后续读请求读到新快照。
    #[tokio::test]
    async fn flags_can_be_toggled_at_runtime() {
        let app = dev_app().await;

        let (_, body) = send(app.clone(), Method::GET, "/api/v1/flags", "").await;
        assert_eq!(parse_json(&body)["data"]["beta_search"], true);

        let (status, body) = send(
            app.clone(),
            Method::PUT,
            "/api/v1/admin/flags/beta_search",
            r#"{"enabled":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(parse_json(&body)["data"]["enabled"], false);

        let (_, body) = send(app, Method::GET, "/api/v1/flags", "").await;
        assert_eq!(parse_json(&body)["data"]["beta_search"], false);
    }

    // ---- 7.3 / 7.4 配置 ----

    /// 7.3：管理接口返回的配置中，口令已脱敏。
    #[tokio::test]
    async fn admin_config_redacts_secret() {
        let (status, body) = send(dev_app().await, Method::GET, "/api/v1/admin/config", "").await;
        assert_eq!(status, StatusCode::OK);

        let text = String::from_utf8_lossy(&body);
        assert!(!text.contains("dev-only-password"), "raw body: {text}");

        let body = parse_json(&body);
        assert_eq!(body["data"]["profile"], "dev");
        assert_eq!(body["data"]["config"]["database"]["password"], "***");
        assert_eq!(body["data"]["config"]["features"]["enable_admin"], true);
    }

    /// 7.4：prod 不挂载管理路由，404 由 Router 的 fallback 返回。
    #[tokio::test]
    async fn admin_routes_are_absent_in_prod() {
        let (status, _) = send(prod_app().await, Method::GET, "/api/v1/admin/config", "").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    /// 7.4：同一份代码在 prod 下使用 prod.toml 的值。
    #[tokio::test]
    async fn prod_profile_changes_effective_config() {
        let (status, body) = send(prod_app().await, Method::GET, "/api/v1/state", "").await;
        assert_eq!(status, StatusCode::OK);

        let body = parse_json(&body);
        assert_eq!(body["data"]["profile"], "prod");
        assert_eq!(body["data"]["bind"], "127.0.0.1:8080");
        assert_eq!(body["data"]["db_max_connections"], 20);
        assert_eq!(body["data"]["greeting"], "hello from prod");
    }

    // ---- 7.5 存储抽象 ----

    /// 7.5：任务 CRUD 全部经由 `TaskRepository`。
    #[tokio::test]
    async fn task_crud_round_trip() {
        let app = dev_app().await;

        let (status, body) = send(
            app.clone(),
            Method::POST,
            "/api/v1/tasks",
            r#"{"title":"write ch07"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let body = parse_json(&body);
        assert_eq!(body["data"]["id"], 1);
        assert_eq!(body["data"]["done"], false);

        let (_, body) = send(app.clone(), Method::GET, "/api/v1/tasks", "").await;
        assert_eq!(parse_json(&body)["data"][0]["title"], "write ch07");

        let (status, body) = send(
            app.clone(),
            Method::PATCH,
            "/api/v1/tasks/1",
            r#"{"done":true}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(parse_json(&body)["data"]["done"], true);

        let (_, body) = send(app, Method::GET, "/api/v1/tasks", "").await;
        assert_eq!(parse_json(&body)["data"][0]["done"], true);
    }

    #[tokio::test]
    async fn empty_task_title_is_rejected() {
        let (status, body) = send(
            dev_app().await,
            Method::POST,
            "/api/v1/tasks",
            r#"{"title":"   "}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(parse_json(&body)["code"], 10000);
    }

    /// 7.5：`StorageError::NotFound` 经 `AppError` 映射为 404。
    #[tokio::test]
    async fn missing_task_maps_to_404() {
        let (status, body) = send(
            dev_app().await,
            Method::PATCH,
            "/api/v1/tasks/99",
            r#"{"done":true}"#,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(parse_json(&body)["code"], 20001);
    }

    /// 7.5：替换存储实现后，同一份路由代码返回上游错误。
    #[tokio::test]
    async fn repository_replacement_changes_behavior() {
        let config = AppConfig::load(Profile::Dev, HashMap::new()).expect("dev config");
        let state = AppState::new(config)
            .await
            .expect("app state")
            .with_repository(Arc::new(AlwaysFailingTaskRepository));
        let app = app(state);

        let (status, body) = send(app.clone(), Method::GET, "/api/v1/tasks", "").await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        let body = parse_json(&body);
        assert_eq!(body["code"], 50001);
        assert_eq!(body["message"], "upstream service unavailable");

        let (_, body) = send(app, Method::GET, "/api/v1/state", "").await;
        assert_eq!(parse_json(&body)["data"]["repository"], "always-failing");
    }

    /// 7.5：JSON 请求体中的字段与 `Task` 的序列化结果一致。
    #[test]
    fn task_serializes_as_expected() {
        let task = Task {
            id: 1,
            title: "write ch07".to_owned(),
            done: false,
        };
        assert_eq!(
            serde_json::to_value(&task).unwrap(),
            json!({"id": 1, "title": "write ch07", "done": false})
        );
    }
}
