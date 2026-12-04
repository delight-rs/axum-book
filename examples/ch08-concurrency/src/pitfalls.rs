//! 8.6 常见坑：锁跨 `.await` 与 `select!` 的取消安全。
//!
//! 这里的两个 handler 都是“可运行的反例/正例”，结论由测试锁定：
//! - `lock_demo`：`tokio::sync::Mutex` 的 guard 可以跨 `.await`，
//!   但持有期间其他请求会排队；短临界区用 `std::sync::Mutex` 更快。
//! - `select_demo`：`mpsc::Receiver::recv` 是取消安全的，分支被丢弃
//!   不会丢消息；`AsyncReadExt::read_exact` 则不是，测试演示进度丢失。

use std::{
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};

use axum::{Json, extract::State};
use serde::Serialize;
use tokio::sync::{Mutex, mpsc};

use crate::{AppState, error::ApiResponse};

/// 进程内共享的锁演示数据。
#[derive(Clone, Default)]
pub struct Counters {
    /// 短临界区：`std::sync::Mutex`，guard 不跨 `.await`。
    pub fast: Arc<StdMutex<u64>>,
    /// 需要跨 `.await` 的临界区：`tokio::sync::Mutex`。
    pub ordered_log: Arc<Mutex<Vec<String>>>,
}

// ANCHOR: lock_demo
#[derive(Debug, Serialize)]
pub struct LockData {
    pub fast_count: u64,
    pub log: Vec<String>,
}

/// `GET /demo/lock`
///
/// 第一段临界区只做一次自增，不含 `.await`，用 `std::sync::Mutex` 即可；
/// 第二段需要跨越 `sleep`，使用 `tokio::sync::Mutex`，但会把并发请求串行化。
pub async fn lock_demo(State(state): State<AppState>) -> Json<ApiResponse<LockData>> {
    let fast_count = {
        let mut guard = state.counters.fast.lock().expect("fast mutex poisoned");
        *guard += 1;
        *guard
    };

    let log = {
        let mut guard = state.counters.ordered_log.lock().await;
        guard.push("enter".to_owned());
        tokio::time::sleep(Duration::from_millis(20)).await;
        guard.push("leave".to_owned());
        guard.clone()
    };

    Json(ApiResponse::ok(LockData { fast_count, log }))
}
// ANCHOR_END: lock_demo

// ANCHOR: select_demo
#[derive(Debug, Serialize)]
pub struct SelectData {
    pub received: Vec<u32>,
    pub ticks: u32,
}

/// `GET /demo/select`
///
/// 两个分支：`recv()` 与 1ms 定时器。定时器赢的时候 `recv()` 被丢弃，
/// 但 `recv()` 是取消安全的，消息不会丢；最终 0..5 全部收到。
pub async fn select_demo() -> Json<ApiResponse<SelectData>> {
    let (sender, mut receiver) = mpsc::channel(8);

    tokio::spawn(async move {
        for value in 0..5 {
            if sender.send(value).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });

    let mut received = Vec::new();
    let mut ticks = 0;

    loop {
        tokio::select! {
            biased;
            maybe = receiver.recv() => match maybe {
                Some(value) => received.push(value),
                None => break,
            },
            _ = tokio::time::sleep(Duration::from_millis(1)) => {
                ticks += 1;
                if ticks > 200 {
                    break;
                }
            }
        }
    }

    Json(ApiResponse::ok(SelectData { received, ticks }))
}
// ANCHOR_END: select_demo

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::http::{Method, StatusCode};

    use super::*;
    use crate::test_util::{parse_json, send};

    /// 8.6：guard 跨 `.await` 时，第二个请求在锁上等待，日志成对出现。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lock_serializes_guard_across_await() {
        let state = AppState::for_tests();
        let app = crate::app(state.clone());

        let first = tokio::spawn({
            let app = app.clone();
            async move { send(app, Method::GET, "/demo/lock", "").await }
        });
        let second = tokio::spawn(async move { send(app, Method::GET, "/demo/lock", "").await });

        assert_eq!(first.await.expect("first request").0, StatusCode::OK);
        assert_eq!(second.await.expect("second request").0, StatusCode::OK);

        let log = state.counters.ordered_log.lock().await.clone();
        assert_eq!(log, ["enter", "leave", "enter", "leave"]);
        assert_eq!(*state.counters.fast.lock().expect("fast mutex"), 2);
    }

    /// 8.6：`select!` 丢弃 `recv()` 分支不会丢消息。
    #[tokio::test]
    async fn select_does_not_lose_messages() {
        let response = select_demo().await;
        assert_eq!(response.0.data.received, [0, 1, 2, 3, 4]);
    }

    /// 8.6：`read_exact` 被 timeout 取消后，已经读到的字节丢失，重试会再次超时。
    // ANCHOR: read_exact_test
    #[tokio::test]
    async fn read_exact_loses_partial_progress_when_cancelled() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

        let (mut client, mut server) = duplex(64);
        client.write_all(b"ab").await.expect("write two bytes");

        let mut buffer = [0_u8; 4];
        let first =
            tokio::time::timeout(Duration::from_millis(20), server.read_exact(&mut buffer)).await;
        assert!(first.is_err(), "read_exact must wait for four bytes");

        let second =
            tokio::time::timeout(Duration::from_millis(20), server.read_exact(&mut buffer)).await;
        assert!(
            second.is_err(),
            "the two bytes consumed by the cancelled attempt are lost"
        );
    }
    // ANCHOR_END: read_exact_test

    /// 8.6：丢弃 `JoinHandle` 只 detach，不会取消任务。
    // ANCHOR: join_handle_test
    #[tokio::test]
    async fn dropping_join_handle_detaches_task() {
        let counter = Arc::new(AtomicUsize::new(0));
        let task_counter = Arc::clone(&counter);

        let handle = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            task_counter.fetch_add(1, Ordering::SeqCst);
        });

        tokio::select! {
            _ = handle => panic!("task finished before the timeout"),
            _ = tokio::time::sleep(Duration::from_millis(10)) => {}
        }

        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(counter.load(Ordering::SeqCst), 1);
    }
    // ANCHOR_END: join_handle_test

    #[tokio::test]
    async fn select_endpoint_returns_all_values() {
        let state = AppState::for_tests();
        let app = crate::app(state);

        let (status, body) = send(app, Method::GET, "/demo/select", "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            parse_json(&body)["data"]["received"],
            serde_json::json!([0, 1, 2, 3, 4])
        );
    }
}
