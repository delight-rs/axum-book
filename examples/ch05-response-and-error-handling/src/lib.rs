//! Ch 5 响应与错误处理示例。
//!
//! 本模块把第 5 章讲到的 `IntoResponse`、统一响应信封、`AppError` 错误分类、
//! 错误码到 HTTP 状态码的映射、错误链与日志集中在一个可运行的服务里。
//! 每一条行为都有对应的测试断言（见文末 `tests` 模块），
//! 书稿中的结论以这些测试的通过为准。
//!
//! 文中 `// ANCHOR:` / `// ANCHOR_END:` 注释是 mdBook 的引用锚点，
//! 书稿通过 `{{#include ...}}` 直接引用本文件，保证书与代码不漂移。

use axum::{
    Json, Router,
    extract::Path,
    http::{HeaderName, HeaderValue, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

// ANCHOR: app
/// 组装演示用路由表，也是 `main.rs` 启动服务时使用的路由表。
pub fn app() -> Router {
    Router::new()
        .route("/hello", get(hello))
        .route("/html", get(html_page))
        .route("/version", get(version))
        .route("/users", post(create_user))
        .route("/users/{id}", get(get_user))
        .route("/secret", get(secret))
        .route("/admin", get(admin))
        .route("/upstream", get(upstream))
        .route("/internal", get(internal))
}
// ANCHOR_END: app

// ---- 5.2 统一响应信封 ----
// ANCHOR: envelope

/// 全书统一的响应信封：`code` 业务码、`message` 人类可读信息、`data` 载荷。
#[derive(Debug, Serialize)]
pub struct ApiResponse<T> {
    pub code: u32,
    pub message: String,
    pub data: T,
}

impl<T> ApiResponse<T> {
    pub fn ok(data: T) -> Self {
        Self {
            code: 0,
            message: "ok".to_owned(),
            data,
        }
    }
}

impl ApiResponse<Value> {
    /// 构造错误信封，`data` 固定为 `null`。
    pub fn err(code: u32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: Value::Null,
        }
    }
}
// ANCHOR_END: envelope

// ---- 5.1 响应构造：Json ----
// ANCHOR: hello

#[derive(Debug, Serialize)]
struct HelloData {
    greeting: String,
}

async fn hello() -> Json<ApiResponse<HelloData>> {
    Json(ApiResponse::ok(HelloData {
        greeting: "hello, axum".to_owned(),
    }))
}
// ANCHOR_END: hello

// ---- 5.1 响应构造：Html ----
// ANCHOR: html

async fn html_page() -> Html<&'static str> {
    Html("<h1>hello, axum</h1>")
}
// ANCHOR_END: html

// ---- 5.1 响应构造：自定义响应头 ----
// ANCHOR: version

#[derive(Debug, Serialize)]
struct VersionData {
    version: String,
}

/// 演示自定义响应头：把版本号同时写进 body 与 `x-app-version` 头。
async fn version() -> Response {
    let body = Json(ApiResponse::ok(VersionData {
        version: "0.1.0".to_owned(),
    }));

    let mut response = body.into_response();
    response.headers_mut().insert(
        HeaderName::from_static("x-app-version"),
        HeaderValue::from_static("0.1.0"),
    );
    response
}
// ANCHOR_END: version

// ---- 5.5 存储层错误类型 ----
// ANCHOR: store_error

/// 模拟存储层的错误类型。它的 message 携带内部细节，不应直接暴露给客户端。
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database connection refused")]
    Connection,
    #[error("record not found: key={0}")]
    Missing(u64),
    #[error("query timed out after {0} ms")]
    Timeout(u64),
}
// ANCHOR_END: store_error

// ---- 5.3 设计 AppError ----
// ANCHOR: app_error

/// 全书统一的业务错误类型。
///
/// 错误码分段约定：`1xxxx` 参数错误 / `2xxxx` 业务错误 /
/// `3xxxx` 认证授权 / `5xxxx` 内部错误（含上游依赖失败）。
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// 1xxxx 参数错误。
    #[error("invalid parameter: {0}")]
    InvalidParameter(String),

    /// 2xxxx 业务错误。
    #[error("resource not found: {0}")]
    NotFound(String),
    #[error("resource already exists: {0}")]
    Conflict(String),

    /// 3xxxx 认证授权。
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    #[error("forbidden: {0}")]
    Forbidden(String),

    /// 5xxxx 上游依赖失败，保留原始 `StoreError` 作为错误来源。
    #[error("upstream service unavailable")]
    Upstream(#[source] StoreError),

    /// 5xxxx 内部错误，`#[from]` 自动生成 `From<std::io::Error>`。
    #[error("internal server error")]
    Internal(#[from] std::io::Error),
}
// ANCHOR_END: app_error

// ANCHOR: from_store_error

/// 把存储层错误翻译成业务错误。
///
/// 「记录不存在」是业务结果，映射为 2xxxx 的 `NotFound`；
/// 连接失败、超时等依赖故障映射为 5xxxx 的 `Upstream`。
impl From<StoreError> for AppError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::Missing(id) => AppError::NotFound(format!("task {id}")),
            other => AppError::Upstream(other),
        }
    }
}
// ANCHOR_END: from_store_error

// ---- 5.4 错误码与 HTTP 状态码映射 ----
// ANCHOR: app_error_mapping

impl AppError {
    /// 返回业务错误码。十位段（1/2/3/5）对应错误分类。
    fn code(&self) -> u32 {
        match self {
            AppError::InvalidParameter(_) => 10000,
            AppError::NotFound(_) => 20001,
            AppError::Conflict(_) => 20002,
            AppError::Unauthorized(_) => 30001,
            AppError::Forbidden(_) => 30003,
            AppError::Upstream(_) => 50001,
            AppError::Internal(_) => 50000,
        }
    }

    /// 返回对外暴露的 HTTP 状态码。
    fn status(&self) -> StatusCode {
        match self {
            AppError::InvalidParameter(_) => StatusCode::BAD_REQUEST,
            AppError::NotFound(_) => StatusCode::NOT_FOUND,
            AppError::Conflict(_) => StatusCode::CONFLICT,
            AppError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            AppError::Forbidden(_) => StatusCode::FORBIDDEN,
            AppError::Upstream(_) => StatusCode::BAD_GATEWAY,
            AppError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}
// ANCHOR_END: app_error_mapping

// ---- 5.4 / 5.5 AppError 转响应 + 错误链日志 ----
// ANCHOR: into_response_for_app_error

/// 沿 `source` 链把每一层错误都记进日志，避免只看最外层丢失上下文。
fn log_error(err: &AppError) {
    let mut chain = Vec::new();
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(error) = current {
        chain.push(error.to_string());
        current = error.source();
    }
    tracing::error!(error_chain = ?chain, "request failed");
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        log_error(&self);

        // 对外只暴露安全的 message；内部细节只出现在日志里。
        let body = Json(ApiResponse::err(self.code(), self.to_string()));
        (self.status(), body).into_response()
    }
}
// ANCHOR_END: into_response_for_app_error

// ---- 5.3 / 5.4 参数与业务错误 ----
// ANCHOR: create_user

#[derive(Debug, Deserialize)]
struct CreateUser {
    name: String,
}

#[derive(Debug, Serialize)]
struct UserData {
    name: String,
}

async fn create_user(
    Json(payload): Json<CreateUser>,
) -> Result<Json<ApiResponse<UserData>>, AppError> {
    if payload.name.is_empty() {
        return Err(AppError::InvalidParameter(
            "name must not be empty".to_owned(),
        ));
    }
    if payload.name == "alice" {
        return Err(AppError::Conflict("user `alice` already exists".to_owned()));
    }
    Ok(Json(ApiResponse::ok(UserData { name: payload.name })))
}
// ANCHOR_END: create_user

// ANCHOR: get_user

async fn get_user(Path(id): Path<u64>) -> Result<Json<ApiResponse<UserData>>, AppError> {
    // StoreError::Missing 经 `From<StoreError>` 转换为 AppError::NotFound。
    let name = find_user(id)?;
    Ok(Json(ApiResponse::ok(UserData { name })))
}
// ANCHOR_END: get_user

// ---- 5.3 / 5.4 认证授权错误 ----
// ANCHOR: auth

async fn secret() -> Result<Json<ApiResponse<()>>, AppError> {
    Err(AppError::Unauthorized(
        "missing Authorization header".to_owned(),
    ))
}

async fn admin() -> Result<Json<ApiResponse<()>>, AppError> {
    Err(AppError::Forbidden("admin role required".to_owned()))
}
// ANCHOR_END: auth

// ---- 5.5 上游依赖失败 ----
// ANCHOR: upstream

async fn upstream() -> Result<Json<ApiResponse<()>>, AppError> {
    // StoreError::Connection 经 `From<StoreError>` 转换为 AppError::Upstream。
    ping_database()?;
    Ok(Json(ApiResponse::ok(())))
}
// ANCHOR_END: upstream

// ---- 5.5 内部错误（#[from] 自动转换） ----
// ANCHOR: internal

async fn internal() -> Result<Json<ApiResponse<()>>, AppError> {
    // std::io::Error 经 #[from] 自动转换为 AppError::Internal。
    let config = load_config().await?;
    let _ = config;
    Ok(Json(ApiResponse::ok(())))
}
// ANCHOR_END: internal

// ---- 5.5 模拟服务层 ----
// ANCHOR: service

/// 模拟服务层：按 id 查用户，未命中返回 `StoreError::Missing`。
fn find_user(id: u64) -> Result<String, StoreError> {
    match id {
        42 => Ok("alice".to_owned()),
        _ => Err(StoreError::Missing(id)),
    }
}

/// 模拟服务层：数据库连接失败。
fn ping_database() -> Result<(), StoreError> {
    Err(StoreError::Connection)
}

/// 模拟读取配置：文件必然不存在，得到 `std::io::Error`。
async fn load_config() -> std::io::Result<String> {
    tokio::fs::read_to_string("/etc/axum-book/missing.toml").await
}
// ANCHOR_END: service

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        extract::Request,
        http::{HeaderMap, Method, header},
    };
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    /// 向路由表发送一个内存请求，返回 (状态码, 响应头, 响应体)。
    async fn send(method: Method, uri: &str, body: &str) -> (StatusCode, HeaderMap, String) {
        let response = app()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_owned()))
                    .expect("valid request"),
            )
            .await
            .expect("router is infallible");

        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();

        (
            status,
            headers,
            String::from_utf8(bytes.to_vec()).expect("utf-8 response"),
        )
    }

    fn json(body: &str) -> Value {
        serde_json::from_str(body).expect("valid json")
    }

    // ---- 5.1 / 5.2 响应构造 ----

    #[tokio::test]
    async fn hello_returns_success_envelope() {
        let (status, _, body) = send(Method::GET, "/hello", "").await;
        assert_eq!(status, StatusCode::OK);
        let body = json(&body);
        assert_eq!(body["code"], 0);
        assert_eq!(body["message"], "ok");
        assert_eq!(body["data"]["greeting"], "hello, axum");
    }

    #[tokio::test]
    async fn html_returns_html_content_type() {
        let (status, headers, body) = send(Method::GET, "/html", "").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            headers[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/html")
        );
        assert_eq!(body, "<h1>hello, axum</h1>");
    }

    #[tokio::test]
    async fn version_sets_custom_header() {
        let (status, headers, _) = send(Method::GET, "/version", "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers.get("x-app-version").unwrap(), "0.1.0");
    }

    // ---- 5.3 / 5.4 错误映射 ----

    #[tokio::test]
    async fn invalid_parameter_maps_to_400() {
        let (status, _, body) = send(Method::POST, "/users", r#"{"name":""}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let body = json(&body);
        assert_eq!(body["code"], 10000);
        assert_eq!(body["data"], Value::Null);
    }

    #[tokio::test]
    async fn conflict_maps_to_409() {
        let (status, _, body) = send(Method::POST, "/users", r#"{"name":"alice"}"#).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let body = json(&body);
        assert_eq!(body["code"], 20002);
    }

    #[tokio::test]
    async fn create_user_succeeds() {
        let (status, _, body) = send(Method::POST, "/users", r#"{"name":"bob"}"#).await;
        assert_eq!(status, StatusCode::OK);
        let body = json(&body);
        assert_eq!(body["code"], 0);
        assert_eq!(body["data"]["name"], "bob");
    }

    #[tokio::test]
    async fn not_found_maps_to_404() {
        let (status, _, body) = send(Method::GET, "/users/7", "").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let body = json(&body);
        assert_eq!(body["code"], 20001);
    }

    #[tokio::test]
    async fn found_user_returns_200() {
        let (status, _, body) = send(Method::GET, "/users/42", "").await;
        assert_eq!(status, StatusCode::OK);
        let body = json(&body);
        assert_eq!(body["data"]["name"], "alice");
    }

    #[tokio::test]
    async fn unauthorized_maps_to_401() {
        let (status, _, body) = send(Method::GET, "/secret", "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let body = json(&body);
        assert_eq!(body["code"], 30001);
    }

    #[tokio::test]
    async fn forbidden_maps_to_403() {
        let (status, _, body) = send(Method::GET, "/admin", "").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let body = json(&body);
        assert_eq!(body["code"], 30003);
    }

    #[tokio::test]
    async fn upstream_maps_to_502() {
        let (status, _, body) = send(Method::GET, "/upstream", "").await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        let body = json(&body);
        assert_eq!(body["code"], 50001);
        assert_eq!(body["message"], "upstream service unavailable");
    }

    #[tokio::test]
    async fn internal_maps_to_500() {
        let (status, _, body) = send(Method::GET, "/internal", "").await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        let body = json(&body);
        assert_eq!(body["code"], 50000);
        assert_eq!(body["message"], "internal server error");
    }

    // ---- 5.5 错误链 ----

    #[test]
    fn missing_store_error_converts_to_not_found() {
        let err: AppError = StoreError::Missing(7).into();
        assert!(matches!(err, AppError::NotFound(_)));
    }

    #[test]
    fn connection_store_error_converts_to_upstream() {
        let err: AppError = StoreError::Connection.into();
        assert!(matches!(err, AppError::Upstream(_)));
    }

    #[test]
    fn upstream_preserves_source_chain() {
        let err: AppError = StoreError::Connection.into();
        let AppError::Upstream(store) = err else {
            panic!("expected Upstream variant");
        };
        assert_eq!(store.to_string(), "database connection refused");
    }
}
