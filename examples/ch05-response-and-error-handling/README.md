# ch05-response-and-error-handling

《Axum 工业级实战全书》第 5 章「响应与错误处理」配套示例。

一个服务把本章的 `IntoResponse`、统一响应信封 `ApiResponse<T>`、`AppError`
错误分类、错误码到 HTTP 状态码的映射、错误链与日志集中在一起。
所有行为断言见 `src/lib.rs` 的 `tests` 模块。

## 运行

```sh
cargo run
# Listening on http://127.0.0.1:3000
```

```sh
cargo test
```

## 错误码分段约定

| 分段    | 含义           | HTTP 状态码示例     |
| ------- | -------------- | ------------------- |
| `1xxxx` | 参数错误       | 400                 |
| `2xxxx` | 业务错误       | 404 / 409           |
| `3xxxx` | 认证授权       | 401 / 403           |
| `5xxxx` | 内部错误（含上游） | 500 / 502          |

## 路由表

| 方法 | 路径          | 说明                                   | 状态码 / code |
| ---- | ------------- | -------------------------------------- | ------------- |
| GET  | `/hello`      | 成功信封 `ApiResponse<T>`              | 200 / 0       |
| GET  | `/html`       | `Html` 响应                            | 200 / —       |
| GET  | `/version`    | 自定义 `x-app-version` 响应头          | 200 / 0       |
| POST | `/users`      | 空名 → 参数错误；`alice` → 冲突        | 400 / 409     |
| GET  | `/users/{id}` | `42` 命中，其余 `NotFound`             | 200 / 404     |
| GET  | `/secret`     | `Unauthorized`                         | 401 / 30001   |
| GET  | `/admin`      | `Forbidden`                            | 403 / 30003   |
| GET  | `/upstream`   | 模拟上游连接失败 → `Upstream`          | 502 / 50001   |
| GET  | `/internal`   | 模拟 `io::Error` → `Internal`          | 500 / 50000   |

## 期望行为（示例）

```text
$ curl -i http://127.0.0.1:3000/hello
HTTP/1.1 200 OK
content-type: application/json

{"code":0,"message":"ok","data":{"greeting":"hello, axum"}}

$ curl -i -X POST http://127.0.0.1:3000/users \
    -H 'content-type: application/json' -d '{"name":""}'
HTTP/1.1 400 Bad Request

{"code":10000,"message":"invalid parameter: name must not be empty","data":null}

$ curl -i http://127.0.0.1:3000/users/7
HTTP/1.1 404 Not Found

{"code":20001,"message":"resource not found: task 7","data":null}

$ curl -i http://127.0.0.1:3000/upstream
HTTP/1.1 502 Bad Gateway

{"code":50001,"message":"upstream service unavailable","data":null}
```

`/upstream` 与 `/internal` 同时会在服务端日志里记录完整错误链：

```text
ERROR ch05_response_and_error_handling: request failed error_chain=["upstream service unavailable", "database connection refused"]
ERROR ch05_response_and_error_handling: request failed error_chain=["internal server error", "No such file or directory (os error 2)"]
```
