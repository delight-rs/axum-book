//! 8.5 连接池原理：用信号量模拟“借出 / 归还 / 排空”的池语义。
//!
//! 真实项目使用 sqlx 的 `PgPool`；本节示例不连接数据库，只把池的
//! 关键参数与获取路径抽出来，让行为可以被测试与压测。

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Json,
    extract::{Query, State},
};
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::{
    AppState,
    error::{ApiResponse, AppError},
};

// ANCHOR: pool_settings
/// 与 sqlx `PgPoolOptions` 一一对应的池参数。
#[derive(Debug, Clone, Serialize)]
pub struct PoolSettings {
    /// 池内连接数上限，也是并发查询的上限。
    pub max_connections: u32,
    /// 启动后预热保持的最小连接数（示例不真正建连）。
    pub min_connections: u32,
    /// 从池里取连接的最长等待时间。
    pub acquire_timeout_ms: u64,
    /// 连接空闲多久后回收。
    pub idle_timeout_secs: u64,
    /// 连接从创建到强制替换的最长寿命。
    pub max_lifetime_secs: u64,
    /// 取连接前是否先做一次健康检查。
    pub test_before_acquire: bool,
}

impl Default for PoolSettings {
    fn default() -> Self {
        Self {
            max_connections: 10,
            min_connections: 2,
            acquire_timeout_ms: 500,
            idle_timeout_secs: 600,
            max_lifetime_secs: 1_800,
            test_before_acquire: true,
        }
    }
}

impl PoolSettings {
    /// 启动期校验：参数错误时不要绑定端口。
    pub fn validate(&self) -> Result<(), String> {
        if self.max_connections == 0 {
            return Err("max_connections must be >= 1".to_owned());
        }
        if self.min_connections > self.max_connections {
            return Err("min_connections must be <= max_connections".to_owned());
        }
        if self.acquire_timeout_ms == 0 {
            return Err("acquire_timeout_ms must be >= 1".to_owned());
        }
        if self.idle_timeout_secs == 0 {
            return Err("idle_timeout_secs must be >= 1".to_owned());
        }
        if self.max_lifetime_secs == 0 {
            return Err("max_lifetime_secs must be >= 1".to_owned());
        }
        Ok(())
    }
}
// ANCHOR_END: pool_settings

// ANCHOR: connection_gate
/// 池的核心：一个信号量、一个使用计数、一个关闭标记。
#[derive(Debug, Clone)]
pub struct ConnectionGate {
    settings: PoolSettings,
    permits: Arc<Semaphore>,
    in_use: Arc<AtomicUsize>,
    closed: Arc<AtomicBool>,
}

/// 借出的连接。drop 时归还许可并把使用计数减一。
#[derive(Debug)]
pub struct ConnectionPermit {
    gate: ConnectionGate,
    permit: Option<OwnedSemaphorePermit>,
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        self.gate.in_use.fetch_sub(1, Ordering::SeqCst);
        drop(self.permit.take());
    }
}

impl ConnectionGate {
    pub fn new(settings: PoolSettings) -> Self {
        debug_assert!(
            settings.validate().is_ok(),
            "PoolSettings must be validated before building the gate"
        );
        let permits = Arc::new(Semaphore::new(settings.max_connections as usize));
        Self {
            settings,
            permits,
            in_use: Arc::new(AtomicUsize::new(0)),
            closed: Arc::new(AtomicBool::new(false)),
        }
    }

    /// 在 `acquire_timeout` 内借出一条连接；池满或关闭时返回错误。
    pub async fn acquire(&self) -> Result<ConnectionPermit, PoolError> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(PoolError::Closed);
        }

        let acquire = Arc::clone(&self.permits).acquire_owned();
        let timeout = Duration::from_millis(self.settings.acquire_timeout_ms);
        let permit = tokio::time::timeout(timeout, acquire)
            .await
            .map_err(|_| PoolError::AcquireTimeout)?
            .map_err(|_| PoolError::Closed)?;

        self.in_use.fetch_add(1, Ordering::SeqCst);
        Ok(ConnectionPermit {
            gate: self.clone(),
            permit: Some(permit),
        })
    }

    pub fn settings(&self) -> &PoolSettings {
        &self.settings
    }

    pub fn in_use(&self) -> usize {
        self.in_use.load(Ordering::SeqCst)
    }

    pub fn available(&self) -> usize {
        self.permits.available_permits()
    }

    /// 停止发放新连接；已经借出的连接由持有者正常归还。
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.permits.close();
    }

    /// 等待所有借出的连接归还。生产代码应再加一个总超时。
    pub async fn drain(&self) {
        while self.in_use() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PoolError {
    #[error("timed out waiting for a pooled connection")]
    AcquireTimeout,
    #[error("connection pool is closed")]
    Closed,
}

impl From<PoolError> for AppError {
    fn from(error: PoolError) -> Self {
        Self::Overloaded(error.to_string())
    }
}
// ANCHOR_END: connection_gate

#[derive(Debug, Serialize)]
pub struct PoolInfo {
    #[serde(flatten)]
    pub settings: PoolSettings,
    pub in_use: usize,
    pub available: usize,
}

pub async fn pool_info(State(state): State<AppState>) -> Json<ApiResponse<PoolInfo>> {
    Json(ApiResponse::ok(PoolInfo {
        settings: state.pool.settings().clone(),
        in_use: state.pool.in_use(),
        available: state.pool.available(),
    }))
}

#[derive(Debug, Deserialize)]
pub struct LeaseQuery {
    /// 持有连接的时间，默认 100ms，上限 5s。
    pub hold_ms: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct LeaseData {
    pub hold_ms: u64,
    pub in_use: usize,
    pub available: usize,
}

/// `GET /demo/pool?hold_ms=300`
pub async fn lease_demo(
    State(state): State<AppState>,
    Query(query): Query<LeaseQuery>,
) -> Result<Json<ApiResponse<LeaseData>>, AppError> {
    let hold_ms = query.hold_ms.unwrap_or(100).min(5_000);
    let _connection = state.pool.acquire().await?;

    tokio::time::sleep(Duration::from_millis(hold_ms)).await;

    Ok(Json(ApiResponse::ok(LeaseData {
        hold_ms,
        in_use: state.pool.in_use(),
        available: state.pool.available(),
    })))
}

#[cfg(test)]
mod tests {
    use axum::http::{Method, StatusCode};
    use serde_json::json;

    use super::*;
    use crate::test_util::{parse_json, send};

    #[test]
    fn invalid_settings_are_rejected() {
        let zero = PoolSettings {
            max_connections: 0,
            ..PoolSettings::default()
        };
        assert!(zero.validate().is_err());

        let inverted = PoolSettings {
            min_connections: 20,
            max_connections: 10,
            ..PoolSettings::default()
        };
        assert!(inverted.validate().is_err());
    }

    /// 8.5：池满时，`acquire` 在等待上限后返回超时；归还后恢复。
    #[tokio::test]
    async fn gate_times_out_when_exhausted() {
        let gate = ConnectionGate::new(PoolSettings {
            max_connections: 1,
            min_connections: 1,
            acquire_timeout_ms: 30,
            ..PoolSettings::default()
        });

        let permit = gate.acquire().await.expect("first lease");
        let error = gate.acquire().await.expect_err("pool must be exhausted");
        assert!(matches!(error, PoolError::AcquireTimeout));
        assert_eq!(gate.in_use(), 1);
        assert_eq!(gate.available(), 0);

        drop(permit);
        let reacquired = gate.acquire().await.expect("reacquire after release");
        assert_eq!(gate.in_use(), 1);
        drop(reacquired);
        assert_eq!(gate.in_use(), 0);
    }

    #[tokio::test]
    async fn closed_gate_rejects_new_leases() {
        let gate = ConnectionGate::new(PoolSettings::default());
        gate.close();
        assert!(matches!(
            gate.acquire().await.expect_err("closed pool"),
            PoolError::Closed
        ));
    }

    #[tokio::test]
    async fn lease_endpoint_reports_pool_state() {
        let state = AppState::for_tests();
        let app = crate::app(state);

        let (status, body) = send(app, Method::GET, "/demo/pool?hold_ms=0", "").await;
        assert_eq!(status, StatusCode::OK);
        let json = parse_json(&body);
        let data = &json["data"];
        assert_eq!(data["hold_ms"], 0);
        assert_eq!(data["in_use"], 1);
        assert_eq!(data["available"], 9);
    }

    /// 8.5：池耗尽时，HTTP 层把 `PoolError` 映射为 503 与 5xxxx 业务码。
    #[tokio::test]
    async fn pool_exhaustion_maps_to_503() {
        let state = AppState::new(PoolSettings {
            max_connections: 1,
            min_connections: 1,
            acquire_timeout_ms: 30,
            ..PoolSettings::default()
        })
        .expect("app state");
        let app = crate::app(state.clone());
        let permit = state
            .pool
            .acquire()
            .await
            .expect("lease the only connection");

        let (status, body) = send(app.clone(), Method::GET, "/demo/pool?hold_ms=0", "").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(parse_json(&body)["code"], 50002);

        drop(permit);
        let (status, _) = send(app, Method::GET, "/demo/pool?hold_ms=0", "").await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn pool_info_reports_settings_and_capacity() {
        let state = AppState::for_tests();
        let app = crate::app(state);

        let (status, body) = send(app, Method::GET, "/debug/pool", "").await;
        assert_eq!(status, StatusCode::OK);
        let json = parse_json(&body);
        let data = &json["data"];
        assert_eq!(data["max_connections"], 10);
        assert_eq!(data["min_connections"], 2);
        assert_eq!(data["available"], 10);
        assert_eq!(data["in_use"], 0);
        assert_eq!(data["test_before_acquire"], json!(true));
    }
}
