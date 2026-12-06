//! 组合根：读取配置、建立数据库连接、装配仓库与用例、启动 HTTP 服务。
//!
//! 只有这一层同时知道 `infra` 与 `application` 的具体类型。

use std::{error::Error, net::SocketAddr, sync::Arc};

use api::{AppState, app};
use application::{
    AuthService, ProjectRepository, ProjectService,
    auth::{AuthConfig, AuthRepository, Notifier, PasswordHasher, TokenService},
};
use infra::{
    Argon2PasswordHasher, DbSettings, JwtTokenService, LogNotifier, SqliteAuthRepository,
    SqliteProjectRepository, connect_pool, run_migrations, seed_demo,
};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new("realworld_api=info,api=info,infra=info,tower_http=info")
    });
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

    let passwords: Arc<dyn PasswordHasher> = Arc::new(Argon2PasswordHasher::new()?);
    if std::env::var("SEED_DEMO").ok().as_deref() == Some("1") {
        let hash = passwords.hash("demo password 123".to_owned()).await?;
        seed_demo(&pool, &hash).await?;
        tracing::info!("seeded demo admin demo@example.com / demo password 123");
    }

    let auth_repo: Arc<dyn AuthRepository> = Arc::new(SqliteAuthRepository::new(pool.clone()));
    let notifier: Arc<dyn Notifier> = Arc::new(LogNotifier);
    let tokens: Arc<dyn TokenService> = Arc::new(JwtTokenService::new(
        std::env::var("JWT_CURRENT_KID").unwrap_or_else(|_| "k1".to_owned()),
        std::env::var("JWT_CURRENT_SECRET")
            .unwrap_or_else(|_| "dev-only-secret-change-me-32-bytes!".to_owned()),
        std::env::var("JWT_ISSUER").unwrap_or_else(|_| "axum-book".to_owned()),
        std::env::var("JWT_AUDIENCE").unwrap_or_else(|_| "axum-book-api".to_owned()),
        env_u64("JWT_ACCESS_TTL_SECS", 900),
    ));
    if std::env::var("JWT_CURRENT_SECRET").is_err() {
        tracing::warn!("JWT_CURRENT_SECRET is not set; using the development secret");
    }
    let auth = Arc::new(AuthService::new(
        auth_repo,
        passwords,
        tokens,
        notifier,
        AuthConfig::default(),
    ));

    let repository: Arc<dyn ProjectRepository> =
        Arc::new(SqliteProjectRepository::new(pool.clone()));
    let projects = Arc::new(ProjectService::new(repository));

    let state = AppState { auth, projects };

    let listener = TcpListener::bind(bind_addr).await?;
    tracing::info!(%bind_addr, database_url = %database_url, "listening");

    axum::serve(listener, app(state))
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    pool.close().await;
    tracing::info!("sqlite pool closed");
    Ok(())
}

async fn shutdown_signal() {
    if let Err(error) = tokio::signal::ctrl_c().await {
        tracing::error!(%error, "failed to install Ctrl+C handler");
    }
    tracing::info!("shutdown signal received");
}

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}
