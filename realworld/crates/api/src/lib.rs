//! HTTP 层：路由、DTO、错误映射与组合根。
//!
//! 这一层依赖 application 与 infra；反过来 application / domain 不依赖 HTTP。

pub mod auth;
pub mod auth_handlers;
pub mod context;
pub mod dto;
pub mod error;
pub mod handlers;

use std::sync::Arc;

use application::{AuthService, ProjectService};
use axum::{
    Router, middleware,
    routing::{delete, get, post},
};
use tower_http::trace::TraceLayer;

use crate::auth::{PermissionState, require_permission};

#[derive(Clone)]
pub struct AppState {
    pub auth: Arc<AuthService>,
    pub projects: Arc<ProjectService>,
}

pub fn app(state: AppState) -> Router {
    let project_read = Router::new()
        .route("/api/v1/projects", get(handlers::list_projects))
        .route("/api/v1/projects/{id}", get(handlers::get_project))
        .route_layer(middleware::from_fn_with_state(
            PermissionState::new(state.auth.clone(), "project:read"),
            require_permission,
        ));

    let project_write = Router::new()
        .route("/api/v1/projects", post(handlers::create_project))
        .route_layer(middleware::from_fn_with_state(
            PermissionState::new(state.auth.clone(), "project:write"),
            require_permission,
        ));

    let project_delete = Router::new()
        .route("/api/v1/projects/{id}", delete(handlers::delete_project))
        .route_layer(middleware::from_fn_with_state(
            PermissionState::new(state.auth.clone(), "project:delete"),
            require_permission,
        ));

    let users = Router::new()
        .route("/api/v1/users", get(auth_handlers::list_users))
        .route_layer(middleware::from_fn_with_state(
            PermissionState::new(state.auth.clone(), "user:read"),
            require_permission,
        ));

    Router::new()
        .route("/healthz", get(handlers::healthz))
        .route("/api/v1/auth/register", post(auth_handlers::register))
        .route("/api/v1/auth/activate", post(auth_handlers::activate))
        .route("/api/v1/auth/login", post(auth_handlers::login))
        .route("/api/v1/auth/refresh", post(auth_handlers::refresh))
        .route("/api/v1/auth/logout", post(auth_handlers::logout))
        .route(
            "/api/v1/auth/password-reset/request",
            post(auth_handlers::request_password_reset),
        )
        .route(
            "/api/v1/auth/password-reset/confirm",
            post(auth_handlers::reset_password),
        )
        .route("/api/v1/me", get(auth_handlers::me))
        .merge(project_read)
        .merge(project_write)
        .merge(project_delete)
        .merge(users)
        .with_state(state)
        .layer(TraceLayer::new_for_http())
}
