# Ch 12 用户系统与认证授权（升级版）

> **本章目标**：把 Ch 11 的项目骨架升级为可用的用户体系：注册后邮箱激活、登录/刷新/登出、基于角色的权限中间件、贯穿所有查询的多租户隔离，以及失败锁定、密码重置与审计日志。读完后你能说明一次登录从密码校验到 access token 校验的完整链路，并能判断一个认证需求应该落在 domain、application、infra 还是 api。
>
> 上一章我们用 `X-Tenant-Id` / `X-User-Id` 两个临时请求头打通项目接口，并明确它们不是安全边界。本章移除这两个头：已认证端点只信任 access token，租户与用户来自签名 claims，角色与权限每次从数据库读取。Ch 10 的 Argon2、JWT 与刷新令牌思路会在这里以分层方式重新落地。

## 12.1 注册、激活、登录与登出

### 12.1.1 用户生命周期

```mermaid
stateDiagram-v2
    [*] --> Pending: register
    Pending --> Active: activate(token)
    Active --> Locked: failed logins
    Locked --> Active: lockout expires
    Active --> Active: login / refresh
    Active --> LoggedOut: logout
    LoggedOut --> Active: login again
```

`Pending` 用户存在于数据库，但 `email_verified_at` 为空；只有激活后才能登录。`Locked` 不是独立状态，而是 `users.locked_until` 非空且仍在未来；锁定到期后自动恢复。`LoggedOut` 表示刷新令牌 family 被吊销，access token 仍会在 `exp` 前有效。

认证相关的 schema 变更集中在 `0002_auth_rbac.sql`：

```sql
{{#include ../../realworld/migrations/0002_auth_rbac.sql}}
```

升级兼容：迁移会把已有用户的 `email_verified_at` 回填为 `created_at`，避免 Ch 11 已有数据在升级后全部无法登录；新注册用户由应用显式写入 `NULL`。

### 12.1.2 注册与邮箱激活

注册用例：

```rust
{{#include ../../realworld/crates/application/src/auth/service.rs:register}}
```

注册流程：

1. `Email::parse` 与 `DisplayName::parse` 完成格式校验，密码长度限制 10–128；
2. `Argon2PasswordHasher` 在 blocking 池计算哈希；
3. `User::new` 构造领域用户，角色固定为 `member`；
4. 仓库写入 `users`，`email_verified_at` 为 `NULL`，`token_version` 为 0；
5. 生成 256 位随机激活 token，数据库只存 SHA-256 摘要，有效期 24 小时；
6. 通过 `Notifier` 发送激活通知；
7. 写审计日志 `auth.register`。

本地通知器：

```rust
{{#include ../../realworld/crates/infra/src/auth/notifier.rs}}
```

`LogNotifier` 把 token 直接写进日志，只适合本地演示与测试。生产环境必须替换为邮件服务，且不要把 token 写进常规日志。测试使用 `CapturingNotifier` 捕获 token，不依赖日志文本。

注册的真实响应（不含 token）：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/register \
    -H 'Content-Type: application/json' \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111' \
    -d '{"email":"alice@example.com","password":"correct horse battery","display_name":"Alice"}'
{"code":0,"message":"ok","data":{"id":"21e1352a-d638-4580-ae6d-8ec729d3daa6","tenant_id":"11111111-1111-1111-1111-111111111111","email":"alice@example.com","display_name":"Alice","role":"member","email_verified":false,"created_at":"2026-12-06T14:42:12.558332Z"}}
```

服务端日志中的激活 token：

```text
INFO infra::auth::notifier: email verification token tenant_id=11111111-... user_id=21e1352a-... email=alice@example.com expires_at=2026-12-07T14:42:12.559011Z token=LxYiakS-YGUACwF_x3GHo6um4h065K-jpOzTwEEhku0
```

激活前登录返回 403 与 `30002`：

```sh
$ curl -s -w '\nHTTP %{http_code}\n' -X POST http://127.0.0.1:3000/api/v1/auth/login \
    -H 'Content-Type: application/json' \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111' \
    -d '{"email":"alice@example.com","password":"correct horse battery"}'
{"code":30002,"message":"please activate your email before logging in","data":null}
HTTP 403
```

激活：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/activate \
    -H 'Content-Type: application/json' \
    -d '{"token":"LxYiakS-YGUACwF_x3GHo6um4h065K-jpOzTwEEhku0"}'
{"code":0,"message":"ok","data":{"message":"email verified"}}
```

注册 handler 只负责 DTO 与上下文转换：

```rust
{{#include ../../realworld/crates/api/src/auth_handlers.rs:register_handler}}
```

### 12.1.3 登录与会话签发

```rust
{{#include ../../realworld/crates/application/src/auth/service.rs:login}}
```

登录顺序：

1. 规范化邮箱，按 `(tenant_id, email)` 查询用户；不存在时执行一次 dummy Argon2 校验，返回统一 401；
2. 检查 `locked_until`，锁定中直接返回 429；
3. 校验密码；失败则递增失败次数，达到阈值写入锁定截止时间；
4. 密码正确但邮箱未验证返回 `30002`；
5. 成功时清零失败计数，写 `auth.login.success` 审计，签发 access token 与 refresh token。

access token 的签发与校验：

```rust
{{#include ../../realworld/crates/infra/src/auth/tokens.rs:issue_access}}
```

```rust
{{#include ../../realworld/crates/infra/src/auth/tokens.rs:verify_access}}
```

claims 中的 `ver` 是用户的 `token_version`。改密时递增版本，旧的 access token 即使签名仍有效，也会在 `AuthUser` 校验阶段被拒绝。`kid`、`iss`、`aud`、`exp` 的校验沿用 Ch 10 的约定。

登录成功响应（token 字段用 `jq` 截取）：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/login \
    -H 'Content-Type: application/json' \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111' \
    -d '{"email":"alice@example.com","password":"correct horse battery"}' \
  | jq '{code, user: .data.user, tokens: {token_type: .data.tokens.token_type, expires_in: .data.tokens.expires_in, access_token_prefix: (.data.tokens.access_token[0:24]), refresh_token: .data.tokens.refresh_token}}'
{
  "code": 0,
  "user": {
    "id": "21e1352a-d638-4580-ae6d-8ec729d3daa6",
    "tenant_id": "11111111-1111-1111-1111-111111111111",
    "email": "alice@example.com",
    "display_name": "Alice",
    "role": "member",
    "email_verified": true,
    "created_at": "2026-12-06T14:42:12.558332Z"
  },
  "tokens": {
    "token_type": "Bearer",
    "expires_in": 900,
    "access_token_prefix": "eyJ0eXAiOiJKV1QiLCJhbGci",
    "refresh_token": "oPl5ZXkeSWldrgLFWpu0R4sS0Bv-Ba7Uf-vji41Hjsc"
  }
}
```

### 12.1.4 刷新与登出

```rust
{{#include ../../realworld/crates/application/src/auth/service.rs:refresh}}
```

刷新令牌是不可透明随机串，数据库只存摘要；轮换在事务中原子消费旧 token，并在同一 family 中插入新 token。旧 token 再次出现时吊销整个 family，与前章一致。

登出按 refresh token 找到 family，吊销全部未撤销记录。access token 不会立即失效，这是 JWT 的固有取舍；需要立即失效时依赖短 TTL 或 `token_version`。

真实轮换与复用检测：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/refresh \
    -H 'Content-Type: application/json' \
    -d '{"refresh_token":"<RT1>"}' \
  | jq '{code, expires_in: .data.tokens.expires_in, new_refresh_token: .data.tokens.refresh_token}'
{
  "code": 0,
  "expires_in": 900,
  "new_refresh_token": "ww_mJ1pXqw3bOP6Fb-8w7zFt3vO2CG-7wHmjyYtd1Q0"
}

$ curl -s -w '\nHTTP %{http_code}\n' -X POST http://127.0.0.1:3000/api/v1/auth/refresh \
    -H 'Content-Type: application/json' \
    -d '{"refresh_token":"<RT1>"}'
{"code":30001,"message":"invalid or expired token","data":null}
HTTP 401
```

## 12.2 RBAC：角色、权限与中间件

### 12.2.1 角色与权限表

`0002_auth_rbac.sql` 创建三张表：

- `roles(name, description)`：角色定义，当前为 `admin` / `member`；
- `permissions(name, description)`：权限点，如 `project:read`；
- `role_permissions(role, permission)`：多对多映射。

种子数据形成矩阵：

| 权限             | admin | member |
| ---------------- | ----- | ------ |
| `project:read`   | ✓     | ✓      |
| `project:write`  | ✓     | ✓      |
| `project:delete` | ✓     | ✗      |
| `user:read`      | ✓     | ✗      |
| `role:manage`    | ✓     | ✗      |

查询角色权限：

```rust
{{#include ../../realworld/crates/infra/src/auth/repository.rs:permissions_repo}}
```

`users.role` 仍是 `admin` / `member` 文本，并通过 `CHECK` 约束限制取值；`roles` 表提供权限映射。这样不用重建 `users` 表，也能在 Ch 13 之后把角色扩展成更细的权限模型。

### 12.2.2 权限中间件

```rust
{{#include ../../realworld/crates/api/src/auth.rs:require_permission}}
```

`PermissionState` 携带 `AuthService` 与权限字符串，与 `AppState` 分离；这样同一个中间件函数可以被不同路由复用：

```rust
{{#include ../../realworld/crates/api/src/lib.rs:router}}
```

项目路由按方法拆分：

- `GET /projects`、`GET /projects/{id}` 走 `project:read`；
- `POST /projects` 走 `project:write`；
- `DELETE /projects/{id}` 走 `project:delete`；
- `GET /users` 走 `user:read`。

中间件先解析 `AuthUser`，查询角色权限，再把 `AuthUser` 写入 request extensions；handler 中的 `AuthUser` 提取器优先读 extensions，避免同一请求重复查库。

真实权限拒绝：

```sh
$ curl -s -w '\nHTTP %{http_code}\n' -X DELETE http://127.0.0.1:3000/api/v1/projects/<id> \
    -H "Authorization: Bearer <member-access-token>"
{"code":30003,"message":"missing permission: project:delete","data":null}
HTTP 403

$ curl -s -w '\nHTTP %{http_code}\n' \
    -H "Authorization: Bearer <member-access-token>" \
    http://127.0.0.1:3000/api/v1/users
{"code":30003,"message":"missing permission: user:read","data":null}
HTTP 403
```

管理员登录后可以删除项目并列出用户：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/login \
    -H 'Content-Type: application/json' \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111' \
    -d '{"email":"demo@example.com","password":"demo password 123"}' \
  | jq '{code, user: .data.user, token_type: .data.tokens.token_type}'
{
  "code": 0,
  "user": {
    "id": "22222222-2222-2222-2222-222222222222",
    "tenant_id": "11111111-1111-1111-1111-111111111111",
    "email": "demo@example.com",
    "display_name": "Demo Admin",
    "role": "admin",
    "email_verified": true,
    "created_at": "2026-12-06T14:43:01.124497Z"
  },
  "token_type": "Bearer"
}

$ curl -s -X DELETE http://127.0.0.1:3000/api/v1/projects/<id> \
    -H "Authorization: Bearer <admin-access-token>"
{"code":0,"message":"ok","data":{"deleted":true}}

$ curl -s -H "Authorization: Bearer <admin-access-token>" \
    http://127.0.0.1:3000/api/v1/users
{"code":0,"message":"ok","data":[{"id":"22222222-2222-2222-2222-222222222222","tenant_id":"11111111-1111-1111-1111-111111111111","email":"demo@example.com","display_name":"Demo Admin","role":"admin","email_verified":true,"created_at":"2026-12-06T14:43:01.124497Z"}]}
```

角色变更后不需要重新登录：`AuthUser` 每次都从数据库读取最新角色，token 里的 `role` 只用于审计展示。

## 12.3 多租户隔离：AuthUser 提取器

### 12.3.1 请求身份

```rust
{{#include ../../realworld/crates/application/src/auth/model.rs:auth_user}}
```

`AuthUser` 只有三个字段：用户、租户、角色。它不携带邮箱、显示名或密码哈希；这些信息通过 `/api/v1/me` 查询。

`AuthUser` 提取器：

```rust
{{#include ../../realworld/crates/api/src/auth.rs:auth_user_extractor}}
```

校验 access token：

```rust
{{#include ../../realworld/crates/application/src/auth/service.rs:authenticate}}
```

校验步骤：

1. `TokenService::verify_access` 校验签名、算法、`iss`、`aud`、`exp` 与 `kid`；
2. 从 claims 取 `tenant_id` 与 `user_id`，按租户与 ID 查询数据库；
3. 比较 `token_version`；不一致说明改密或主动撤销，返回 401；
4. 检查 `email_verified_at`、`disabled`、`deleted_at`；
5. 角色取数据库最新值，而不是 claims 中的快照。

请求同时带 `X-Tenant-Id` 时，已认证路由**不读取**它；租户唯一来源是 token。这样即使客户端改头，也无法跨租户访问。

### 12.3.2 查询过滤

项目仓库的每个方法都带 `tenant_id`：

```sql
SELECT ... FROM projects
WHERE tenant_id = ? AND id = ? AND deleted_at IS NULL
```

handler 不再接收 `X-User-Id`，创建项目时 `owner_id` 来自 `auth.user_id`：

```rust
{{#include ../../realworld/crates/api/src/handlers.rs:create_project_handler}}
```

集成测试 `cross_tenant_project_is_not_visible` 验证：租户 A 创建的项目，用租户 B 的 access token 查询返回 404；数据库层没有跨租户行返回，HTTP 层也不会泄露资源是否存在。

## 12.4 账户安全：失败锁定、密码重置与审计

### 12.4.1 失败锁定

```rust
{{#include ../../realworld/crates/application/src/auth/service.rs:record_failure}}
```

仓库更新失败计数与锁定时间：

```rust
{{#include ../../realworld/crates/infra/src/auth/repository.rs:login_security}}
```

规则：

- 连续失败达到 `max_failed_attempts`（默认 5）后写入 `locked_until = now + 15min`；
- 锁定期间登录在密码校验前返回 429，避免继续消耗 Argon2；
- 成功登录清零计数并清除锁定；
- 用户不存在时执行 dummy 校验，错误信息统一为 `invalid credentials`，避免账号枚举。

真实锁定：

```sh
wrong attempts: 401 401 401 401 401

$ curl -s -w '\nHTTP %{http_code}\n' -X POST http://127.0.0.1:3000/api/v1/auth/login \
    -H 'Content-Type: application/json' \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111' \
    -d '{"email":"alice@example.com","password":"new correct horse battery"}'
{"code":30004,"message":"account locked; retry in 899s","data":null}
HTTP 429
```

### 12.4.2 密码重置

请求重置：

```rust
{{#include ../../realworld/crates/application/src/auth/service.rs:request_password_reset}}
```

确认重置：

```rust
{{#include ../../realworld/crates/application/src/auth/service.rs:reset_password}}
```

仓库在同一事务中更新密码、递增 `token_version` 并吊销全部刷新令牌：

```rust
{{#include ../../realworld/crates/infra/src/auth/repository.rs:reset_password_repo}}
```

安全要点：

- 重置请求对不存在的邮箱也返回 200，避免通过响应差异枚举账号；
- 重置 token 只存摘要，默认 1 小时有效，`kind` 必须匹配 `password_reset`；
- token 原子消费，二次使用返回无效；
- `token_version + 1` 让所有旧 access token 立即失效；
- 刷新令牌全部吊销，旧 refresh token 无法续期；
- 同一事务清理该用户其它未使用的重置 token，避免多封邮件里的 token 继续可用；
- 通过邮箱完成重置本身证明了邮箱可达，仓库用 `COALESCE(email_verified_at, now)` 顺带完成验证。

真实重置流程：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/password-reset/request \
    -H 'Content-Type: application/json' \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111' \
    -d '{"email":"alice@example.com"}'
{"code":0,"message":"ok","data":{"message":"if the account exists, a reset email has been sent"}}
```

日志中出现重置 token：

```text
INFO infra::auth::notifier: password reset token ... token=2ViRzAk_TIdqBqrysg42YVejLX_pZ9y3AXu8lsETXM0
```

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/password-reset/confirm \
    -H 'Content-Type: application/json' \
    -d '{"token":"2ViRzAk_TIdqBqrysg42YVejLX_pZ9y3AXu8lsETXM0","new_password":"new correct horse battery"}'
{"code":0,"message":"ok","data":{"message":"password updated"}}

$ curl -s -w '\nHTTP %{http_code}\n' \
    -H "Authorization: Bearer <old-access-token>" \
    http://127.0.0.1:3000/api/v1/me
{"code":30001,"message":"token has been revoked or account is inactive","data":null}
HTTP 401

$ curl -s -w '\nHTTP %{http_code}\n' -X POST http://127.0.0.1:3000/api/v1/auth/login \
    -H 'Content-Type: application/json' \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111' \
    -d '{"email":"alice@example.com","password":"correct horse battery"}'
{"code":30001,"message":"invalid credentials","data":null}
HTTP 401
```

### 12.4.3 审计日志

```rust
{{#include ../../realworld/crates/infra/src/auth/repository.rs:audit_repo}}
```

审计事件包括：

- `auth.register`、`auth.activate`；
- `auth.login.success`、`auth.login.failed`；
- `auth.refresh`、`auth.logout`；
- `auth.password_reset.requested`、`auth.password_reset.completed`。

审计写入是 best-effort：`AuthService` 忽略审计失败，不让日志故障阻塞登录。生产环境更严谨的做法是 outbox 表 + 异步投递；Ch 17 会把审计日志接入 tracing 与指标。

## 12.5 运行与测试

### 12.5.1 启动

```sh
$ SEED_DEMO=1 cargo run -p api --bin realworld-api
```

```text
INFO realworld_api: seeded demo admin demo@example.com / demo password 123
WARN realworld_api: JWT_CURRENT_SECRET is not set; using the development secret
INFO realworld_api: listening bind_addr=127.0.0.1:3000 database_url=sqlite://realworld.db
```

`SEED_DEMO=1` 只用于本地联调：它创建演示租户与管理员，生产环境应关闭。普通用户通过注册接口创建；激活与重置 token 从日志读取，或替换 `LogNotifier` 为真实邮件服务。

### 12.5.2 测试

```sh
$ cargo test --workspace
...
running 10 tests   # api 集成测试：注册/激活/登录/刷新/密码重置/RBAC/租户隔离
test result: ok. 10 passed; 0 failed
running 4 tests    # application 项目用例
test result: ok. 4 passed; 0 failed
running 17 tests   # domain 值对象/实体
test result: ok. 17 passed; 0 failed
running 14 tests   # infra：Argon2、JWT、认证仓库、SQLite
test result: ok. 14 passed; 0 failed
running 2 tests    # shared 时间工具
test result: ok. 2 passed; 0 failed
```

共 47 个测试。重点用例：

| 测试                                          | 覆盖内容                                      |
| --------------------------------------------- | --------------------------------------------- |
| `register_activate_login_and_me`              | 未激活 403、激活、登录、`/me`、登出、刷新失效 |
| `duplicate_email_is_conflict`                 | 同租户邮箱唯一约束                            |
| `wrong_password_locks_account`                | 失败计数、锁定、429                           |
| `refresh_rotation_and_reuse_detection`        | 轮换、复用检测、family 吊销                   |
| `password_reset_invalidates_old_credentials`  | 重置后旧 access/密码/refresh 全部失效         |
| `member_can_write_but_not_delete_projects`    | RBAC 权限中间件                               |
| `promoted_admin_can_delete_and_list_users`    | 数据库角色变更立即生效                        |
| `cross_tenant_project_is_not_visible`         | 租户 A 的项目对租户 B 返回 404                |
| `missing_bearer_and_invalid_input_are_mapped` | 401/400 与错误码映射                          |

测试使用 `sqlite::memory:` 单连接、`CapturingNotifier` 捕获 token，不绑定端口，也不依赖外部邮件服务。

### 12.5.3 校验命令

```sh
$ cargo fmt --all --check
$ cargo clippy --workspace --all-targets -- -D warnings
$ cargo test --workspace
```

按 Ctrl+C 停机，日志会显示 `shutdown signal received` 与 `sqlite pool closed`。

## 12.6 常见坑

1. **注册响应直接返回激活 token**。示例只在服务端日志/通知器中返回；生产必须通过邮件发送，不能放进 API 响应。
2. **激活/重置 token 明文入库**。数据库泄露后可直接激活账号或重置密码；只存 SHA-256 摘要。
3. **把 token 写进生产日志**。`LogNotifier` 只用于本地演示；生产日志必须脱敏。
4. **未验证邮箱就允许登录**。`email_verified_at` 为空时返回 `30002`，避免虚假邮箱注册。
5. **登录错误区分“用户不存在”和“密码错误”**。攻击者可枚举账号；统一 401，并对不存在用户执行 dummy Argon2。
6. **锁定只按账号维度**。攻击者可故意失败锁定受害者；生产应叠加 IP/全局限流与告警（Ch 18）。
7. **密码重置不失效旧 access token**。只改密码不递增 `token_version`，旧 token 仍可用；必须在同一事务里更新版本并吊销 refresh。
8. **忘记校验 `token_version`**。JWT 签名有效不代表会话仍有效；`AuthUser` 每次请求都要比对数据库版本。
9. **信任 JWT 里的角色**。角色是签发时快照；本章从数据库读取最新角色，降级立即生效。
10. **已认证路由继续读 `X-Tenant-Id`**。请求头可伪造；租户唯一来源应是 token claims。
11. **刷新令牌复用检测误伤并发刷新**。客户端应单飞，或服务端加短宽限期；严格策略下多个标签页可能被强制下线。
12. **一次性 token 可重复消费**。激活/重置 token 必须原子 `UPDATE ... WHERE consumed_at IS NULL`，并校验 `kind`。
13. **重置 token 当作激活 token**。`account_tokens.kind` 必须与调用场景匹配，避免跨用途使用。
14. **审计写入阻塞主流程**。审计失败不应让登录失败；示例 best-effort，生产可用 outbox/异步队列。
15. **把邮箱或 token 写进审计 metadata**。审计日志同样会泄露 PII；只记录必要 ID 与动作。
16. **RBAC 权限缓存不失效**。本章每次查询数据库，保证角色变更立即生效；引入缓存后必须处理失效。
17. **跨租户查询漏 `tenant_id`**。仓库方法必须带租户条件，并用集成测试锁定。
18. **登录请求体没有大小限制**。超长密码/JSON 会放大 Argon2 与日志成本；配置 `DefaultBodyLimit` 与密码长度上限。

## 12.7 小结

> **生命周期**：注册创建未验证用户，激活 token 只存摘要；登录要求邮箱已验证，失败计数与锁定时间落库；登出吊销 refresh family。

> **会话**：access token 是短期 JWT，claims 含 `tenant_id`、`role` 与 `token_version`；refresh token 是不透明随机串，数据库只存摘要，轮换与复用检测沿用 Ch 10。

> **RBAC**：`roles` / `permissions` / `role_permissions` 三张表 + 种子矩阵；API 用 `PermissionState` 与 `require_permission` 按方法保护路由；角色从数据库读取，变更立即生效。

> **多租户**：`AuthUser` 提取器从 Bearer token 解析身份，校验 `token_version`、邮箱验证、禁用与软删除；handler 只用 `auth.tenant_id` 查询，`X-Tenant-Id` 只用于注册/登录等未认证入口。

> **账户安全**：失败锁定、密码重置、`token_version` 失效旧 access、吊销全部 refresh、审计日志；一次性 token 原子消费，错误信息避免账号枚举。

下一章进入业务 CRUD：项目与任务接口会复用本章的 `AuthUser`、权限矩阵与多租户过滤；Ch 13 还会补分页、乐观锁与更复杂的查询。

## 12.8 习题

1. 基础题：完成注册 → 从日志取激活 token → 激活 → 登录 → `/me` 的全流程，记录每一步状态码与错误码。
2. 基础题：连续 5 次错误密码，记录第 5 次与第 6 次的响应；把 `AuthConfig.max_failed_attempts` 改为 3，观察锁定阈值。
3. 基础题：用成员账号尝试 `DELETE /api/v1/projects/{id}` 与 `GET /api/v1/users`，解释 403 与 `30003` 的来源。
4. 进阶题：增加 `POST /api/v1/auth/resend-activation`，对未验证用户重新发送激活 token；要求旧 token 失效或设置重发冷却。
5. 进阶题：给密码重置增加“重置后通知原邮箱”的审计事件，并保证通知失败不回滚密码更新。
6. 进阶题：实现按 IP 的登录失败限制，与账号锁定叠加；思考反向代理下如何安全获取客户端 IP。
7. 进阶题：把 `LogNotifier` 替换为 SMTP 实现，用 trait object 注入；补一个发送失败的测试，说明注册/重置的错误语义。
8. 进阶题：为 `AuthRepository` 写内存实现，给 `AuthService` 补注册/登录/重置的单元测试，比较与 API 集成测试的覆盖差异。
9. 进阶题：实现权限缓存（如 `moka` 或 `HashMap` + TTL），并处理角色变更后的缓存失效；评估一致性与性能。
10. 思考题：为什么 `AuthUser` 要从数据库读取角色与 `token_version`，而不是完全信任 JWT claims？这会带来多少次查询，如何优化？
11. 思考题：多实例部署时，激活/重置 token、刷新令牌、锁定计数分别应该放在哪里？SQLite 方案在哪些场景会失效？

## 本章对应代码路径

- `realworld/migrations/0002_auth_rbac.sql`：12.1–12.4 的认证列、刷新令牌、账号 token、RBAC 与审计表
- `realworld/crates/domain/src/user.rs`：12.1 的 `UserSnapshot` / `User::restore`
- `realworld/crates/shared/src/time.rs`：12.1 的固定宽度时间戳与 `add_seconds`（2 个测试）
- `realworld/crates/application/src/error.rs`：12.1–12.4 的认证错误变体（401/403/429 语义）
- `realworld/crates/application/src/auth/ports.rs`：12.1–12.4 的 `AuthRepository`、`TokenService`、`PasswordHasher`、`Notifier` 与 `AuthConfig`
- `realworld/crates/application/src/auth/service.rs`：12.1–12.4 的注册、激活、登录、刷新、登出、鉴权、密码重置与失败计数
- `realworld/crates/infra/src/auth/password.rs`：12.1 的 Argon2id 密码哈希（2 个测试）
- `realworld/crates/infra/src/auth/tokens.rs`：12.1 的 JWT 签发/校验与不透明 token（3 个测试）
- `realworld/crates/infra/src/auth/notifier.rs`：12.1 的本地激活/重置通知器
- `realworld/crates/infra/src/auth/repository.rs`：12.1–12.4 的 SQLite 认证仓库、锁定、重置、RBAC 与审计（4 个测试）
- `realworld/crates/infra/src/sqlite.rs`：连接池、迁移、项目仓库与演示种子（5 个测试）
- `realworld/crates/api/src/auth.rs`：12.2 / 12.3 的 `AuthUser` 提取器与权限中间件
- `realworld/crates/api/src/auth_handlers.rs`：12.1 的注册/登录/刷新/登出/密码重置 handler
- `realworld/crates/api/src/lib.rs`：12.2 的路由与按方法权限分层
- `realworld/crates/api/src/error.rs`：12.1–12.4 的 401/403/429 与错误码映射
- `realworld/crates/api/src/main.rs`：12.5 的组合根与演示管理员种子
- `realworld/crates/api/tests/api.rs`：12.5 的 10 个认证/授权/租户隔离集成测试
- `realworld/README.md`：运行方式、路由表、环境变量与演示账号
- `src/part3/ch12-user-system.md`：本章书稿
