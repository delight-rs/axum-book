//! 8.3 背压与超时：并发限制、信号量与超时取消。
//!
//! 三条路线分别解决不同问题：
//! - `ConcurrencyLimitLayer`：限制同时在处理的请求数，超出的请求排队等待。
//! - `RequestGate`（`Semaphore` + 超时）：等不到许可就快速失败，返回 429。
//! - `TimeoutLayer`：给整个路由设预算，超时后丢弃 handler future。

use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use axum::{
    Json,
    extract::{Query, State},
};
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::{
    AppState, DemoMetrics,
    error::{ApiResponse, AppError},
};

// ANCHOR: request_gate
/// 带等待上限的信号量。等不到许可时返回 429，而不是无限排队。
#[derive(Clone)]
pub struct RequestGate {
    semaphore: Arc<Semaphore>,
    acquire_timeout: Duration,
}

impl RequestGate {
    pub fn new(permits: usize, acquire_timeout: Duration) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(permits)),
            acquire_timeout,
        }
    }

    /// 在 `acquire_timeout` 内获取一个许可；超时返回 `TooManyRequests`。
    ///
    /// 返回的 `OwnedSemaphorePermit` 在 drop 时释放许可，因此 handler
    /// 被取消（客户端断开、上层 timeout）时也不会泄漏。
    pub async fn acquire(&self) -> Result<OwnedSemaphorePermit, AppError> {
        let acquire = Arc::clone(&self.semaphore).acquire_owned();

        match tokio::time::timeout(self.acquire_timeout, acquire).await {
            Ok(Ok(permit)) => Ok(permit),
            Ok(Err(error)) => Err(AppError::Overloaded(format!(
                "request gate closed: {error}"
            ))),
            Err(_) => Err(AppError::TooManyRequests(format!(
                "no permit available within {} ms",
                self.acquire_timeout.as_millis()
            ))),
        }
    }

    pub fn available(&self) -> usize {
        self.semaphore.available_permits()
    }
}
// ANCHOR_END: request_gate

#[derive(Debug, Deserialize)]
pub struct HoldQuery {
    /// 持有许可 / 模拟处理的时间，默认 100ms，上限 2s。
    pub hold_ms: Option<u64>,
}

fn hold_duration(query: &HoldQuery) -> Duration {
    Duration::from_millis(query.hold_ms.unwrap_or(100).min(2_000))
}

// ANCHOR: limited_demo
/// 统计路由上实际的最大并发数。`Drop` 保证取消时也会减一。
struct InFlightGuard {
    metrics: Arc<DemoMetrics>,
}

impl InFlightGuard {
    fn enter(metrics: Arc<DemoMetrics>) -> Self {
        let current = metrics.limited_in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        metrics.limited_max.fetch_max(current, Ordering::SeqCst);
        Self { metrics }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.metrics
            .limited_in_flight
            .fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Debug, Serialize)]
pub struct LimitedData {
    pub hold_ms: u64,
    pub max_observed: usize,
}

/// `GET /demo/limited?hold_ms=300`，路由上挂了 `ConcurrencyLimitLayer::new(2)`。
pub async fn limited_demo(
    State(state): State<AppState>,
    Query(query): Query<HoldQuery>,
) -> Json<ApiResponse<LimitedData>> {
    let hold = hold_duration(&query);
    let _guard = InFlightGuard::enter(Arc::clone(&state.metrics));

    tokio::time::sleep(hold).await;

    Json(ApiResponse::ok(LimitedData {
        hold_ms: hold.as_millis() as u64,
        max_observed: state.metrics.limited_max.load(Ordering::SeqCst),
    }))
}
// ANCHOR_END: limited_demo

#[derive(Debug, Serialize)]
pub struct LimitedStats {
    pub in_flight: usize,
    pub max_observed: usize,
}

pub async fn limited_stats(State(state): State<AppState>) -> Json<ApiResponse<LimitedStats>> {
    Json(ApiResponse::ok(LimitedStats {
        in_flight: state.metrics.limited_in_flight.load(Ordering::SeqCst),
        max_observed: state.metrics.limited_max.load(Ordering::SeqCst),
    }))
}

// ANCHOR: semaphore_demo
#[derive(Debug, Serialize)]
pub struct SemaphoreData {
    pub hold_ms: u64,
}

/// `GET /demo/semaphore?hold_ms=500`
///
/// 只有一个许可；第二个并发请求在 50ms 内拿不到许可就返回 429。
pub async fn semaphore_demo(
    State(state): State<AppState>,
    Query(query): Query<HoldQuery>,
) -> Result<Json<ApiResponse<SemaphoreData>>, AppError> {
    let hold = hold_duration(&query);
    let _permit = state.gate.acquire().await?;

    tokio::time::sleep(hold).await;
    state
        .metrics
        .semaphore_completed
        .fetch_add(1, Ordering::SeqCst);

    Ok(Json(ApiResponse::ok(SemaphoreData {
        hold_ms: hold.as_millis() as u64,
    })))
}
// ANCHOR_END: semaphore_demo

#[derive(Debug, Deserialize)]
pub struct TimeoutQuery {
    /// handler 内部的睡眠时间，默认 300ms。路由预算为 100ms。
    pub sleep_ms: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct TimeoutData {
    pub sleep_ms: u64,
}

// ANCHOR: timeout_demo
/// `GET /demo/timeout?sleep_ms=500`，路由上挂了 100ms 的 `TimeoutLayer`。
///
/// 超时后 handler future 被丢弃，`_permit` 随 drop 释放。
pub async fn timeout_demo(
    State(state): State<AppState>,
    Query(query): Query<TimeoutQuery>,
) -> Result<Json<ApiResponse<TimeoutData>>, AppError> {
    let sleep_ms = query.sleep_ms.unwrap_or(300).min(2_000);
    let _permit = state.timeout_gate.acquire().await?;

    tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
    state
        .metrics
        .timeout_completed
        .fetch_add(1, Ordering::SeqCst);

    Ok(Json(ApiResponse::ok(TimeoutData { sleep_ms })))
}
// ANCHOR_END: timeout_demo

#[cfg(test)]
mod tests {
    use axum::http::{Method, StatusCode};
    use serde_json::json;

    use super::*;
    use crate::test_util::{parse_json, send};

    /// 8.3：信号量被占满时，请求在等待上限后返回 429；释放后恢复。
    #[tokio::test]
    async fn semaphore_rejects_when_busy() {
        let state = AppState::for_tests();
        let app = crate::app(state.clone());
        let permit = state.gate.acquire().await.expect("first permit");

        let (status, body) = send(app.clone(), Method::GET, "/demo/semaphore?hold_ms=10", "").await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(parse_json(&body)["code"], 20002);

        drop(permit);

        let (status, _) = send(app, Method::GET, "/demo/semaphore?hold_ms=0", "").await;
        assert_eq!(status, StatusCode::OK);
    }

    /// 8.3：`TimeoutLayer` 取消 handler 后，信号量许可被释放，且业务计数不增加。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn timeout_cancels_handler_and_releases_permit() {
        let state = AppState::for_tests();
        let app = crate::app(state.clone());

        let (status, _) = send(app.clone(), Method::GET, "/demo/timeout?sleep_ms=500", "").await;
        assert_eq!(status, StatusCode::REQUEST_TIMEOUT);

        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(state.timeout_gate.available(), 1);
        assert_eq!(
            state.metrics.timeout_completed.load(Ordering::SeqCst),
            0,
            "cancelled handler must not reach the completion counter"
        );

        let (status, _) = send(app, Method::GET, "/demo/timeout?sleep_ms=0", "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(state.metrics.timeout_completed.load(Ordering::SeqCst), 1);
    }

    /// 8.3：`ConcurrencyLimitLayer::new(2)` 把实际并发限制在 2。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrency_limit_bounds_in_flight_requests() {
        let state = AppState::for_tests();
        let app = crate::app(state.clone());

        let mut handles = Vec::new();
        for _ in 0..4 {
            let app = app.clone();
            handles.push(tokio::spawn(async move {
                send(app, Method::GET, "/demo/limited?hold_ms=80", "").await
            }));
        }

        for handle in handles {
            let (status, _) = handle.await.expect("request task");
            assert_eq!(status, StatusCode::OK);
        }

        assert!(
            state.metrics.limited_max.load(Ordering::SeqCst) <= 2,
            "the concurrency layer must keep at most two handlers in flight"
        );
        assert_eq!(state.metrics.limited_in_flight.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn limited_stats_report_zero_when_idle() {
        let state = AppState::for_tests();
        let app = crate::app(state);

        let (status, body) = send(app, Method::GET, "/debug/limited", "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            parse_json(&body),
            json!({
                "code": 0,
                "message": "ok",
                "data": { "in_flight": 0, "max_observed": 0 }
            })
        );
    }
}
