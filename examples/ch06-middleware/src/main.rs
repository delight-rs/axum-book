use ch06_middleware::app;
use tokio::net::TcpListener;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                // TraceLayer 的日志来自 tower_http 的 target，需要一并打开。
                tracing_subscriber::EnvFilter::new("ch06_middleware=debug,tower_http=info")
            }),
        )
        .init();

    let addr = "127.0.0.1:3000";
    let listener = TcpListener::bind(addr).await.unwrap();

    tracing::info!("Listening on http://{addr}");

    axum::serve(listener, app()).await.unwrap();
}
