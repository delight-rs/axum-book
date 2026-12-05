# Ch 10 认证与会话基础

> **本章目标**：在 Ch 9 的 SQLite 仓库之上实现一套可运行的认证链路：Argon2id 密码哈希、JWT access token、可轮换的刷新令牌、`AuthUser` 提取器、角色授权与登录限流。读完后你能说明每个 token 的生命周期、每类失败该返回 401 还是 403，并能独立完成注册、登录、刷新、登出与改密的端到端验证。
>
> 上一章我们把任务数据落到 SQLite，并用 `X-Tenant-Id` 手工传递租户。这个请求头来自客户端，不能作为安全边界：任何人改一个 UUID 就能尝试访问别的租户。本章把租户与用户身份放进经过签名的 token，由服务端验证后再交给 handler；Ch 9 的连接池、仓库模式与时间格式约定会继续使用。

## 10.1 认证、授权与会话选型

### 10.1.1 认证与授权是两件事

认证（authentication）回答「你是谁」，授权（authorization）回答「你能做什么」。两者失败时的 HTTP 状态不同：

| 问题         | 名称 | 典型失败原因                   | 状态码 |
| ------------ | ---- | ------------------------------ | ------ |
| 你是谁？     | 认证 | 密码错误、token 过期、缺少凭据 | 401    |
| 你能做什么？ | 授权 | 角色不足、跨租户访问、权限不够 | 403    |

这条区分会贯穿本章：`AuthUser` 提取器负责认证，失败返回 `30001`；`require_admin` 负责授权，失败返回 `30003`。把两者混成一个 401，会让客户端无法判断应该重新登录还是放弃操作。

### 10.1.2 三种常见的会话形态

Web 应用保存登录态的方式主要有三类：

| 维度       | 服务端 Session           | JWT access token                             | 不透明 token（opaque token）    |
| ---------- | ------------------------ | -------------------------------------------- | ------------------------------- |
| 状态存放   | 服务端内存或 Redis       | 客户端持有，服务端只验签                     | 服务端数据库或 Redis            |
| 客户端携带 | Cookie                   | `Authorization: Bearer <JWT>`                | `Authorization: Bearer <token>` |
| 撤销       | 删除服务端记录，立即生效 | 到期前难以撤销                               | 删除或标记记录，立即生效        |
| 跨服务验证 | 需要共享会话存储         | 持有公钥（RS256）或共享密钥（HS256）即可验证 | 每个服务都要查存储              |
| 体积       | Cookie 很小              | 数百字节，随 claims 增长                     | 固定长度随机串                  |
| 典型场景   | 同域 Web、需要即时踢下线 | 多服务 API、短生命周期凭据                   | 刷新令牌、一次性链接、API Key   |

JWT 的核心取舍是「无状态验证」：服务端不需要查询存储，只要签名有效、claims 未过期就放行。代价是撤销困难——token 一旦签发，在 `exp` 之前都有效。因此生产系统通常采用混合方案：

- **access token 用 JWT，有效期短**（示例 15 分钟），减少每次请求查库；
- **refresh token 用不透明随机串，有效期长**（示例 30 天），只用于换取新的 access token；
- **refresh token 在服务端存摘要**，可以轮换、吊销与检测复用。

本章示例采用的就是这套组合。示例用 SQLite 保存刷新令牌，保证单机可直接运行；多实例部署时，应把会话状态迁移到 Redis 等共享存储，Ch 17 会把 Redis 纳入就绪探针，Ch 20 讨论生产部署。

> Cookie 还是 `Authorization` 头？浏览器同域应用可以把会话放在 `HttpOnly; Secure; SameSite=Lax` 的 Cookie 中，降低 XSS 读取 token 的风险，但要额外处理 CSRF。面向移动端、命令行或第三方集成的 API 更适合 Bearer 头。示例为了便于 `curl` 演示，把 token 放在 JSON 响应里；浏览器端的 Cookie 封装与 CSRF 防护会在 Ch 12 的用户系统升级中继续讨论。

### 10.1.3 一次登录与一次受保护请求

```mermaid
flowchart TD
    A[客户端] -->|POST /auth/login| B[登录 handler]
    B --> C[规范化邮箱与密码]
    C --> D{限流检查}
    D -->|已锁定| E[429]
    D -->|允许| F[按租户与邮箱查用户]
    F --> G{Argon2 校验}
    G -->|失败| H[401 并记录失败]
    G -->|成功| I[签发 access token]
    I --> J[生成 refresh token]
    J --> K[数据库存 SHA-256 摘要]
    K --> L[返回 token 对]
    L --> M[客户端携带 Bearer 访问 API]
    M --> N[AuthUser 提取器]
    N --> O{签名与 claims 校验}
    O -->|失败| P[401]
    O -->|成功| Q[handler]
    Q --> R[返回业务数据]
```

图中两个分支对应两类凭据：登录接口用密码换取 token；业务接口用 access token 证明身份。刷新令牌只在 `/auth/refresh` 使用，不参与普通业务请求。

### 10.1.4 启动示例

示例默认使用当前目录的 `ch10.db`，监听 `127.0.0.1:3000`。在 `examples/ch10-auth` 目录下首次启动会自动创建数据库并执行迁移：

```sh
$ DATABASE_URL=sqlite://ch10.db \
  SEED_ADMIN_TENANT_ID=55555555-5555-5555-5555-555555555555 \
  SEED_ADMIN_EMAIL=admin@example.com \
  SEED_ADMIN_PASSWORD='admin password 123' \
  cargo run
```

```text
INFO ch10_auth: seeded admin user user_id=d769511e-3224-4cc4-8e04-460dc87fb71f
WARN ch10_auth: JWT_CURRENT_SECRET is not set; using the development secret
INFO ch10_auth: listening bind_addr=127.0.0.1:3000 database_url=sqlite://ch10.db
```

`JWT_CURRENT_SECRET` 未设置时使用开发密钥并打印警告；生产环境必须通过环境变量或密钥管理服务注入至少 32 字节的随机密钥。管理员种子只在三个 `SEED_ADMIN_*` 变量同时存在时执行，用户已存在则跳过。完整环境变量表见 `examples/ch10-auth/README.md`。

## 10.2 密码存储：Argon2id

### 10.2.1 为什么不能用 SHA-256

密码哈希的目标不是「不可逆」这么简单，而是**让离线爆破足够昂贵**。攻击者拿到数据库后，可以对候选密码逐个计算哈希并比对。现代 GPU 上的 SHA-256 每秒可计算数十亿次，用户密码的熵又通常不高，因此必须使用专门的口令哈希函数：

- **加盐（salt）**：每个用户使用不同的随机盐，相同的密码得到不同的哈希，阻止彩虹表与批量比对；
- **慢哈希**：通过可调的计算成本降低单位时间内的尝试次数；
- **内存硬（memory-hard）**：要求大量内存，削弱 GPU/ASIC 的并行优势。

Argon2 是当前推荐的口令哈希算法，有三个变体：

| 变体     | 访存模式 | 说明                                     |
| -------- | -------- | ---------------------------------------- |
| Argon2d  | 数据相关 | 抗 GPU 强，但存在侧信道风险              |
| Argon2i  | 数据无关 | 抗侧信道，但抗 GPU 稍弱                  |
| Argon2id | 混合     | 前半段数据无关，后半段数据相关；默认推荐 |

示例使用 `Argon2::default()`，即 Argon2id、`m=19456 KiB`（19 MiB）、`t=2`、`p=1`、输出 32 字节，与 OWASP 的基线建议一致。数据库里保存的是 PHC 字符串，例如：

```text
$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHQ$...
```

PHC 字符串自带算法、版本、参数与盐，校验时不需要额外的列。升级参数后，旧哈希仍能按其自带参数验证；可以在用户下次登录成功时重新哈希并更新。

### 10.2.2 密码服务

```rust
{{#include ../../examples/ch10-auth/src/password.rs:password_service}}
```

同步计算部分展示了 PHC 字符串的生成与校验：

```rust
{{#include ../../examples/ch10-auth/src/password.rs:password_sync_helpers}}
```

三个细节值得展开：

1. **`spawn_blocking`**。Argon2 是 CPU 与内存密集操作，单次计算可能占用几十毫秒。如果直接在 tokio worker 线程上执行，会阻塞同一线程上的其他异步任务（Ch 8 已讨论）。`PasswordService` 把 `hash_sync` / `verify_sync` 放进 blocking 线程池，await 结果后再回到异步上下文。
2. **随机盐**。`SaltString::generate(&mut OsRng)` 每次生成新盐，所以同一密码两次注册得到不同哈希。测试 `same_password_gets_different_salts` 锁定了这个行为。
3. **常时间校验**。`Argon2::verify_password` 内部按固定流程比较摘要，不因前缀匹配长度提前返回。上层的 `verify` 只返回 `bool`，不区分「用户不存在」与「密码错误」。

`PasswordService::new` 还会预先计算一个 `dummy_hash`。登录时如果用户不存在，代码仍会对这个假哈希执行一次校验，使响应时间接近真实用户；这叫**等时校验（timing equalization）**。它不能消除所有时间差（数据库查询本身也有差异），但能显著降低通过响应时间枚举账号的可行性。

### 10.2.3 参数调优

Argon2 的参数没有一组放之四海皆准的值，需要在目标服务器上实测：

| 参数 | 含义            | 调整方向                                   |
| ---- | --------------- | ------------------------------------------ |
| `m`  | 内存成本（KiB） | 越大越抗 GPU，但并发登录时内存占用成倍增加 |
| `t`  | 迭代次数        | 越大越慢，线性增加 CPU 时间                |
| `p`  | 并行度          | 通常设为 1；提高后需要相应增加内存与线程   |

调优步骤：

1. 以 OWASP 基线 `m=19 MiB, t=2, p=1` 为起点；
2. 在目标机型上测量单次哈希耗时，目标通常是**几十毫秒到数百毫秒**；
3. 估算峰值登录 QPS × 单次耗时，确认 blocking 池与 CPU 能承受；
4. 写压力测试，观察登录尾延迟与内存峰值，再决定是否提高参数。

参数过高会把登录变成拒绝服务入口：攻击者并发提交登录请求，每个请求都触发一次高成本哈希。参数过低则降低离线爆破成本。两者之间需要用真实硬件数据权衡，而不是照抄一个数字。

### 10.2.4 用户表与注册

```sql
{{#include ../../examples/ch10-auth/migrations/0001_users.sql}}
```

`password_hash` 只存 PHC 字符串，不存明文，也不存可逆密文。`UNIQUE (tenant_id, email)` 保证同一租户内邮箱唯一；不同租户可以有相同邮箱，这是多租户系统常见的要求。UUID 以 `BLOB` 存储、时间以固定宽度 RFC3339 `TEXT` 存储，沿用 Ch 9 的约定。

创建用户的仓库方法：

```rust
{{#include ../../examples/ch10-auth/src/repository.rs:create_user}}
```

`INSERT ... RETURNING` 在一条语句里完成写入并取回完整记录。SQLite 的唯一约束冲突会返回数据库错误，仓库层通过 `error.is_unique_violation()` 转成 `AuthRepoError::Conflict`，最终映射为 409 与错误码 `20003`。这样 handler 不需要解析数据库错误文本。

注册请求的真实响应（下面用 `jq` 选取关键字段，token 字段省略；没有安装 `jq` 时可以去掉管道，直接查看完整 JSON）：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/register \
    -H 'Content-Type: application/json' \
    -H 'X-Tenant-Id: 66666666-6666-6666-6666-666666666666' \
    -d '{"email":"alice@example.com","password":"correct horse battery","display_name":"Alice"}' \
  | jq '{code, user: .data.user, tokens: {token_type: .data.tokens.token_type, expires_in: .data.tokens.expires_in}}'
{
  "code": 0,
  "user": {
    "id": "43d943e2-24d2-4cc5-a819-3e0616066ab7",
    "tenant_id": "66666666-6666-6666-6666-666666666666",
    "email": "alice@example.com",
    "display_name": "Alice",
    "role": "member",
    "created_at": "2026-12-05T13:58:17.277873Z"
  },
  "tokens": {
    "token_type": "Bearer",
    "expires_in": 900
  }
}
```

注册成功返回 201。响应中的 `PublicUser` 不包含 `password_hash`；数据库模型 `User` 也刻意没有派生 `Debug`，避免调试日志意外打印哈希。这个取舍会在「常见坑」再次提到。

密码策略在 `model.rs` 中集中实现：邮箱去空白并转小写，密码长度限制为 10–128 个字符，`display_name` 限制为 1–50 个字符。长度上限不只是产品规则，也是输入边界：没有上限时，超长密码会放大哈希与日志的成本。

## 10.3 JWT：签发、校验与密钥轮换

### 10.3.1 JWT 的结构

JWT 由三段 Base64URL 文本组成，以 `.` 分隔：

```text
header.payload.signature
```

- **header**：算法与密钥 ID，例如 `{"typ":"JWT","alg":"HS256","kid":"k1"}`；
- **payload**：claims，例如用户 ID、租户、角色、签发时间与过期时间；
- **signature**：对 `header.payload` 的签名，防止篡改。

Base64URL 只是编码，不是加密。任何人都能解码 payload 并读取其中的字段。签名保证的是**完整性**（内容未被修改）与**来源可信**（由持有密钥的一方签发），不保证**机密性**。因此 claims 里不能放密码、手机号、身份证号等敏感数据。

### 10.3.2 最小 claims

```rust
{{#include ../../examples/ch10-auth/src/model.rs:claims}}
```

逐个字段说明：

| 字段        | 作用                                       |
| ----------- | ------------------------------------------ |
| `sub`       | 用户 ID；JWT 标准字段                      |
| `tenant_id` | 租户 ID；业务自定义字段                    |
| `role`      | 角色；用于路由级授权                       |
| `jti`       | token 唯一 ID；用于审计与将来的撤销列表    |
| `iat`       | 签发时间；秒级 Unix 时间戳                 |
| `exp`       | 过期时间；秒级 Unix 时间戳                 |
| `iss`       | 签发方；验证方据此拒绝其他系统签发的 token |
| `aud`       | 接收方；防止 token 被拿到其他服务复用      |

claims 应该尽量小：JWT 会随每个请求发送，字段越多，带宽与解析成本越高；更重要的是，claims 在 token 有效期内是**快照**。如果把用户的完整权限列表放进 token，权限变更后必须等 token 过期才生效。示例只放 `role`，并在需要更细权限时查库或使用短 TTL。

### 10.3.3 签发

`JwtKeys` 保存当前密钥、可选的上一把密钥、`iss`/`aud` 与 access TTL：

```rust
{{#include ../../examples/ch10-auth/src/jwt.rs:jwt_key_material}}
```

```rust
{{#include ../../examples/ch10-auth/src/jwt.rs:jwt_issue}}
```

签发流程：

1. 取当前时间 `now`，计算 `exp = now + access_ttl_secs`；
2. 构造 `Claims`，`jti` 使用 `Uuid::new_v4()`；
3. 创建 `Header::new(Algorithm::HS256)`，把当前密钥的 `kid` 写入 header；
4. 用当前密钥调用 `encode`，得到 JWT 字符串。

`kid` 本身不是密钥，它位于 header 中，并随 header 一起被签名覆盖；验证方用它选择对应的密钥。因此 `kid` 可以公开，但必须与密钥正确对应。

### 10.3.4 校验

```rust
{{#include ../../examples/ch10-auth/src/jwt.rs:jwt_verify}}
```

校验顺序与安全要点：

1. **先解析 header，取 `kid`**。没有 `kid` 或 `kid` 未知的 token 直接拒绝，避免在密钥轮换期间误用错误的密钥。
2. **固定算法**。`Validation::new(Algorithm::HS256)` 只接受 HS256。如果验证方盲目相信 header 里的 `alg`，攻击者可以把算法改成 `none` 或换成非对称算法，制造算法混淆漏洞。
3. **校验 `iss` 与 `aud`**。`set_issuer` / `set_audience` 限制 token 的签发方与接收方，防止其他系统签发的 token 在本服务复用。
4. **要求必要 claims**。`set_required_spec_claims(&["exp", "iss", "aud", "sub"])` 拒绝缺失字段的 token。
5. **允许时钟偏移**。`leeway = 5` 秒，容忍签发方与验证方之间的轻微时钟误差；设置过大等于延长 token 寿命。
6. **校验过期**。`validate_exp = true` 是默认行为，这里显式写出，提醒读者它是安全边界的一部分。

所有校验失败都返回统一的 `401` 与 `invalid or expired token`，不向客户端泄露是哪一步失败。服务端日志可以记录更细的原因，但不要记录完整 token。

### 10.3.5 HS256 与 RS256

示例使用 HS256（HMAC-SHA256），签名与验证共用同一个密钥：

| 维度     | HS256                   | RS256 / EdDSA                  |
| -------- | ----------------------- | ------------------------------ |
| 密钥     | 共享 secret             | 私钥签名，公钥验证             |
| 多服务   | 每个验证方都持有 secret | 只分发公钥，泄露风险更低       |
| 性能     | 快                      | 非对称运算稍慢                 |
| 密钥轮换 | 需要同步更新所有服务    | 通过 JWKS 发布公钥，轮换更平滑 |
| 适用场景 | 单服务、内部系统        | 多服务、第三方集成、公开 API   |

单服务场景下 HS256 足够；一旦有多个服务需要验证 token，或者验证方不完全可信，就应该换成 RS256 或 EdDSA。切换时保持 `kid` 机制不变：验证方根据 header 选择对应公钥即可。

### 10.3.6 `kid` 轮换

密钥不能永久不变。轮换的难点不是「换一把新密钥」，而是「换的过程中不能让已签发的 token 立刻失效」。示例的做法是同时保留当前密钥与上一把密钥：

```rust
{{#include ../../examples/ch10-auth/src/jwt.rs:jwt_rotation}}
```

轮换步骤：

1. 配置 `k2` 为当前密钥，`k1` 为 `previous`；
2. 新 token 用 `k2` 签发，header 中 `kid=k2`；
3. 旧 token 的 `kid=k1`，验证时回退到 `previous`，在过期前继续可用；
4. 等待至少一个 access token TTL（加上 leeway）后，移除 `k1`；
5. 需要再次轮换时，把 `k2` 放入 `previous`，引入 `k3`。

如果直接删除旧密钥，所有已签发的 access token 会立即验证失败，用户被迫重新登录。轮换窗口应覆盖最长 token 寿命，而不是「部署完成」就删除旧密钥。

### 10.3.7 解码一个真实 token

把注册响应中的 access token 取出并解码 payload，可以看到 claims 的实际内容：

```json
{
    "sub": "43d943e2-24d2-4cc5-a819-3e0616066ab7",
    "tenant_id": "66666666-6666-6666-6666-666666666666",
    "role": "member",
    "jti": "4286a0cb-c766-4bed-b697-5c5de3232f00",
    "iat": 1796479097,
    "exp": 1796479997,
    "iss": "axum-book",
    "aud": "axum-book-api"
}
```

`exp - iat = 900`，对应 `JWT_ACCESS_TTL_SECS=900`。`jti` 每次登录都不同，即使同一用户在同一秒登录，token 也不相同。payload 中没有邮箱与显示名——这些信息可以通过 `/api/v1/me` 查询，不需要放进每个请求都携带的 token。

## 10.4 `AuthUser` 提取器与角色授权

### 10.4.1 为什么用 `FromRequestParts`

Ch 4 讲过两类提取器：

- `FromRequestParts` 只读取请求头、路径、查询参数等「不消耗请求体」的部分；
- `FromRequest` 需要取得请求体所有权，因此只能作为最后一个提取器。

认证只需要 `Authorization` 头，不需要请求体，所以 `AuthUser` 实现 `FromRequestParts`。这样它可以和 `Json<ChangePasswordRequest>` 等消耗请求体的提取器同时使用，且顺序不受限制。

```rust
{{#include ../../examples/ch10-auth/src/auth_user.rs:auth_user_extractor}}
```

实现步骤：

1. 从 `parts.headers` 读取 `Authorization`；
2. 去掉 `Bearer ` 前缀，得到 token 字符串；
3. 调用 `state.service().jwt().verify_access_token(token)`；
4. 如果请求同时携带 `X-Tenant-Id`，解析并与 `claims.tenant_id` 比较；
5. 返回 `AuthUser { user_id, tenant_id, role }`。

第 4 步是本章新增的安全边界。Ch 9 的 `X-Tenant-Id` 是客户端说「我想操作哪个租户」；本章的 `X-Tenant-Id` 只能作为**一致性校验**：它必须与 token 中的租户相同，否则返回 403。真正的租户来源是签名 token，而不是请求头。这样即使攻击者修改请求头，也无法跨租户访问。

`AppState` 只持有一个 `AuthService`，提取器通过 `state.service()` 访问 JWT 验证能力：

```rust
{{#include ../../examples/ch10-auth/src/lib.rs:app_state}}
```

### 10.4.2 提取器与 handler

注册 handler 展示了「读取租户头 → 调用服务 → 包装响应」的固定结构：

```rust
{{#include ../../examples/ch10-auth/src/lib.rs:register_handler}}
```

`tenant_id(&headers)` 从 `X-Tenant-Id` 解析 UUID，缺失或格式错误返回 `10000`。注册成功返回 201；登录成功返回 200。handler 不直接操作数据库，也不直接验签，职责保持在参数提取与响应包装。

### 10.4.3 路由级管理员校验

```rust
{{#include ../../examples/ch10-auth/src/auth_user.rs:require_admin}}
```

`require_admin` 是一个普通的 axum 中间件：

1. 参数中的 `auth: AuthUser` 触发提取器，验证失败直接返回 401；
2. `auth.is_admin()` 为假时返回 403；
3. 通过后调用 `next.run(request)`，把请求交给 handler。

路由组织如下：

```rust
{{#include ../../examples/ch10-auth/src/lib.rs:app}}
```

`admin` 子路由先挂上 `/api/v1/admin/users`，再用 `route_layer` 加上 `require_admin`。`route_layer` 只作用于已经匹配到该子路由的请求，不影响 `/healthz`、登录等公开端点；最后 `merge` 回主路由，并统一注入 `AppState`。

这种写法的好处是：授权规则与路由定义放在一起，新增管理员端点时只要挂到 `admin` 子路由就会自动受保护，不需要在每个 handler 里重复写 `if !auth.is_admin()`。

注意：`require_admin` 与管理员 handler 都声明了 `AuthUser`，同一个请求会执行两次 JWT 验签。HMAC 验签成本不高，示例保留这种写法以强调两处职责；如果压测显示验签成为瓶颈，可以在中间件中把解析后的 claims 写入 request extensions，让提取器优先读取 extensions，避免重复解析。

### 10.4.4 受保护请求的真实验证

普通成员访问 `/api/v1/me`：

```sh
$ curl -s -H "Authorization: Bearer <member-access-token>" \
    http://127.0.0.1:3000/api/v1/me
{"code":0,"message":"ok","data":{"id":"43d943e2-24d2-4cc5-a819-3e0616066ab7","tenant_id":"66666666-6666-6666-6666-666666666666","email":"alice@example.com","display_name":"Alice","role":"member","created_at":"2026-12-05T13:58:17.277873Z"}}
```

同一成员访问管理员路由：

```sh
$ curl -s -w '\nHTTP %{http_code}\n' \
    -H "Authorization: Bearer <member-access-token>" \
    http://127.0.0.1:3000/api/v1/admin/users
{"code":30003,"message":"forbidden: admin role required","data":null}
HTTP 403
```

管理员登录后访问同一路由：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/login \
    -H 'Content-Type: application/json' \
    -H 'X-Tenant-Id: 55555555-5555-5555-5555-555555555555' \
    -d '{"email":"admin@example.com","password":"admin password 123"}' \
  | jq '{code, user: .data.user, token_type: .data.tokens.token_type}'
{
  "code": 0,
  "user": {
    "id": "d769511e-3224-4cc4-8e04-460dc87fb71f",
    "tenant_id": "55555555-5555-5555-5555-555555555555",
    "email": "admin@example.com",
    "display_name": "Admin",
    "role": "admin",
    "created_at": "2026-12-05T13:58:10.894658Z"
  },
  "token_type": "Bearer"
}

$ curl -s -H "Authorization: Bearer <admin-access-token>" \
    http://127.0.0.1:3000/api/v1/admin/users
{"code":0,"message":"ok","data":[{"id":"d769511e-3224-4cc4-8e04-460dc87fb71f","tenant_id":"55555555-5555-5555-5555-555555555555","email":"admin@example.com","display_name":"Admin","role":"admin","created_at":"2026-12-05T13:58:10.894658Z"}]}
```

注意：管理员列表只返回**当前租户**的用户。`list_users(auth)` 使用 `auth.tenant_id` 作为查询条件，而不是从请求头读取。角色授权解决「是不是管理员」，租户条件解决「管理哪个租户的数据」，两者缺一不可。

## 10.5 刷新令牌：轮换、复用检测与登出

### 10.5.1 为什么需要刷新令牌

access token 有效期短，是为了缩小泄露后的可用窗口；但让用户每 15 分钟重新输密码不可接受。刷新令牌承担「长期凭据」的角色：

- 登录成功后，服务端同时签发 access token 与 refresh token；
- access token 过期后，客户端用 refresh token 换一对新的 token；
- refresh token 只发送给刷新端点，不随普通业务请求发送，暴露面更小。

与 access token 不同，示例的 refresh token 是**不透明随机串**：32 字节随机数，Base64URL 编码后 43 个字符。服务端不解析它，只把它当作数据库中的索引。

### 10.5.2 只存摘要，不存明文

```rust
{{#include ../../examples/ch10-auth/src/token.rs:refresh_token_helpers}}
```

刷新令牌只存 SHA-256 摘要，原因与密码不同：

- 密码是低熵的人类输入，必须用 Argon2 这类慢哈希抵抗离线爆破；
- 刷新令牌是 256 位随机数，暴力搜索不可行，SHA-256 的快速计算不会降低安全性；
- 刷新是高频操作，如果每次都用 Argon2，会带来不必要的延迟与 CPU 开销。

数据库泄露时，攻击者拿到的是摘要，无法反推出原始 token；原始 token 只在响应中返回一次。`token_hash` 列有唯一约束，查询与轮换都通过摘要定位。

### 10.5.3 刷新令牌表

```sql
{{#include ../../examples/ch10-auth/migrations/0002_refresh_tokens.sql}}
```

字段含义：

| 字段          | 作用                                         |
| ------------- | -------------------------------------------- |
| `id`          | 每次轮换生成的新记录 ID                      |
| `user_id`     | 所属用户；外键删除时级联删除                 |
| `family_id`   | 同一次登录派生出的所有 token 共享的 ID       |
| `token_hash`  | 刷新令牌的 SHA-256 摘要，唯一                |
| `expires_at`  | 过期时间；固定宽度 RFC3339，字典序等于时间序 |
| `revoked_at`  | 吊销时间；`NULL` 表示仍有效                  |
| `created_at`  | 创建时间                                     |
| `replaced_by` | 轮换后指向新记录的 ID，用于审计与复用排查    |

三个索引分别服务「按用户查」「按 family 吊销」「按过期时间清理」。`expires_at` 使用 `TEXT` 而不是整数时间戳，是为了沿用 Ch 9 的约定；固定 6 位小数保证字符串比较与时间比较一致。

### 10.5.4 轮换流程

```mermaid
sequenceDiagram
    participant C as 客户端
    participant S as 认证服务
    participant D as SQLite
    C->>S: refresh(RT1)
    S->>D: UPDATE RT1 置 revoked_at
    S->>D: INSERT RT2 同一 family
    S-->>C: 新 access + RT2
    Note over C,S: RT1 再次被使用
    C->>S: refresh(RT1)
    S->>D: 吊销整个 family
    S-->>C: 401
```

正常的刷新请求会消耗旧 token，并签发同 family 的新 token。旧 token 被再次使用时，说明它可能已经泄露：攻击者与合法客户端都持有 RT1，先到达的请求完成轮换，后到达的请求触发复用检测。服务端无法判断谁是攻击者，因此采取保守策略：**吊销整个 family，让双方都重新登录**。

插入与轮换的仓库代码：

```rust
{{#include ../../examples/ch10-auth/src/repository.rs:insert_refresh}}
```

```rust
{{#include ../../examples/ch10-auth/src/repository.rs:rotate_refresh}}
```

轮换在事务中完成，顺序很关键：

1. 先执行 `UPDATE ... WHERE token_hash = ? AND revoked_at IS NULL AND expires_at > ?`，用 `RETURNING` 取回旧记录；
2. 如果更新到一行，说明旧 token 有效，且当前事务完成了对它的消费；随后插入新记录并提交；
3. 如果没有更新到行，再查询该 token：
    - `revoked_at` 非空：判定为复用，吊销整个 family；
    - 已过期：吊销整个 family；
    - 不存在：返回统一无效错误；
4. 任何分支都不向客户端区分「复用」「过期」「不存在」。

先写后读的另一个原因是 SQLite 的锁行为：如果先 `SELECT` 再尝试升级为写事务，并发下容易遇到 `SQLITE_BUSY`。直接用 `UPDATE` 取得写锁，可以把「检查 + 消费」合并成一条原子语句（Ch 9 的原子领取也是同一思路）。

### 10.5.5 服务层的刷新编排

```rust
{{#include ../../examples/ch10-auth/src/service.rs:refresh}}
```

服务层先生成新 token 与摘要，再调用仓库轮换；无论仓库返回 `RefreshReused`、`RefreshExpired` 还是 `RefreshInvalid`，对外都映射为同一个 401。复用检测会在服务端记录一条 `WARN` 日志，便于安全审计，但响应体不泄露原因。

### 10.5.6 复用检测的边界

复用检测不是免费的，它会带来一个真实的工程问题：**并发刷新**。浏览器多个标签页可能同时用同一个 RT1 刷新：

- 标签页 A 先到，RT1 被消费，得到 RT2；
- 标签页 B 稍后到达，看到 RT1 已吊销，触发复用检测，整个 family 被吊销；
- 用户被强制重新登录。

常见缓解方式：

1. **客户端单飞（single-flight）**：同一时刻只允许一个刷新请求，其他请求等待它的结果；
2. **服务端宽限期**：记录 `replaced_by`，在轮换后几秒内允许旧 token 再换一次，并返回同一个新 token；这需要额外存储新 token 的明文或可逆密文；
3. **按会话串行化**：同一 family 的刷新请求进入队列，后到者等待先到者完成后再读取结果。

示例选择严格策略，便于把安全语义讲清楚；生产系统应根据客户端形态决定是否加宽限期。宽限期会扩大泄露 token 的可用窗口，必须配合短 TTL 与审计。

### 10.5.7 登出与改密

登出按刷新令牌找到 family，吊销其中所有未撤销的记录：

```rust
{{#include ../../examples/ch10-auth/src/repository.rs:revoke_family}}
```

该操作是幂等的：token 不存在时更新 0 行，仍返回成功，不向调用方泄露 token 是否有效。登出后：

- refresh token 立即失效；
- 已签发的 access token 在 `exp` 之前仍然有效。

这是 JWT 的固有取舍。如果业务要求「改密后所有设备立即下线」，需要额外的机制：在用户表增加 `token_version`，签发时写入 claims，校验时与数据库比较；或者维护 `jti` 拒绝列表。前者每次请求多一次查询，后者需要存储与清理过期项。示例采取短 access TTL + 改密吊销全部刷新令牌的折中：攻击者最多再用旧 access token 15 分钟，且无法续期。

改密流程在 `AuthService::change_password` 中实现：验证当前密码 → 计算新哈希 → 更新用户 → `revoke_all_for_user` 吊销该用户全部刷新令牌。真实响应：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/change-password \
    -H "Authorization: Bearer <access-token>" \
    -H 'Content-Type: application/json' \
    -d '{"current_password":"correct horse battery","new_password":"correct horse battery 2"}'
{"code":0,"message":"ok","data":{"changed":true}}

$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/change-password \
    -H "Authorization: Bearer <access-token>" \
    -H 'Content-Type: application/json' \
    -d '{"current_password":"correct horse battery","new_password":"correct horse battery 3"}'
{"code":30001,"message":"unauthorized: current password is incorrect","data":null}
```

### 10.5.8 刷新的真实验证

轮换成功：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/refresh \
    -H 'Content-Type: application/json' \
    -d '{"refresh_token":"<RT1>"}' \
  | jq '{code, expires_in: .data.tokens.expires_in, new_refresh_token: .data.tokens.refresh_token}'
{
  "code": 0,
  "expires_in": 900,
  "new_refresh_token": "l-32Xxwocqu0T7WqOGbnYR4cd-Pi89K9zRw8JMdcZgw"
}
```

再次使用 RT1：

```sh
$ curl -s -w '\nHTTP %{http_code}\n' -X POST http://127.0.0.1:3000/api/v1/auth/refresh \
    -H 'Content-Type: application/json' \
    -d '{"refresh_token":"<RT1>"}'
{"code":30001,"message":"unauthorized: invalid or expired refresh token","data":null}
HTTP 401
```

服务端日志会同时出现复用检测记录：

```text
WARN ch10_auth::service: refresh token reuse detected; family revoked
```

登出：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/auth/logout \
    -H 'Content-Type: application/json' \
    -d '{"refresh_token":"<RT>"}'
{"code":0,"message":"ok","data":{"logged_out":true}}
```

登出后再次刷新：

```sh
$ curl -s -w '\nHTTP %{http_code}\n' -X POST http://127.0.0.1:3000/api/v1/auth/refresh \
    -H 'Content-Type: application/json' \
    -d '{"refresh_token":"<RT>"}'
{"code":30001,"message":"unauthorized: invalid or expired refresh token","data":null}
HTTP 401
```

> 示例用 SQLite 保存 family；多实例部署时，应把 family、拒绝列表与限流计数迁移到 Redis 等共享存储。存储位置变化不会改变本章的轮换与复用检测语义；Ch 17 的健康检查会把 Redis 纳入依赖探测。

## 10.6 登录限流与防暴力破解

### 10.6.1 威胁模型

登录端点是最容易被自动化攻击的入口：

- **暴力破解**：对单个账号穷举密码；
- **撞库（credential stuffing）**：用泄露的邮箱/密码组合批量尝试；
- **密码喷洒（password spraying）**：用少量常见密码尝试大量账号，避免触发单账号锁定。

Argon2 让每次尝试变慢，但不能替代限流：攻击者可以用大量账号分散成本。限流的目标是提高单位时间内的尝试成本，同时尽量避免误伤正常用户。

### 10.6.2 固定窗口失败计数

```rust
{{#include ../../examples/ch10-auth/src/limiter.rs:login_limiter}}
```

`LoginLimiter` 以 `tenant_id:email` 为键，维护三项状态：

- `failures`：当前窗口内的失败次数；
- `window_started`：窗口开始时间；
- `locked_until`：锁定截止时间，`None` 表示未锁定。

三个方法：

- `check(key)`：登录前调用；清理过期记录，若仍在锁定中返回 429，并在消息中给出剩余秒数；
- `record_failure(key)`：登录失败后调用；窗口过期则重置计数，达到阈值后写入 `locked_until`；
- `clear(key)`：登录成功后删除该键，清零失败记录。

`Mutex` 是 `std::sync::Mutex`，三个方法都是同步方法，锁的持有范围只包含内存操作，不跨越 `await`。这一点在异步服务中很重要：如果持锁期间执行数据库查询或 Argon2 哈希，会阻塞整个 worker 线程，严重时造成任务饥饿（Ch 8 的 `Mutex` 讨论）。

### 10.6.3 在登录流程中接入

```rust
{{#include ../../examples/ch10-auth/src/service.rs:login}}
```

登录流程的顺序：

1. 规范化邮箱与密码；
2. 用 `tenant_id:email` 检查限流，锁定中直接返回 429；
3. 查询用户；不存在时执行 `verify_dummy`，记录失败并返回统一 401；
4. 校验密码；用户被禁用或密码错误时记录失败并返回统一 401；
5. 成功后 `clear(key)`，签发 token。

限流检查放在数据库查询与 Argon2 之前，锁定的请求不会消耗哈希成本。`record_failure` 同时覆盖「用户不存在」与「密码错误」，攻击者无法通过限流状态判断账号是否存在。

### 10.6.4 真实验证

连续 5 次错误密码，前 5 次返回 401，第 6 次返回 429：

```sh
$ curl -s -w '\nHTTP %{http_code}\n' -X POST http://127.0.0.1:3000/api/v1/auth/login \
    -H 'Content-Type: application/json' \
    -H 'X-Tenant-Id: 66666666-6666-6666-6666-666666666666' \
    -d '{"email":"alice@example.com","password":"wrong password!"}'
{"code":30004,"message":"too many requests: too many login attempts; retry in 299s","data":null}
HTTP 429
```

`retry` 的秒数来自 `locked_until - now`，向下取整并至少为 1。达到阈值的那次失败本身仍返回 401；下一次请求才会看到锁定。

### 10.6.5 单机限流的局限

示例实现适合单实例与教学，生产环境要正视以下问题：

| 问题             | 后果                                           | 改进方向                            |
| ---------------- | ---------------------------------------------- | ----------------------------------- |
| 计数在进程内存   | 多实例之间不共享，重启后清零                   | Redis 或集中式限流服务              |
| 仅按账号限流     | 攻击者可用大量邮箱分散尝试；也可故意锁定受害者 | 同时按 IP、设备指纹、全局维度限流   |
| `HashMap` 无上限 | 大量不同键会持续占用内存                       | LRU/分片 + 定期清理，或交给专用组件 |
| 固定窗口         | 窗口边界附近可能出现双倍突发                   | 滑动窗口、令牌桶或漏桶              |
| 无 `Retry-After` | 客户端只能解析消息文本                         | 在 429 响应中加标准头               |

`tower_governor` 提供基于 tower 的 IP/全局限流，Ch 18 会把它接入中间件栈；多实例的共享计数需要 Redis 等集中式存储，Ch 17 与 Ch 20 会分别讨论依赖探测与部署。两者与本章的账号级限流不冲突：账号级防定向爆破，IP/全局级防分布式撞库。

## 10.7 运行与测试

### 10.7.1 测试覆盖

示例共有 26 个测试，分布在单元测试与 API 测试中：

```sh
$ cargo test --all-targets
...
     Running unittests src/lib.rs

running 26 tests
...
test result: ok. 26 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.08s

     Running unittests src/main.rs

running 0 tests

test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
```

测试分组：

| 模块                 | 覆盖内容                                                                                              |
| -------------------- | ----------------------------------------------------------------------------------------------------- |
| `error.rs`           | 401/403/429 的状态码与错误码映射                                                                      |
| `model.rs`           | 邮箱规范化、密码长度校验                                                                              |
| `password.rs`        | 哈希/校验往返、错误密码拒绝、同密码不同盐                                                             |
| `jwt.rs`             | 签发/校验往返、轮换后旧 token 仍可验证、未知 `kid` 拒绝                                               |
| `token.rs`           | 刷新令牌随机性、摘要稳定性、时间戳固定宽度                                                            |
| `limiter.rs`         | 达到阈值后锁定、成功后清零                                                                            |
| `lib.rs`（API 测试） | 注册登录、重复邮箱、错误密码、缺失 Bearer、租户不匹配、角色授权、刷新轮换与复用检测、登出、改密、限流 |

API 测试使用 `tower::ServiceExt::oneshot` 直接调用 `Router`，不绑定端口，也不会产生真实网络请求：

```rust
{{#include ../../examples/ch10-auth/src/lib.rs:test_send}}
```

测试数据库使用 `sqlite::memory:`，并把池限制为单连接：

```rust
{{#include ../../examples/ch10-auth/src/lib.rs:test_pool}}
```

原因在 Ch 9 已经讲过：`sqlite::memory:` 默认是「每个连接一个独立数据库」，多连接时迁移与查询可能落在不同的库上，表现为「表不存在」。

### 10.7.2 校验命令

```sh
$ cargo fmt --check
$ cargo clippy --all-targets -- -D warnings
$ cargo test --all-targets
```

三个命令全部通过后再提交。Argon2 用例需要实际计算哈希，测试总耗时约 2 秒，属于正常范围。

运行演示后，按 Ctrl+C 触发优雅停机；日志会显示 `shutdown signal received` 与 `sqlite pool closed`。如果不再需要数据，可以删除 `ch10.db`、`ch10.db-shm`、`ch10.db-wal`；示例工程已把 `*.db*` 加入 `.gitignore`。

## 10.8 常见坑

1. **把 JWT 当加密容器**。JWT 的 payload 只是 Base64URL 编码，任何人都能解码；不要放密码、手机号、身份证号等敏感字段。需要机密性时应在应用层加密，而不是依赖 JWT。
2. **把 access token 存进 `localStorage`**。XSS 可以直接读取；浏览器场景优先 `HttpOnly` Cookie，并配合 CSRF 防护。移动端使用系统安全存储。
3. **给 `User` 派生 `Debug`**。示例刻意没有给数据库模型 `User` 派生 `Debug`，避免日志或 `assert_eq!` 意外输出 `password_hash`。需要调试时打印 `PublicUser` 或手写脱敏实现。
4. **在异步 worker 上直接跑 Argon2**。CPU 密集计算会阻塞 tokio worker；必须放进 `spawn_blocking`，并给 blocking 池设置合理上限。
5. **用 `==` 比较密码哈希**。普通字符串比较可能在第一个不同字节处提前返回，泄露前缀信息；应使用 Argon2 的 `verify_password`，它内部按固定流程比较。
6. **相信 token header 里的 `alg`**。不固定算法会引入算法混淆与 `alg=none` 攻击；验证方必须显式指定允许的算法。
7. **忘记校验 `iss` / `aud` / `exp`**。只验签名不验 claims，会让其他系统签发的 token 或过期 token 通过；用 `Validation` 一次性设置。
8. **轮换密钥后立即删除旧密钥**。已签发的 token 会全部失效；保留 `previous` 至少一个 access TTL，再移除。
9. **把刷新令牌明文存库**。数据库泄露后攻击者可直接使用；只存 SHA-256 摘要，原始 token 只返回给客户端一次。
10. **复用检测误伤并发刷新**。多个标签页同时刷新会触发 family 吊销；客户端应单飞，或服务端加短宽限期，并监控复用日志。
11. **登出只删除客户端 token**。服务端 family 仍然有效；登出必须调用 `revoke_family_by_token`，并让客户端删除本地副本。
12. **以为登出能立刻让 access token 失效**。JWT 在 `exp` 前仍然有效；需要即时下线时使用短 TTL、`token_version` 或 `jti` 拒绝列表。
13. **只按邮箱限流**。攻击者可以故意失败以锁定受害者，形成拒绝服务；同时按 IP、设备与全局维度限流，并对锁定行为告警。
14. **限流器持锁跨 `await`**。`std::sync::Mutex` 的守卫不能跨越 `.await`；限流方法保持同步、锁内只做内存操作，异步操作放在锁外。
15. **信任 `X-Tenant-Id` 而不比对 token**。请求头可以伪造；必须与 token 中的 `tenant_id` 比较，或以 token 为唯一来源。
16. **角色变更后旧 token 仍带旧角色**。claims 是签发时的快照；短 TTL 能缩小窗口，要求即时生效时查库或引入 `token_version`。
17. **密码没有长度上限**。超长输入会放大哈希与日志成本；设置 128 字符上限，并给请求体设置 `DefaultBodyLimit`。
18. **`Bearer` 前缀大小写敏感**。示例用 `strip_prefix("Bearer ")` 按字节比较；RFC 7235 规定认证方案名不区分大小写，生产实现可先按空格切分，再用 `eq_ignore_ascii_case` 比较。

## 10.9 小结

> **认证与授权**：认证返回 401，授权返回 403；本章用 JWT 证明身份，用角色中间件做路由级授权，用 token 中的 `tenant_id` 作为租户边界。

> **密码**：Argon2id + 随机盐 + 慢哈希 + 内存硬；`Argon2::default()` 对应 OWASP 基线，参数需按目标硬件实测。哈希放在 `spawn_blocking`，用户不存在时执行 dummy 校验，错误信息统一为 `invalid credentials`。

> **JWT**：签名保证完整性与来源，不保证机密性；claims 只放最小身份信息；验证时固定算法，校验 `iss`、`aud`、`exp` 与必要字段；`kid` 支持平滑轮换，旧密钥至少保留一个 access TTL。

> **提取器与授权**：`AuthUser` 实现 `FromRequestParts`，不消耗请求体；`require_admin` 通过 `route_layer` 只保护管理员子路由；`X-Tenant-Id` 必须与 token 中的租户一致。

> **刷新令牌**：32 字节随机串，数据库只存 SHA-256 摘要；轮换在事务中原子消费旧 token；旧 token 再次出现时吊销整个 family；登出与改密吊销刷新令牌，但 access token 仍存活到 `exp`。

> **限流**：按「租户 + 邮箱」的固定窗口失败计数能抵御单账号爆破，但单机内存实现不适合多实例；生产要叠加 IP/全局限流、集中式存储与告警。

下一章进入第三篇，把本章的认证雏形放进完整的 realworld 项目骨架：领域建模、分层边界、配置与依赖注入都会升级。Ch 12 会在此基础上补齐邮箱验证、RBAC 与账户安全，形成更完整的用户体系。

## 10.10 习题

1. 基础题：完成注册、登录、`/api/v1/me` 的完整 `curl` 流程；把 access token 的 payload 解码出来，对照 `exp - iat` 与 `JWT_ACCESS_TTL_SECS`，解释每个 claim 的作用。
2. 基础题：把 `Argon2::default()` 改成 `m=4096, t=3, p=1`，运行 `cargo test` 并测量登录耗时；再改回默认参数。解释为什么不能只看「测试通过」就认为参数合理。
3. 基础题：连续触发 6 次错误登录，记录每次的状态码与响应体；把 `LOGIN_MAX_ATTEMPTS` 改为 3、`LOGIN_LOCKOUT_SECS` 改为 10，观察锁定与自动解锁。
4. 进阶题：给 429 响应增加 `Retry-After` 头，值为剩余秒数；补充 API 测试断言该头存在且为正整数。
5. 进阶题：实现按 IP 的限流。可以通过 `ConnectInfo<SocketAddr>` 获取客户端地址，把 `tenant:email` 与 IP 两个维度组合；思考在反向代理后面如何安全获取真实 IP。
6. 进阶题：为刷新令牌复用检测增加 5 秒宽限期：旧 token 在轮换后 5 秒内再次使用，返回同一个新 token 而不是吊销 family。需要调整表结构或增加缓存，并补并发测试说明取舍。
7. 进阶题：给用户表增加 `token_version`，签发时写入 claims，`AuthUser` 校验时与数据库比较；改密后递增版本，使旧 access token 立即失效。评估每个请求多一次查询的成本，并给出优化方案。
8. 进阶题：把 HS256 换成 RS256：启动时从文件加载私钥/公钥，保留 `kid` 轮换；写测试证明旧公钥仍能验证旧 token，删除旧公钥后验证失败。
9. 进阶题：为浏览器场景实现 refresh token 的 `HttpOnly; Secure; SameSite=Lax` Cookie 传输，并补 CSRF 防护（双提交 Cookie 或 SameSite + 自定义头）。说明与当前 JSON 返回方案的差异。
10. 思考题：把本章服务部署为 4 个实例，共享一个 SQLite 文件、限流器在各自内存中。哪些行为会不一致？如果换成 Redis 存刷新令牌与限流计数，哪些问题消失，哪些问题仍然存在？
11. 思考题：JWT 的 `role` 是签发时快照。产品要求管理员被降级后 1 秒内失去管理员权限，你会选择短 TTL、查库、`token_version` 还是 `jti` 拒绝列表？分别评估一致性、延迟与存储成本。

## 本章对应代码路径

- `examples/ch10-auth/Cargo.toml`：axum 0.8、sqlx 0.8（SQLite + migrate）、argon2、jsonwebtoken、sha2、base64 等依赖
- `examples/ch10-auth/migrations/0001_users.sql`：10.2 的用户表与 `(tenant_id, email)` 唯一约束
- `examples/ch10-auth/migrations/0002_refresh_tokens.sql`：10.5 的刷新令牌表、family 与索引
- `examples/ch10-auth/src/error.rs`：10.4 的响应信封、`AppError`、401/403/429 与错误码映射（3 个测试）
- `examples/ch10-auth/src/model.rs`：10.2 / 10.3 / 10.4 的 `Role`、`User`、`PublicUser`、请求类型、`Claims`、`AuthUser` 与参数校验（2 个测试）
- `examples/ch10-auth/src/password.rs`：10.2 的 Argon2id 哈希、`spawn_blocking` 与 dummy 校验（3 个测试）
- `examples/ch10-auth/src/jwt.rs`：10.3 的签发、校验、`iss`/`aud`/`exp` 与 `kid` 轮换（3 个测试）
- `examples/ch10-auth/src/token.rs`：10.5 的刷新令牌生成、SHA-256 摘要与固定宽度时间戳（3 个测试）
- `examples/ch10-auth/src/limiter.rs`：10.6 的固定窗口登录限流（1 个测试）
- `examples/ch10-auth/src/repository.rs`：10.2 / 10.5 的用户与刷新令牌仓库、原子轮换与复用检测
- `examples/ch10-auth/src/service.rs`：10.2 / 10.5 / 10.6 的注册、登录、刷新、登出、改密编排
- `examples/ch10-auth/src/auth_user.rs`：10.4 的 `AuthUser` 提取器与 `require_admin` 中间件
- `examples/ch10-auth/src/lib.rs`：10.1 / 10.4 的路由、handler、`AppState` 与 11 个 API 测试
- `examples/ch10-auth/src/main.rs`：环境变量、管理员种子、优雅停机与 `pool.close()`
- `examples/ch10-auth/README.md`：运行方式、路由表、环境变量、curl 示例与测试命令
- `src/part2/ch10-auth.md`：本章书稿
