# ch09-db

《Axum 工业级实战全书》第 9 章「数据库实战（sqlx + SQLite）」配套示例。

示例把 SQLite 连接池、迁移、运行时查询、编译期 `query!`、事务、乐观锁、
原子领取、offset/keyset 分页与真实 SQLite 集成测试集中在一个服务里。
SQLite 是嵌入式的，不需要 Docker 或独立数据库进程。

## 运行

```sh
# 默认使用当前目录下的 ch09.db；文件不存在时自动创建
cargo run

# 指定其他 SQLite 文件
DATABASE_URL=sqlite://data/axum_book.db BIND_ADDR=127.0.0.1:3000 cargo run
```

启动时会自动运行 `migrations/` 中尚未应用的迁移，并开启：

- WAL（读写可并发，写仍然串行）；
- `busy_timeout=5000ms`（遇到写锁时等待而不是立即报 `database is locked`）；
- `foreign_keys=ON`（SQLite 默认不启用外键）。

可选手动迁移：

```sh
sqlx database create
sqlx migrate run
```

## 路由表

| 方法   | 路径                   | 说明                                            |
| ------ | ---------------------- | ----------------------------------------------- |
| GET    | `/healthz`             | 健康检查                                        |
| GET    | `/debug/db`            | 当前后端与连接池容量                            |
| POST   | `/api/v1/tasks`        | 创建任务（同一事务写入 `task_events`）          |
| GET    | `/api/v1/tasks`        | offset 分页：`?page=1&page_size=20&status=todo` |
| GET    | `/api/v1/tasks/keyset` | keyset 分页：`?limit=20&cursor=...`             |
| GET    | `/api/v1/tasks/{id}`   | 查询单个任务                                    |
| PATCH  | `/api/v1/tasks/{id}`   | 乐观锁更新，必须携带当前 `version`              |
| DELETE | `/api/v1/tasks/{id}`   | 软删除                                          |
| POST   | `/api/v1/tasks/claim`  | 原子领取下一个待办任务                          |

所有 `/api/v1` 请求都需要 `X-Tenant-Id: <uuid>` 请求头；查询、更新、
删除、领取都会带租户条件，避免跨租户访问。

## 期望行为

```sh
$ curl -s http://127.0.0.1:3000/debug/db
{"code":0,"message":"ok","data":{"backend":"sqlite","pool_size":1,"idle":1,"max_connections":5}}

$ curl -s http://127.0.0.1:3000/api/v1/tasks \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111' \
    -H 'Content-Type: application/json' \
    -d '{"title":"write ch09","priority":5}'
{"code":0,"message":"ok","data":{"id":"311e9af5-ca3a-4253-a8f8-8f6dcb9b77a5","tenant_id":"11111111-1111-1111-1111-111111111111","title":"write ch09","description":null,"status":"todo","priority":5,"version":0,"created_at":"2026-12-04T00:45:46.064655Z","updated_at":"2026-12-04T00:45:46.064655Z"}}

$ curl -s 'http://127.0.0.1:3000/api/v1/tasks?page=1&page_size=1' \
    -H 'X-Tenant-Id: 33333333-3333-3333-3333-333333333333'
{"code":0,"message":"ok","data":{"items":[...],"page":{"page":1,"page_size":1,"total":2}}}

$ curl -s 'http://127.0.0.1:3000/api/v1/tasks/keyset?limit=1' \
    -H 'X-Tenant-Id: 33333333-3333-3333-3333-333333333333'
{"code":0,"message":"ok","data":{"items":[...],"next_cursor":"1796345148211339:2c090fbb-c078-4c51-90d7-33f4a8b44cae","has_more":true}}

$ curl -s -X PATCH http://127.0.0.1:3000/api/v1/tasks/e6e26214-767e-4411-b54d-d0cefca2c71a \
    -H 'X-Tenant-Id: 33333333-3333-3333-3333-333333333333' \
    -H 'Content-Type: application/json' \
    -d '{"title":"stale","version":0}'
{"code":20003,"message":"conflict: expected version 0, found 1","data":null}

$ curl -s -X POST http://127.0.0.1:3000/api/v1/tasks/claim \
    -H 'X-Tenant-Id: 33333333-3333-3333-3333-333333333333'
{"code":0,"message":"ok","data":{"id":"2c090fbb-c078-4c51-90d7-33f4a8b44cae","title":"write migration","status":"in_progress","version":1,...}}
```

## 编译期 `query!`（可选 feature）

`query!` 需要编译期连接 SQLite 或读取 `.sqlx` 离线缓存。默认构建不开启：

```sh
# 安装带 SQLite 支持的 sqlx-cli
cargo install sqlx-cli --no-default-features --features sqlite

export DATABASE_URL=sqlite://ch09.db
sqlx migrate run
cargo sqlx prepare
cargo check --features query-macro
```

CI 中设置 `SQLX_OFFLINE=true` 后只读缓存，不连接数据库。对应代码在
`src/query_macro.rs`。

## 测试

SQLite 是嵌入式的，集成测试直接使用 `sqlite::memory:`，不需要外部服务：

```sh
cargo test
cargo test --test sqlite_integration
cargo clippy --all-targets -- -D warnings
```

单元/API 测试使用内存仓库；集成测试使用真实 SQLite 执行迁移、SQL、事务、
乐观锁、原子领取与分页。
