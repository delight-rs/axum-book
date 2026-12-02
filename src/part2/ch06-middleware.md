# Ch 6 中间件与 tower 服务模型

> **本章目标**：理解"为什么 Axum 的一切都是 tower `Service`"。读完这一章，你能解释中间件（middleware）在 axum 里的工作机制，能配置 tower-http 全家桶（日志、CORS、压缩、请求 ID、超时、panic 兜底），能自己写 `from_fn` 中间件和手写 `Layer`（限流雏形），并且知道全局层、路由层、嵌套层分别该怎么挂、顺序陷阱怎么避。
>
> 上一章我们把响应与错误处理统一收口到 `ApiResponse<T>` 信封和 `AppError` 上，并在结尾预告："请求在到达 handler 之前，还会经过一层层 `Layer` 的前置与后置处理"。本章就来兑现这句话：先讲清 tower 的 `Service` / `Layer` 模型（这是"为什么 axum 这样设计"的根），再逐个介绍 tower-http 提供的现成中间件，最后动手写自己的中间件。此后 Ch 7 到 Ch 20 的每个示例都会大量使用本章建立的中间件知识。

## 6.1 一切皆 Service：tower 的服务模型

### 6.1.1 心智模型：Router 是一台"请求加工机"

第 2、3 章里，`Router` 负责把请求路由到 handler。你有没有想过：`Router` 在类型系统里到底是什么？它和 handler、中间件、`axum::serve` 之间又是什么关系？

答案是：**它们都是 tower 的 `Service`（服务）**。tower 是 Rust 异步生态里一个极简的服务抽象库，只定义了一个核心 trait：

```rust
// 签名示意：tower::Service 的核心定义
pub trait Service<Request> {
    type Response;
    type Error;
    type Future: Future<Output = Result<Self::Response, Self::Error>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>>;
    fn call(&mut self, req: Request) -> Self::Future;
}
```

用流水线的类比来建立直觉：一个 `Service` 就是流水线上的一个工位——从上游接收请求，处理后吐出响应。trait 的三个部分各司其职：

- `type Response` / `type Error` / `type Future`：这个工位的"产出规格"。它处理完请求后，异步地（`Future`）返回 `Result<Response, Error>`。
- `call`：真正"加工"的方法。传入请求，返回一个尚未完成的 `Future`，由调用方去 `poll`。
- `poll_ready`：**就绪检查**。tower 把"能不能接受新请求"和"怎么处理请求"拆成两步，为背压（backpressure，上游请求太快时让上游等一等）留出空间。绝大多数服务（包括 `Router` 和 handler）没有前置条件，直接返回 `Poll::Ready(Ok(()))`；像连接池、限流器这类中间件才需要在这里排队。

axum 的 `Router` 实现了 `Service<Request>`，`axum::serve` 也接受任何满足约束的 `Service`。所以本书第 2 章那句"把 `app` 交给 `axum::serve`"，本质上就是"把一个 tower 服务挂到 TCP 监听器上"。

`Service` 可以直接调用，不需要真的开一个端口。第 5 章测试里用过的 `tower::ServiceExt::oneshot` 就是这个用法——本章示例的测试 `router_is_a_tower_service` 再次演示：构造一个 `Request`，对 `app()` 调用 `oneshot`，就能拿到完整响应。**"Router 是一个 Service"不是修辞，是可以在代码里直接使用的类型事实。**

### 6.1.2 Layer：给服务套上"包装壳"

有了 `Service`，中间件就有了统一的表达方式：**中间件就是 `Layer`（层）**——一个"服务工厂的包装器"：

```rust
// 签名示意：tower::Layer 的核心定义
pub trait Layer<S> {
    type Service;
    fn layer(&self, inner: S) -> Self::Service;
}
```

`Layer` 接受一个内层服务，返回一个新的外层服务。新的服务在 `call` 里先做自己的事，再调用内层，最后（可选地）处理响应——这就是常说的"洋葱模型"：请求一层层剥进去，响应一层层剥出来。

```mermaid
flowchart LR
  A[请求] --> L1[TraceLayer 前置]
  L1 --> L2[Auth 中间件 前置]
  L2 --> R[Router 匹配路由]
  R --> H[handler]
  H --> L2b[Auth 后置]
  L2b --> L1b[Trace 后置]
  L1b --> O[响应]
```

要点有三个：

1. **中间件不修改 Router 本身**。`.layer(l)` 返回的是一个"包了一层新壳"的新 Router，原来那个不变。
2. **包装发生在编译期**。每一层都是泛型嵌套出的新类型，没有运行时的反射或动态派发开销（除非中间件自己引入）。
3. **壳是逐连接克隆的**。`axum::serve` 每接受一个 TCP 连接，就克隆一份完整的服务链去处理它。这决定了中间件想共享状态时，必须把状态放在 `Layer`（或共享指针）里——6.4 会展开讲。

axum 对挂在 Router 上的中间件有一组硬性约束（`Router::layer` 的签名要求）：`Layer` 必须 `Clone + Send + Sync + 'static`，产出的服务必须实现 `Service<Request>` 且 `Clone + Send + Sync`，响应实现 `IntoResponse`，错误类型能转换成 `Infallible`（中间件本身不允许失败，失败要用响应表达），`Future` 是 `Send` 的。你写的中间件只要满足这些约束，就能挂上去；绝大多数中间件的错误类型就是 `Infallible`。

### 6.1.3 axum::serve 只认 tower Service

"一切皆 Service"最有力的证据：一个完全不依赖 axum、手写的 `Service`，也能直接交给 `axum::serve` 运行。看 `service_model.rs` 里的 `HelloService`：

```rust
{{#include ../../examples/ch06-middleware/src/service_model.rs:hello_service}}
```

它不路由、不解析路径参数，只把请求路径原样拼进响应体。`poll_ready` 直接返回 `Ready(Ok(()))`，`call` 返回一个 `Ready` future——这是最简单也最典型的实现方式。

要让 `axum::serve` 接受它，还需要一个"连接工厂"实现。`axum::serve` 的第二个参数实际上是个 make-service：监听器每收到一个 TCP 连接，就调用它一次，得到处理该连接的服务实例。`Router<()>` 在 axum 内部就是这么做的（源码里 `impl Service<IncomingStream> for Router<()>` 与下面这段几乎一样）：

```rust
{{#include ../../examples/ch06-middleware/src/service_model.rs:make_service}}
```

`call` 收到一个 `IncomingStream`（进来的 TCP 连接），返回 `self.clone()`——每连接一份独立克隆，这就是前面说的"壳是逐连接克隆的"。

启动壳也简单，`cargo run --bin bare-service`：

```rust
{{#include ../../examples/ch06-middleware/src/bin/bare_service.rs}}
```

```sh
$ curl -i http://127.0.0.1:3001/any/path/you/like
HTTP/1.1 200 OK
content-length: 36

HelloService saw: /any/path/you/like
```

没有 `Router`、没有路由表，`axum::serve` 照样服务。这就是本章标题的含义：axum 的一切（Router、handler、中间件、甚至 `serve` 的服务端）都是 tower `Service`，axum 只是提供了"Web 场景下最好用的那一批实现"。理解了这一点，后面讲中间件就只是"把新壳套到现有服务上"的问题。

## 6.2 tower-http 全家桶

tower 是抽象，tower-http 是官方维护的中间件集合：日志、CORS、压缩、请求 ID、超时、panic 兜底等生产环境的高频需求都有现成实现。axum 选择复用这套生态，而不是自己重写一遍。本节演示六个最常用的中间件，全部挂在 `tower_http_demo()` 这个路由表上：

```rust
{{#include ../../examples/ch06-middleware/src/tower_http_demo.rs:tower_http_demo}}
```

先记住这里的两个约定，后面每小节都会用到：

- `.layer()` 挂在 `get(handler)` 之后，表示"只作用于这一个路由"（6.5 详述）；
- `/rid` 路由上连续调了两次 `route_layer`：**后加的层在外层、先执行**（6.3 详述）。所以 `SetRequestIdLayer` 是外层——请求进来先由它生成请求 ID，再由内层的 `PropagateRequestIdLayer` 把 ID 回写到响应头。

### 6.2.1 TraceLayer：给每个请求开一个"日志档案"

`tracing` 生态用 span（跨度）表示"一段执行区间"。`TraceLayer` 为每个请求创建一个 span，把 HTTP 方法、路径、版本等作为结构化字段挂上去；请求结束时的回调再把状态码、耗时记录进日志。本节示例的全局 TraceLayer 配置在 `lib.rs` 的 `app()` 里：

```rust
{{#include ../../examples/ch06-middleware/src/lib.rs:trace_layer}}
```

三行配置各做一件事：`new_for_http` 创建按 HTTP 语义分类（5xx 算失败）的默认层；`make_span_with` 定制 span 的字段（这里显式把 span 级别提到 `INFO`，默认是 `DEBUG`）；`on_response` 注册响应回调——`span.in_scope` 进入该请求的 span 后，记录一行带 `status` 与 `latency_ms` 字段的日志。

```sh
$ curl http://127.0.0.1:3000/echo
{"code":0,"message":"ok","data":{"greeting":"hello from a layered pipeline"}}
```

服务端日志（默认过滤器 `ch06_middleware=debug,tower_http=info`）：

```text
INFO request{method=GET uri=/echo version=HTTP/1.1}: ch06_middleware: request finished status=200 OK latency_ms=0
```

`request{method=GET uri=/echo ...}` 就是 span 及其字段，`status`、`latency_ms` 是回调里显式记录的字段。404、401、500 的请求同样会留下这样一行，只是 `status` 不同。Ch 17 会在此基础上把 span 和字段接入 OpenTelemetry，让日志可检索、可关联；现在你只需要知道：**给应用挂全局 TraceLayer 是零成本的观测性起点**。

### 6.2.2 CorsLayer：跨域资源共享

浏览器有同源策略（Same-Origin Policy）：`https://a.com` 页面里的 JavaScript 默认不能读 `https://b.com` 接口的响应。CORS（Cross-Origin Resource Sharing，跨域资源共享）就是服务端通过一组响应头，明确声明"允许哪些来源跨域访问我"。`CorsLayer` 负责生成这些头，以及处理浏览器在真正请求之前发出的预检（preflight）`OPTIONS` 请求：

```rust
{{#include ../../examples/ch06-middleware/src/tower_http_demo.rs:cors_layer}}
```

来源在白名单里的普通请求与预检请求：

```sh
$ curl -i -H 'Origin: https://example.com' http://127.0.0.1:3000/cors
HTTP/1.1 200 OK
vary: origin, access-control-request-method, access-control-request-headers
access-control-allow-origin: https://example.com

{"code":0,"message":"ok","data":{"message":"cors ok"}}

$ curl -i -X OPTIONS \
    -H 'Origin: https://example.com' \
    -H 'Access-Control-Request-Method: GET' \
    http://127.0.0.1:3000/cors
HTTP/1.1 200 OK
access-control-allow-methods: GET,POST
access-control-allow-headers: content-type
access-control-allow-origin: https://example.com
```

不在白名单里的来源，不会收到 `access-control-allow-origin` 头——浏览器因此会拦截响应，这个行为由测试 `cors_ignores_unknown_origin` 断言。

### 6.2.3 CompressionLayer：gzip 压缩

HTTP 允许对响应体做内容编码（content encoding）。客户端在 `Accept-Encoding` 头里声明支持哪些算法，服务端据此压缩，客户端再解压。`CompressionLayer` 默认在响应体超过 32 字节时启用 gzip（启用 `compression-gzip` feature 的情况下）：

```sh
$ curl -s -D - -o /dev/null -H 'Accept-Encoding: gzip' http://127.0.0.1:3000/compressed
HTTP/1.1 200 OK
content-type: application/json
vary: accept-encoding
content-encoding: gzip

$ curl -s --compressed http://127.0.0.1:3000/compressed | head -c 120
{"code":0,"message":"ok","data":{"message":"Axum 压缩示例：同一句话重复很多遍，让响应体超过压缩阈值。Axum 压缩示例……
```

`vary: accept-encoding` 告诉缓存"同一个 URL 对不同编码的响应不同，别混用"；`--compressed` 让 curl 自动解压，所以第二行看到的是明文。压缩省带宽、费 CPU，文本类响应收益最大——图片、视频这类已经压缩过的内容不适合再套一层。tower-http 还提供 `Predicate` 接口让你按 Content-Type 或大小精细控制，见官方文档。

### 6.2.4 SetRequestIdLayer + PropagateRequestIdLayer：请求 ID 贯穿

排查问题时，能把同一请求在网关、业务服务、数据库里的日志串起来，靠的是请求 ID（request id）。这两个层配合使用：`SetRequestIdLayer` 在外层，给没有 ID 的请求生成一个 UUID；`PropagateRequestIdLayer` 在内层，把请求头里的 ID 复制到响应头，让客户端也拿到它：

```sh
$ curl -i http://127.0.0.1:3000/rid
HTTP/1.1 200 OK
x-request-id: 6b6ea5bb-42e6-4b3a-bcb9-477a1779a740

{"code":0,"message":"ok","data":{"message":"request id propagated"}}

$ curl -i -H 'x-request-id: client-abc-123' http://127.0.0.1:3000/rid
HTTP/1.1 200 OK
x-request-id: client-abc-123
```

注意第二组输出：如果请求自带 `x-request-id`，`SetRequestIdLayer` 默认**保留**它而不是覆盖——这保证经过多跳调用后 ID 仍是同一串（也可以配置 `overwrite(true)` 强制覆盖）。测试 `request_id_keeps_client_supplied_value` 锁定了这个行为。

### 6.2.5 TimeoutLayer：给处理时间设上限

超过预算的请求直接返回 408，同时内层的 future 会被丢弃（示例里 `tokio::time::sleep` 被取消）：

```rust
{{#include ../../examples/ch06-middleware/src/tower_http_demo.rs:handlers}}
```

`/slow` 的 handler 睡 200ms，而路由上的 `TimeoutLayer` 预算是 100ms：

```sh
$ curl -i http://127.0.0.1:3000/slow
HTTP/1.1 408 Request Timeout
content-length: 0
```

两点注意：408 的响应体是空的，客户端要按状态码处理，别期待统一信封；tower-http 0.6.7 起推荐用 `TimeoutLayer::with_status_code(status, duration)` 代替 `new(duration)`（后者已标记弃用），上面的路由用的就是新写法，状态码可以自定义。超时时间从哪里取、要不要按路由差异化，是 Ch 7 配置管理的题目。

### 6.2.6 CatchPanicLayer：panic 兜底

Rust 的错误处理首选 `Result`（Ch 5 的 `AppError` 就是这条路线），但 bug 难免——数组越界、`unwrap` 到 `None` 都会让任务 panic。默认情况下，一个 handler panic 只会终止它所在的那个请求任务，服务本身不崩；`CatchPanicLayer` 则更进一步，用 `catch_unwind` 把 panic 截获并转成 500 响应：

```sh
$ curl -i http://127.0.0.1:3000/panic
HTTP/1.1 500 Internal Server Error
content-type: text/plain; charset=utf-8

Service panicked
```

服务端日志同时有两行——一行来自标准 panic hook，一行来自 `CatchPanicLayer`：

```text
thread 'tokio-rt-worker' panicked at src/tower_http_demo.rs:108:5:
boom: deliberate panic for CatchPanicLayer demo
ERROR request{method=GET uri=/panic version=HTTP/1.1}: tower_http::catch_panic: Service panicked: boom: deliberate panic for CatchPanicLayer demo
```

它的默认响应体是纯文本、不带业务信封。想让 panic 也返回 `{code, message, data}` 信封，可以给 `CatchPanicLayer::custom` 传一个自定义的 `ResponseForPanic` 实现——本章习题 5 就是这个方向。要反复强调一句：**`CatchPanicLayer` 是最后防线，不是错误处理手段**；能用 `Result` 表达的错误都应该走 `AppError`。

### 6.2.7 全家桶速查

| 中间件                                          | 解决的问题                      | 失败时的表现                             |
| ----------------------------------------------- | ------------------------------- | ---------------------------------------- |
| `TraceLayer`                                    | 每请求日志（span + 结构化字段） | 不拦截，只记录                           |
| `CorsLayer`                                     | 浏览器跨域访问控制              | 不生成 CORS 响应头，浏览器侧拦截         |
| `CompressionLayer`                              | 响应体压缩，省带宽              | 不压缩（谓词不满足或无 Accept-Encoding） |
| `SetRequestIdLayer` + `PropagateRequestIdLayer` | 请求 ID 贯穿                    | 不拦截                                   |
| `TimeoutLayer`                                  | 超时控制                        | 408（状态码可自定义）                    |
| `CatchPanicLayer`                               | panic 转 500 响应               | 500，响应体可定制                        |

tower-http 还有 `ServeDir`（静态文件）、`RequestBodyLimitLayer`（请求体大小限制）、`SetHeaderLayer`、`NormalizePathLayer` 等成员，Ch 14、Ch 18 会用到其中一部分。需要时先查 tower-http 文档，不必手写。

## 6.3 组合与顺序：ServiceBuilder 与顺序陷阱

### 6.3.1 两个组合器，两套顺序约定

多个中间件叠加时，"谁先执行"由层的位置决定。麻烦的是，axum 和 tower 的两套 API 顺序约定**正好相反**。先看用 tower 的 `ServiceBuilder` 组合：

```rust
{{#include ../../examples/ch06-middleware/src/order.rs:order_router}}
```

`ServiceBuilder` 是 tower 提供的组合器，本身也实现 `Layer`，可以整体交给 `Router::layer`。它的约定是：**先加的层在外层、先执行**。这里先加 `a` 后加 `b`，所以执行顺序是 `a → b → handler`。

再看 axum 原生的 `Router::layer` 逐个添加：

```rust
{{#include ../../examples/ch06-middleware/src/order.rs:order_router_via_layer}}
```

这里同样先加 `a` 后加 `b`，执行顺序却是 `b → a → handler`——**`Router::layer`（以及 `route_layer`、`MethodRouter::layer`）的约定是后加的层在外层、先执行**。同一个"先 a 后 b"，两套 API 给出相反的结果，这就是本节标题里的"顺序陷阱"。

| API                                                     | 约定           | 先 a 后 b 的执行顺序 |
| ------------------------------------------------------- | -------------- | -------------------- |
| `tower::ServiceBuilder`                                 | 先加的层在外层 | a → b → handler      |
| `Router::layer` / `route_layer` / `MethodRouter::layer` | 后加的层在外层 | b → a → handler      |

### 6.3.2 用"轨迹"验证谁先执行

顺序问题不能靠猜，要让代码自己说话。示例里两个中间件和一个 handler 共享一份 `Arc<Mutex<Vec<String>>>` 轨迹，各自按执行时机追加记录：

```rust
{{#include ../../examples/ch06-middleware/src/order.rs:tag_middleware}}
```

```rust
{{#include ../../examples/ch06-middleware/src/order.rs:order_handler}}
```

`tag_middleware` 返回的闭包在进入时追加 `<name>-enter`，`next.run(request).await` 返回后再追加 `<name>-exit`；handler 追加 `handler` 并把此刻的轨迹放进响应体。请求 `/order`：

```sh
$ curl http://127.0.0.1:3000/order
{"code":0,"message":"ok","data":{"seen":["a-enter","b-enter","handler"]}}
```

响应体展示的是"请求下行"一侧的顺序：`a` 在外层先进入，`b` 次之，最后到 handler。完整的往返轨迹（含两个后置记录）在测试里断言：

```text
["a-enter", "b-enter", "handler", "b-exit", "a-exit"]
```

对应测试有两个：`service_builder_first_layer_is_outermost`（ServiceBuilder 版本，即上面这条轨迹）和 `router_layer_last_added_is_outermost`（`Router::layer` 版本，轨迹为 `b-enter → a-enter → handler → a-exit → b-exit`）。这套"共享轨迹 + 测试断言"的办法值得抄走：以后每次排错中间件顺序，先写断言再调代码。

```mermaid
flowchart LR
  subgraph 外层
    A[a-enter]
  end
  A --> B[b-enter]
  B --> H[handler]
  H --> B2[b-exit]
  B2 --> A2[a-exit]
```

### 6.3.3 顺序怎么定：三条经验

知道了约定，实战中"谁该在外层"有三条经验：

1. **观测性层放最外层**。`TraceLayer` 在最外层，它量到的时间、看到的请求头才是"真实入口"的。放在内层就测不到更外层中间件的时间。
2. **短路/兜底类层放外层，加工型层放内层**。`TimeoutLayer` 要在内层 future 未完成时提前返回 408 并丢弃它，放外层；`CompressionLayer` 只关心 handler 产出的响应体，放内层。请求 ID 的 `SetRequestIdLayer` 必须包在 `PropagateRequestIdLayer` 外面，否则内层先执行时请求头里还没有 ID。
3. **同一批层，只选一种 API 组合**。ServiceBuilder 和 `Router::layer` 混用是事故高发区。习惯上用 ServiceBuilder 组织"应用级"中间件栈，用 `route_layer` 做路由级裁剪，尽量避免在同一段代码里两种约定交错。

## 6.4 自定义中间件

### 6.4.1 from_fn：把一个异步函数变成中间件

最常见的自研需求是"请求前后各做点事"。axum 的 `middleware::from_fn` 把一个签名为 `async fn(Request, Next) -> Response` 的函数直接变成 `Layer`。示例：统计处理耗时，写进响应头：

```rust
{{#include ../../examples/ch06-middleware/src/custom.rs:latency}}
```

两个参数的职责是固定的：`request` 是当前请求（可读头、可挂扩展），`Next` 是"内层服务的句柄"——它包装了内层 `Service`，`next.run(request)` 等价于调用内层服务的 `call` 并等待其 `Future` 完成。前置处理写在 `next.run` 之前，后置处理写在其后。

```sh
$ curl -i http://127.0.0.1:3000/latency
HTTP/1.1 200 OK
x-latency-ms: 0

{"code":0,"message":"ok","data":{"message":"ok"}}
```

`from_fn` 适合逻辑简单的场景：加个响应头、校验个 token、记个耗时。它有两个边界：函数里放不下"跨请求共享的可变状态"（下一节和 6.6 解决），也表达不了 `poll_ready` 阶段的逻辑（需要手写 `Layer`）。

### 6.4.2 手写 Layer：限流中间件雏形

限流（rate limiting）是生产环境刚需：同一来源每秒 N 次，超出返回 429。我们手写一个固定窗口限流器，完整走一遍 `Layer` + `Service` 的流程。先看 `Layer` 和共享状态：

```rust
{{#include ../../examples/ch06-middleware/src/custom.rs:rate_limit_layer}}
```

三个设计点：

1. **状态放在 `Layer` 里，不放 `Service` 里**。`RateLimitLayer` 持有 `Arc<RateLimitState>`，`layer()` 给每个服务实例发一份 `Arc` 克隆。回忆 6.1.2：服务链会随连接克隆，如果计数状态放在 `Service` 字段里，每个连接各自计数、互不相通，限流形同虚设。`Arc` 保证所有克隆指向同一份计数。
2. **`RateLimitState` 的 `allow` 做固定窗口计数**：`(窗口起点 Instant, 窗口内计数 u64)`。当前时间距窗口起点超过 1 秒就重置窗口并放行；窗口内计数未达上限则计数加一并放行；否则拒绝。锁用 `std::sync::Mutex`——临界区只有两次赋值，同步锁足够，不需要 `tokio::sync::Mutex`；`unwrap_or_else(|poisoned| poisoned.into_inner())` 在锁中毒时恢复数据而不是直接 panic。
3. **`assert!(limit > 0)` 把配置错误挡在启动期**。`limit = 0` 会拒绝所有请求，这种错误越早暴露越好。

再看 `Service` 实现：

```rust
{{#include ../../examples/ch06-middleware/src/custom.rs:rate_limit_service}}
```

`poll_ready` 直接透传给内层服务——限流检查放在 `call` 里，因为 `call` 才携带"这次请求"的上下文。`call` 里先执行 `self.state.allow(self.limit)`：返回 `false` 时构造 `AppError::RateLimited` 并转成响应，用一个立即完成的 boxed future 返回；返回 `true` 时克隆内层服务并调用它的 `call`，把请求传递下去。两个分支的 future 类型不同，所以 `Self::Future` 定义为 `Pin<Box<dyn Future<...> + Send>>` 统一擦除。

拒绝分支走的是 Ch 5 的 `AppError` 体系。本章示例在 `error.rs` 里放了裁剪版 `AppError`（只有 `RateLimited`、`Unauthorized`、`Internal` 三个变体，信封与错误码分段与 Ch 5 完全一致），完整版定义见 Ch 5：

```rust
{{#include ../../examples/ch06-middleware/src/error.rs:app_error}}
```

挂载与验证。`custom_demo()` 把限流层挂给 `/limited`（每秒 3 次），`from_fn` 挂给 `/latency`：

```rust
{{#include ../../examples/ch06-middleware/src/custom.rs:custom_demo}}
```

注意 `.layer(RateLimitLayer::new(3))` 出现在 `/latency` 注册之前——所以它只作用于 `/limited`，这是 6.5 要讲的 `.layer()` 只覆盖"已注册路由"的规则。1 秒内连发 4 个请求：

```sh
$ curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:3000/limited  # 第 1 次
200
$ curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:3000/limited  # 第 2 次
200
$ curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:3000/limited  # 第 3 次
200
$ curl -s http://127.0.0.1:3000/limited                                    # 第 4 次
{"code":20003,"message":"rate limited: limit 3 requests/s exceeded","data":null}
```

第 4 次返回 429 与业务码 `20003`。测试 `rate_limit_allows_up_to_limit_then_denies` 与 `rate_limit_state_is_shared_across_service_clones` 分别断言"前 3 次放行、第 4 次拒绝"和"换一个服务克隆计数仍然共享"。

这个限流器是**雏形**：固定窗口在窗口边界有缺陷——窗口末尾与下一窗口开头的两个请求可以在极短时间内先后放行，实际速率接近上限的两倍；计数只存在单机内存，多实例部署时各自为政；也没有按来源区分。滑动窗口、令牌桶和 Redis 共享计数是 Ch 19 的话题。但它已经完整展示了手写中间件的骨架：`Layer` 持共享状态、`Service` 在 `call` 里做判断、拒绝时走统一错误体系。

## 6.5 作用域：全局、路由级、嵌套

中间件"管多宽"由挂载位置决定。axum 提供三种粒度：

```mermaid
flowchart TB
  subgraph G[全局层 .layer 最后调用]
    subgraph P[路由级 .layer / route_layer]
      R1[/ping]
      R2[/limited]
    end
    subgraph N[嵌套 Router /admin]
      R3[/admin/dashboard]
    end
  end
```

1. **全局**：在所有 `merge` 之后调用 `.layer(l)`，覆盖全部路由。本章的 `TraceLayer` 就是这么挂的。
2. **路由级**：`get(h).layer(l)` 只作用于这一个路由；`route_layer(l)` 作用于当前 Router 里**已注册**的全部路由。
3. **嵌套**：先构造一个带 `route_layer` 的子 Router，再用 `nest` 挂到指定前缀下，实现对"一组路径"的成片保护。

6.5 的示例是鉴权中间件 + 嵌套路由：

```rust
{{#include ../../examples/ch06-middleware/src/scopes.rs:require_auth}}
```

```rust
{{#include ../../examples/ch06-middleware/src/scopes.rs:scopes_demo}}
```

`admin` 子 Router 先注册 `/dashboard`，再 `route_layer(from_fn(require_auth))`，于是 `admin` 里的全部路由都要求 `Authorization: Bearer admin-token`；外层 Router 的 `/ping` 不受影响。请求结果：

```sh
$ curl http://127.0.0.1:3000/ping
{"code":0,"message":"ok","data":{"scope":"public"}}

$ curl -i http://127.0.0.1:3000/admin/dashboard
HTTP/1.1 401 Unauthorized

{"code":30001,"message":"unauthorized: missing or invalid bearer token","data":null}

$ curl -H 'Authorization: Bearer admin-token' http://127.0.0.1:3000/admin/dashboard
{"code":0,"message":"ok","data":{"scope":"admin"}}
```

被拒绝时服务端日志同时留下两行——中间件自己的 `ERROR`（`AppError::into_response` 里记录的）和 TraceLayer 的 `INFO`：

```text
ERROR ch06_middleware::error: request rejected by middleware error=unauthorized: missing or invalid bearer token
INFO request{method=GET uri=/admin/dashboard version=HTTP/1.1}: ch06_middleware: request finished status=401 Unauthorized
```

### 6.5.1 顺序陷阱：route_layer 只覆盖"之前"的路由

`.layer()` / `route_layer()` 都只作用于调用**之前**已注册的路由——之后加的路由不会被覆盖。这既是特性（可以精确裁剪），也是坑：

```rust
{{#include ../../examples/ch06-middleware/src/scopes.rs:route_layer_trap}}
```

`/guarded` 在 `route_layer` 之前注册，受保护；`/open` 在其后注册，不受保护。测试 `route_layer_only_guards_earlier_routes` 断言：`/guarded` 无令牌返回 401，`/open` 直接 200。把 6.4 的 `custom_demo()` 重读一遍，那里 `.layer(RateLimitLayer::new(3))` 没罩住后注册的 `/latency`，是同一个规则在起作用。

### 6.5.2 layer 与 route_layer 的差异

两者还有一个细微差别：`Router::layer` 会**同时**作用于 fallback（未匹配路由时的兜底处理器），`route_layer` 不会。绝大多数情况下 fallback 返回 404、没有敏感逻辑，差异无感；但如果你用 fallback 服务 SPA 前端或反向代理，就要注意这点。

| 挂载方式                              | 覆盖范围                    | 作用于 fallback |
| ------------------------------------- | --------------------------- | --------------- |
| `Router::layer(l)`                    | 调用前已注册的全部路由      | 是              |
| `Router::route_layer(l)`              | 调用前已注册的全部路由      | 否              |
| `get(h).layer(l)` / `.route_layer(l)` | 单个路由（该 MethodRouter） | 否              |

选择口诀：**看"谁需要它"。**只有个别路由需要（鉴权、限流、超时差异化）→ 路由级；所有请求都需要（日志、请求 ID、压缩）→ 全局。

## 6.6 带状态的中间件：from_fn_with_state

6.4.1 说过 `from_fn` 放不下跨请求共享的状态。`from_fn_with_state` 补上这一块：它把一份状态交给中间件函数里的 `State` 提取器（extractor），闭包每次执行都拿到同一份状态的克隆。示例状态是一个全局请求计数器：

```rust
{{#include ../../examples/ch06-middleware/src/state_mw.rs:app_state}}
```

```rust
{{#include ../../examples/ch06-middleware/src/state_mw.rs:count_requests}}
```

`Arc<AtomicU64>` 两个成员缺一不可：`Arc` 让"每连接一份"的服务克隆共享同一份计数（与 6.4.2 把 `Arc` 放进 `Layer` 是同一思路，`from_fn_with_state` 内部就是把状态存在 `FromFnLayer` 里）；`AtomicU64` 提供无锁的自增（fetch_add）与读取（load），比 `Mutex<u64>` 更轻。中间件用 `fetch_add(1, Ordering::Relaxed)` 先自增再取值，得到"本次请求的序号"，写进 `x-request-count` 响应头。

handler 侧通过闭包捕获同一个 `Arc`，把当前计数读进响应体：

```rust
{{#include ../../examples/ch06-middleware/src/state_mw.rs:state_demo}}
```

连续两次请求：

```sh
$ curl -s -D - -o /dev/null http://127.0.0.1:3000/count | grep -i x-request-count
x-request-count: 1
$ curl -s http://127.0.0.1:3000/count
{"code":0,"message":"ok","data":{"seen":2}}
```

第一次请求的响应头是 `1`，第二次请求的响应体是 `2`——中间件先自增，handler 后读取，看到的是同一个计数器的连续值。测试 `state_is_shared_between_middleware_and_handler` 断言了这两个数字，以及"第二次请求用的是另一个服务克隆"仍然共享计数。

关于状态的放置，本章已经出现三种形态，值得并排总结：

| 场景                         | 状态放哪里                               |
| ---------------------------- | ---------------------------------------- |
| `from_fn` 闭包捕获           | 闭包捕获的 `Arc`（手动共享）             |
| 手写 `Layer`（6.4）          | `Layer` 结构体里的 `Arc<State>`          |
| `from_fn_with_state`（本节） | `FromFnLayer` 内部的 `state`（框架托管） |

三者殊途同归：**状态必须挂在 `Layer` 这一层，随克隆共享**。本章只讲了中间件侧的状态；handler 侧的 `State<T>` 提取器、`Router::with_state` 注入、`RwLock` / `ArcSwap` 等内部可变性选型，是下一章（Ch 7 应用状态与配置管理）的主题——届时会把这个计数器升级成真正的配置与连接池。

## 6.7 常见坑

1. **模块名遮蔽外部 crate 名**。给模块起名 `tower_http`（文件名 `tower_http.rs`）后，同文件里 `use tower_http::trace` 会解析到自己的模块而不是外部 crate，报"could not find `trace` in `tower_http`"。命名避开依赖名，或用绝对路径 `::tower_http::...` 显式指向外部 crate。本章示例的 6.2 模块就叫 `tower_http_demo`，正是为了绕开这个坑。
2. **ServiceBuilder 与 Router::layer 顺序约定相反**。前者先加的层在外层，后者后加的层在外层。混用两套 API 是中间件顺序 bug 的头号来源；不确定时用 6.3.2 的"轨迹 + 测试"办法验证。
3. **在 `.layer()` 之后继续注册路由**。`.layer()` / `route_layer()` 只覆盖调用前已注册的路由，之后注册的不会套上这层。全局层务必放在所有 `merge` 之后。
4. **把共享状态放在 `Service` 而不是 `Layer` 里**。服务实例随连接克隆，状态放在 `Service` 字段会导致每个连接各持一份，限流、计数全部失效。
5. **给错误类型是 `Infallible` 的中间件用 `MethodRouter::layer` 链式叠加**。链上第二个 `.layer()` 可能报 E0283 类型推断错误（`Infallible` 能转换成任意错误类型，推断无法唯一确定）。改用 `route_layer` 逐个添加——它要求错误类型保持不变，恰好匹配。本章 `/rid` 路由就是因此用了 `route_layer`。
6. **`CorsLayer` 传单个 `HeaderValue` 给 `allow_origin`**。tower-http 把常量 origin 当作"对所有请求都返回该值"，不做来源校验；需要真校验要用 `AllowOrigin::list([...])`。本章示例用的就是 list 变体。
7. **把 panic 当错误处理用**。`CatchPanicLayer` 保证服务不因单个请求的 panic 出乱子，但 panic 响应是 500 纯文本，日志也只有残缺上下文。业务可预期的失败一律走 `Result` + `AppError`。
8. **在中间件里做重操作或阻塞调用**。中间件的 `call` 在异步任务里执行，`std::thread::sleep` 这类阻塞会把整个 worker 线程卡住；耗时 CPU 任务要 `spawn_blocking`（Ch 8）。同步锁的临界区也要保持极小（6.4.2 的两行赋值就是范例）。

## 6.8 小结

本章的核心可以压缩成三句话：

> **axum 的一切都是 tower `Service`：Router、handler、中间件都实现 `Service<Request>`，`axum::serve` 接受任何满足约束的 `Service`；中间件是 `Layer`——把内层服务包装成新的外层服务。**
>
> **tower-http 提供生产级现成中间件：`TraceLayer` 记每请求日志，`CorsLayer` 管跨域，`CompressionLayer` 做 gzip，`SetRequestIdLayer` + `PropagateRequestIdLayer` 贯穿请求 ID，`TimeoutLayer` 上超时保险，`CatchPanicLayer` 做 panic 兜底。**
>
> **顺序与作用域靠两条规则：ServiceBuilder 先加在外层、`Router::layer` 后加在外层；`.layer()` / `route_layer()` 只覆盖调用前已注册的路由，全局层放最后。自研中间件优先 `from_fn`，需要状态用 `from_fn_with_state` 或手写 `Layer`（状态放 `Layer` 里随 `Arc` 共享）。**

从下一章开始，中间件会成为每章的默认配置而非话题：Ch 7 把状态、配置接入中间件，Ch 8 深入 `poll_ready` 与并发，Ch 10 用本章的鉴权雏形换成真正的 JWT 认证，Ch 17 把 TraceLayer 升级成 OpenTelemetry。

## 6.9 习题

1. 基础题：写出 `Service` trait 的两个方法，各用一句话说明职责。为什么 `Router` 可以直接交给 `axum::serve`，而一个手写的 `Service` 需要额外实现 `Service<IncomingStream>`？
2. 基础题：给 `/echo` 挂一个 `from_fn` 中间件，向响应添加 `x-powered-by: axum-book` 头。用 curl 验证，并仿照 `latency` 的写法说明 `Next` 参数的作用。
3. 进阶题：把 6.4.2 的固定窗口限流改成"滑动窗口"实现——把 `(窗口起点, 计数)` 换成"最近 N 次放行时间戳的 `VecDeque`"，每次 `allow` 先弹出窗口外的旧时间戳再判断。保持原有两个测试通过，并补一个覆盖窗口边界的测试说明改进点。
4. 进阶题：用 `ServiceBuilder` 组合 `TraceLayer` 和一个自定义 `from_fn` 中间件挂到 `/order` 上，先判断"谁先执行"，再仿照 6.3.2 写轨迹测试锁定结论。
5. 思考题：`CatchPanicLayer` 的默认 panic 响应为什么是纯文本 500 而不是 `{code, message, data}` 信封？如果项目要求 panic 也走统一信封，你打算在哪里、怎么实现？（提示：`CatchPanicLayer::custom` 与 `ResponseForPanic`。）
6. 思考题：一个"记录请求体大小"的中间件应该挂在压缩层的哪一侧？一个"给所有响应加安全头"的中间件呢？说明判断依据。

## 本章对应代码路径

- `examples/ch06-middleware/src/service_model.rs`：6.1 的 `HelloService`（手写 `Service` 与 make-service 实现）
- `examples/ch06-middleware/src/bin/bare_service.rs`：6.1 的 curl 演示（裸 `Service` 直接服务）
- `examples/ch06-middleware/src/tower_http_demo.rs`：6.2 的 tower-http 全家桶（含 8 个测试）
- `examples/ch06-middleware/src/order.rs`：6.3 的 `ServiceBuilder` / `Router::layer` 顺序演示（轨迹 + 2 个测试）
- `examples/ch06-middleware/src/custom.rs`：6.4 的 `from_fn` 延迟统计与手写 `RateLimitLayer` / `RateLimitService`（3 个测试）
- `examples/ch06-middleware/src/scopes.rs`：6.5 的鉴权中间件、嵌套路由与 `route_layer` 顺序陷阱（4 个测试）
- `examples/ch06-middleware/src/state_mw.rs`：6.6 的 `from_fn_with_state` 带状态中间件（1 个测试）
- `examples/ch06-middleware/src/error.rs`：本章裁剪版 `AppError` 与响应信封（完整版见 Ch 5）
- `examples/ch06-middleware/src/lib.rs`：`app()` 组装、全局 `TraceLayer` 与 3 个整体测试
- `examples/ch06-middleware/src/main.rs`：启动壳与日志初始化
- `examples/ch06-middleware/README.md`：运行方式、路由表与 curl 示例
- `src/part2/ch06-middleware.md`：本章书稿
