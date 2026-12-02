//! 6.5 中间件作用域演示：全局 / 路由级 / 嵌套 Router。
//!
//! - `layer`：作用于调用前已注册的全部路由（全局或局部，取决于调用位置）；
//! - `route_layer`：只作用于当前 Router 里已注册的路由，适合给"一组路由"加中间件；
//! - 嵌套 `Router` + `route_layer`：把受保护的路由圈进一个子 Router，再整体挂到 `/admin` 下。

use axum::{
    Json, Router,
    extract::Request,
    http::header,
    middleware::{Next, from_fn},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;

use crate::error::{ApiResponse, AppError};

// ANCHOR: require_auth
/// 检查 `Authorization: Bearer admin-token`，不通过则直接返回 401 信封。
pub async fn require_auth(request: Request, next: Next) -> Response {
    let authorized = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        == Some("Bearer admin-token");

    if !authorized {
        return AppError::Unauthorized("missing or invalid bearer token".to_owned())
            .into_response();
    }
    next.run(request).await
}
// ANCHOR_END: require_auth

// ANCHOR: scopes_handlers
#[derive(Debug, Serialize)]
struct ScopeData {
    scope: String,
}

async fn ping() -> Json<ApiResponse<ScopeData>> {
    Json(ApiResponse::ok(ScopeData {
        scope: "public".to_owned(),
    }))
}

async fn dashboard() -> Json<ApiResponse<ScopeData>> {
    Json(ApiResponse::ok(ScopeData {
        scope: "admin".to_owned(),
    }))
}
// ANCHOR_END: scopes_handlers

// ANCHOR: scopes_demo
/// 公开路由 + 受保护的 `/admin` 嵌套路由。
///
/// `route_layer` 只作用于 `admin` 子 Router 里已注册的路由，
/// 与它之后注册到外层 Router 的路由无关。
pub fn scopes_demo() -> Router {
    let admin = Router::new()
        .route("/dashboard", get(dashboard))
        .route_layer(from_fn(require_auth));

    Router::new()
        .route("/ping", get(ping))
        .nest("/admin", admin)
}
// ANCHOR_END: scopes_demo

// ANCHOR: route_layer_trap
/// 顺序陷阱演示：`route_layer` 只作用于它**之前**注册的路由。
/// 于是 `/guarded` 需要令牌，`/open` 不需要。
pub fn route_layer_trap_demo() -> Router {
    Router::new()
        .route("/guarded", get(dashboard))
        .route_layer(from_fn(require_auth))
        .route("/open", get(ping))
}
// ANCHOR_END: route_layer_trap

#[cfg(test)]
mod tests {
    use axum::http::{Method, StatusCode, header};

    use crate::test_util::send;

    use super::*;

    fn auth_headers() -> axum::http::HeaderMap {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(header::AUTHORIZATION, "Bearer admin-token".parse().unwrap());
        headers
    }

    #[tokio::test]
    async fn public_route_needs_no_auth() {
        let (status, _, _) = send(
            scopes_demo(),
            Method::GET,
            "/ping",
            axum::http::HeaderMap::new(),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn admin_route_denies_without_token() {
        let (status, _, body) = send(
            scopes_demo(),
            Method::GET,
            "/admin/dashboard",
            axum::http::HeaderMap::new(),
            "",
        )
        .await;

        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], 30001);
    }

    #[tokio::test]
    async fn admin_route_allows_with_token() {
        let (status, _, body) = send(
            scopes_demo(),
            Method::GET,
            "/admin/dashboard",
            auth_headers(),
            "",
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], 0);
        assert_eq!(body["data"]["scope"], "admin");
    }

    #[tokio::test]
    async fn route_layer_only_guards_earlier_routes() {
        let app = route_layer_trap_demo();

        let (guarded, _, _) = send(
            app.clone(),
            Method::GET,
            "/guarded",
            axum::http::HeaderMap::new(),
            "",
        )
        .await;
        assert_eq!(guarded, StatusCode::UNAUTHORIZED);

        let (open, _, _) = send(app, Method::GET, "/open", axum::http::HeaderMap::new(), "").await;
        assert_eq!(open, StatusCode::OK);
    }
}
