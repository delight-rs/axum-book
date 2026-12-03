use std::{collections::HashMap, error::Error};

use ch07_state_config::{
    app,
    config::{AppConfig, Profile},
    state::AppState,
};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    // 1. 配置最先加载：失败时不绑定端口，进程直接以非零码退出。
    let profile = Profile::from_env()?;
    let config = AppConfig::load(profile, std::env::vars().collect::<HashMap<_, _>>())?;

    // 2. 日志过滤器来自配置；RUST_LOG 存在时优先使用环境变量。
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(&config.log.filter));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .try_init()?;

    // 3. 先记录有效配置：即使后续连接池失败，日志里也能看到启动时使用的配置。
    // `Secret` 的 Debug 输出 `***`，整份配置可以安全落日志。
    tracing::debug!(config = ?config, "effective configuration");

    // 4. 连接池与状态：真实项目在这里连接数据库（Ch 9）。
    let state = AppState::new(config).await?;
    let bind_addr = state.config.bind_addr();

    tracing::info!(
        profile = %state.config.profile,
        bind = %bind_addr,
        db = %state.pool.url(),
        max_connections = state.pool.max_connections(),
        "configuration loaded"
    );

    // 5. 路由与中间件。
    let app = app(state);

    // 6. 监听：绑定失败同样以非零码退出。
    let listener = TcpListener::bind(&bind_addr).await?;
    tracing::info!("listening on http://{bind_addr}");

    axum::serve(listener, app).await?;
    Ok(())
}
