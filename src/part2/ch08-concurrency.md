# Ch 8 异步运行时与并发模型

> **本章目标**：理解 tokio 多线程运行时如何调度任务，能识别并消除阻塞调用，用超时、并发限制与信号量实现背压，写出可优雅停机的服务，并按连接池原理配置 sqlx 池参数。
>
> 上一章我们把配置、连接池、存储抽象和启动流程收口到 `AppState`，但 `main` 的最后一步只是把 Router 交给 `axum::serve`，没有处理进程退出；7.2 还留下一个结论没有展开：`std::sync` 的锁 guard 不能跨 `.await`，而 `tokio::sync` 的锁可以。Ch 6 也提前预告过“耗时 CPU 任务要 `spawn_blocking`”。本章把这些线索放回 tokio 的运行时模型里：先看任务如何被 worker 调度，再看阻塞调用为什么危险，然后依次解决背压、停机与连接池，最后集中处理锁和 `select!` 的取消安全。

## 8.1 tokio 运行时：worker 线程与任务调度

### 8.1.1 心智模型：固定工位与可挂起的工单

把多线程 runtime 想成一个小型加工车间（概念类比）：**worker 线程是固定数量的工位，任务（task）是工单**。工位不会为每张工单新建一个，而是在工单之间轮转；工单遇到需要等待的外部操作（网络、磁盘、定时器）时，会主动让出工位，等条件满足后再排队回到工位继续执行。

这个模型对应三条精确规则：

1. **任务不是操作系统线程**。tokio 任务是由 runtime 调度的绿色线程（green thread），一个进程里可以有几十万个任务，但 worker 线程数通常等于 CPU 核数。
2. **调度是合作式的**。任务只在 `.await` 点或显式 `yield_now` 时让出 worker；一段没有 `.await` 的长循环会一直占用工位。
3. **阻塞工作有独立通道**。`spawn_blocking` 把闭包交给 blocking 线程池，CPU 密集或同步 IO 不应该留在 worker 上。

```mermaid
flowchart TB
  S[axum::serve accept 循环] --> T[连接 / 请求任务]
  T --> Q[runtime 任务队列]
  Q --> W1[worker 1]
  Q --> W2[worker 2]
  Q --> WN[worker N]
  W1 --> B[blocking 线程池]
  W2 --> B
  WN --> B
  W1 --> R[rayon 专用池]
  W2 --> R
  WN --> R
```

图中三条执行通道的职责不同：

| 通道            | 适合的工作                         | 数量与调度                                  |
| --------------- | ---------------------------------- | ------------------------------------------- |
| worker 线程     | 异步 IO、短计算、请求编排          | 默认等于逻辑 CPU 数，任务可被工作窃取       |
| blocking 线程池 | 同步文件 IO、旧式驱动、短 CPU 计算 | 默认上限 512 个线程，队列本身无界           |
| rayon 专用池    | 可并行的 CPU 密集计算              | 由 `ThreadPoolBuilder` 固定线程数，工作窃取 |

### 8.1.2 手动构建 runtime

`#[tokio::main]` 展开后也是一次 runtime 构建，只是参数写死为默认值。本章示例需要把 worker 数和 blocking 池上限暴露成环境变量，所以直接写 `main`：

```rust
{{#include ../../examples/ch08-concurrency/src/main.rs:runtime_builder}}
```

`Builder::new_multi_thread()` 创建多线程 runtime；三个调用分别决定：

- `worker_threads(n)`：worker 数量。默认值是 `available_parallelism`，容器里通常受 CPU limit 影响；演示时固定成 2 更容易观察阻塞效果。
- `max_blocking_threads(n)`：blocking 池上限。默认 512 对大多数服务过大，CPU 密集任务应该进 rayon，而不是把 blocking 池当第二个 runtime。
- `enable_all()`：打开 IO 与定时器驱动。漏掉它，`TcpListener` 和 `sleep` 都会 panic。

runtime 构建完成后，所有异步代码都在 `runtime.block_on(...)` 里执行。`run` 函数负责创建状态、绑定端口和启动服务，下一节会逐步展开。

> 本章示例的依赖特性：`tower` 需要 `limit`（并发限制），`tower-http` 需要 `timeout`（超时层），`tokio-util` 需要 `rt`（`TaskTracker`），另加 `rayon`。完整清单见 `examples/ch08-concurrency/Cargo.toml`。

### 8.1.3 读取运行时指标

tokio 提供了稳定的运行时指标，不需要额外依赖。示例把最常用的几个暴露成 `/debug/runtime`：

```rust
{{#include ../../examples/ch08-concurrency/src/runtime.rs:runtime_info}}
```

运行：

```sh
cd examples/ch08-concurrency
WORKER_THREADS=2 cargo run
```

```sh
$ curl -s http://127.0.0.1:3000/debug/runtime
{"code":0,"message":"ok","data":{"worker_threads":2,"alive_tasks":2,"available_parallelism":16,"thread_name":"ch08-worker"}}
```

三个字段的含义：

- `worker_threads` 是 runtime 配置值，不是机器核数。上面机器有 16 个逻辑 CPU，但 worker 只有 2 个。
- `alive_tasks` 是当前存活的 tokio 任务数，包含处理本请求的任务；它适合做趋势监控，不适合精确对账。
- `thread_name` 证明 handler 运行在 `ch08-worker` 上；如果这里出现 `main`，通常说明代码跑在 `current_thread` runtime 或阻塞调用里。

### 8.1.4 调度细节与 `spawn`

`tokio::spawn` 把一个 future 交给 runtime，返回 `JoinHandle<T>`。它有三条硬性要求：

| 要求           | 原因                                                     |
| -------------- | -------------------------------------------------------- |
| `Send`         | 任务可能被工作窃取到任意 worker 线程                     |
| `'static`      | 任务的生命周期不受某个请求栈帧限制，不能借用请求里的数据 |
| `Output: Send` | 结果可能在线程之间传递                                   |

任务 panic 不会传播到 spawn 调用方，而是被 `JoinHandle` 捕获成 `JoinError`；如果不 await 这个 handle，调用方就无法观察到这个 `JoinError`（默认 panic hook 仍会把 panic 信息打印到 stderr）。任务被 detach（丢弃 handle）后仍会继续运行，这一点在 8.6 会再次出现。

worker 采用工作窃取（work stealing）：每个 worker 有本地队列，空闲时从其他 worker 的本地队列窃取任务。为了防止单个任务长期占用 worker，tokio 给任务一个有限的合作式预算，预算耗尽后任务会被强制让出一次。这个机制只保证“有 `.await` 的任务能被调度”，不能把同步阻塞变成异步。

## 8.2 阻塞陷阱：CPU 密集与同步 IO

### 8.2.1 一个阻塞调用如何占满整个 worker

假设 runtime 有 2 个 worker，三个请求同时到达，每个 handler 都调用 `std::thread::sleep(500ms)`：

```mermaid
sequenceDiagram
  participant C1 as 请求 1
  participant C2 as 请求 2
  participant C3 as 请求 3
  participant W1 as worker 1
  participant W2 as worker 2
  C1->>W1: handler 开始，阻塞 500ms
  C2->>W2: handler 开始，阻塞 500ms
  C3->>W1: 排队等 worker
  Note over W1,W2: 定时器、健康检查、其他请求都无法被调度
  W1-->>C1: 500ms 后返回
  W2-->>C2: 500ms 后返回
  W1->>C3: 才开始处理请求 3
```

`std::thread::sleep`、同步文件读写、`reqwest::blocking`、CPU 长循环都属于同一类问题：它们不让出 worker。worker 被占满后，连 `/healthz` 和 tokio 定时器都会延迟，负载均衡器会把实例判成不健康。

### 8.2.2 三种执行方式的对照实验

示例用“统计 `2..=n` 之间的素数个数”作为可控的 CPU 负载，提供三种模式：

```rust
{{#include ../../examples/ch08-concurrency/src/blocking.rs:compute}}
```

核心计算函数如下。`count_primes` 是单线程试除，`count_primes_parallel` 用 rayon 把区间并行切分：

```rust
{{#include ../../examples/ch08-concurrency/src/blocking.rs:prime_functions}}
```

三个分支的调度位置需要区分清楚：

- `Mode::Sync`：`count_primes(n)` 直接在 handler future 里执行。future 从第一次 poll 到返回都没有 `.await`，当前 worker 被完整占用。
- `Mode::SpawnBlocking`：`spawn_blocking` 把闭包交给 blocking 池，worker 在 `.await` 处让出；`JoinError` 通过 `?` 转成 `AppError::Internal`。
- `Mode::Rayon`：先在 blocking 池里执行闭包，闭包内部用 `pool.install` 进入 rayon 专用池。不能直接在 handler 里调用 `install`，因为它会阻塞调用线程直到闭包完成。

运行三个请求：

```sh
$ curl -s 'http://127.0.0.1:3000/demo/blocking?n=100000&mode=sync'
{"code":0,"message":"ok","data":{"mode":"sync","n":100000,"primes":9592,"elapsed_ms":2}}

$ curl -s 'http://127.0.0.1:3000/demo/blocking?n=100000&mode=spawn-blocking'
{"code":0,"message":"ok","data":{"mode":"spawn-blocking","n":100000,"primes":9592,"elapsed_ms":2}}

$ curl -s 'http://127.0.0.1:3000/demo/blocking?n=100000&mode=rayon'
{"code":0,"message":"ok","data":{"mode":"rayon","n":100000,"primes":9592,"elapsed_ms":3}}
```

单请求看不出差别，因为计算量太小。8.2.5 会用并发压测放大差异。

### 8.2.3 `spawn_blocking` 的边界

`spawn_blocking` 不是“把任何东西变快”的开关，它的语义是“把闭包放到另一个线程池执行”：

- 闭包必须 `Send + 'static`。需要请求里的数据时，先克隆成拥有所有权的值；借用 `&Request` 无法跨线程。
- 返回值是 `JoinHandle<T>`，任务 panic 会变成 `JoinError`。`?` 会把 `JoinError` 转成业务错误，但不会自动重试。
- **取消不会终止闭包**。客户端断开或上层 timeout 只会丢弃 `JoinHandle`，闭包会继续在 blocking 线程上跑完。对不可中断的同步 IO，这是必须接受的代价；对 CPU 任务，应该在循环里检查取消标记。
- blocking 池的队列是无界的。如果每个请求都 `spawn_blocking` 一个 10 秒任务，队列会无限增长，内存和延迟一起上升。需要用 8.3 的信号量或并发限制做准入。

### 8.2.4 rayon：把 CPU 并行交给专用池

rayon 是数据并行库：`into_par_iter()` 把区间拆成多个子任务，由 rayon 池的 worker 并行处理。`into_par_iter` 来自 `rayon::prelude::*`，使用前需要导入这个 prelude。它和 tokio 的职责分工是：

- tokio 负责 IO 与请求编排；
- rayon 负责 CPU 密集、可拆分的计算；
- 两者之间用 `spawn_blocking` 连接，避免 rayon 的 `install` 阻塞 tokio worker。

示例在 `AppState::new` 里创建专用池：

```rust
{{#include ../../examples/ch08-concurrency/src/lib.rs:rayon_pool}}
```

`num_threads` 默认等于逻辑 CPU 数；`ThreadPoolBuilder` 允许给池起名，日志里能区分 `ch08-worker` 与 `ch08-rayon-*`。如果服务同时承载多个 CPU 任务，应该给它们分配独立的池或限制并发，避免一个批量任务占满 rayon 池。

### 8.2.5 对比基准

`scripts/bench.sh` 用 2 个 worker、8 并发、48 个请求、`n=800000` 跑三种模式；脚本会自动做 release 构建。内置的 `loadgen` 只用标准库，每个请求新建 TCP 连接，统计总耗时、吞吐与分位数：

```sh
$ sh scripts/bench.sh

== mode=sync n=800000 concurrency=8 requests=48 workers=2 ==
requests=48 ok=48 errors=0 concurrency=8 total=942.4ms throughput=50.9 req/s p50=154.1ms p95=197.2ms

== mode=spawn-blocking n=800000 concurrency=8 requests=48 workers=2 ==
requests=48 ok=48 errors=0 concurrency=8 total=351.4ms throughput=136.6 req/s p50=55.8ms p95=66.6ms

== mode=rayon n=800000 concurrency=8 requests=48 workers=2 ==
requests=48 ok=48 errors=0 concurrency=8 total=293.9ms throughput=163.3 req/s p50=39.9ms p95=125.6ms
```

这组数字来自一台 16 逻辑 CPU 的机器，绝对值会随机器变化，但相对关系可以解释：

| 模式             | 并行度来源                      | 结果                                         |
| ---------------- | ------------------------------- | -------------------------------------------- |
| `sync`           | 只有 2 个 tokio worker          | 8 个请求在 2 个 worker 上排队，吞吐最低      |
| `spawn-blocking` | blocking 池最多 8 个线程        | worker 不再被占，8 个请求并行，吞吐约 2.7 倍 |
| `rayon`          | 16 线程 rayon 池 + 8 个并发请求 | 计算被进一步并行，吞吐最高，p50 最低         |

rayon 的 p95 反而比 `spawn-blocking` 高，是因为 8 个请求同时争用 16 个 rayon 线程，尾部请求要等前面的并行任务收尾。压测不能只看平均值；p95/p99 才反映尾部体验。

> **注意**：基准只用于比较相对差异。生产压测要固定 CPU、内存、数据库和网络条件，并使用 `wrk`、`oha` 或 `k6` 这类专业工具；`loadgen` 的作用是让读者在没有额外依赖时也能复现实验。

## 8.3 背压与超时

### 8.3.1 为什么需要背压

异步服务很容易“接收得比处理得快”。如果没有上限，请求会在内存里排队，延迟上升、内存上涨，最终所有请求一起超时。背压（backpressure）就是让上游感知下游容量，常见手段有三类：

```mermaid
flowchart LR
  C[客户端请求] --> G{准入控制}
  G -->|有容量| H[handler]
  G -->|无容量| Q[有界队列等待]
  Q -->|等待超时| E[429 / 503]
  H --> T{处理超时?}
  T -->|是| E
  T -->|否| R[响应]
```

- **并发限制**：限制同时处理的请求数，超出的请求排队。
- **快速失败**：等不到许可就立刻返回 429/503，让客户端退避或换实例。
- **超时**：给排队和处理设总预算，防止请求无限期占用资源。

三者通常组合使用：并发限制控制进入处理区的数量，超时控制队列等待的上限，快速失败保护调用方。

### 8.3.2 `tower::limit::ConcurrencyLimitLayer`

tower 的并发限制中间件在 `poll_ready` 阶段获取一个信号量许可；没有许可时返回 `Pending`，请求在服务外面排队。处理完成后，`ResponseFuture` 持有许可直到内层服务返回 `Response`，再释放；如果响应体是流式的，许可会在响应体发送完成前就释放。

示例只给 `/demo/limited` 挂这个层：

```rust
{{#include ../../examples/ch08-concurrency/src/lib.rs:limited_route}}
```

handler 用 `InFlightGuard` 统计实际并发；`Drop` 在正常返回和取消时都会把计数减一：

```rust
{{#include ../../examples/ch08-concurrency/src/limits.rs:limited_demo}}
```

同时发起 4 个 `hold_ms=300` 的请求，再读统计：

```sh
$ for i in 1 2 3 4; do curl -s 'http://127.0.0.1:3000/demo/limited?hold_ms=300' > /dev/null & done
$ sleep 0.15
$ curl -s http://127.0.0.1:3000/debug/limited
{"code":0,"message":"ok","data":{"in_flight":2,"max_observed":2}}
```

`max_observed` 是 2，说明第 3、4 个请求没有进入 handler，而是在层外等待。`ConcurrencyLimitLayer` 的语义是**排队**，不是拒绝；如果队列里的请求已经等了几秒，客户端可能早已断开。tower-http 的 `TimeoutLayer` 只从 handler 开始计时，不覆盖 `ConcurrencyLimit` 在 `poll_ready` 阶段的排队等待；要限制排队时间，用 `RequestGate` 的 `acquire_timeout`，或在准入逻辑里自己做超时。

tower 还提供 `RateLimitLayer`（固定窗口限流，限制单位时间的请求数）与 `LoadShedLayer`（内层未就绪时直接返回错误）。`LoadShedLayer` 会改变服务的错误类型，直接挂在 Router 上会导致 `axum::serve` 的 `Error = Infallible` 约束不满足；需要先用 `HandleErrorLayer` 把 `Overloaded` 映射成 503 响应。

### 8.3.3 信号量：有界等待 + 快速失败

并发限制层适合“所有请求都值得排队”的场景；如果请求价值不同，或者你希望明确告诉客户端“现在忙”，可以用信号量（semaphore）自己做准入：

```rust
{{#include ../../examples/ch08-concurrency/src/limits.rs:request_gate}}
```

`RequestGate` 在 `acquire_timeout` 内等待许可，超时返回 `AppError::TooManyRequests`，映射为 429。handler 只需要：

```rust
{{#include ../../examples/ch08-concurrency/src/limits.rs:semaphore_demo}}
```

`_permit` 是 `OwnedSemaphorePermit`，在 handler 返回、panic 或 future 被取消时都会 drop，许可自动归还。这是“取消安全”的资源管理方式：不需要手写 `finally`，也不需要在每个错误分支释放。

复现：

```sh
$ curl -s 'http://127.0.0.1:3000/demo/semaphore?hold_ms=500' > /tmp/sem.json &
$ sleep 0.1
$ curl -s -i 'http://127.0.0.1:3000/demo/semaphore?hold_ms=10'
HTTP/1.1 429 Too Many Requests
Content-Type: application/json

{"code":20002,"message":"too many requests: no permit available within 50 ms","data":null}
```

### 8.3.4 `TimeoutLayer`：给整个路由设预算

`TimeoutLayer` 已经在 Ch 6 出现过；这里把它放进背压链路。示例给 `/demo/timeout` 挂 100ms 预算：

```rust
{{#include ../../examples/ch08-concurrency/src/lib.rs:timeout_route}}
```

handler 先拿信号量许可，再睡眠：

```rust
{{#include ../../examples/ch08-concurrency/src/limits.rs:timeout_demo}}
```

超时后：

```sh
$ curl -s -i 'http://127.0.0.1:3000/demo/timeout?sleep_ms=500'
HTTP/1.1 408 Request Timeout
Content-Length: 0

$ curl -s 'http://127.0.0.1:3000/demo/timeout?sleep_ms=0'
{"code":0,"message":"ok","data":{"sleep_ms":0}}
```

第二行证明许可已经归还：如果超时没有 drop handler future，`timeout_gate` 的唯一许可会泄漏，后续请求会一直拿到 429。测试 `timeout_cancels_handler_and_releases_permit` 还断言 `timeout_completed` 没有增加，说明超时的 handler 没有执行到业务完成点。

三个注意点：

1. `TimeoutLayer` 的 408 响应体为空，不走 `AppError` 信封。需要统一格式时，在 handler 内用 `tokio::time::timeout` 包住业务逻辑，或者自己写一个把超时映射为信封的 Layer。
2. 超时只取消 future，不会中断 `spawn_blocking` 里的闭包；CPU 任务需要自己检查取消标记。
3. 超时时间要覆盖“队列等待 + 实际处理”。`TimeoutLayer` 只覆盖实际处理；如果并发限制层排队 2 秒，还要用 `RequestGate` 的 `acquire_timeout` 或自定义准入超时限制等待。

## 8.4 优雅停机

### 8.4.1 停机信号如何传导

优雅停机（graceful shutdown）的目标是：进程退出前不再接收新请求，让已经接收的请求和后台任务完成或主动取消，并释放连接池等资源。生产环境的停机信号通常来自编排系统：Kubernetes 发送 SIGTERM，等待 `terminationGracePeriodSeconds`，超时才 SIGKILL。服务需要在这段时间里完成四件事：

```mermaid
sequenceDiagram
  participant K as 编排系统
  participant M as main
  participant S as axum::serve
  participant T as 后台任务
  participant P as 连接池
  K->>M: SIGTERM
  M->>M: 取消 CancellationToken
  M->>S: graceful shutdown
  S->>S: 停止 accept，等待在途请求
  T->>T: 观察到取消，提前返回
  S-->>M: serve 返回
  M->>T: TaskTracker::wait
  M->>P: close + drain
  M-->>K: 进程退出
```

`with_graceful_shutdown` 负责第 3 步：它停止接受新连接，允许现有连接上的在途请求完成，然后关闭连接。它**不负责**取消后台任务，也不负责排空连接池；这两件事要在 `serve` 返回后自己做。

### 8.4.2 信号处理与 serve

信号处理只做一件事：取消根 token。

```rust
{{#include ../../examples/ch08-concurrency/src/shutdown.rs:shutdown_signal}}
```

`tokio::select!` 同时等待 Ctrl+C 与 SIGTERM，任意一个到达就取消 token。`#[cfg(unix)]` 让 Windows 构建只保留 Ctrl+C；非 Unix 平台的 `pending` future 永远不会完成，不会影响编译。

`main` 中的服务启动与排空顺序：

```rust
{{#include ../../examples/ch08-concurrency/src/main.rs:serve_graceful}}
```

`serve` 返回后，先 `drain` 后台任务与连接池，再打印 `shutdown complete`。顺序不能反：连接池必须在后台任务之后关闭，否则后台任务还在用连接时会拿到 “pool is closed”；等待任务时要用 `CancellationToken` 让它们能及时退出，不能无限期阻塞。

### 8.4.3 `CancellationToken` 传导

`CancellationToken` 是广播式的取消原语：克隆出来的 token 共享同一个取消状态，任意一个调用 `cancel()`，所有等待 `cancelled()` 的任务都会醒来。示例把根 token 放进 `AppState`，后台任务克隆一份：

```rust
{{#include ../../examples/ch08-concurrency/src/shutdown.rs:long_task}}
```

`run_steps` 每一步都在 `select!` 里等待两件事：`token.cancelled()` 与 `sleep`。取消分支先完成时返回 `Err(completed)`，handler 把已完成步数写进响应：

```sh
$ curl -s 'http://127.0.0.1:3000/demo/long-task?steps=50&step_ms=100'
# 在另一个终端按 Ctrl+C 后：
{"code":0,"message":"ok","data":{"status":"cancelled","completed_steps":4,"total_steps":50}}
```

服务端日志：

```text
INFO ch08_concurrency::shutdown: shutdown signal received
INFO ch08_concurrency: server stopped accepting connections; draining
INFO ch08_concurrency::shutdown: background tasks drained
INFO ch08_concurrency::shutdown: connection pool drained
INFO ch08_concurrency: shutdown complete
```

`TaskTracker` 与 `tokio::spawn` 的区别：

| 能力                   | `tokio::spawn`       | `TaskTracker::spawn` |
| ---------------------- | -------------------- | -------------------- |
| 返回 `JoinHandle`      | 是                   | 是                   |
| 丢弃 handle 后任务继续 | 是                   | 是                   |
| 统一等待所有任务结束   | 否，需要 `JoinSet`   | `close` + `wait`     |
| 停机时等待托管任务     | 需要自己维护任务集合 | 内置                 |

`TaskTracker::wait` 只有在 tracker 被 `close` 且任务数为 0 时才完成；`close` 本身不会阻止继续 spawn，所以必须先让 `serve` 停止接收请求，再调用 `close`。

### 8.4.4 在途请求与连接池排空

`/demo/slow` 故意不观察取消信号：

```sh
$ curl -s 'http://127.0.0.1:3000/demo/slow?ms=1500'
# 请求进行中按 Ctrl+C，curl 仍会收到完整响应：
{"code":0,"message":"ok","data":{"slept_ms":1500,"shutting_down":true}}
```

`shutting_down` 为 `true`，说明停机信号已经触发，但在途请求被允许完成。这是优雅停机的默认语义：不强制中断正在处理的请求，只停止接收新请求。对确实需要快速退出的任务，再在 handler 内用 token 主动取消。

排空函数：

```rust
{{#include ../../examples/ch08-concurrency/src/shutdown.rs:drain}}
```

示例的 `ConnectionGate` 用 `close` 停止发放新连接，用 `drain` 等待 `in_use` 归零。真实 sqlx 中对应 `pool.close().await`：它会等待所有连接归还并关闭；直接 drop `PgPool` 不会等待，连接可能以半开状态留在数据库侧，直到 TCP 超时。

停机时间预算要满足：

```text
terminationGracePeriodSeconds
  > 最长在途请求
  + 后台任务收尾
  + 连接池排空
  + 日志/指标 flush
  + 安全余量
```

如果第二次 SIGTERM 到达，通常应该跳过等待强制退出；示例没有实现这一点，习题会要求补上。

## 8.5 连接池原理与调优

### 8.5.1 池解决什么问题

数据库连接不是免费的：TCP 握手、TLS、认证、会话初始化都要时间。连接池（connection pool）做三件事：

1. **复用**：连接用完后归还，而不是关闭重建。
2. **限流**：用 `max_connections` 限制同时访问数据库的查询数，保护数据库。
3. **健康检查**：借出前检测失效连接，必要时重建。

```mermaid
flowchart LR
  R1[请求 1] --> G{信号量 / 空闲队列}
  R2[请求 2] --> G
  R3[请求 3] --> G
  G --> C1[连接 1]
  G --> C2[连接 2]
  G --> C3[连接 3]
  G -->|等待超时| E[acquire_timeout]
```

从实现角度看，池 = 一个信号量（限制借出数量）+ 一个空闲连接队列 + 健康检查与生命周期管理。示例用 `ConnectionGate` 模拟信号量与借出计数；真实 sqlx 的 `PgPool` 还负责空闲队列、建立连接、事务、prepared statement 缓存等。

### 8.5.2 与 sqlx 对应的参数

```rust
{{#include ../../examples/ch08-concurrency/src/pool.rs:pool_settings}}
```

示例的 `ConnectionGate` 只模拟 `max_connections` 与 `acquire_timeout` 的行为；`min_connections`、`idle_timeout`、`max_lifetime` 在这里作为配置展示，真实语义由 sqlx 的池实现负责。

字段与 sqlx `PgPoolOptions` 的对应关系：

| 示例字段              | sqlx 方法                 | sqlx 默认值 | 作用                           |
| --------------------- | ------------------------- | ----------- | ------------------------------ |
| `max_connections`     | `.max_connections(n)`     | 10          | 池内连接上限，也是并发查询上限 |
| `min_connections`     | `.min_connections(n)`     | 0           | 启动后预热保持的最小连接数     |
| `acquire_timeout_ms`  | `.acquire_timeout(d)`     | 30s         | 从池里取连接的最长等待时间     |
| `idle_timeout_secs`   | `.idle_timeout(d)`        | 10min       | 连接空闲多久后回收             |
| `max_lifetime_secs`   | `.max_lifetime(d)`        | 30min       | 连接从创建到强制替换的最长寿命 |
| `test_before_acquire` | `.test_before_acquire(b)` | true        | 取连接前是否先做一次健康检查   |

示例的默认值（`min_connections = 2`、`acquire_timeout_ms = 500`）是为了演示和测试，不是 sqlx 默认值。Ch 9 会把上述参数落到下面的形态（示意，依赖 sqlx，本章示例不引入也不编译）：

```rust
let pool = PgPoolOptions::new()
    .max_connections(20)
    .min_connections(2)
    .acquire_timeout(Duration::from_secs(3))
    .idle_timeout(Duration::from_secs(600))
    .max_lifetime(Duration::from_secs(1_800))
    .connect(&config.database_url)
    .await?;
```

### 8.5.3 借出、归还与排空

```rust
{{#include ../../examples/ch08-concurrency/src/pool.rs:connection_gate}}
```

三个关键点：

- `acquire` 先检查 `closed`，再用 `timeout` 包住 `acquire_owned`。等待超时映射为 `PoolError::AcquireTimeout`，HTTP 层转成 503；池关闭映射为 `Closed`。
- `ConnectionPermit` 的 `Drop` 同时做两件事：`in_use -= 1`，drop 许可。正常返回、错误返回、future 取消都会走 `Drop`，因此不会泄漏连接。
- `close` 关闭信号量，阻止新借出；`drain` 轮询 `in_use`，直到所有借出的连接归还。生产实现应给 `drain` 加总超时，避免某个任务永久占用连接导致进程无法退出。

运行：

```sh
$ curl -s http://127.0.0.1:3000/debug/pool
{"code":0,"message":"ok","data":{"max_connections":10,"min_connections":2,"acquire_timeout_ms":500,"idle_timeout_secs":600,"max_lifetime_secs":1800,"test_before_acquire":true,"in_use":0,"available":10}}

$ curl -s 'http://127.0.0.1:3000/demo/pool?hold_ms=10'
{"code":0,"message":"ok","data":{"hold_ms":10,"in_use":1,"available":9}}
```

池耗尽时（用 `DB_MAX_CONNECTIONS=1` 启动）：

```sh
$ curl -s 'http://127.0.0.1:3001/demo/pool?hold_ms=500' > /tmp/pool.json &
$ sleep 0.1
$ curl -s -i 'http://127.0.0.1:3001/demo/pool?hold_ms=10'
HTTP/1.1 503 Service Unavailable
Content-Type: application/json

{"code":50002,"message":"service overloaded: timed out waiting for a pooled connection","data":null}
```

### 8.5.4 池大小怎么定

池大小不是越大越好，也不是简单等于 worker 数。用 Little 定律估算：

```text
并发查询数 L ≈ 每秒查询数 λ × 单次查询平均耗时 W
```

例如单实例 1000 QPS、平均查询 5ms，则平均并发约 5；再考虑峰值系数 3，池大小 15 左右即可。还要满足：

```text
单实例 max_connections × 实例数 < 数据库 max_connections - 运维/迁移预留
```

数据库的 `max_connections` 是所有实例共享的硬上限；每个实例都配 10，扩到 20 个副本就是 200 条连接，很容易耗尽数据库的连接数。常见做法：

- `max_connections` 按“单实例峰值并发查询”设置，不按 worker 数设置。
- `min_connections` 不大于 `max_connections`，只预热关键实例；预热过多会长期占用数据库连接。
- `acquire_timeout` 要小于上游请求超时，让池等待变成可控的 503，而不是导致整个请求链超时。
- `idle_timeout` 应小于数据库/代理的空闲超时（如 PostgreSQL 的 `idle_session_timeout`、PgBouncer 的 `server_idle_timeout`），避免借到已被服务端关闭的连接。
- `max_lifetime` 用于 DNS 变更、主从切换、凭据轮换；没有它，长连接可能永远连在旧实例上。
- `test_before_acquire` 能发现失效连接，但每次借出多一次往返；网络稳定且已有健康检查时可以评估关闭。

当实例数很多时，在应用和数据库之间加 PgBouncer 之类的连接池代理，把“每实例池”收敛成共享池；此时应用侧 `max_connections` 要按代理的连接上限重新计算。

## 8.6 常见坑：锁跨 `.await` 与 `select!` 取消安全

### 8.6.1 `Mutex` vs `RwLock` 跨 `.await`

Rust 的同步锁 guard 不是 `Send`。把 `std::sync::MutexGuard` 持有到 `.await` 之后，handler 的 future 就不再满足 `Send`，编译器会报：

```text
future cannot be sent between threads safely
```

原因很直接：guard 绑定在获取它的线程上，任务被工作窃取到另一个 worker 后不能安全释放。解决办法有两种：

1. 临界区不含 `.await`，用完立刻 drop guard；
2. 需要跨 `.await` 时用 `tokio::sync::Mutex` / `RwLock`，它们的 guard 是 `Send`。

示例同时演示两种：

```rust
{{#include ../../examples/ch08-concurrency/src/pitfalls.rs:lock_demo}}
```

第一段用 `std::sync::Mutex`，只做一次自增；第二段用 `tokio::sync::Mutex`，guard 跨越 20ms 睡眠。并发请求的日志会变成：

```text
["enter", "leave", "enter", "leave"]
```

第二组 `enter/leave` 不会出现在第一组中间，说明锁确实串行化了。这也是代价：`tokio::sync::Mutex` 持有期间其他请求都在等锁，吞吐下降。选型原则：

| 场景                                  | 推荐                              |
| ------------------------------------- | --------------------------------- |
| 临界区只有几次内存操作，不含 `.await` | `std::sync::Mutex`（更快）        |
| 读多写少，guard 需要跨 `.await`       | `tokio::sync::RwLock`             |
| 写操作需要跨 `.await`，读写都频繁     | `tokio::sync::Mutex` 或缩小临界区 |
| 读路径极热、写路径很少                | `ArcSwap`（Ch 7）                 |

另外两条规则：不要按不同顺序获取多把锁，否则会死锁；不要在持有锁时做网络 IO 或 `spawn_blocking`，临界区会被拉长到不可控。

### 8.6.2 `select!` 的取消安全

`tokio::select!` 同时轮询多个分支，第一个完成的分支胜出，其他分支的 future 被丢弃。被丢弃的 future 是否“取消安全”（cancel safe），取决于它内部是否保存了无法回滚的进度。

示例用一个 `mpsc` 通道演示安全的情况：

```rust
{{#include ../../examples/ch08-concurrency/src/pitfalls.rs:select_demo}}
```

`recv()` 在定时器分支胜出时被丢弃，但通道里的消息不会丢；最终 `received` 仍然是 `[0, 1, 2, 3, 4]`。`mpsc::Receiver::recv` 的文档明确保证 cancel safe。

反例是 `AsyncReadExt::read_exact`：

```rust
{{#include ../../examples/ch08-concurrency/src/pitfalls.rs:read_exact_test}}
```

第一次尝试读走 2 个字节后等待剩余 2 个字节，被 20ms timeout 取消；第二次重新 `read_exact` 时，流里已经没有那 2 个字节了，所以再次超时。正确做法是用 cancel-safe 的 `read` / `read_buf` 自己维护缓冲区，或者把整个读取过程放进一个不会被取消的任务。

常见 future 的取消安全：

| Future                            | 取消安全 | 说明                         |
| --------------------------------- | -------- | ---------------------------- |
| `tokio::time::sleep`              | 是       | 丢弃后不再触发               |
| `mpsc::Receiver::recv`            | 是       | 消息不会丢                   |
| `tokio::sync::Mutex::lock`        | 是       | 取消时不会留下已加锁的 guard |
| `JoinHandle`                      | 是       | 丢弃只 detach，任务继续运行  |
| `AsyncReadExt::read` / `read_buf` | 是       | 保证没有数据被读走           |
| `AsyncReadExt::read_exact`        | 否       | 可能已经读入部分数据         |
| `AsyncWriteExt::write_all`        | 否       | 可能已经写出部分数据         |

`select!` 还有一个调度细节：默认随机选择就绪分支，`biased;` 让它按书写顺序优先。示例用 `biased` 优先处理消息，避免定时器分支在消息就绪时仍然先完成。

### 8.6.3 丢弃 `JoinHandle` 不等于取消任务

`tokio::spawn` 返回的 `JoinHandle` 被丢弃时，任务继续运行，只是没人接收结果和 panic。示例测试用 `select!` 丢弃 handle，80ms 后计数器仍然加一：

```rust
{{#include ../../examples/ch08-concurrency/src/pitfalls.rs:join_handle_test}}
```

如果任务必须在停机时结束，用 `CancellationToken` 显式取消，再用 `TaskTracker` 等待；不要依赖 drop handle。

## 8.7 更多常见坑

1. **在 handler 里调用 `std::thread::sleep`、同步文件 IO 或阻塞客户端**。worker 被占满后，定时器、健康检查、其他请求都会延迟。用 `tokio::time::sleep`、`tokio::fs` 或 `spawn_blocking`。
2. **把 `spawn_blocking` 当无限容量的后台队列**。blocking 池默认最多 512 个线程，队列无界；每个请求都提交长任务会耗尽线程和内存。用信号量或 `ConcurrencyLimitLayer` 做准入。
3. **直接在 async handler 里调用 `rayon::ThreadPool::install`**。`install` 会阻塞调用线程直到闭包完成，等于让 tokio worker 执行阻塞的 rayon 调用；必须包在 `spawn_blocking` 里。
4. **以为超时会终止阻塞任务**。`TimeoutLayer` 和 `tokio::time::timeout` 只丢弃 future；`spawn_blocking` 里的闭包、同步 IO 会继续执行。需要取消时在闭包内部检查原子标记或 token。
5. **在 `select!` 里使用非取消安全的 future**。`read_exact`、`write_all` 可能在取消前已经处理了部分数据；改用 `read` / `read_buf`，或把操作放进独立任务。
6. **丢弃 `JoinHandle` 后以为任务被取消**。丢弃只是 detach；任务会继续运行，panic 也不会被观察到。需要生命周期管理时用 `TaskTracker` 或 `JoinSet`。
7. **忘记把 `CancellationToken` 传进后台任务**。根 token 取消后，没持有克隆的任务不会感知；在创建任务时克隆 token，并在循环/IO 前后检查。
8. **`TaskTracker::close` 之后继续 spawn**。`close` 只让 `wait` 可以在任务归零后完成，并不阻止新任务；必须先停止接收请求，再关闭 tracker。
9. **池大小按 worker 数配置**。数据库连接是 IO 资源，不是 CPU 资源；按峰值并发查询和数据库上限计算，并给所有副本留出总量余量。
10. **在 `Drop` 里做阻塞清理**。future 被取消时会执行局部变量的 `Drop`；如果 `Drop` 里同步 flush 磁盘或关闭网络连接，仍然会阻塞 worker。把清理逻辑显式放到 `spawn_blocking` 或停机流程里。
11. **在异步上下文里调用 `Handle::block_on`**。在 runtime 内部调用 `block_on` 会 panic 或死锁；需要同步等待时用 `spawn_blocking`，不要在 worker 上等待另一个 future。
12. **给全局 Router 加 `LoadShedLayer` 后无法编译**。`LoadShedLayer` 的错误类型不是 `Infallible`，`axum::serve` 不接受；用 `HandleErrorLayer` 映射成 503，或改成在 handler 内用信号量快速失败。

最后说明一个容易被忽略的边界：`Query<T>` 反序列化失败发生在进入 handler 之前，axum 默认返回纯文本 400；本章示例为了聚焦并发，没有自定义 `Query` 的 rejection。需要统一信封时，按 Ch 5 的提取器错误处理方式实现 `FromRequestParts` 或包装提取器。

## 8.8 小结

> **运行时**：tokio 多线程 runtime 用固定数量的 worker 调度大量任务；任务只在 `.await` 或显式让出时切换，阻塞调用会占住 worker。worker 数默认等于逻辑 CPU 数，blocking 池与 rayon 池是两条独立的执行通道。

> **阻塞分流**：CPU 密集或同步 IO 用 `spawn_blocking` 移出 worker；可并行的 CPU 计算再进入 rayon 专用池。`spawn_blocking` 不会因取消而停止，blocking 队列无界，必须配合准入控制。

> **背压**：`ConcurrencyLimitLayer` 用排队限制并发，`RequestGate` 用信号量 + 超时快速失败，`TimeoutLayer` 给路由设预算并取消 future。超时响应默认是空体 408，需要信封时在 handler 内处理。

> **优雅停机**：`with_graceful_shutdown` 停止接收新连接并等待在途请求；`CancellationToken` 把取消信号传给后台任务；`TaskTracker::close + wait` 与连接池 `close + drain` 负责收尾。停机预算要覆盖最长请求、任务收尾、池排空和 flush。

> **连接池与锁**：池大小的依据是并发查询数与数据库总连接上限，不是 worker 数；`max_connections`、`acquire_timeout`、`idle_timeout`、`max_lifetime` 各有独立作用。锁的 guard 跨 `.await` 要改用 `tokio::sync`，但会串行化临界区；`select!` 只应使用取消安全的 future。

下一章进入数据库实战：把 8.5 的池参数落到 sqlx `PgPoolOptions`，用迁移、`query!` 离线宏、事务和分页把 `realworld` 的数据层搭起来。本章的 `ConnectionGate` 会被 `PgPool` 替换，`CancellationToken` 会继续用于事务取消与停机排空。

## 8.9 习题

1. 基础题：分别用 `WORKER_THREADS=1`、`2`、`4` 启动服务，运行 `scripts/bench.sh` 的 `sync` 模式，记录吞吐与 p95。解释 worker 数增加时曲线为什么不是线性的。
2. 基础题：把 `Mode::Sync` 分支改成 `tokio::task::yield_now().await` 后再计算，观察并发 8 时的 p95。说明 `yield_now` 能改善什么、不能解决什么。
3. 进阶题：给 `/demo/semaphore` 增加按租户限流：从 `X-Tenant-Id` 读取租户，用一个 `tokio::sync::Mutex<HashMap<String, Arc<Semaphore>>>` 保存每个租户的信号量。要求没有租户头时使用默认租户，并补测试证明两个租户互不影响。
4. 进阶题：实现一个返回统一信封的超时中间件：用 `tokio::time::timeout` 包住 handler 的业务 future，超时返回 `{code: 50003, message: "request timeout", data: null}` 与 504。对比它与 `TimeoutLayer` 的 408 空响应在客户端处理上的差异。
5. 进阶题：给 `/demo/slow` 增加 `mode=cancel` 查询参数：`mode=cancel` 时用 `select!` 同时等待 `sleep` 与 `shutdown.cancelled()`，停机时提前返回 `status = "cancelled"`；默认模式保持现在的“在途请求完成”。补两个测试分别锁定两种行为。
6. 进阶题：给 `TaskTracker` 增加一个 `/debug/tasks` 接口，返回 `tracker.len()` 与 `tracker.is_closed()`；在 `drain` 前后各读一次，验证任务数归零。思考为什么 `len()` 不能替代 `wait()`。
7. 思考题：某服务单实例峰值 3000 QPS，数据库查询平均 4ms，部署 8 个副本，数据库 `max_connections = 200`。用 Little 定律估算每实例池大小，并说明还要考虑哪些因素（峰值系数、慢查询、迁移、PgBouncer）。
8. 思考题：`spawn_blocking` 里的任务被 timeout 取消后仍在运行。设计一个可取消的 CPU 任务：用 `Arc<AtomicBool>` 或 `CancellationToken` 在循环中检查取消，并说明检查频率与吞吐之间的取舍。
9. 思考题：`select!` 的 `biased` 与默认随机模式分别适合什么场景？如果两个分支都持续就绪，默认模式能提供什么保证，`biased` 又可能带来什么问题？
10. 进阶题：实现第二次 SIGTERM 强制退出：第一次信号取消 token 并开始排空，第二次信号直接调用 `std::process::exit(130)`。说明为什么不能在第一次信号就强制退出，以及如何避免测试环境误杀进程。

## 本章对应代码路径

- `examples/ch08-concurrency/src/main.rs`：8.1 的 runtime 构建、8.4 的 `serve` + 优雅停机、环境变量解析
- `examples/ch08-concurrency/src/runtime.rs`：8.1 的 `/debug/runtime` 指标（1 个测试）
- `examples/ch08-concurrency/src/blocking.rs`：8.2 的三种执行模式、素数计算与 `loadgen` 基准（5 个测试）
- `examples/ch08-concurrency/src/limits.rs`：8.3 的 `RequestGate`、并发限制、超时取消（4 个测试）
- `examples/ch08-concurrency/src/shutdown.rs`：8.4 的 `CancellationToken`、`TaskTracker`、信号处理与排空（4 个测试）
- `examples/ch08-concurrency/src/pool.rs`：8.5 的池参数、`ConnectionGate`、借出/归还/排空（6 个测试）
- `examples/ch08-concurrency/src/pitfalls.rs`：8.6 的锁跨 `.await`、`select!` 取消安全、`read_exact` 反例（5 个测试）
- `examples/ch08-concurrency/src/error.rs`：本章裁剪版 `AppError` 与错误码映射（2 个测试）
- `examples/ch08-concurrency/src/lib.rs`：`AppState`、`app()` 路由组装与整体测试（3 个测试）
- `examples/ch08-concurrency/src/bin/loadgen.rs`：标准库实现的并发 HTTP 压测器
- `examples/ch08-concurrency/scripts/bench.sh`：8.2.5 的三模式对比脚本
- `examples/ch08-concurrency/README.md`：运行方式、路由表、curl 与停机示例
- `src/part2/ch08-concurrency.md`：本章书稿
