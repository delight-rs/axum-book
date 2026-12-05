//! 10.6 登录限流：按“租户 + 邮箱”统计失败次数，窗口内超限锁定。
//!
//! 这是单实例内存实现，适合示例与单机部署；多实例生产应使用 Redis
//! 或 `tower_governor`（Ch 18），并同时按 IP 与账号限流。

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crate::error::AppError;

#[derive(Debug, Clone)]
struct Attempt {
    failures: u32,
    window_started: Instant,
    locked_until: Option<Instant>,
}

// ANCHOR: login_limiter
/// 固定窗口失败计数器。
#[derive(Clone)]
pub struct LoginLimiter {
    inner: Arc<Mutex<HashMap<String, Attempt>>>,
    max_attempts: u32,
    window: Duration,
    lockout: Duration,
}

impl LoginLimiter {
    pub fn new(max_attempts: u32, window: Duration, lockout: Duration) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            max_attempts: max_attempts.max(1),
            window,
            lockout,
        }
    }

    /// 在尝试登录前调用。锁定中返回 429。
    pub fn check(&self, key: &str) -> Result<(), AppError> {
        let now = Instant::now();
        let mut inner = self.inner.lock().expect("login limiter mutex");

        inner.retain(|_, attempt| match attempt.locked_until {
            Some(until) => until > now,
            None => attempt.window_started + self.window > now,
        });

        if let Some(attempt) = inner.get(key)
            && let Some(until) = attempt.locked_until
            && until > now
        {
            let retry = until.duration_since(now).as_secs().max(1);
            return Err(AppError::TooManyRequests(format!(
                "too many login attempts; retry in {retry}s"
            )));
        }
        Ok(())
    }

    /// 登录失败后调用；达到阈值后锁定。
    pub fn record_failure(&self, key: &str) {
        let now = Instant::now();
        let mut inner = self.inner.lock().expect("login limiter mutex");
        let attempt = inner.entry(key.to_owned()).or_insert(Attempt {
            failures: 0,
            window_started: now,
            locked_until: None,
        });

        if attempt.window_started + self.window <= now {
            attempt.failures = 0;
            attempt.window_started = now;
            attempt.locked_until = None;
        }

        attempt.failures = attempt.failures.saturating_add(1);
        if attempt.failures >= self.max_attempts {
            attempt.locked_until = Some(now + self.lockout);
        }
    }

    /// 登录成功后清空该账号的失败记录。
    pub fn clear(&self, key: &str) {
        self.inner.lock().expect("login limiter mutex").remove(key);
    }
}
// ANCHOR_END: login_limiter

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lockout_after_max_failures_and_clear() {
        let limiter = LoginLimiter::new(2, Duration::from_secs(60), Duration::from_secs(60));
        let key = "tenant:alice@example.com";

        assert!(limiter.check(key).is_ok());
        limiter.record_failure(key);
        assert!(limiter.check(key).is_ok());
        limiter.record_failure(key);
        assert!(limiter.check(key).is_err());

        limiter.clear(key);
        assert!(limiter.check(key).is_ok());
    }
}
