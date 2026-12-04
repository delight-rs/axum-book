# ch08-concurrency

《Axum 工业级实战全书》第 8 章「异步运行时与并发模型」配套示例。

一个服务把本章的 tokio 多线程 runtime、阻塞任务分流、背压与超时、
`CancellationToken` 优雅停机、连接池语义和并发常见坑集中在一起。
所有行为断言见各模块文末的 `tests` 子模块，`cargo test` 全绿（30 个测试）。

## 运行

```sh
# 默认 16 逻辑 CPU 上会开 16 个 worker；演示时建议固定 2 个
WORKER_THREADS=2 cargo run

# 换端口 + 自定义 blocking 池上限
WORKER_THREADS=2 MAX_BLOCKING_THREADS=32 BIND_ADDR=127.0.0.1:18080 cargo run

# 单连接池，便于复现 503
DB_MAX_CONNECTIONS=1 DB_MIN_CONNECTIONS=1 DB_ACQUIRE_TIMEOUT_MS=50 \
    BIND_ADDR=127.0.0.1:3001 cargo run
```

启动日志：

```text
INFO ch08_concurrency: listening bind_addr=127.0.0.1:3000 worker_threads=2 max_blocking_threads=64 max_connections=10
```

## 路由表

| 方法 | 路径                  | 说明                                                     |
| ---- | --------------------- | -------------------------------------------------------- |
| GET  | `/healthz`            | 健康检查                                                 |
| GET  | `/debug/runtime`      | worker 线程数、存活任务数、当前线程名                    |
| GET  | `/debug/pool`         | 连接池参数、已借出/可用连接数                            |
| GET  | `/debug/limited`      | `/demo/limited` 的当前并发与历史最大并发                 |
| GET  | `/demo/blocking`      | `mode=sync / spawn-blocking / rayon` 的 CPU 计算对比     |
| GET  | `/demo/semaphore`     | 单许可信号量 + 50ms 等待上限，忙时返回 429               |
| GET  | `/demo/timeout`       | 路由 100ms 超时，超时返回 408，handler future 被取消      |
| GET  | `/demo/limited`       | `ConcurrencyLimitLayer::new(2)` 限流，超出请求排队        |
| GET  | `/demo/long-task`     | `TaskTracker` 托管的后台任务，停机时通过 token 提前取消   |
| GET  | `/demo/slow`          | 不观察 token 的在途请求，优雅停机等待它完成               |
| GET  | `/demo/pool`          | 模拟借出连接 `hold_ms`，池满时 503                        |
| GET  | `/demo/lock`          | `std::sync::Mutex` 短临界区 + `tokio::sync::Mutex` 跨 await |
| GET  | `/demo/select`        | `select!` 中 `recv()` 的取消安全演示                      |

## 期望行为（示例）

```sh
$ curl -s http://127.0.0.1:3000/debug/runtime
{"code":0,"message":"ok","data":{"worker_threads":2,"alive_tasks":2,"available_parallelism":16,"thread_name":"ch08-worker"}}

$ curl -s 'http://127.0.0.1:3000/demo/blocking?n=100000&mode=sync'
{"code":0,"message":"ok","data":{"mode":"sync","n":100000,"primes":9592,"elapsed_ms":2}}

$ curl -s 'http://127.0.0.1:3000/demo/blocking?n=100000&mode=spawn-blocking'
{"code":0,"message":"ok","data":{"mode":"spawn-blocking","n":100000,"primes":9592,"elapsed_ms":2}}

$ curl -s 'http://127.0.0.1:3000/demo/blocking?n=100000&mode=rayon'
{"code":0,"message":"ok","data":{"mode":"rayon","n":100000,"primes":9592,"elapsed_ms":3}}
```

信号量忙时快速失败：

```sh
$ curl -s 'http://127.0.0.1:3000/demo/semaphore?hold_ms=500' > /tmp/sem.json &
$ sleep 0.1
$ curl -s -i 'http://127.0.0.1:3000/demo/semaphore?hold_ms=10'
HTTP/1.1 429 Too Many Requests
Content-Type: application/json

{"code":20002,"message":"too many requests: no permit available within 50 ms","data":null}
```

并发限制生效：

```sh
$ # 同时发起 4 个 hold_ms=300 的请求
$ curl -s http://127.0.0.1:3000/debug/limited
{"code":0,"message":"ok","data":{"in_flight":2,"max_observed":2}}
```

超时取消：

```sh
$ curl -s -i 'http://127.0.0.1:3000/demo/timeout?sleep_ms=500'
HTTP/1.1 408 Request Timeout
Content-Length: 0
```

池耗尽（需要 `DB_MAX_CONNECTIONS=1` 启动）：

```sh
$ curl -s 'http://127.0.0.1:3001/demo/pool?hold_ms=500' > /tmp/pool.json &
$ sleep 0.1
$ curl -s -i 'http://127.0.0.1:3001/demo/pool?hold_ms=10'
HTTP/1.1 503 Service Unavailable
Content-Type: application/json

{"code":50002,"message":"service overloaded: timed out waiting for a pooled connection","data":null}
```

## 优雅停机

```sh
# 终端 1：启动服务
WORKER_THREADS=2 cargo run

# 终端 2：发起一个 1.5s 的在途请求
curl -s 'http://127.0.0.1:3000/demo/slow?ms=1500'

# 终端 1：按 Ctrl+C，等 curl 返回
# INFO ch08_concurrency::shutdown: shutdown signal received
# INFO ch08_concurrency: server stopped accepting connections; draining
# INFO ch08_concurrency::shutdown: background tasks drained
# INFO ch08_concurrency::shutdown: connection pool drained
# INFO ch08_concurrency: shutdown complete
```

`/demo/slow` 的响应会带上 `"shutting_down":true`，说明停机信号已触发但请求被允许完成。
`/demo/long-task` 则会观察 `CancellationToken`，收到信号后立即返回
`{"status":"cancelled", ...}`。

## 压测

```sh
sh scripts/bench.sh
```

脚本用 2 个 worker、8 并发、48 个请求、`n=800000` 对比三种执行方式。
本机（16 逻辑 CPU）的一次实测结果：

| mode           | total  | throughput | p50     | p95     |
| -------------- | ------ | ---------- | ------- | ------- |
| sync           | 942ms  | 50.9 req/s | 154.1ms | 197.2ms |
| spawn-blocking | 351ms  | 136.6 req/s| 55.8ms  | 66.6ms  |
| rayon          | 294ms  | 163.3 req/s| 39.9ms  | 125.6ms |

数字随机器与负载变化，结论看相对关系：`sync` 把 2 个 worker 占满，
`spawn-blocking` 把阻塞工作移出 worker，`rayon` 进一步利用全部 CPU 核。

也可以单独调用内置压测器：

```sh
cargo run --release --bin loadgen -- \
    --url http://127.0.0.1:3000 \
    --path '/demo/blocking?mode=rayon&n=800000' \
    --concurrency 8 --requests 48
```

## 测试

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```
