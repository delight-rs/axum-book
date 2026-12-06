# realworld

《Axum 工业级实战全书》第三篇起的完整项目骨架。

## 分层

| crate         | 职责                                  | 依赖                                       |
| ------------- | ------------------------------------- | ------------------------------------------ |
| `shared`      | 时间戳等纯工具                        | 无内部依赖                                 |
| `domain`      | 实体、值对象、业务不变量              | `shared`                                   |
| `application` | 用例、仓库 trait、认证与项目服务      | `domain`、`shared`                         |
| `infra`       | SQLite、Argon2、JWT、通知器与仓库实现 | `application`、`domain`、`shared`          |
| `api`         | HTTP 路由、DTO、错误映射、组合根      | `application`、`domain`、`infra`、`shared` |

依赖方向只能自上而下：`domain` 不依赖 axum / sqlx / tokio；`application`
不依赖 infra；`api` 是唯一同时知道 application 与 infra 具体类型的层。

## 运行

```sh
# 默认 sqlite://realworld.db，监听 127.0.0.1:3000
SEED_DEMO=1 cargo run -p api --bin realworld-api
```

`SEED_DEMO=1` 会插入固定演示租户与管理员：

- tenant：`11111111-1111-1111-1111-111111111111`
- admin：`demo@example.com` / `demo password 123`
- 普通成员通过注册接口创建，使用同一租户 ID

激活与密码重置 token 由 `LogNotifier` 写入日志，仅用于本地演示；生产环境
应替换为 SMTP、队列或第三方邮件服务。

## 环境变量

| 变量                                     | 默认值                        | 说明                       |
| ---------------------------------------- | ----------------------------- | -------------------------- |
| `DATABASE_URL`                           | `sqlite://realworld.db`       | SQLite 连接串              |
| `BIND_ADDR`                              | `127.0.0.1:3000`              | 监听地址                   |
| `JWT_CURRENT_KID` / `JWT_CURRENT_SECRET` | `k1` / 开发密钥               | JWT 签名密钥；生产必须设置 |
| `JWT_ISSUER` / `JWT_AUDIENCE`            | `axum-book` / `axum-book-api` | `iss` 与 `aud`             |
| `JWT_ACCESS_TTL_SECS`                    | `900`                         | access token 有效期        |
| `SEED_DEMO`                              | 未设置                        | 设为 `1` 时插入演示管理员  |

认证配置默认值：refresh token 30 天、激活 token 24 小时、重置 token 1 小时、
连续失败 5 次锁定 15 分钟。

## 路由表

| 方法   | 路径                                  | 认证/权限        | 说明                 |
| ------ | ------------------------------------- | ---------------- | -------------------- |
| GET    | `/healthz`                            | 无               | 健康检查             |
| POST   | `/api/v1/auth/register`               | `X-Tenant-Id`    | 注册，发送激活 token |
| POST   | `/api/v1/auth/activate`               | token            | 激活邮箱             |
| POST   | `/api/v1/auth/login`                  | `X-Tenant-Id`    | 登录                 |
| POST   | `/api/v1/auth/refresh`                | refresh token    | 轮换刷新令牌         |
| POST   | `/api/v1/auth/logout`                 | refresh token    | 吊销当前 family      |
| POST   | `/api/v1/auth/password-reset/request` | `X-Tenant-Id`    | 请求密码重置         |
| POST   | `/api/v1/auth/password-reset/confirm` | token            | 确认密码重置         |
| GET    | `/api/v1/me`                          | Bearer           | 当前用户             |
| GET    | `/api/v1/users`                       | `user:read`      | 当前租户用户列表     |
| GET    | `/api/v1/projects`                    | `project:read`   | 项目列表             |
| POST   | `/api/v1/projects`                    | `project:write`  | 创建项目             |
| GET    | `/api/v1/projects/{id}`               | `project:read`   | 项目详情             |
| DELETE | `/api/v1/projects/{id}`               | `project:delete` | 软删除项目           |

Ch 11 的 `X-Tenant-Id` / `X-User-Id` 临时头已移除；已认证端点只从 access
token 读取租户与用户。

## 角色/权限矩阵

| 权限             | admin | member |
| ---------------- | ----- | ------ |
| `project:read`   | ✓     | ✓      |
| `project:write`  | ✓     | ✓      |
| `project:delete` | ✓     | ✗      |
| `user:read`      | ✓     | ✗      |
| `role:manage`    | ✓     | ✗      |

## 期望行为

注册（租户使用演示 ID）：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/register \
    -H 'Content-Type: application/json' \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111' \
    -d '{"email":"alice@example.com","password":"correct horse battery","display_name":"Alice"}'
{"code":0,"message":"ok","data":{"id":"...","tenant_id":"11111111-1111-1111-1111-111111111111","email":"alice@example.com","display_name":"Alice","role":"member","email_verified":false,"created_at":"..."}}
```

激活 token 在服务日志中：

```text
INFO infra::auth::notifier: email verification token ... token=...
```

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/activate \
    -H 'Content-Type: application/json' \
    -d '{"token":"<activation-token>"}'
{"code":0,"message":"ok","data":{"message":"email verified"}}
```

登录：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/login \
    -H 'Content-Type: application/json' \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111' \
    -d '{"email":"alice@example.com","password":"correct horse battery"}'
{"code":0,"message":"ok","data":{"user":{...,"role":"member","email_verified":true},"tokens":{"access_token":"...","refresh_token":"...","token_type":"Bearer","expires_in":900}}}
```

普通成员删除项目会被权限中间件拒绝：

```sh
$ curl -s -X DELETE http://127.0.0.1:3000/api/v1/projects/<id> \
    -H "Authorization: Bearer <member-access-token>"
{"code":30003,"message":"missing permission: project:delete","data":null}
```

演示管理员可以删除并列出用户：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/login \
    -H 'Content-Type: application/json' \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111' \
    -d '{"email":"demo@example.com","password":"demo password 123"}'
{"code":0,"message":"ok","data":{"user":{...,"role":"admin"},"tokens":{...}}}

$ curl -s -H "Authorization: Bearer <admin-access-token>" \
    http://127.0.0.1:3000/api/v1/users
{"code":0,"message":"ok","data":[...]}
```

密码重置成功后，旧 access token 与旧密码都会失效。

## 测试

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

测试覆盖 Argon2、JWT、账号 token、刷新令牌轮换/复用检测、RBAC 权限、
多租户隔离、邮箱激活、失败锁定、密码重置、审计写入与 API 错误映射。
