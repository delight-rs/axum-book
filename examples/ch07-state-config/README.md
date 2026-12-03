# ch07-state-config

《Axum 工业级实战全书》第 7 章「应用状态与配置管理」配套示例。

一个服务把本章的 `State<T>` 注入与 `FromRef` 子状态、`tokio::sync::RwLock`
与 `ArcSwap` 的内部可变性、`config` 分层配置、dev / test / prod 切换、
trait 解耦存储层与启动流程集中在一起。所有行为断言见各模块文末的
`tests` 子模块，`cargo test` 全绿。

## 运行

```sh
# dev 环境（默认），端口 3000
cargo run

# 环境变量覆盖：改端口、改口令
APP_SERVER__PORT=18080 APP_DATABASE__PASSWORD=local-secret cargo run

# prod 环境：必须提供口令，否则启动失败
APP_ENV=prod APP_DATABASE__PASSWORD=prod-secret cargo run
# 若 8080 已被占用，追加 APP_SERVER__PORT=18080 覆盖端口
```

配置优先级从低到高：`config/base.toml` → `config/{dev,test,prod}.toml` →
`APP_` 前缀环境变量。嵌套键用 `__` 分隔，例如
`APP_SERVER__PORT=18080` 对应 `server.port`。

## 路由表

| 方法  | 路径                         | 说明                                         |
| ----- | ---------------------------- | -------------------------------------------- |
| GET   | `/healthz`                   | 健康检查                                     |
| GET   | `/api/v1/state`              | 展示注入的配置、连接池、存储实现与开关       |
| GET   | `/api/v1/runtime`            | 读取 `RwLock` 保护的运行期设置               |
| GET   | `/api/v1/flags`              | 读取 `ArcSwap` 保护的特性开关                |
| GET   | `/api/v1/tasks`              | 列出任务                                     |
| POST  | `/api/v1/tasks`              | 创建任务                                     |
| PATCH | `/api/v1/tasks/{id}`         | 更新完成状态                                 |
| GET   | `/api/v1/admin/config`       | 脱敏后的有效配置（仅 `enable_admin = true`） |
| PUT   | `/api/v1/admin/runtime`      | 整体替换运行期设置（仅 dev / test）          |
| PUT   | `/api/v1/admin/flags/{name}` | 修改特性开关（仅 dev / test）                |

prod 的 `enable_admin = false`，三条 `/admin` 路由不会挂载，访问返回 404。

## 期望行为（示例）

```sh
$ curl http://127.0.0.1:3000/api/v1/state
{"code":0,"message":"ok","data":{"profile":"dev","bind":"127.0.0.1:3000","db_url":"postgres://127.0.0.1:5432/axum_book","db_max_connections":10,"repository":"in-memory","flags":{"beta_search":true,"new_task_ui":false},"greeting":"hello from dev"}}

$ curl -X POST http://127.0.0.1:3000/api/v1/tasks \
    -H 'content-type: application/json' -d '{"title":"write ch07"}'
{"code":0,"message":"ok","data":{"id":1,"title":"write ch07","done":false}}

$ curl -X PUT http://127.0.0.1:3000/api/v1/admin/runtime \
    -H 'content-type: application/json' \
    -d '{"greeting":"hello after reload","page_size":50}'
{"code":0,"message":"ok","data":{"greeting":"hello after reload","page_size":50}}

$ curl http://127.0.0.1:3000/api/v1/admin/config
{"code":0,"message":"ok","data":{"config":{"database":{"max_connections":10,"password":"***","url":"postgres://127.0.0.1:5432/axum_book","user":"axum"},"features":{"enable_admin":true},"flags":{"beta_search":true,"new_task_ui":false},"log":{"filter":"ch07_state_config=debug,tower_http=info"},"runtime":{"greeting":"hello from dev","page_size":20},"server":{"host":"127.0.0.1","port":3000,"request_timeout_ms":5000}},"profile":"dev"}}

$ APP_ENV=prod cargo run
Error: database.password is required in prod; set APP_DATABASE__PASSWORD
```

> 运行测试时 `cargo` 的工作目录是本工程根目录，`config/*.toml` 按相对路径读取。

```sh
cargo test
```
