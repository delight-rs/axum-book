//! Ch 8 异步运行时与并发模型示例。
//!
//! 本模块把 tokio 运行时、阻塞任务分流、背压与超时、优雅停机、
//! 连接池语义和常见并发坑集中在一个可运行的服务里。
//! 每一条行为都有对应测试，书稿中的结论以这些测试的通过为准。
//!
//! 文中 `// ANCHOR:` / `// ANCHOR_END:` 注释是 mdBook 的引用锚点，
//! 书稿通过 `{{#include ...}}` 直接引用本文件，保证书与代码不漂移。

pub mod blocking;
pub mod error;
pub mod limits;
pub mod pitfalls;
pub mod pool;
pub mod runtime;
pub mod shutdown;

use std::{
    sync::{Arc, atomic::AtomicUsize},
    time::Duration,
};

use axum::{Json, Router, http::StatusCode, routing::get};
use rayon::ThreadPool;
use serde::Serialize;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tower::limit::ConcurrencyLimitLayer;
use tower_http::timeout::TimeoutLayer;

use crate::{
    error::ApiResponse,
    limits::RequestGate,
    pitfalls::Counters,
    pool::{ConnectionGate, PoolSettings},
};

// ANCHOR: app_state
/// 全部请求共享的应用状态。
///
/// 所有字段的克隆都只增加引用计数或复制轻量句柄，因此可以按请求克隆。
#[derive(Clone)]
pub struct AppState {
    /// 停机广播：所有后台任务共享同一个根 token。
    pub shutdown: CancellationToken,
    /// 托管后台任务；停机时 `close + wait` 排空。
    pub tasks: TaskTracker,
    /// CPU 密集任务专用 rayon 池，线程数默认等于逻辑 CPU 数。
    pub cpu_pool: Arc<ThreadPool>,
    /// 模拟的连接池：信号量 + 使用计数 + 关闭标记。
    pub pool: ConnectionGate,
    /// 单许可信号量，演示快速失败的限流。
    pub gate: RequestGate,
    /// 超时路由专用的单许可信号量，用来验证取消后许可归还。
    pub timeout_gate: RequestGate,
    /// 锁演示数据。
    pub counters: Counters,
    /// 演示用原子计数。
    pub metrics: Arc<DemoMetrics>,
    /// `/demo/limited` 路由的并发上限。
    pub limit_concurrency: usize,
}

/// 并发演示的可观测计数。
#[derive(Debug, Default)]
pub struct DemoMetrics {
    pub limited_in_flight: AtomicUsize,
    pub limited_max: AtomicUsize,
    pub semaphore_completed: AtomicUsize,
    pub timeout_completed: AtomicUsize,
}

#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[error("invalid pool settings: {0}")]
    Pool(String),
    #[error("failed to build rayon pool: {0}")]
    Rayon(#[from] rayon::ThreadPoolBuildError),
}

impl AppState {
    /// 按启动顺序创建状态：校验池参数 → 建 rayon 池 → 建信号量。
    pub fn new(pool_settings: PoolSettings) -> Result<Self, StateError> {
        pool_settings.validate().map_err(StateError::Pool)?;

        let cpu_threads = std::thread::available_parallelism()
            .map(|value| value.get())
            .unwrap_or(1);
        // ANCHOR: rayon_pool
        let cpu_pool = rayon::ThreadPoolBuilder::new()
            .num_threads(cpu_threads)
            .thread_name(|index| format!("ch08-rayon-{index}"))
            .build()?;
        // ANCHOR_END: rayon_pool

        Ok(Self {
            shutdown: CancellationToken::new(),
            tasks: TaskTracker::new(),
            cpu_pool: Arc::new(cpu_pool),
            pool: ConnectionGate::new(pool_settings),
            gate: RequestGate::new(1, Duration::from_millis(50)),
            timeout_gate: RequestGate::new(1, Duration::from_millis(200)),
            counters: Counters::default(),
            metrics: Arc::new(DemoMetrics::default()),
            limit_concurrency: 2,
        })
    }

    #[cfg(test)]
    pub(crate) fn for_tests() -> Self {
        Self::new(PoolSettings::default()).expect("test app state")
    }
}
// ANCHOR_END: app_state

// ANCHOR: app
/// 组装演示路由表。
///
/// 注意 `ConcurrencyLimitLayer` 挂在独立的 `limited` 路由上，
/// 只作用于 `/demo/limited`，不影响其他端点。
pub fn app(state: AppState) -> Router {
    // ANCHOR: limited_route
    let limited = Router::new()
        .route("/demo/limited", get(limits::limited_demo))
        .route_layer(ConcurrencyLimitLayer::new(state.limit_concurrency));
    // ANCHOR_END: limited_route

    Router::new()
        .route("/healthz", get(healthz))
        .route("/debug/runtime", get(runtime::runtime_info))
        .route("/debug/pool", get(pool::pool_info))
        .route("/debug/limited", get(limits::limited_stats))
        .route("/demo/blocking", get(blocking::compute))
        .route("/demo/semaphore", get(limits::semaphore_demo))
        .route(
            "/demo/timeout",
            // ANCHOR: timeout_route
            get(limits::timeout_demo).layer(TimeoutLayer::with_status_code(
                StatusCode::REQUEST_TIMEOUT,
                Duration::from_millis(100),
            )),
            // ANCHOR_END: timeout_route
        )
        .route("/demo/long-task", get(shutdown::long_task))
        .route("/demo/slow", get(shutdown::slow))
        .route("/demo/pool", get(pool::lease_demo))
        .route("/demo/lock", get(pitfalls::lock_demo))
        .route("/demo/select", get(pitfalls::select_demo))
        .merge(limited)
        .with_state(state)
}
// ANCHOR_END: app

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
    use std::sync::atomic::Ordering;

    use axum::http::{Method, StatusCode};

    use super::{
        AppState, PoolSettings, Router, app,
        test_util::{parse_json, send},
    };

    #[tokio::test]
    async fn healthz_returns_envelope() {
        let state = AppState::for_tests();
        let (status, body) = send(app(state), Method::GET, "/healthz", "").await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(parse_json(&body)["code"], 0);
        assert_eq!(parse_json(&body)["data"]["status"], "ok");
    }

    #[test]
    fn invalid_pool_settings_are_rejected_at_startup() {
        let error = match AppState::new(PoolSettings {
            max_connections: 0,
            ..PoolSettings::default()
        }) {
            Ok(_) => panic!("zero max_connections must fail"),
            Err(error) => error,
        };

        assert!(error.to_string().contains("max_connections"));
    }

    #[tokio::test]
    async fn app_starts_with_fresh_metrics() {
        let state = AppState::for_tests();
        let _app: Router = app(state.clone());

        assert_eq!(state.metrics.limited_in_flight.load(Ordering::SeqCst), 0);
        assert_eq!(state.metrics.limited_max.load(Ordering::SeqCst), 0);
        assert_eq!(state.pool.in_use(), 0);
        assert_eq!(state.pool.available(), 10);
    }
}
