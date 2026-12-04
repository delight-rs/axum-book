//! Ch 9 示例入口：连接 SQLite、运行迁移并启动 API。
//!
//! 默认数据库是当前目录下的 `ch09.db`；可以用 `DATABASE_URL` 覆盖，
//! 例如 `sqlite://data/axum_book.db`。

use std::{error::Error, net::SocketAddr, sync::Arc};

use ch09_db::{
    AppState, app,
    sqlite::{DbSettings, SqliteTaskRepository, connect_pool, run_migrations},
};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("ch09_db=info,tower_http=info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let database_url = std::env::var("DATABASE_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
        .unwrap_or_else(|| "sqlite://ch09.db".to_owned());
    let settings = DbSettings::from_env();

    let pool = connect_pool(&database_url, &settings).await?;
    run_migrations(&pool).await?;
    let repo = Arc::new(SqliteTaskRepository::new(pool.clone()));
    let state = AppState::new(repo, Some(pool.clone()));

    let backend = state.backend();
    let app = app(state);
    let bind_addr: SocketAddr = std::env::var("BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:3000".to_owned())
        .parse()?;
    let listener = TcpListener::bind(bind_addr).await?;

    tracing::info!(
        %bind_addr,
        backend,
        database_url = %database_url,
        max_connections = settings.max_connections,
        busy_timeout_ms = settings.busy_timeout.as_millis(),
        "listening"
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    pool.close().await;
    tracing::info!("sqlite pool closed");
    tracing::info!("shutdown complete");
    Ok(())
}

async fn shutdown_signal() {
    if let Err(error) = tokio::signal::ctrl_c().await {
        tracing::error!(%error, "failed to install Ctrl+C handler");
    }
    tracing::info!("shutdown signal received");
}
