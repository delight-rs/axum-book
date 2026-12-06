//! 本地通知器：把激活/重置链接写到日志。
//!
//! 生产环境应替换为 SMTP、队列或第三方邮件服务；当前实现只服务于
//! 本地演示与测试，token 会出现在日志中。

use application::auth::{ActivationNotice, Notifier, NotifyError, PasswordResetNotice};
use async_trait::async_trait;
use shared::to_rfc3339;

#[derive(Clone, Default)]
pub struct LogNotifier;

#[async_trait]
impl Notifier for LogNotifier {
    async fn send_activation(&self, notice: ActivationNotice) -> Result<(), NotifyError> {
        tracing::info!(
            tenant_id = %notice.tenant_id,
            user_id = %notice.user_id,
            email = %notice.email,
            expires_at = %to_rfc3339(notice.expires_at),
            token = %notice.token,
            "email verification token"
        );
        Ok(())
    }

    async fn send_password_reset(&self, notice: PasswordResetNotice) -> Result<(), NotifyError> {
        tracing::info!(
            tenant_id = %notice.tenant_id,
            user_id = %notice.user_id,
            email = %notice.email,
            expires_at = %to_rfc3339(notice.expires_at),
            token = %notice.token,
            "password reset token"
        );
        Ok(())
    }
}
