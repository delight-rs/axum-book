# ch10-auth

《Axum 工业级实战全书》第 10 章「认证与会话基础」配套示例。

示例在 Ch 9 的 SQLite 连接池与仓库模式之上，实现一条完整的认证链路：

- Argon2id 密码哈希与常时间校验；
- JWT access token 的签发、校验、过期与 `kid` 轮换；
- `AuthUser` 提取器与管理员角色中间件；
- 刷新令牌轮换、复用检测、登出与改密；
- 按「租户 + 邮箱」的登录失败限流。

数据默认落在当前目录的 `ch10.db`，不需要 Docker 或独立数据库进程。

## 运行

```sh
# 默认 sqlite://ch10.db，监听 127.0.0.1:3000
cargo run

# 指定数据库与端口
DATABASE_URL=sqlite://data/auth.db BIND_ADDR=127.0.0.1:3100 cargo run
```

启动时自动执行 `migrations/` 中尚未应用的迁移。为了演示管理员路由，可在启动时创建一个管理员：

```sh
DATABASE_URL=sqlite://ch10.db \
SEED_ADMIN_TENANT_ID=55555555-5555-5555-5555-555555555555 \
SEED_ADMIN_EMAIL=admin@example.com \
SEED_ADMIN_PASSWORD='admin password 123' \
cargo run
```

三个 `SEED_ADMIN_*` 变量必须同时提供；用户已存在时跳过，不会重复创建。

## 环境变量

| 变量                                                                 | 默认值                              | 说明                                   |
| -------------------------------------------------------------------- | ----------------------------------- | -------------------------------------- |
| `DATABASE_URL`                                                       | `sqlite://ch10.db`                  | SQLite 连接串                          |
| `BIND_ADDR`                                                          | `127.0.0.1:3000`                    | 监听地址                               |
| `JWT_CURRENT_KID` / `JWT_CURRENT_SECRET`                             | `k1` / 开发密钥                     | 当前签名密钥；生产必须显式设置         |
| `JWT_PREVIOUS_KID` / `JWT_PREVIOUS_SECRET`                           | 无                                  | 轮换期间的旧密钥                       |
| `JWT_ISSUER` / `JWT_AUDIENCE`                                        | `axum-book` / `axum-book-api`       | `iss` 与 `aud` 校验值                  |
| `JWT_ACCESS_TTL_SECS`                                                | `900`                               | access token 有效期（秒）              |
| `LOGIN_MAX_ATTEMPTS`                                                 | `5`                                 | 窗口内允许的失败次数                   |
| `LOGIN_WINDOW_SECS`                                                  | `300`                               | 失败计数窗口（秒）                     |
| `LOGIN_LOCKOUT_SECS`                                                 | `300`                               | 达到阈值后的锁定时长（秒）             |
| `REFRESH_TTL_SECS`                                                   | `2592000`（30 天）                  | refresh token 有效期（秒）             |
| `SEED_ADMIN_TENANT_ID` / `SEED_ADMIN_EMAIL` / `SEED_ADMIN_PASSWORD`  | 无                                  | 可选的管理员种子                       |

## 路由表

| 方法 | 路径                          | 认证         | 说明                                   |
| ---- | ----------------------------- | ------------ | -------------------------------------- |
| GET  | `/healthz`                    | 无           | 健康检查                               |
| POST | `/api/v1/auth/register`       | `X-Tenant-Id` | 注册并返回 access/refresh token       |
| POST | `/api/v1/auth/login`          | `X-Tenant-Id` | 登录并返回 access/refresh token       |
| POST | `/api/v1/auth/refresh`        | refresh token | 轮换刷新令牌，返回新的 token 对        |
| POST | `/api/v1/auth/logout`         | refresh token | 吊销该登录会话的整个 token family      |
| POST | `/api/v1/auth/change-password`| Bearer       | 修改密码并吊销该用户全部刷新令牌       |
| GET  | `/api/v1/me`                  | Bearer       | 当前用户信息                           |
| GET  | `/api/v1/admin/users`         | Bearer + admin | 当前租户的用户列表                    |

注册与登录通过 `X-Tenant-Id: <uuid>` 指定租户。已认证请求如果同时携带
`X-Tenant-Id`，必须与 token 中的 `tenant_id` 一致，否则返回 403。

## 期望行为

以下命令假设服务监听 `127.0.0.1:3000`。为了便于排版，token 字段在部分输出中省略；
实际响应同时包含 `access_token` 与 `refresh_token`。

注册：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/register \
    -H 'Content-Type: application/json' \
    -H 'X-Tenant-Id: 66666666-6666-6666-6666-666666666666' \
    -d '{"email":"alice@example.com","password":"correct horse battery","display_name":"Alice"}'
{"code":0,"message":"ok","data":{"user":{"id":"...","tenant_id":"66666666-6666-6666-6666-666666666666","email":"alice@example.com","display_name":"Alice","role":"member","created_at":"..."},"tokens":{"access_token":"...","refresh_token":"...","token_type":"Bearer","expires_in":900}}}
```

登录失败统一返回 401，不区分「用户不存在」与「密码错误」：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/login \
    -H 'Content-Type: application/json' \
    -H 'X-Tenant-Id: 66666666-6666-6666-6666-666666666666' \
    -d '{"email":"alice@example.com","password":"wrong password!"}'
{"code":30001,"message":"unauthorized: invalid credentials","data":null}
```

普通成员访问管理员路由返回 403：

```sh
$ curl -s -H "Authorization: Bearer <member-access-token>" \
    http://127.0.0.1:3000/api/v1/admin/users
{"code":30003,"message":"forbidden: admin role required","data":null}
```

刷新令牌轮换成功后，旧刷新令牌立即失效；再次使用旧令牌会触发复用检测，
整个 token family 被吊销：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/refresh \
    -H 'Content-Type: application/json' \
    -d '{"refresh_token":"<old-refresh-token>"}'
{"code":30001,"message":"unauthorized: invalid or expired refresh token","data":null}
```

登出：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/logout \
    -H 'Content-Type: application/json' \
    -d '{"refresh_token":"<refresh-token>"}'
{"code":0,"message":"ok","data":{"logged_out":true}}
```

连续 5 次登录失败后，第 6 次返回 429：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/login \
    -H 'Content-Type: application/json' \
    -H 'X-Tenant-Id: 66666666-6666-6666-6666-666666666666' \
    -d '{"email":"alice@example.com","password":"wrong password!"}'
{"code":30004,"message":"too many requests: too many login attempts; retry in 299s","data":null}
```

## 测试

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

测试覆盖：密码哈希与校验、JWT 签发/校验/轮换、刷新令牌轮换与复用检测、
登出与改密吊销、租户头不匹配、角色授权、登录限流，以及完整的 API 流程。
Argon2 用例需要实际计算哈希，测试耗时约 2 秒。
