//! 6.1 tower `Service` / `Layer` 模型演示。
//!
//! `HelloService` 是一个不依赖任何框架、手写的 tower `Service`，
//! 它实现 `Service<Request<Body>>`（处理请求），再补一个
//! `Service<IncomingStream>` 实现（充当 make-service），
//! 就能直接交给 `axum::serve` 运行 —— 证明"axum 的一切都是 tower Service"，
//! `Router` 只是其中一个实现。

use std::{
    convert::Infallible,
    future::Ready,
    task::{Context, Poll},
};

use axum::{body::Body, http::Request, response::Response};
use tower::Service;

// ANCHOR: hello_service
/// 对任意请求都返回 `HelloService saw: <path>` 的手写服务。
#[derive(Clone)]
pub struct HelloService;

impl Service<Request<Body>> for HelloService {
    type Response = Response;
    type Error = Infallible;
    type Future = Ready<Result<Response, Infallible>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        // 本服务没有任何"准备好"的前置条件，永远可用。
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: Request<Body>) -> Ready<Result<Response, Infallible>> {
        let path = req.uri().path().to_owned();
        std::future::ready(Ok(Response::new(Body::from(format!(
            "HelloService saw: {path}"
        )))))
    }
}
// ANCHOR_END: hello_service

// ANCHOR: make_service
/// 让 `HelloService` 能被 `axum::serve` 接受：
/// 对每个进来的连接克隆一个新的服务实例。
/// 这正是 axum 内部对 `Router<()>` 的处理方式
/// （见 axum 源码 `src/routing/mod.rs` 的 `Service<IncomingStream> for Router<()>`）。
impl<L> Service<axum::serve::IncomingStream<'_, L>> for HelloService
where
    L: axum::serve::Listener,
{
    type Response = HelloService;
    type Error = Infallible;
    type Future = Ready<Result<HelloService, Infallible>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(
        &mut self,
        _stream: axum::serve::IncomingStream<'_, L>,
    ) -> Ready<Result<HelloService, Infallible>> {
        std::future::ready(Ok(self.clone()))
    }
}
// ANCHOR_END: make_service
