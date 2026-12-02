//! 6.1 的 curl 演示：用 `axum::serve` 直接服务手写的 tower `Service`。
//!
//! 运行：`cargo run --bin bare-service`，然后 `curl http://127.0.0.1:3001/任意路径`。

use ch06_middleware::service_model::HelloService;

#[tokio::main]
async fn main() {
    let addr = "127.0.0.1:3001";
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    println!("Listening on http://{addr} (a bare tower Service, no Router)");
    axum::serve(listener, HelloService).await.unwrap();
}
