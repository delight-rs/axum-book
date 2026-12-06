//! 用户认证与授权用例。

pub mod model;
pub mod ports;
pub mod service;

pub use model::{
    AccessClaims, AccountTokenKind, AuditEntry, AuthSession, AuthUser, LoginInput, RegisterInput,
    StoredUser, UserProfile,
};
pub use ports::{
    ActivationNotice, AuthConfig, AuthRepoError, AuthRepository, HashError, Notifier, NotifyError,
    PasswordHasher, PasswordResetNotice, TokenError, TokenService,
};
pub use service::AuthService;
