//! 6.6 `middleware::from_fn_with_state` 与带状态中间件。
//!
//! `AppState` 里放一个 `Arc<AtomicU64>` 计数器：中间件进入时加一，
//! 序号同时写入 `x-request-count` 响应头；handler 通过闭包捕获同一个
//! `Arc`，把当前计数读出来放进响应体。多个连接、多个服务克隆共享同一份状态。
//!
//! handler 侧的 `State<T>` 提取器与 `Router::with_state` 属于 Ch 7 的主题。

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use axum::{
    Json, Router,
    extract::{Request, State},
    http::HeaderValue,
    middleware::{Next, from_fn_with_state},
    response::Response,
    routing::get,
};
use serde::Serialize;

use crate::error::ApiResponse;

// ANCHOR: app_state
/// 共享状态：全局请求计数器。
///
/// `Arc<AtomicU64>` 保证克隆出来的每个服务实例（每个连接一个）
/// 都指向同一份计数。
#[derive(Clone, Default)]
pub struct AppState {
    pub counter: Arc<AtomicU64>,
}
// ANCHOR_END: app_state

// ANCHOR: count_requests
/// 带状态中间件：进入时计数 +1，并把序号写入 `x-request-count` 响应头。
async fn count_requests(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let n = state.counter.fetch_add(1, Ordering::Relaxed) + 1;
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        "x-request-count",
        HeaderValue::from_str(&n.to_string()).expect("digits are valid header values"),
    );
    response
}
// ANCHOR_END: count_requests

// ANCHOR: state_demo
#[derive(Debug, Serialize)]
struct CountData {
    seen: u64,
}

/// 6.6 演示：中间件与 handler 共享同一个 `AppState`。
///
/// `from_fn_with_state` 把状态交给中间件的 `State` 提取器；
/// handler 通过闭包捕获同一个 `Arc`，读到中间件刚更新过的计数。
pub fn state_demo() -> Router {
    let state = AppState::default();

    let handler = {
        let counter = Arc::clone(&state.counter);
        move || {
            let counter = Arc::clone(&counter);
            async move {
                Json(ApiResponse::ok(CountData {
                    seen: counter.load(Ordering::Relaxed),
                }))
            }
        }
    };

    Router::new()
        .route("/count", get(handler))
        .route_layer(from_fn_with_state(state, count_requests))
}
// ANCHOR_END: state_demo

#[cfg(test)]
mod tests {
    use axum::http::{Method, StatusCode};

    use crate::test_util::send;

    use super::*;

    #[tokio::test]
    async fn state_is_shared_between_middleware_and_handler() {
        let app = state_demo();

        let (status, headers, body) = send(
            app.clone(),
            Method::GET,
            "/count",
            axum::http::HeaderMap::new(),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["x-request-count"], "1");
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["data"]["seen"], 1);

        // 第二个请求（另一个服务克隆）看到同一个计数器的值 2。
        let (_, headers, body) =
            send(app, Method::GET, "/count", axum::http::HeaderMap::new(), "").await;
        assert_eq!(headers["x-request-count"], "2");
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["data"]["seen"], 2);
    }
}
