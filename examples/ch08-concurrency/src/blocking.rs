//! 8.2 阻塞陷阱：同一段 CPU 密集计算在三种执行方式下的表现。
//!
//! - `sync`：直接在 handler 里计算，占满一个 worker 线程。
//! - `spawn-blocking`：把计算移交给 tokio 的 blocking 线程池。
//! - `rayon`：在 blocking 线程池里调用专用 rayon 线程池，CPU 并行。

use std::{sync::Arc, time::Instant};

use axum::{
    Json,
    extract::{Query, State},
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{
    AppState,
    error::{ApiResponse, AppError},
};

/// 参数上限：避免一次演示请求把进程拖住太久。
const MAX_N: u64 = 2_000_000;

// ANCHOR: compute
/// 计算 `2..=n` 之间的素数个数。
///
/// `mode` 决定这段计算运行在哪里；返回值里带上耗时，便于对比。
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// 直接在异步任务里计算：会阻塞当前 worker。
    #[default]
    Sync,
    /// 交给 tokio 的 blocking 线程池。
    SpawnBlocking,
    /// 交给专用 rayon 线程池并行计算。
    Rayon,
}

#[derive(Debug, Deserialize)]
pub struct ComputeQuery {
    /// 计算范围的上界，默认 200000。
    pub n: Option<u64>,
    /// 执行方式，默认 `sync`。
    pub mode: Option<Mode>,
}

#[derive(Debug, Serialize)]
pub struct ComputeResult {
    pub mode: Mode,
    pub n: u64,
    pub primes: u64,
    pub elapsed_ms: u128,
}

/// `GET /demo/blocking?n=800000&mode=spawn-blocking`
pub async fn compute(
    State(state): State<AppState>,
    Query(query): Query<ComputeQuery>,
) -> Result<Json<ApiResponse<ComputeResult>>, AppError> {
    let n = query.n.unwrap_or(200_000);
    if n > MAX_N {
        return Err(AppError::InvalidParameter(format!(
            "n must be <= {MAX_N}, got {n}"
        )));
    }

    let mode = query.mode.unwrap_or_default();
    let started = Instant::now();

    let primes = match mode {
        // 反例：在当前 worker 线程上同步计算，期间无法调度其他任务。
        Mode::Sync => count_primes(n),
        // 正例：阻塞工作交给 blocking 线程池，worker 线程可以继续调度。
        Mode::SpawnBlocking => tokio::task::spawn_blocking(move || count_primes(n)).await?,
        // 正例：blocking 线程池里再进入 rayon 专用池，CPU 并行计算。
        Mode::Rayon => {
            let pool = Arc::clone(&state.cpu_pool);
            tokio::task::spawn_blocking(move || pool.install(|| count_primes_parallel(n))).await?
        }
    };

    Ok(Json(ApiResponse::ok(ComputeResult {
        mode,
        n,
        primes,
        elapsed_ms: started.elapsed().as_millis(),
    })))
}
// ANCHOR_END: compute

// ANCHOR: prime_functions
/// 单线程版本：逐个试除到 `sqrt(n)`。
pub fn count_primes(limit: u64) -> u64 {
    if limit < 2 {
        return 0;
    }

    (2..=limit).filter(|&candidate| is_prime(candidate)).count() as u64
}

/// rayon 版本：把区间并行切分后分别计数，再求和。
///
/// 调用方必须通过 `ThreadPool::install` 进入专用池，避免使用全局池。
pub fn count_primes_parallel(limit: u64) -> u64 {
    if limit < 2 {
        return 0;
    }

    (2..=limit)
        .into_par_iter()
        .filter(|&candidate| is_prime(candidate))
        .count() as u64
}

fn is_prime(n: u64) -> bool {
    if n < 2 {
        return false;
    }
    if n.is_multiple_of(2) {
        return n == 2;
    }

    let mut divisor = 3;
    while divisor * divisor <= n {
        if n.is_multiple_of(divisor) {
            return false;
        }
        divisor += 2;
    }
    true
}
// ANCHOR_END: prime_functions

#[cfg(test)]
mod tests {
    use axum::{
        extract::{Query, State},
        http::{Method, StatusCode},
    };

    use super::*;
    use crate::test_util::{parse_json, send};

    #[test]
    fn prime_counts_match_known_values() {
        assert_eq!(count_primes(1), 0);
        assert_eq!(count_primes(10), 4);
        assert_eq!(count_primes(100), 25);
        assert_eq!(count_primes(1_000), 168);
    }

    #[test]
    fn rayon_matches_sequential() {
        assert_eq!(count_primes_parallel(10_000), count_primes(10_000));
        assert_eq!(count_primes_parallel(100_000), count_primes(100_000));
    }

    /// 8.2：三种执行方式的结果必须一致，差别只在调度位置与耗时。
    #[tokio::test]
    async fn all_modes_return_the_same_count() {
        let state = AppState::for_tests();
        let query = |mode| {
            Query(ComputeQuery {
                n: Some(10_000),
                mode: Some(mode),
            })
        };

        let sync = compute(State(state.clone()), query(Mode::Sync))
            .await
            .expect("sync mode");
        let blocking = compute(State(state.clone()), query(Mode::SpawnBlocking))
            .await
            .expect("spawn-blocking mode");
        let rayon = compute(State(state.clone()), query(Mode::Rayon))
            .await
            .expect("rayon mode");

        assert_eq!(sync.0.data.primes, 1_229);
        assert_eq!(blocking.0.data.primes, sync.0.data.primes);
        assert_eq!(rayon.0.data.primes, sync.0.data.primes);
    }

    #[tokio::test]
    async fn oversized_input_is_rejected() {
        let state = AppState::for_tests();
        let error = compute(
            State(state),
            Query(ComputeQuery {
                n: Some(MAX_N + 1),
                mode: Some(Mode::Sync),
            }),
        )
        .await
        .expect_err("n above the cap must fail");

        assert!(matches!(error, AppError::InvalidParameter(_)));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn http_endpoint_accepts_kebab_case_mode() {
        let state = AppState::for_tests();
        let app = crate::app(state);

        let (status, body) = send(
            app,
            Method::GET,
            "/demo/blocking?n=1000&mode=spawn-blocking",
            "",
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        let json = parse_json(&body);
        assert_eq!(json["code"], 0);
        assert_eq!(json["data"]["mode"], "spawn-blocking");
        assert_eq!(json["data"]["n"], 1000);
        assert_eq!(json["data"]["primes"], 168);
    }
}
