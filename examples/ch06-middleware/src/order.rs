//! 6.3 `ServiceBuilder` 组合与中间件顺序陷阱演示。
//!
//! 两个 `from_fn` 中间件 `a` / `b` 与 handler 一起往共享轨迹里追加
//! `<名字>-enter` / `<名字>-exit`，请求结束后整条轨迹就是真实的执行顺序：
//! 后加的 Layer 是外层，先执行。

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    extract::Request,
    middleware::{Next, from_fn},
    response::Response,
    routing::get,
};
use serde::Serialize;
use tower::ServiceBuilder;

use crate::error::ApiResponse;

/// 共享的执行轨迹：中间件与 handler 按执行顺序追加字符串。
pub type TraceLog = Arc<Mutex<Vec<String>>>;

/// 往轨迹追加一条记录。
fn record(log: &TraceLog, entry: impl Into<String>) {
    log.lock().unwrap().push(entry.into());
}

// ANCHOR: tag_middleware
/// 返回一个 `from_fn` 可用的中间件：进入时记录 `<name>-enter`，返回前记录 `<name>-exit`。
fn tag_middleware(
    name: &'static str,
    log: TraceLog,
) -> impl FnMut(Request, Next) -> Pin<Box<dyn Future<Output = Response> + Send>> + Clone {
    move |request: Request, next: Next| {
        let log = Arc::clone(&log);
        Box::pin(async move {
            record(&log, format!("{name}-enter"));
            let response = next.run(request).await;
            record(&log, format!("{name}-exit"));
            response
        })
    }
}
// ANCHOR_END: tag_middleware

// ANCHOR: order_handler
#[derive(Debug, Serialize)]
struct OrderData {
    seen: Vec<String>,
}

/// handler 记录自己的执行，并把"到目前为止"的轨迹作为响应返回。
fn order_handler(
    log: TraceLog,
) -> impl Fn() -> Pin<Box<dyn Future<Output = Json<ApiResponse<OrderData>>> + Send>> + Clone {
    move || {
        let log = Arc::clone(&log);
        Box::pin(async move {
            record(&log, "handler");
            let seen = log.lock().unwrap().clone();
            Json(ApiResponse::ok(OrderData { seen }))
        })
    }
}
// ANCHOR_END: order_handler

// ANCHOR: order_router
/// 用 `ServiceBuilder` 组合两个中间件：**先加**的 `a` 是外层、先执行。
///
/// 请求轨迹：a-enter → b-enter → handler → b-exit → a-exit。
pub fn order_router(log: TraceLog) -> Router {
    let middleware = ServiceBuilder::new()
        .layer(from_fn(tag_middleware("a", Arc::clone(&log))))
        .layer(from_fn(tag_middleware("b", Arc::clone(&log))));

    Router::new()
        .route("/order", get(order_handler(Arc::clone(&log))))
        .layer(middleware)
}
// ANCHOR_END: order_router

// ANCHOR: order_router_via_layer
/// 同样两个中间件，改用 `Router::layer` 逐个添加：**后加**的 `b` 是外层、先执行。
///
/// 请求轨迹：b-enter → a-enter → handler → a-exit → b-exit。
/// 与 `order_router` 对比：`ServiceBuilder` 与 `Router::layer` 的顺序约定相反。
pub fn order_router_via_layer(log: TraceLog) -> Router {
    Router::new()
        .route("/order", get(order_handler(Arc::clone(&log))))
        .layer(from_fn(tag_middleware("a", Arc::clone(&log))))
        .layer(from_fn(tag_middleware("b", Arc::clone(&log))))
}
// ANCHOR_END: order_router_via_layer

/// `app()` 里合并用的入口：轨迹只为演示服务，不对外暴露。
pub fn order_demo() -> Router {
    order_router(TraceLog::default())
}

#[cfg(test)]
mod tests {
    use axum::http::{Method, StatusCode};

    use crate::test_util::send;

    use super::*;

    fn seen(log: &TraceLog) -> Vec<String> {
        log.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn service_builder_first_layer_is_outermost() {
        let log = TraceLog::default();
        let (status, _, body) = send(
            order_router(Arc::clone(&log)),
            Method::GET,
            "/order",
            axum::http::HeaderMap::new(),
            "",
        )
        .await;

        assert_eq!(status, StatusCode::OK);

        // handler 看到的轨迹：a-enter 在前（先执行），handler 最后。
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            body["data"]["seen"],
            serde_json::json!(["a-enter", "b-enter", "handler"])
        );

        // 请求结束后，完整轨迹含两个后置记录。
        assert_eq!(
            seen(&log),
            vec!["a-enter", "b-enter", "handler", "b-exit", "a-exit"]
        );
    }

    #[tokio::test]
    async fn router_layer_last_added_is_outermost() {
        let log = TraceLog::default();
        let (_, _, body) = send(
            order_router_via_layer(Arc::clone(&log)),
            Method::GET,
            "/order",
            axum::http::HeaderMap::new(),
            "",
        )
        .await;

        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            body["data"]["seen"],
            serde_json::json!(["b-enter", "a-enter", "handler"])
        );
        assert_eq!(
            seen(&log),
            vec!["b-enter", "a-enter", "handler", "a-exit", "b-exit"]
        );
    }
}
