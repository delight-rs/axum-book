//! Ch 10 示例入口：SQLite 用户库 + JWT/刷新令牌认证服务。
//!
//! 默认数据库 `sqlite://ch10.db`。可选环境变量：
//! - `JWT_CURRENT_KID` / `JWT_CURRENT_SECRET`：当前签名密钥；
//! - `JWT_PREVIOUS_KID` / `JWT_PREVIOUS_SECRET`：轮换期间的旧密钥；
//! - `SEED_ADMIN_TENANT_ID` / `SEED_ADMIN_EMAIL` / `SEED_ADMIN_PASSWORD`：
//!   启动时创建一个管理员，便于本地演示管理路由。

use std::{error::Error, net::SocketAddr, time::Duration};

use ch10_auth::{
    AppState, app,
    jwt::JwtKeys,
    limiter::LoginLimiter,
    model::Role,
    password::PasswordService,
    repository::{AuthRepository, DbSettings, connect_pool, run_migrations},
    service::AuthService,
};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("ch10_auth=info,tower_http=info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let database_url = std::env::var("DATABASE_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
        .unwrap_or_else(|| "sqlite://ch10.db".to_owned());
    let pool = connect_pool(&database_url, &DbSettings::default()).await?;
    run_migrations(&pool).await?;
    let repo = AuthRepository::new(pool.clone());
    let passwords = PasswordService::new()?;

    seed_admin(&repo, &passwords).await?;

    if std::env::var("JWT_CURRENT_SECRET").is_err() {
        tracing::warn!("JWT_CURRENT_SECRET is not set; using the development secret");
    }
    let jwt = JwtKeys::from_env();
    let limiter = LoginLimiter::new(
        env_u32("LOGIN_MAX_ATTEMPTS", 5),
        Duration::from_secs(env_u64("LOGIN_WINDOW_SECS", 300)),
        Duration::from_secs(env_u64("LOGIN_LOCKOUT_SECS", 300)),
    );
    let refresh_ttl = Duration::from_secs(env_u64("REFRESH_TTL_SECS", 30 * 24 * 60 * 60));
    let service = AuthService::new(repo, passwords, jwt, limiter, refresh_ttl);
    let state = AppState::new(service);

    let app = app(state);
    let bind_addr: SocketAddr = std::env::var("BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:3000".to_owned())
        .parse()?;
    let listener = TcpListener::bind(bind_addr).await?;
    tracing::info!(%bind_addr, database_url = %database_url, "listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    pool.close().await;
    tracing::info!("sqlite pool closed");
    Ok(())
}

/// 可选的管理员种子：只在三个环境变量都提供时执行。
async fn seed_admin(
    repo: &AuthRepository,
    passwords: &PasswordService,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let (Ok(tenant), Ok(email), Ok(password)) = (
        std::env::var("SEED_ADMIN_TENANT_ID"),
        std::env::var("SEED_ADMIN_EMAIL"),
        std::env::var("SEED_ADMIN_PASSWORD"),
    ) else {
        return Ok(());
    };
    let tenant = Uuid::parse_str(&tenant)?;
    let hash = passwords.hash(password).await?;
    match repo
        .create_user(tenant, &email.to_lowercase(), &hash, "Admin", Role::Admin)
        .await
    {
        Ok(user) => tracing::info!(user_id = %user.id, "seeded admin user"),
        Err(ch10_auth::repository::AuthRepoError::Conflict(_)) => {
            tracing::info!("admin seed skipped: user already exists")
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

async fn shutdown_signal() {
    if let Err(error) = tokio::signal::ctrl_c().await {
        tracing::error!(%error, "failed to install Ctrl+C handler");
    }
    tracing::info!("shutdown signal received");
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
