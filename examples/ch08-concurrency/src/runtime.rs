//! 8.1 运行时信息：把 worker 线程数与当前任务数暴露成只读接口。
//!
//! 这些指标来自 `tokio::runtime::Handle::metrics()`，是不依赖外部
//! metrics 系统的稳定 API；生产环境应把它们接入 Ch 17 的指标体系。

use axum::Json;
use serde::Serialize;

use crate::error::ApiResponse;

// ANCHOR: runtime_info
/// `GET /debug/runtime` 的返回载荷。
#[derive(Debug, Serialize)]
pub struct RuntimeInfo {
    /// 当前 runtime 配置的 worker 线程数。
    pub worker_threads: usize,
    /// 当前仍然存活的 tokio 任务数（包含处理本请求的任务）。
    pub alive_tasks: usize,
    /// 操作系统报告的逻辑 CPU 数，rayon 池默认按它建线程。
    pub available_parallelism: usize,
    /// 处理本请求的线程名，用来确认代码确实运行在 worker 上。
    pub thread_name: String,
}

/// 读取当前运行时指标。`Handle::current()` 在 runtime 内部总是可用。
pub async fn runtime_info() -> Json<ApiResponse<RuntimeInfo>> {
    let metrics = tokio::runtime::Handle::current().metrics();
    let available_parallelism = std::thread::available_parallelism()
        .map(|value| value.get())
        .unwrap_or(1);

    Json(ApiResponse::ok(RuntimeInfo {
        worker_threads: metrics.num_workers(),
        alive_tasks: metrics.num_alive_tasks(),
        available_parallelism,
        thread_name: std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_owned(),
    }))
}
// ANCHOR_END: runtime_info

#[cfg(test)]
mod tests {
    use super::*;

    /// 8.1：`num_workers` 反映的是 runtime 的配置，而不是 CPU 数。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reports_configured_worker_count() {
        let response = runtime_info().await;
        assert_eq!(response.0.data.worker_threads, 2);
        assert!(response.0.data.available_parallelism >= 1);
        assert!(!response.0.data.thread_name.is_empty());
    }
}
