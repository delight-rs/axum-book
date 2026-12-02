# ch06-middleware

《Axum 工业级实战全书》第 6 章「中间件与 tower 服务模型」配套示例。

一个服务把本章的 tower `Service` / `Layer` 模型、tower-http 全家桶、中间件顺序、
自定义中间件（`from_fn` 与手写 `Layer` 限流）、作用域与带状态中间件集中在一起。
所有行为断言见各模块文末的 `tests` 子模块，`cargo test` 全绿。

## 运行

```sh
# 主演示服务（端口 3000）
cargo run --bin ch06-middleware
# Listening on http://127.0.0.1:3000

# 6.1 的"裸 tower Service"演示（端口 3001，不使用 Router）
cargo run --bin bare-service
```

```sh
cargo test
```

## 路由表

| 方法 | 路径              | 挂载的中间件                                             | 说明                          |
| ---- | ----------------- | -------------------------------------------------------- | ----------------------------- |
| GET  | `/echo`           | 全局 `TraceLayer`                                        | 最小路由 + 日志 span          |
| GET  | `/cors`           | `CorsLayer`（allow_origin 列表）                         | 仅列表内 Origin 收到 CORS 头  |
| GET  | `/compressed`     | `CompressionLayer`（gzip）                               | 超过 32 字节自动压缩          |
| GET  | `/rid`            | `SetRequestIdLayer` + `PropagateRequestIdLayer`          | 生成/回传 `x-request-id`      |
| GET  | `/slow`           | `TimeoutLayer`（100ms）                                  | 超时返回 408                  |
| GET  | `/panic`          | `CatchPanicLayer`                                        | handler panic 转成 500        |
| GET  | `/order`          | 两个 `from_fn` 中间件 + `ServiceBuilder`                 | 响应体展示请求侧执行顺序      |
| GET  | `/latency`        | `from_fn` 延迟统计                                       | 响应头 `x-latency-ms`         |
| GET  | `/limited`        | 手写 `RateLimitLayer`（每秒 3 次）                       | 超限返回 429 + code 20003     |
| GET  | `/ping`           | 无                                                       | 公开路由                      |
| GET  | `/admin/dashboard`| 嵌套 Router + `route_layer` 鉴权                         | 需 `Authorization: Bearer admin-token` |
| GET  | `/count`          | `from_fn_with_state` 带状态中间件                        | 响应头 `x-request-count`      |

## 期望行为（示例）

```text
$ curl -i http://127.0.0.1:3000/echo
HTTP/1.1 200 OK
content-type: application/json

{"code":0,"message":"ok","data":{"greeting":"hello from a layered pipeline"}}

$ curl -i -H 'Origin: https://example.com' http://127.0.0.1:3000/cors
HTTP/1.1 200 OK
access-control-allow-origin: https://example.com

$ curl -i -H 'Accept-Encoding: gzip' http://127.0.0.1:3000/compressed
HTTP/1.1 200 OK
content-encoding: gzip

$ curl -i http://127.0.0.1:3000/slow
HTTP/1.1 408 Request Timeout

$ curl -i http://127.0.0.1:3000/panic
HTTP/1.1 500 Internal Server Error
content-type: text/plain; charset=utf-8

Service panicked

$ curl http://127.0.0.1:3000/limited   # 连续第 4 次
HTTP/1.1 429 Too Many Requests

{"code":20003,"message":"rate limited: limit 3 requests/s exceeded","data":null}

$ curl -i http://127.0.0.1:3000/admin/dashboard   # 无令牌
HTTP/1.1 401 Unauthorized

{"code":30001,"message":"unauthorized: missing or invalid bearer token","data":null}
```

`TraceLayer` 会在服务端为每个请求记录一行日志：

```text
INFO request{method=GET uri=/echo version=HTTP/1.1}: ch06_middleware: request finished status=200 OK latency_ms=0
```

`cargo run --bin bare-service` 后：

```text
$ curl http://127.0.0.1:3001/any/path/you/like
HelloService saw: /any/path/you/like
```
