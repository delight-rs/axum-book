//! Ch 9 示例入口：有 DATABASE_URL 时连接 PostgreSQL，否则回退到内存仓库。
//!
//! 生产部署应始终提供 DATABASE_URL；内存模式只是为了在没有数据库的
//! 开发机/CI 中仍能启动 API、执行 curl 演示与单元测试。

use std::{error::Error, net::SocketAddr, sync::Arc};

use ch09_db::{
    AppState, app,
    postgres::{DbSettings, PgTaskRepository, connect_pool, run_migrations},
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
        .filter(|url| !url.trim().is_empty());
    let settings = DbSettings::from_env();

    let (state, pool) = if let Some(url) = database_url {
        let pool = connect_pool(&url, &settings).await?;
        run_migrations(&pool).await?;
        let repo = Arc::new(PgTaskRepository::new(pool.clone()));
        (AppState::new(repo, Some(pool.clone())), Some(pool))
    } else {
        tracing::warn!(
            "DATABASE_URL is not set; using the in-memory repository. \
             Set DATABASE_URL to run against PostgreSQL."
        );
        (AppState::memory(), None)
    };

    let backend = state.backend();
    let app = app(state);
    let bind_addr: SocketAddr = std::env::var("BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:3000".to_owned())
        .parse()?;
    let listener = TcpListener::bind(bind_addr).await?;

    tracing::info!(%bind_addr, backend, "listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    if let Some(pool) = pool {
        pool.close().await;
        tracing::info!("database pool closed");
    }
    tracing::info!("shutdown complete");
    Ok(())
}

async fn shutdown_signal() {
    if let Err(error) = tokio::signal::ctrl_c().await {
        tracing::error!(%error, "failed to install Ctrl+C handler");
    }
    tracing::info!("shutdown signal received");
}
