//! 领域层：实体、值对象与业务不变量。
//!
//! 这一层不依赖 axum、sqlx 或 tokio；所有时间由调用方传入，便于测试。

pub mod comment;
pub mod error;
pub mod project;
pub mod task;
pub mod tenant;
pub mod user;
pub mod value;

pub use comment::Comment;
pub use error::Error;
pub use project::{NewProject, Project, ProjectSnapshot};
pub use task::{NewTask, Task};
pub use tenant::Tenant;
pub use user::{NewUser, User, UserSnapshot};
pub use value::{
    CommentBody, DisplayName, Email, Priority, ProjectName, Role, TaskStatus, TaskTitle, TenantName,
};
