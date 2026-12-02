//! Ch 6 中间件与 tower 服务模型示例。
//!
//! 本模块把第 6 章讲到的 tower `Service` / `Layer` 模型、tower-http 全家桶、
//! 中间件顺序、自定义中间件、作用域与带状态中间件集中在一个可运行的服务里。
//! 每一条行为都有对应的测试断言（见各模块文末的 `tests` 子模块），
//! 书稿中的结论以这些测试的通过为准。
//!
//! 文中 `// ANCHOR:` / `// ANCHOR_END:` 注释是 mdBook 的引用锚点，
//! 书稿通过 `{{#include ...}}` 直接引用本文件，保证书与代码不漂移。

pub mod custom;
pub mod error;
pub mod order;
pub mod scopes;
pub mod service_model;
pub mod state_mw;
pub mod tower_http_demo;

use std::time::Duration;

use axum::{Json, Router, response::Response, routing::get};
use serde::Serialize;
use tower_http::trace::{DefaultMakeSpan, TraceLayer};
use tracing::{Level, Span};

use crate::{
    custom::custom_demo, error::ApiResponse, order::order_demo, scopes::scopes_demo,
    state_mw::state_demo, tower_http_demo::tower_http_demo,
};

// ANCHOR: app
/// 组装第 6 章演示用的完整路由表，也是 `main.rs` 启动服务时使用的路由表。
///
/// `TraceLayer` 最后添加，成为全局最外层：所有路由（含各自的局部中间件）
/// 都会被它包裹。注意：`.layer()` 只作用于它**之前**已注册的路由，
/// 所以"全局"层必须放在所有 `merge` 之后。
pub fn app() -> Router {
    // ANCHOR: trace_layer
    // DefaultMakeSpan 默认用 DEBUG 级建 span，这里显式提到 INFO。
    let trace = TraceLayer::new_for_http()
        .make_span_with(DefaultMakeSpan::new().level(Level::INFO))
        .on_response(|response: &Response, latency: Duration, span: &Span| {
            span.in_scope(|| {
                tracing::info!(
                    status = %response.status(),
                    latency_ms = latency.as_millis(),
                    "request finished",
                );
            });
        });
    // ANCHOR_END: trace_layer

    Router::new()
        .route("/echo", get(echo))
        .merge(tower_http_demo())
        .merge(order_demo())
        .merge(custom_demo())
        .merge(scopes_demo())
        .merge(state_demo())
        .layer(trace)
}
// ANCHOR_END: app

// ANCHOR: echo
#[derive(Debug, Serialize)]
struct EchoData {
    greeting: String,
}

async fn echo() -> Json<ApiResponse<EchoData>> {
    Json(ApiResponse::ok(EchoData {
        greeting: "hello from a layered pipeline".to_owned(),
    }))
}
// ANCHOR_END: echo

#[cfg(test)]
pub(crate) mod test_util {
    use axum::{
        body::Body,
        extract::Request,
        http::{HeaderMap, Method, StatusCode},
        response::IntoResponse,
    };
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    /// 向一个路由表发送内存请求，返回 (状态码, 响应头, 响应体字节)。
    pub(crate) async fn send<S>(
        app: S,
        method: Method,
        uri: &str,
        headers: HeaderMap,
        body: &str,
    ) -> (StatusCode, HeaderMap, Vec<u8>)
    where
        S: tower::Service<Request, Error = std::convert::Infallible> + Clone,
        S::Response: IntoResponse,
    {
        let mut builder = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            if let Some(name) = name {
                builder = builder.header(name, value);
            }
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
        let headers = response.headers().clone();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("response body is collectable")
            .to_bytes();

        (status, headers, bytes.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use axum::http::{Method, StatusCode};
    use http_body_util::BodyExt;

    use super::*;
    use crate::test_util::send;

    /// 6.1：`Router` 本身就是一个 tower `Service`，可以用 `oneshot` 直接调用。
    #[tokio::test]
    async fn router_is_a_tower_service() {
        let (status, _, body) = send(
            app(),
            Method::GET,
            "/echo",
            axum::http::HeaderMap::new(),
            "",
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], 0);
        assert_eq!(body["data"]["greeting"], "hello from a layered pipeline");
    }

    /// 6.1：手写的 tower `Service`（不经过 Router）也能处理请求。
    #[tokio::test]
    async fn bare_service_answers_directly() {
        use tower::ServiceExt;

        let service = service_model::HelloService;
        let response = service
            .oneshot(
                axum::extract::Request::builder()
                    .uri("/any/path")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&bytes[..], b"HelloService saw: /any/path");
    }

    /// 全局 TraceLayer 挂在最外层：所有路由都经过它（这里只验证能正常响应）。
    #[tokio::test]
    async fn global_trace_layer_does_not_break_routes() {
        for path in [
            "/echo",
            "/cors",
            "/compressed",
            "/rid",
            "/order",
            "/latency",
            "/ping",
            "/admin/dashboard",
            "/count",
        ] {
            let mut headers = axum::http::HeaderMap::new();
            if path == "/admin/dashboard" {
                headers.insert(
                    axum::http::header::AUTHORIZATION,
                    "Bearer admin-token".parse().unwrap(),
                );
            }
            let (status, _, _) = send(app(), Method::GET, path, headers, "").await;
            assert_ne!(status, StatusCode::INTERNAL_SERVER_ERROR, "path {path}");
        }
    }
}
