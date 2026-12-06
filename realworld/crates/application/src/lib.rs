//! 应用层：编排用例，定义仓库端口，不依赖具体数据库与 HTTP。
//!
//! 领域对象只负责业务不变量；事务、幂等、权限等跨实体流程放在这里。

pub mod auth;
pub mod error;
pub mod ports;
pub mod project_service;

pub use auth::AuthService;
pub use error::Error;
pub use ports::{ProjectRepository, RepositoryError};
pub use project_service::{CreateProject, ProjectService};
