//! HTTP 层：路由、DTO、错误映射与组合根。
//!
//! 这一层依赖 application 与 infra；反过来 application / domain 不依赖 HTTP。

pub mod context;
pub mod dto;
pub mod error;
pub mod handlers;

use std::sync::Arc;

use application::ProjectService;
use axum::{Router, routing::get};
use tower_http::trace::TraceLayer;

// ANCHOR: app_state
#[derive(Clone)]
pub struct AppState {
    pub projects: Arc<ProjectService>,
}
// ANCHOR_END: app_state

// ANCHOR: router
pub fn app(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(handlers::healthz))
        .route(
            "/api/v1/projects",
            get(handlers::list_projects).post(handlers::create_project),
        )
        .route(
            "/api/v1/projects/{id}",
            get(handlers::get_project).delete(handlers::delete_project),
        )
        .with_state(state)
        .layer(TraceLayer::new_for_http())
}
// ANCHOR_END: router
