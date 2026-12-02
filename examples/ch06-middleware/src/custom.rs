//! 6.4 自定义中间件：`middleware::from_fn` 与手写 `Layer`（限流中间件雏形）。
//!
//! - `latency`：`from_fn` 风格的中间件，统计处理耗时并写入 `x-latency-ms` 响应头；
//! - `RateLimitLayer` / `RateLimitService`：手写 `Layer` + `Service`，
//!   用固定窗口计数实现每秒 N 次的限流，超限返回 429 + `AppError` 信封。

use std::{
    convert::Infallible,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::Request,
    http::{HeaderName, HeaderValue},
    middleware::{Next, from_fn},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;
use tower::{Layer, Service};

use crate::error::{ApiResponse, AppError};

// ---- from_fn：延迟统计 ----

// ANCHOR: latency
/// 统计处理耗时并写入 `x-latency-ms` 响应头。
pub async fn latency(request: Request, next: Next) -> Response {
    let start = Instant::now();
    let mut response = next.run(request).await;
    let elapsed_ms = start.elapsed().as_millis();
    response.headers_mut().insert(
        HeaderName::from_static("x-latency-ms"),
        HeaderValue::from_str(&elapsed_ms.to_string()).expect("digits are valid header values"),
    );
    response
}
// ANCHOR_END: latency

// ---- 手写 Layer：固定窗口限流 ----

/// 限流窗口长度。
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(1);

// ANCHOR: rate_limit_layer
/// 固定窗口限流的 `Layer`。
///
/// `Arc<RateLimitState>` 放在 `Layer` 里而不是 `Service` 里，
/// 保证由它产出的所有服务实例（每个连接一个）共享同一份计数。
#[derive(Clone)]
pub struct RateLimitLayer {
    limit: u64,
    state: Arc<RateLimitState>,
}

impl RateLimitLayer {
    pub fn new(limit: u64) -> Self {
        assert!(limit > 0, "rate limit must be positive");
        Self {
            limit,
            state: Arc::new(RateLimitState::default()),
        }
    }
}

impl<S> Layer<S> for RateLimitLayer {
    type Service = RateLimitService<S>;

    fn layer(&self, inner: S) -> RateLimitService<S> {
        RateLimitService {
            inner,
            limit: self.limit,
            state: Arc::clone(&self.state),
        }
    }
}

/// 共享的限流状态：`(窗口起点, 窗口内计数)`。
struct RateLimitState {
    window: Mutex<(Instant, u64)>,
}

impl Default for RateLimitState {
    fn default() -> Self {
        Self {
            window: Mutex::new((Instant::now(), 0)),
        }
    }
}

impl RateLimitState {
    /// 固定窗口计数：窗口过期则重置并放行；未达上限则计数并放行；否则拒绝。
    fn allow(&self, limit: u64) -> bool {
        let now = Instant::now();
        let mut window = self
            .window
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (start, count) = *window;

        if now.duration_since(start) >= RATE_LIMIT_WINDOW {
            *window = (now, 1);
            true
        } else if count < limit {
            *window = (start, count + 1);
            true
        } else {
            false
        }
    }
}
// ANCHOR_END: rate_limit_layer

// ANCHOR: rate_limit_service
/// 由 `RateLimitLayer` 产出的服务：先检查计数，再决定放行还是直接返回 429。
#[derive(Clone)]
pub struct RateLimitService<S> {
    inner: S,
    limit: u64,
    state: Arc<RateLimitState>,
}

impl<S> Service<Request> for RateLimitService<S>
where
    S: Service<Request, Response = Response, Error = Infallible> + Clone + Send + Sync + 'static,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send + 'static>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        self.inner.poll_ready(cx)
    }

    fn call(
        &mut self,
        req: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send + 'static>> {
        if !self.state.allow(self.limit) {
            let response =
                AppError::RateLimited(format!("limit {} requests/s exceeded", self.limit))
                    .into_response();
            return Box::pin(async move { Ok(response) });
        }

        let mut inner = self.inner.clone();
        Box::pin(async move { inner.call(req).await })
    }
}
// ANCHOR_END: rate_limit_service

// ANCHOR: custom_demo
#[derive(Debug, Serialize)]
struct PlainData {
    message: String,
}

async fn plain_handler() -> Json<ApiResponse<PlainData>> {
    Json(ApiResponse::ok(PlainData {
        message: "ok".to_owned(),
    }))
}

/// 6.4 演示路由：`/limited` 挂手写限流 Layer（每秒 3 次），
/// `/latency` 挂 `from_fn` 延迟统计中间件。
pub fn custom_demo() -> Router {
    Router::new()
        .route("/limited", get(plain_handler))
        .layer(RateLimitLayer::new(3))
        .route("/latency", get(plain_handler).layer(from_fn(latency)))
}
// ANCHOR_END: custom_demo

#[cfg(test)]
mod tests {
    use axum::http::{Method, StatusCode};

    use crate::test_util::send;

    use super::*;

    #[tokio::test]
    async fn latency_middleware_reports_elapsed_ms() {
        let (status, headers, _) = send(
            custom_demo(),
            Method::GET,
            "/latency",
            axum::http::HeaderMap::new(),
            "",
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        let elapsed: u64 = headers["x-latency-ms"]
            .to_str()
            .unwrap()
            .parse()
            .expect("latency is a number");
        // 中间件记录的是处理耗时，至少是 0（不可能为负）。
        assert!(elapsed < 1000, "unexpectedly slow: {elapsed} ms");
    }

    #[tokio::test]
    async fn rate_limit_allows_up_to_limit_then_denies() {
        let app = custom_demo();

        for _ in 0..3 {
            let (status, _, body) = send(
                app.clone(),
                Method::GET,
                "/limited",
                axum::http::HeaderMap::new(),
                "",
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["code"], 0);
        }

        // 第 4 个请求超过窗口上限，被 429 + 业务码 20003 拒绝。
        let (status, _, body) = send(
            app,
            Method::GET,
            "/limited",
            axum::http::HeaderMap::new(),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], 20003);
        assert_eq!(body["data"], serde_json::Value::Null);
    }

    #[tokio::test]
    async fn rate_limit_state_is_shared_across_service_clones() {
        let app = custom_demo();

        let (status, _, _) = send(
            app.clone(),
            Method::GET,
            "/limited",
            axum::http::HeaderMap::new(),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        // 换一个克隆实例再请求 3 次：前 2 次放行（累计 3 次），第 3 次被拒。
        for _ in 0..2 {
            let (status, _, _) = send(
                app.clone(),
                Method::GET,
                "/limited",
                axum::http::HeaderMap::new(),
                "",
            )
            .await;
            assert_eq!(status, StatusCode::OK);
        }
        let (status, _, _) = send(
            app,
            Method::GET,
            "/limited",
            axum::http::HeaderMap::new(),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    }
}
