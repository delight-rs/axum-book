# ch09-db

《Axum 工业级实战全书》第 9 章「数据库实战（sqlx + PostgreSQL）」配套示例。

示例把连接池、迁移、运行时查询、编译期 `query!`、事务、乐观锁、
`FOR UPDATE SKIP LOCKED`、offset/keyset 分页与真实 PostgreSQL 测试
集中在一个服务里。

## 两种运行模式

```sh
# 1) 无数据库：使用内存仓库，便于本地看 API 与跑单元测试
cargo run

# 2) PostgreSQL：连接、运行迁移并切换到 PgTaskRepository
export DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/axum_book
cargo run
```

没有现成 PostgreSQL 时可以用 Docker：

```sh
docker run --rm --name axum-book-pg \
    -e POSTGRES_PASSWORD=postgres \
    -e POSTGRES_DB=axum_book \
    -p 5432:5432 postgres:16
```

启动时会自动运行 `migrations/` 中尚未应用的迁移；也可以先手动执行：

```sh
sqlx database create
sqlx migrate run
```

## 路由表

| 方法   | 路径                        | 说明                                             |
| ------ | --------------------------- | ------------------------------------------------ |
| GET    | `/healthz`                  | 健康检查                                         |
| GET    | `/debug/db`                 | 当前后端与连接池容量                             |
| POST   | `/api/v1/tasks`             | 创建任务（同一事务写入 `task_events`）           |
| GET    | `/api/v1/tasks`             | offset 分页：`?page=1&page_size=20&status=todo`  |
| GET    | `/api/v1/tasks/keyset`      | keyset 分页：`?limit=20&cursor=...`              |
| GET    | `/api/v1/tasks/{id}`        | 查询单个任务                                     |
| PATCH  | `/api/v1/tasks/{id}`        | 乐观锁更新，必须携带当前 `version`               |
| DELETE | `/api/v1/tasks/{id}`        | 软删除                                           |
| POST   | `/api/v1/tasks/claim`       | 原子领取下一个待办任务                           |

所有 `/api/v1` 请求都需要 `X-Tenant-Id: <uuid>` 请求头；查询、更新、
删除、领取都会带租户条件，避免跨租户访问。

## 期望行为（无数据库模式）

```sh
$ curl -s http://127.0.0.1:3000/debug/db
{"code":0,"message":"ok","data":{"backend":"memory"}}

$ curl -s http://127.0.0.1:3000/api/v1/tasks \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111' \
    -H 'Content-Type: application/json' \
    -d '{"title":"write ch09","priority":5}'
{"code":0,"message":"ok","data":{"id":"e1dcdd10-6ffb-4c22-94f8-1ea029b2a94e","tenant_id":"11111111-1111-1111-1111-111111111111","title":"write ch09","description":null,"status":"todo","priority":5,"version":0,"created_at":"2026-12-04T00:30:56.185574Z","updated_at":"2026-12-04T00:30:56.185574Z"}}

$ curl -s 'http://127.0.0.1:3000/api/v1/tasks?page=1&page_size=2' \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111'
{"code":0,"message":"ok","data":{"items":[...],"page":{"page":1,"page_size":2,"total":5}}}

$ curl -s 'http://127.0.0.1:3000/api/v1/tasks/keyset?limit=2' \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111'
{"code":0,"message":"ok","data":{"items":[...],"next_cursor":"1796344259052884:9361c3f6-7ced-4a13-9818-f8b9b72c9d86","has_more":true}}

$ curl -s -X PATCH http://127.0.0.1:3000/api/v1/tasks/e1dcdd10-6ffb-4c22-94f8-1ea029b2a94e \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111' \
    -H 'Content-Type: application/json' \
    -d '{"title":"stale update","version":0}'
{"code":20003,"message":"conflict: expected version 0, found 1","data":null}
```

设置 `DATABASE_URL` 后，`/debug/db` 会返回：

```json
{"code":0,"message":"ok","data":{"backend":"postgres","pool_size":2,"idle":2,"max_connections":10}}
```

实际数字取决于连接池配置与并发请求。

## 编译期 `query!`（可选 feature）

`query!` 需要编译期连接数据库或 `.sqlx` 离线缓存。默认构建不开启：

```sh
export DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/axum_book
sqlx migrate run
cargo sqlx prepare
cargo check --features query-macro
```

CI 中设置 `SQLX_OFFLINE=true` 后只读缓存，不连接数据库。对应的代码在
`src/query_macro.rs`。

## 测试

```sh
# 单元测试 + 内存仓库 API 测试（不需要数据库）
cargo test

# 真实 PostgreSQL 集成测试（未设置时自动跳过）
TEST_DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/axum_book_test \
    cargo test --test pg_integration
```

CI 中推荐用 testcontainers 启动 PostgreSQL，把连接串注入
`TEST_DATABASE_URL`，然后运行真实 SQL 测试；不要 mock 数据库。
