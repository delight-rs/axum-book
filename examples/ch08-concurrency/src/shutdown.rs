//! 8.4 优雅停机：`CancellationToken` 传导与 `TaskTracker` 排空。
//!
//! 停机顺序：
//! 1. 收到 SIGTERM / Ctrl+C，取消 `CancellationToken`；
//! 2. `axum::serve` 停止接受新连接，等待在途请求结束；
//! 3. 后台任务观察到取消信号，尽快返回；
//! 4. `TaskTracker::wait` 与连接池 `drain` 确认资源归零。

use std::time::Duration;

use axum::{
    Json,
    extract::{Query, State},
};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::{
    AppState,
    error::{ApiResponse, AppError},
};

#[derive(Debug, Deserialize)]
pub struct LongTaskQuery {
    /// 总步数，默认 10，上限 100。
    pub steps: Option<u32>,
    /// 每步耗时，默认 100ms，上限 1s。
    pub step_ms: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct LongTaskData {
    pub status: &'static str,
    pub completed_steps: u32,
    pub total_steps: u32,
}

// ANCHOR: long_task
/// `GET /demo/long-task?steps=20&step_ms=100`
///
/// 后台任务由 `TaskTracker` 托管；收到停机信号后，`select!` 的取消分支
/// 立即完成，handler 返回 `status = "cancelled"`，不必等满全部步数。
pub async fn long_task(
    State(state): State<AppState>,
    Query(query): Query<LongTaskQuery>,
) -> Result<Json<ApiResponse<LongTaskData>>, AppError> {
    let total_steps = query.steps.unwrap_or(10).clamp(1, 100);
    let step_ms = query.step_ms.unwrap_or(100).clamp(1, 1_000);
    let token = state.shutdown.clone();

    let handle = state
        .tasks
        .spawn(async move { run_steps(token, total_steps, step_ms).await });

    let outcome = handle
        .await
        .map_err(|error| AppError::Internal(format!("long task join failed: {error}")))?;

    match outcome {
        Ok(completed_steps) => Ok(Json(ApiResponse::ok(LongTaskData {
            status: "completed",
            completed_steps,
            total_steps,
        }))),
        Err(completed_steps) => Ok(Json(ApiResponse::ok(LongTaskData {
            status: "cancelled",
            completed_steps,
            total_steps,
        }))),
    }
}

/// 返回 `Ok(完成步数)` 或 `Err(取消时已完成步数)`。
async fn run_steps(token: CancellationToken, total_steps: u32, step_ms: u64) -> Result<u32, u32> {
    let mut completed = 0;

    for _ in 0..total_steps {
        tokio::select! {
            _ = token.cancelled() => return Err(completed),
            _ = tokio::time::sleep(Duration::from_millis(step_ms)) => completed += 1,
        }
    }

    Ok(completed)
}
// ANCHOR_END: long_task

#[derive(Debug, Deserialize)]
pub struct SlowQuery {
    /// 在途请求的处理时间，默认 300ms，上限 5s。
    pub ms: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct SlowData {
    pub slept_ms: u64,
    /// 请求结束时停机信号是否已经触发。
    pub shutting_down: bool,
}

/// `GET /demo/slow?ms=3000`
///
/// 这个 handler 不观察取消信号，用来演示：优雅停机不会中断在途请求，
/// `axum::serve` 会等它返回。
pub async fn slow(
    State(state): State<AppState>,
    Query(query): Query<SlowQuery>,
) -> Json<ApiResponse<SlowData>> {
    let slept_ms = query.ms.unwrap_or(300).min(5_000);
    tokio::time::sleep(Duration::from_millis(slept_ms)).await;

    Json(ApiResponse::ok(SlowData {
        slept_ms,
        shutting_down: state.shutdown.is_cancelled(),
    }))
}

// ANCHOR: shutdown_signal
/// 等待 Ctrl+C 或 SIGTERM，然后取消根 token。
///
/// 取消 token 只是广播信号；具体任务需要在 `select!` 或检查点里响应它。
pub async fn shutdown_signal(state: AppState) {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }

    tracing::info!("shutdown signal received");
    state.shutdown.cancel();
}
// ANCHOR_END: shutdown_signal

// ANCHOR: drain
/// 在 `axum::serve` 返回后调用：等待后台任务退出，再排空连接池。
pub async fn drain(state: &AppState) {
    state.tasks.close();
    state.tasks.wait().await;
    tracing::info!("background tasks drained");

    state.pool.close();
    state.pool.drain().await;
    tracing::info!("connection pool drained");
}
// ANCHOR_END: drain

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use axum::http::{Method, StatusCode};

    use super::*;
    use crate::test_util::{parse_json, send};

    /// 8.4：取消 token 后，托管任务提前返回，响应标记为 cancelled。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancellation_stops_tracked_task() {
        let state = AppState::for_tests();
        let app = crate::app(state.clone());

        let request = tokio::spawn(async move {
            send(app, Method::GET, "/demo/long-task?steps=50&step_ms=20", "").await
        });

        tokio::time::sleep(Duration::from_millis(80)).await;
        state.shutdown.cancel();

        let (status, body) = request.await.expect("request task");
        assert_eq!(status, StatusCode::OK);

        let json = parse_json(&body);
        assert_eq!(json["data"]["status"], "cancelled");
        assert!(
            json["data"]["completed_steps"].as_u64().expect("number") < 50,
            "cancelled task must stop before all steps complete"
        );

        state.tasks.close();
        state.tasks.wait().await;
    }

    /// 8.4：不观察 token 的在途请求会正常完成，响应里能看到停机已触发。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn in_flight_request_completes_after_cancel() {
        let state = AppState::for_tests();
        let app = crate::app(state.clone());

        let request =
            tokio::spawn(async move { send(app, Method::GET, "/demo/slow?ms=80", "").await });

        tokio::time::sleep(Duration::from_millis(10)).await;
        state.shutdown.cancel();

        let (status, body) = request.await.expect("request task");
        assert_eq!(status, StatusCode::OK);
        assert_eq!(parse_json(&body)["data"]["shutting_down"], true);
    }

    /// 8.4：`drain` 会等待已托管的背景任务完成。
    #[tokio::test]
    async fn drain_waits_for_tracked_tasks() {
        let state = AppState::for_tests();
        let finished = Arc::new(AtomicBool::new(false));

        state.tasks.spawn({
            let finished = Arc::clone(&finished);
            async move {
                tokio::time::sleep(Duration::from_millis(30)).await;
                finished.store(true, Ordering::SeqCst);
            }
        });

        drain(&state).await;
        assert!(finished.load(Ordering::SeqCst));
    }

    /// 8.4：`run_steps` 在 token 取消后返回已完成的步数。
    #[tokio::test]
    async fn run_steps_returns_completed_count_on_cancel() {
        let token = CancellationToken::new();
        let task = tokio::spawn(run_steps(token.clone(), 100, 10));

        tokio::time::sleep(Duration::from_millis(35)).await;
        token.cancel();

        let result = task.await.expect("task");
        let completed = result.expect_err("must be cancelled");
        assert!(completed < 100);
    }
}
