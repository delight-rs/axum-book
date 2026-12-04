//! Ch 8 示例服务入口：手动构建多线程 runtime，并接入优雅停机。
//!
//! 与 `#[tokio::main]` 相比，手动构建可以在启动日志里明确看到
//! worker 数与 blocking 池上限，也方便把参数接到 Ch 7 的配置系统。

use std::{error::Error, net::SocketAddr};

use ch08_concurrency::{
    AppState, app,
    pool::PoolSettings,
    shutdown::{drain, shutdown_signal},
};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

// ANCHOR: runtime_builder
fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("ch08_concurrency=info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let available = std::thread::available_parallelism()
        .map(|value| value.get())
        .unwrap_or(1);
    let worker_threads = env_usize("WORKER_THREADS", available).max(1);
    let max_blocking_threads = env_usize("MAX_BLOCKING_THREADS", 64).max(1);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads)
        .max_blocking_threads(max_blocking_threads)
        .thread_name("ch08-worker")
        .enable_all()
        .build()?;

    runtime.block_on(run(worker_threads, max_blocking_threads))
}
// ANCHOR_END: runtime_builder

// ANCHOR: serve_graceful
async fn run(
    worker_threads: usize,
    max_blocking_threads: usize,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let pool_settings = PoolSettings {
        max_connections: env_u32("DB_MAX_CONNECTIONS", 10),
        min_connections: env_u32("DB_MIN_CONNECTIONS", 2),
        acquire_timeout_ms: env_u64("DB_ACQUIRE_TIMEOUT_MS", 500),
        idle_timeout_secs: env_u64("DB_IDLE_TIMEOUT_SECS", 600),
        max_lifetime_secs: env_u64("DB_MAX_LIFETIME_SECS", 1_800),
        test_before_acquire: true,
    };

    let state = AppState::new(pool_settings)?;
    let app = app(state.clone());

    let bind_addr: SocketAddr = env_string("BIND_ADDR", "127.0.0.1:3000").parse()?;
    let listener = TcpListener::bind(bind_addr).await?;

    tracing::info!(
        %bind_addr,
        worker_threads,
        max_blocking_threads,
        max_connections = state.pool.settings().max_connections,
        "listening"
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal(state.clone()))
        .await?;

    tracing::info!("server stopped accepting connections; draining");
    drain(&state).await;
    tracing::info!("shutdown complete");
    Ok(())
}
// ANCHOR_END: serve_graceful

// ANCHOR: env_helpers
fn env_usize(key: &str, default: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn env_u32(key: &str, default: u32) -> u32 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn env_string(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_owned())
}
// ANCHOR_END: env_helpers
