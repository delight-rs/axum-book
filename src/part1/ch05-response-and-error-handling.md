# Ch 5 响应与错误处理

> **本章目标**：建立全书统一的响应与错误体系。读完这一章，你能解释 handler 的返回值如何变成 HTTP 响应，能设计带错误码分段、错误分类与错误链的 `AppError`，并让错误在日志里保留完整来源。
>
> 上一章我们把「从请求里取值」抽象成提取器（Extractor），它的失败通过 `Rejection: IntoResponse` 直接变成响应。但那时我们手写了一个临时的 `ExtractError`，响应信封也只在局部使用。本章把响应构造与错误处理统一收口：定义全书的 `ApiResponse<T>` 信封和 `AppError` 错误类型，此后 Ch 6 到 Ch 20 的所有示例都复用这一套。

## 5.1 `IntoResponse` 与响应构造

### 5.1.1 handler 的返回值也要「过一道关卡」

第 2、3 章里，handler 有时返回 `String`，有时返回 `Json<T>`，有时返回 `(StatusCode, T)`。为什么这些类型都能当返回值？因为它们背后是同一个 trait：

```rust
// 签名示意：axum 中 IntoResponse 的真实定义
pub trait IntoResponse {
    fn into_response(self) -> Response;
}
```

`IntoResponse` 翻译成中文是「响应转换」，它的职责是把一个值转换成 HTTP 响应（`Response`）。axum 对 handler 的约束只有一条：**返回值必须实现 `IntoResponse`**。handler 执行结束后，axum 调用 `into_response`，把返回值转成 `Response`，再写回网络。

```mermaid
flowchart LR
  H[handler 返回值] --> I[into_response]
  I --> R[Response]
  R --> N[写回网络]
```

这条链路里最关键的是 `Response`：它是 hyper 的最终响应类型，包含状态码、响应头、响应体三部分。`IntoResponse` 让你不必手动构造 `Response`，而是用更自然的类型（字符串、JSON 结构体、元组）表达返回值。

axum 为许多类型预置了 `IntoResponse` 实现：

| 返回值类型                                       | 说明                            |
| ------------------------------------------------ | ------------------------------- |
| `String` / `&'static str`                        | `text/plain` 纯文本，状态码 200 |
| `Json<T>`（`T: Serialize`）                      | `application/json`，状态码 200  |
| `Html<T>`                                        | `text/html`，状态码 200         |
| `StatusCode`                                     | 只有状态码，响应体为空          |
| `(StatusCode, T)`                                | 自定义状态码 + 响应体           |
| `(StatusCode, [(HeaderName, V)], T)`             | 自定义状态码 + 响应头 + 响应体  |
| `Response`                                       | 原样返回                        |
| `Result<T, E>`（`T`、`E` 都实现 `IntoResponse`） | 成功走 `T`，失败走 `E`          |

`(StatusCode, [(HeaderName, V)], T)` 这一行里，第二个元素是「响应头数组」。因为 `IntoResponse` 是逐个为不同的元组形状实现，所以你想要「状态码 + 一堆头 + 响应体」这种组合时，直接返回一个三元组即可。

### 5.1.2 `Json`：结构化 JSON 响应

第 4 章我们已经见过 `Json<T>` 作为提取器（读请求体）。它同样实现了 `IntoResponse`（写响应体）：传入一个实现 `Serialize` 的值，它就把值序列化成 JSON。

```rust
{{#include ../../examples/ch05-response-and-error-handling/src/lib.rs:hello}}
```

```sh
$ curl -i http://127.0.0.1:3000/hello
HTTP/1.1 200 OK
content-type: application/json

{"code":0,"message":"ok","data":{"greeting":"hello, axum"}}
```

`Json<ApiResponse<HelloData>>` 作为返回类型时，`Json` 负责序列化，`ApiResponse` 负责响应结构。这里的 `ApiResponse` 是本章 5.2 要定义的统一信封，先把它当普通结构体看。

### 5.1.3 `Html`：返回网页片段

```rust
{{#include ../../examples/ch05-response-and-error-handling/src/lib.rs:html}}
```

```sh
$ curl -i http://127.0.0.1:3000/html
HTTP/1.1 200 OK
content-type: text/html; charset=utf-8

<h1>hello, axum</h1>
```

`Html<T>` 与 `Json<T>` 的唯一区别是自动设置的 `Content-Type`：前者是 `text/html`，后者是 `application/json`。两者都不做任何「安全转义」，`Html` 传入什么字符串就原样输出，因此渲染用户输入前必须在业务层做转义，避免 XSS（跨站脚本）漏洞——这是 Ch 18 的话题。

### 5.1.4 自定义响应头

有些信息不想塞进响应体，而是放在响应头里，例如 API 版本号、请求 ID、限流配额。axum 提供了两种方式：返回带头的元组，或者直接构造 `Response`。

```rust
{{#include ../../examples/ch05-response-and-error-handling/src/lib.rs:version}}
```

这里先调用 `body.into_response()` 得到 `Json` 生成的 `Response`，再用 `headers_mut()` 拿到可变响应头表，插入 `x-app-version`。注意 `HeaderName` 和 `HeaderValue` 都是 `http` crate 的类型，字符串字面量不会自动转成它们，需要用 `from_static` 构造。

```sh
$ curl -i http://127.0.0.1:3000/version
HTTP/1.1 200 OK
content-type: application/json
x-app-version: 0.1.0

{"code":0,"message":"ok","data":{"version":"0.1.0"}}
```

### 5.1.5 `impl IntoResponse` 的三种写法

上面的 `version` 返回 `Response`，显式返回了具体类型。如果响应类型比较复杂，或者你想在函数内部用 `?` 提前返回错误，可以返回 `impl IntoResponse`：

```rust
// 片段示意：让编译器推断具体返回类型
async fn version() -> impl IntoResponse {
    // ...
}
```

返回 `impl IntoResponse` 有个约束：函数体里所有的 `return` 表达式必须返回**同一个具体类型**，因为 `impl Trait` 最终仍要确定唯一类型。混合返回 `Response` 和 `Json<T>` 的写法无法通过编译。需要「成功返回一种、失败返回另一种」时，用 `Result<T, E>`，它的 `Ok` 与 `Err` 可以是不同但都实现 `IntoResponse` 的类型——这正是 5.4 的 `AppError` 依赖的机制。

## 5.2 统一响应规范：`{code, message, data}` 信封

### 5.2.1 为什么需要信封

一个 handler 直接返回 `Json<Task>` 时，前端拿到的是 `{"title":"..."}`。一旦接口出错，返回的却是另一种形状的 body，前端就得针对每个接口写不同的解析逻辑。更麻烦的是：HTTP 状态码只能表达「请求是否成功」，表达不了「到底是哪种业务错误」。

因此全书约定：**所有接口的响应体都套一层信封**，无论成功还是失败，结构完全一致：

```json
{"code": 0, "message": "ok", "data": ...}
```

三个字段的职责：

- `code`：业务错误码。`0` 表示成功，非零表示失败。它是程序判断分支的依据，不应被用户直接看到。
- `message`：人类可读的信息。成功时为 `ok`，失败时为错误描述。前端可以直接展示，或用于日志。
- `data`：真正的业务载荷。成功时是接口要返回的数据，失败时固定为 `null`。

用生活化的说法：信封让「状态码」和「业务码」各司其职——HTTP 状态码负责传输层的成败（400/401/404/500……），业务码负责领域层的语义（参数错、没权限、资源不存在……）。两者可以叠加：同样是 400，业务码能区分「字段缺失」和「字段格式错」。

### 5.2.2 定义信封类型

```rust
{{#include ../../examples/ch05-response-and-error-handling/src/lib.rs:envelope}}
```

`ApiResponse<T>` 是泛型结构体，`data` 的类型由 `T` 决定。两个构造器：

- `ok(data)`：成功信封，`code` 固定为 `0`，`message` 为 `ok`。
- `err(code, message)`：错误信封，`data` 固定为 `Value::Null`。

`err` 单独写在 `impl ApiResponse<Value>` 里，是因为错误响应的 `data` 恒为 `null`，把它限制在 `Value` 上能让类型更精确：错误信封的 `data` 类型是 `serde_json::Value`，成功信封的 `data` 类型才是真正的业务类型。

`ApiResponse<T>` 本身不实现 `IntoResponse`，handler 里用 `Json(ApiResponse::ok(...))` 包裹后返回。这样响应构造的职责保持单一：`ApiResponse` 只负责结构，`Json` 只负责序列化。

## 5.3 设计 `AppError`

### 5.3.1 错误分类与错误码分段

上一章的自定义提取器里，我们手写了 `ExtractError`，每个错误都临时挑一个状态码和 code。这种方式在单个示例里够用，但一旦业务变多，code 就会散落各处、互相冲突。本章把它收敛成一个统一的 `AppError` 枚举，并按下面的分段约定分配错误码：

| 分段    | 分类     | 典型场景                           | 对应 HTTP 状态码 |
| ------- | -------- | ---------------------------------- | ---------------- |
| `1xxxx` | 参数错误 | 字段缺失、格式非法、越界           | 400              |
| `2xxxx` | 业务错误 | 资源不存在、状态冲突、违反业务规则 | 404 / 409        |
| `3xxxx` | 认证授权 | 未登录、无权限                     | 401 / 403        |
| `5xxxx` | 内部错误 | 代码缺陷、上游依赖失败             | 500 / 502 / 503  |

注意 5.3 提到「上游」却没有单独的 `4xxxx` 段。这是有意为之：**上游依赖失败从客户端的视角看依然是「服务端没能完成任务」**，因此与代码缺陷同属 `5xxxx`，只是通过 HTTP 状态码（上游 `502`/`503`，内部 `500`）和具体 code 进一步区分。这个约定在全书的 `realworld` 项目里保持一致。

错误码的十位段（`code / 10000`）直接对应分类，这让我们能从一个错误码反推它的类别，排查日志时不需要额外的映射表。

### 5.3.2 存储层的错误类型

真实的错误体系通常是分层的：存储层、服务层、handler 各自有各自的错误类型，逐层翻译。本章用一个模拟的存储层错误类型演示这一点：

```rust
{{#include ../../examples/ch05-response-and-error-handling/src/lib.rs:store_error}}
```

`StoreError` 用 `thiserror` 派生宏生成 `std::error::Error` 实现。`#[error("...")]` 里的字符串就是 `Display` 的输出，`{0}` 引用第一个字段。注意它的 message 携带内部细节（例如「database connection refused」），这些细节**不应该**原样返回给客户端——客户端不需要知道数据库用了什么、表叫什么。5.5 会专门处理这个「对外安全、对内完整」的问题。

### 5.3.3 用 thiserror 定义 `AppError`

`AppError` 是全书统一的业务错误类型，它的每个变体对应一个错误类别：

```rust
{{#include ../../examples/ch05-response-and-error-handling/src/lib.rs:app_error}}
```

逐行看这个定义：

- `#[derive(Debug, thiserror::Error)]`：`Debug` 用于日志与调试；`thiserror::Error` 是派生宏，为枚举生成 `Display` 与 `std::error::Error` 实现。每个变体上的 `#[error("...")]` 定义该变体的 `Display` 输出。
- `InvalidParameter(String)`、`NotFound(String)` 等变体直接持有错误消息字符串。这些字符串最终会出现在响应体的 `message` 字段里，因此必须是「对外安全」的文案。
- `Upstream(#[source] StoreError)`：`#[source]` 标记 `StoreError` 是这个错误的来源，`std::error::Error::source()` 会返回它。这建立了错误链。
- `Internal(#[from] std::io::Error)`：`#[from]` 让 thiserror 自动生成 `impl From<std::io::Error> for AppError`，并同时把 `io::Error` 标记为 source。这样在返回 `Result<_, AppError>` 的函数里，直接对 `io::Result` 用 `?`，就会自动转成 `AppError::Internal`。

`#[source]` 与 `#[from]` 的区别是本节的核心：

- `#[source]` 只建立「来源」关系，不生成 `From` 转换。
- `#[from]` 同时做两件事：生成 `From<Source>` 转换，并把 `Source` 设为来源。

所以「想要自动 `?` 转换」用 `#[from]`；「只想保留来源、转换逻辑要自己写」用 `#[source]`。

### 5.3.4 翻译层：`From<StoreError> for AppError`

`StoreError::Missing`（记录不存在）和 `StoreError::Connection`（连接失败）性质不同：前者是业务结果，应该变成 `NotFound`（`2xxxx`）；后者是依赖故障，应该变成 `Upstream`（`5xxxx`）。如果简单用 `#[from]` 把整个 `StoreError` 都映射到 `Upstream`，就会把「记录不存在」错误地归类为内部错误。所以我们手写这个转换：

```rust
{{#include ../../examples/ch05-response-and-error-handling/src/lib.rs:from_store_error}}
```

`match` 按变体分派：`StoreError::Missing(id)` 返回 `AppError::NotFound`，携带格式化后的资源标识；其余变体（`Connection`、`Timeout`）由通配分支 `other` 接收，包装进 `AppError::Upstream`。这样 `get_user` 里的 `find_user(id)?` 既能自动触发转换，又不会丢失「记录不存在 vs 连接失败」的语义差异。

## 5.4 `IntoResponse` for `AppError`

### 5.4.1 错误码与 HTTP 状态码的映射

`AppError` 要变成响应，需要回答两个问题：返回什么 HTTP 状态码、返回什么业务 code。我们把这两个映射集中写在 `AppError` 的两个方法里：

```rust
{{#include ../../examples/ch05-response-and-error-handling/src/lib.rs:app_error_mapping}}
```

`code()` 与 `status()` 各用一个 `match`，把七个变体映射到对应的值。两张表并排看：

| 变体                  | `code()` | `status()`                     |
| --------------------- | -------- | ------------------------------ |
| `InvalidParameter(_)` | 10000    | `BAD_REQUEST`（400）           |
| `NotFound(_)`         | 20001    | `NOT_FOUND`（404）             |
| `Conflict(_)`         | 20002    | `CONFLICT`（409）              |
| `Unauthorized(_)`     | 30001    | `UNAUTHORIZED`（401）          |
| `Forbidden(_)`        | 30003    | `FORBIDDEN`（403）             |
| `Upstream(_)`         | 50001    | `BAD_GATEWAY`（502）           |
| `Internal(_)`         | 50000    | `INTERNAL_SERVER_ERROR`（500） |

把映射集中在一个地方的好处：新增一个错误变体时，只需要在 `AppError` 枚举、`code()`、`status()` 三处各加一行，编译器会帮你检查有没有漏掉分支（`match` 穷尽）。散落在每个 handler 里的 `if` 判断就没有这种保障。

### 5.4.2 把 `AppError` 变成响应

有了映射，实现 `IntoResponse` 就只是「调用映射方法 + 构造信封」：

```rust
{{#include ../../examples/ch05-response-and-error-handling/src/lib.rs:into_response_for_app_error}}
```

`into_response` 依次做三件事：

1. 调用 `log_error(&self)` 记录完整错误链（5.5 展开）。
2. 用 `ApiResponse::err(self.code(), self.to_string())` 构造错误信封。`self.to_string()` 调用 `Display` 实现，输出对外安全的 message。
3. 用 `(self.status(), body).into_response()` 组合状态码与 JSON 响应体。

注意第 2 步用的是 `self.to_string()`（`Display`），而不是把 `#[source]` 引用的内部错误也写入 `message`。这样响应体里的 `message` 只包含「upstream service unavailable」，而「database connection refused」只出现在日志里。

实现了 `IntoResponse for AppError` 之后，handler 就可以统一返回 `Result<Json<ApiResponse<T>>, AppError>`：

```rust
{{#include ../../examples/ch05-response-and-error-handling/src/lib.rs:get_user}}
```

`get_user` 里 `find_user(id)?` 的 `?` 触发 `From<StoreError> for AppError`，得到一个 `AppError`；`Err(AppError)` 作为 `Result` 的失败分支，再走 `IntoResponse for AppError` 变成响应。`Result<T, E>` 的 `IntoResponse` 实现由 axum 提供，条件就是 `T` 和 `E` 都实现 `IntoResponse`（`Json<T>` 与 `AppError` 都满足）。

下面把每个错误类别各打一发请求，观察响应：

```sh
# 参数错误（1xxxx）
$ curl -i -X POST http://127.0.0.1:3000/users \
    -H 'content-type: application/json' -d '{"name":""}'
HTTP/1.1 400 Bad Request
{"code":10000,"message":"invalid parameter: name must not be empty","data":null}

# 业务错误（2xxxx）
$ curl -i -X POST http://127.0.0.1:3000/users \
    -H 'content-type: application/json' -d '{"name":"alice"}'
HTTP/1.1 409 Conflict
{"code":20002,"message":"resource already exists: user `alice` already exists","data":null}

$ curl -i http://127.0.0.1:3000/users/7
HTTP/1.1 404 Not Found
{"code":20001,"message":"resource not found: task 7","data":null}

# 认证授权（3xxxx）
$ curl -i http://127.0.0.1:3000/secret
HTTP/1.1 401 Unauthorized
{"code":30001,"message":"unauthorized: missing Authorization header","data":null}

$ curl -i http://127.0.0.1:3000/admin
HTTP/1.1 403 Forbidden
{"code":30003,"message":"forbidden: admin role required","data":null}

# 内部错误（5xxxx）
$ curl -i http://127.0.0.1:3000/upstream
HTTP/1.1 502 Bad Gateway
{"code":50001,"message":"upstream service unavailable","data":null}

$ curl -i http://127.0.0.1:3000/internal
HTTP/1.1 500 Internal Server Error
{"code":50000,"message":"internal server error","data":null}
```

`code` 与 HTTP 状态码一一对应、互不冲突：`code` 用于前端程序分支，HTTP 状态码用于 HTTP 层语义（缓存、网关、监控）。两者叠加才是完整的错误表达。

## 5.5 错误链与日志

### 5.5.1 为什么不能只看最外层错误

`AppError::Upstream(StoreError::Connection)` 里实际有两层错误：外层是「upstream service unavailable」，内层是「database connection refused」。如果只记录外层的 `Display`，排查问题时就丢失了「到底哪个依赖、什么原因挂了」的关键信息。

Rust 的标准错误类型通过 `source()` 把错误串成一条链：每个错误都能返回它的「来源」错误。thiserror 的 `#[source]` / `#[from]` 会自动填充这个链。我们要做的，是顺着链把每一层都记下来。

```mermaid
flowchart LR
  A[AppError] -->|source| B[StoreError]
  B -->|source| C[None]
```

这条链从最外层到最内层，一层层调用 `source()`，直到返回 `None`。

### 5.5.2 沿 `source` 链记录日志

```rust
{{#include ../../examples/ch05-response-and-error-handling/src/lib.rs:into_response_for_app_error}}
```

`log_error` 用一个 `while let` 循环遍历错误链：把当前错误的 `to_string()` 放进 `chain` 向量，再把 `current` 更新为 `error.source()`，直到 `None`。最后用 `tracing::error!` 把整个 `chain` 作为结构化字段记录。

对应的服务层模拟代码：

```rust
{{#include ../../examples/ch05-response-and-error-handling/src/lib.rs:service}}
```

`ping_database` 返回 `StoreError::Connection`，在 `upstream` 里经 `?` 转成 `AppError::Upstream`；`load_config` 返回 `std::io::Error`，在 `internal` 里经 `#[from]` 转成 `AppError::Internal`。

启动服务，分别请求这两个接口后，服务端日志（`tracing_subscriber` 的输出）会记录完整错误链：

```text
ERROR ch05_response_and_error_handling: request failed error_chain=["upstream service unavailable", "database connection refused"]
ERROR ch05_response_and_error_handling: request failed error_chain=["internal server error", "No such file or directory (os error 2)"]
```

两条日志分别展示了两种来源：第一条的 `StoreError`（两层），第二条的 `io::Error`（两层）。外层 message 是给客户端看的，内层 message 是给开发者看的，两者在同一行日志里分别呈现。

这里的日志记录放在 `into_response` 里，意味着**每个返回的错误都会被记录**，不需要在每个 handler 里重复写 `tracing::error!`。这正是「把错误策略收敛到类型里」的收益：日志、映射、信封三件事，都在 `AppError` 这一处完成。Ch 17 会在此基础上引入 request-id 贯穿、结构化字段与 OpenTelemetry，让日志可检索、可关联。

## 5.6 常见坑

1. **handler 返回 `Result` 时，`E` 必须实现 `IntoResponse`**。`Result<Json<T>, anyhow::Error>` 无法编译，因为 `anyhow::Error` 不实现 `IntoResponse`。axum 提供的 `Result` 实现要求 `Ok` 与 `Err` 两个分支都实现 `IntoResponse`。改用 `AppError` 或实现 `IntoResponse` 的自定义类型即可。

2. **把 `#[from]` 用在需要分类的转换上**。如果直接给 `Upstream(#[from] StoreError)`，那么 `StoreError::Missing` 也会变成 `Upstream`，「记录不存在」就被错误归类为内部错误。需要按变体区分的转换要手写 `impl From`（如 5.3.4）。

3. **把内部错误细节写进响应体**。`StoreError` 的 message 可能暴露数据库、表名、依赖地址等内部信息。响应体用 `AppError` 的 `Display`（对外安全文案），内部细节只进日志。

4. **返回 `impl IntoResponse` 时混合多种具体类型**。`impl Trait` 要求函数体所有 `return` 返回同一具体类型。需要在成功与失败返回不同类型时，改用 `Result<T, E>`，而不是 `impl IntoResponse`。

5. **只记录最外层错误**。只打印 `AppError` 的 `Display` 会丢失 `source` 链里的上游细节。日志里应沿 `source()` 遍历，把每一层都记录下来。

6. **错误码与 HTTP 状态码混用**。`code` 是业务码（`0` 成功 / `1xxxx` 参数 / `2xxxx` 业务 / `3xxxx` 认证 / `5xxxx` 内部），HTTP 状态码是传输层语义。两者含义不同、并行存在，不要用一个取代另一个。

7. **在 `into_response` 里做耗时或可失败的操作**。`into_response` 在请求处理路径上执行，日志、序列化等轻量操作可以放这里，但数据库查询、远程调用等重操作应该放在 handler 或服务层。

## 5.7 小结

本章的核心可以压缩成三句话：

> **handler 的返回值必须实现 `IntoResponse`；`Json`、`Html`、`(StatusCode, ...)` 都是预置实现，`Result<T, E>` 让成功与失败分支各走各的实现。**
>
> **统一信封 `{code, message, data}` 把「业务码」与「HTTP 状态码」分离，`code = 0` 表示成功，非零按 `1xxxx/2xxxx/3xxxx/5xxxx` 分段归类。**
>
> **`AppError` 用 thiserror 定义错误分类，`#[source]`/`#[from]` 保留错误链，`From<StoreError>` 做分层翻译，`IntoResponse` 统一完成映射、信封与日志。**

`ApiResponse<T>` 与 `AppError` 是全书后续章节的基础设施：Ch 6 的中间件会依赖它们做统一响应，Ch 7 会把它接入真实状态，Ch 9 会把 `sqlx::Error` 翻译进 `AppError` 的上游分支，Ch 10 会把认证失败接入 `3xxxx` 段。下一章进入中间件与 tower 服务模型：请求在到达 handler 之前，还会经过一层层 `Layer` 的前置与后置处理。

## 5.8 习题

1. 基础题：handler 返回 `(StatusCode, Json<T>)` 时，axum 如何把它变成 `Response`？这个元组对应 `IntoResponse` 表中的哪一行？
2. 基础题：为 `AppError` 增加一个 `RateLimited(String)` 变体，错误码 `20003`、HTTP 状态码 `429 Too Many Requests`，并补齐 `code()`、`status()` 与一个测试。
3. 进阶题：把 `StoreError` 增加一个 `Timeout(u64)` 变体（已存在），在 `From<StoreError>` 中让它映射为 `AppError::Upstream`。解释为什么它不能映射为 `NotFound`。
4. 进阶题：写一个 handler 返回 `Result<Json<ApiResponse<T>>, AppError>`，在成功分支用 `ApiResponse::ok`，在失败分支用 `?` 把某个 `std::io::Error` 自动转成 `AppError::Internal`。编译通过后，用 `curl` 验证错误响应体。
5. 思考题：为什么把「上游依赖失败」归入 `5xxxx` 而不是单独开一个 `4xxxx` 段？如果项目需要区分「数据库挂了」和「第三方服务挂了」，你会怎么在现有体系里表达？

## 5.9 本章对应代码路径

- `examples/ch05-response-and-error-handling/src/lib.rs`：响应信封、`AppError`、错误映射、错误链日志与 15 个测试
- `examples/ch05-response-and-error-handling/src/main.rs`：启动壳与 tracing 日志初始化
- `examples/ch05-response-and-error-handling/Cargo.toml`：本章依赖（axum 0.8、thiserror 2、serde、tracing）
- `examples/ch05-response-and-error-handling/README.md`：运行方式、错误码分段表与 curl 示例
- `src/part1/ch05-response-and-error-handling.md`：本章书稿
