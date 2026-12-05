# realworld

《Axum 工业级实战全书》第三篇起的完整项目骨架。

## 分层

| crate         | 职责                             | 依赖                                       |
| ------------- | -------------------------------- | ------------------------------------------ |
| `shared`      | 时间戳等纯工具                   | 无内部依赖                                 |
| `domain`      | 实体、值对象、业务不变量         | `shared`                                   |
| `application` | 用例、仓库 trait、应用错误       | `domain`、`shared`                         |
| `infra`       | SQLite 连接池、迁移、仓库实现    | `application`、`domain`、`shared`          |
| `api`         | HTTP 路由、DTO、错误映射、组合根 | `application`、`domain`、`infra`、`shared` |

依赖方向只能自上而下：`domain` 不依赖 axum / sqlx / tokio；`application`
不依赖 infra；`api` 是唯一同时知道 application 与 infra 具体类型的层。

## 运行

```sh
# 默认 sqlite://realworld.db，监听 127.0.0.1:3000
# SEED_DEMO=1 会插入固定的演示租户与用户，方便直接 curl
SEED_DEMO=1 cargo run -p api --bin realworld-api

# 指定数据库与端口
DATABASE_URL=sqlite://data/realworld.db BIND_ADDR=127.0.0.1:3100 \
  SEED_DEMO=1 cargo run -p api --bin realworld-api
```

演示 ID：租户 `11111111-1111-1111-1111-111111111111`，用户
`22222222-2222-2222-2222-222222222222`。`seed_demo` 只用于 Ch 11 联调，
Ch 12 接入真实注册后会移除。

首次启动自动执行 `migrations/` 中的迁移。当前只实现了一条最小项目链路：
创建、列表、详情与软删除。Ch 12 接入认证，Ch 13 扩充完整 CRUD。

## 路由表

| 方法   | 路径                    | 说明               |
| ------ | ----------------------- | ------------------ |
| GET    | `/healthz`              | 健康检查           |
| GET    | `/api/v1/projects`      | 当前租户的项目列表 |
| POST   | `/api/v1/projects`      | 创建项目           |
| GET    | `/api/v1/projects/{id}` | 项目详情           |
| DELETE | `/api/v1/projects/{id}` | 软删除项目         |

Ch 11 临时使用 `X-Tenant-Id` 与 `X-User-Id` 两个请求头；Ch 12 会替换成
`Authorization: Bearer <JWT>` 与 `AuthUser` 提取器。

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/projects \
    -H 'Content-Type: application/json' \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111' \
    -H 'X-User-Id: 22222222-2222-2222-2222-222222222222' \
    -d '{"name":"Apollo","description":"launch plan"}'
{"code":0,"message":"ok","data":{"id":"...","tenant_id":"11111111-1111-1111-1111-111111111111","owner_id":"22222222-2222-2222-2222-222222222222","name":"Apollo","description":"launch plan","created_at":"...","updated_at":"..."}}
```

## 测试

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

测试覆盖值对象校验、任务状态流转、项目用例、SQLite 仓库、迁移触发器，
以及 API 的创建、列表、详情、软删除与错误映射。
