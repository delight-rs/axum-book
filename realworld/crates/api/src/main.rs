//! 组合根：读取配置、建立数据库连接、装配仓库与用例、启动 HTTP 服务。
//!
//! 只有这一层同时知道 `infra` 与 `application` 的具体类型。

use std::{error::Error, net::SocketAddr, sync::Arc};

use api::{AppState, app};
use application::{ProjectRepository, ProjectService};
use infra::{DbSettings, SqliteProjectRepository, connect_pool, run_migrations, seed_demo};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

// ANCHOR: composition_root
#[tokio::main]
async fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("realworld_api=info,api=info,tower_http=info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let database_url = std::env::var("DATABASE_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
        .unwrap_or_else(|| "sqlite://realworld.db".to_owned());
    let bind_addr: SocketAddr = std::env::var("BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:3000".to_owned())
        .parse()?;

    let pool = connect_pool(&database_url, &DbSettings::default()).await?;
    run_migrations(&pool).await?;
    if std::env::var("SEED_DEMO").ok().as_deref() == Some("1") {
        seed_demo(&pool).await?;
        tracing::info!("seeded demo tenant and user");
    }

    let repository: Arc<dyn ProjectRepository> =
        Arc::new(SqliteProjectRepository::new(pool.clone()));
    let projects = Arc::new(ProjectService::new(repository));
    let state = AppState { projects };

    let listener = TcpListener::bind(bind_addr).await?;
    tracing::info!(%bind_addr, database_url = %database_url, "listening");

    axum::serve(listener, app(state))
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    pool.close().await;
    tracing::info!("sqlite pool closed");
    Ok(())
}
// ANCHOR_END: composition_root

async fn shutdown_signal() {
    if let Err(error) = tokio::signal::ctrl_c().await {
        tracing::error!(%error, "failed to install Ctrl+C handler");
    }
    tracing::info!("shutdown signal received");
}
