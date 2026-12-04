# Ch 9 数据库实战（sqlx + PostgreSQL）

> **本章目标**：掌握生产级数据访问全链路。读完这一章，你能用 sqlx 建立并调优 `PgPool`，用版本化迁移管理表结构，在 `query!` 编译期校验与运行时 `QueryBuilder` 之间做出选择，正确使用事务、乐观锁与 `FOR UPDATE`，实现 offset / keyset 两种分页，并能用 `EXPLAIN` 与真实 PostgreSQL 测试定位问题。
>
> 上一章我们把 `AppState` 里的池占位留在 `ConnectionGate`，并说明了连接池的容量语义；本章把它替换成真正的 `PgPool`，把存储抽象 `TaskRepository` 落到 PostgreSQL。Ch 7 的 trait 解耦、Ch 8 的池参数与优雅停机都会在这里汇合：handler 只依赖仓库接口，SQL 与事务集中在 `postgres.rs`，测试用内存实现跑快速用例，用真实 PG 跑集成用例。

## 9.1 选型：sqlx、sea-orm 与 diesel

Rust 生态里主流的数据访问方案可以分成三类：

| 维度       | sqlx                                   | sea-orm                       | diesel                            |
| ---------- | -------------------------------------- | ----------------------------- | --------------------------------- |
| 抽象层级   | SQL-first，查询与结果映射              | 实体/关系 ORM，隐藏部分 SQL   | 类型安全查询 DSL，编译期生成 SQL  |
| 异步       | 原生 async                             | 基于 sqlx 的 async            | 同步为主；异步依赖 `diesel-async` |
| 编译期校验 | `query!` 连接数据库或离线缓存          | 实体关系在编译期检查          | DSL 编译期检查，SQL 运行期生成    |
| 动态查询   | `QueryBuilder` 运行时拼接              | `Select` 构造器               | 动态查询需要额外技巧              |
| 迁移       | `sqlx migrate`，SQL 文件               | `sea-orm-cli`，迁移与实体生成 | `diesel migration`，SQL 文件      |
| 学习曲线   | 需要会 SQL，Rust 侧较薄                | 需要理解 ORM 实体关系         | 需要理解 DSL 与 trait             |
| 适合场景   | 复杂查询、需要精确控制 SQL、渐进式迁移 | 关系模型清晰、CRUD 为主的业务 | 强类型、同步/嵌入式场景           |

本书选择 sqlx，原因有三点：

1. **SQL 是一等公民**。本章的 keyset 分页、`FOR UPDATE SKIP LOCKED`、`EXPLAIN` 优化都直接对应 SQL；ORM 的抽象会增加解释成本。
2. **async 与 axum 对齐**。sqlx 的 `PgPool` 与 tokio 原生协作，不需要桥接同步驱动。
3. **两种查询模式可以并存**。`query!` 提供编译期校验，`query_as` / `QueryBuilder` 处理动态 SQL；团队可以按场景选择，而不是被迫全用宏或全用运行时。

sea-orm 的对照见附录 D；diesel 适合另一类项目，本书不展开。选型没有绝对优劣，关键是团队是否愿意把 SQL 作为可审查的资产。

## 9.2 连接池配置与 `PgPool` 注入

### 9.2.1 从 Ch 8 的池参数到 `PgPoolOptions`

Ch 8 的 `ConnectionGate` 模拟了 `max_connections` 与 `acquire_timeout`；真实 sqlx 的池还负责建立连接、空闲回收、最大寿命与健康检查。示例把参数收在 `DbSettings`：

```rust
{{#include ../../examples/ch09-db/src/postgres.rs:db_settings}}
```

`from_env` 从环境变量读取并做基本约束（`max_connections >= 1`、`min_connections <= max_connections`）。生产项目应把这段接到 Ch 7 的 `config`，而不是散落的 `env::var`。

建立连接池：

```rust
{{#include ../../examples/ch09-db/src/postgres.rs:connect_pool}}
```

`connect` 会立即建立至少 `min_connections` 条连接；数据库不可达时启动失败，而不是带着坏池继续监听端口。另一个选择是 `connect_lazy`：只解析 URL，不建立连接，首个查询时才失败。生产启动通常选 `connect`，让编排系统尽早发现依赖故障；无服务器/冷启动场景可以评估 `connect_lazy`。

> 示例的 sqlx 依赖启用 `runtime-tokio`、`postgres`、`macros`、`derive`、`migrate`、`json`、`chrono`、`uuid`；完整清单见 `examples/ch09-db/Cargo.toml`。

### 9.2.2 `AppState` 中的仓库与池

```rust
{{#include ../../examples/ch09-db/src/lib.rs:app_state}}
```

handler 只依赖 `Arc<dyn TaskRepository>`；`PgPool` 放在 `AppState` 里只用于 `/debug/db` 暴露容量指标。这样做的原因是：**业务代码不应该直接拿池执行 SQL**，否则事务边界、租户条件和错误映射会散落在 handler 里。

`PgPool` 克隆只增加引用计数，`AppState` 可以按请求克隆。真实项目还应在这里放入缓存、对象存储等依赖；Ch 11 会把它扩展成完整的应用状态。

无数据库模式下的 `/debug/db`：

```sh
# 不设置 DATABASE_URL 时使用内存仓库
$ cargo run

# 设置后连接 PostgreSQL、运行迁移并切换到 PgTaskRepository
$ DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/axum_book cargo run
```

```sh
$ curl -s http://127.0.0.1:3000/debug/db
{"code":0,"message":"ok","data":{"backend":"memory"}}
```

接上 PostgreSQL 后，`backend` 变成 `postgres`，并出现 `pool_size`、`idle`、`max_connections` 字段；具体数字取决于 `DB_MAX_CONNECTIONS` 与当前并发。

### 9.2.3 池参数速查

| 参数                  | 建议                                                           |
| --------------------- | -------------------------------------------------------------- |
| `max_connections`     | 按单实例峰值并发查询设置，不按 worker 数；总量要小于数据库上限 |
| `min_connections`     | 只预热关键实例；设为 0 可以避免空闲连接长期占槽                |
| `acquire_timeout`     | 小于上游请求超时，让池等待变成 503 而不是导致整个请求链超时    |
| `idle_timeout`        | 小于数据库/代理的空闲超时，避免借到已被服务端关闭的连接        |
| `max_lifetime`        | 用于 DNS 变更、主从切换、凭据轮换；没有它长连接可能永远不换    |
| `test_before_acquire` | 多一次往返换健康检查；网络稳定且已有探活时可以评估关闭         |

示例没有暴露 `test_before_acquire`，使用 sqlx 默认值 `true`；需要时在 `PgPoolOptions` 上显式设置。

停机时调用 `pool.close().await`，它会等待所有连接归还并关闭；直接 drop 不会等待。示例的 `main` 在 `serve` 返回后执行这一步；信号处理只演示了 Ctrl+C，生产应按 Ch 8 同时监听 SIGTERM。

> TLS：示例为了本地开发只启用 `runtime-tokio`，没有启用 TLS feature。生产连接云数据库时，在 `Cargo.toml` 加上 `tls-rustls-ring`（或团队选定的 TLS 后端），并在 URL/参数里配置 `sslmode`。

## 9.3 Migrations：版本化表结构

### 9.3.1 迁移文件

把迁移想成数据库的 Git 历史（概念类比）：每个迁移是一个只追加的提交，已应用的提交不能被改写；回滚不是删除提交，而是再提交一个反向变更。

示例的初始表结构：

```sql
{{#include ../../examples/ch09-db/migrations/0001_init.sql}}
```

索引单独放在第二个迁移：

```sql
{{#include ../../examples/ch09-db/migrations/0002_indexes.sql}}
```

迁移文件用 `NNNN_描述.sql` 命名，按文件名排序执行。sqlx 在 `_sqlx_migrations` 表中记录每个版本的校验和；已应用的迁移**不能修改**，否则下次启动会因为 checksum 不一致而失败。需要变更时新增一个迁移，而不是“就地改历史”。

### 9.3.2 运行迁移

```rust
{{#include ../../examples/ch09-db/src/postgres.rs:run_migrations}}
```

`migrate!` 在编译期把 `migrations/` 目录嵌入二进制，运行期只执行尚未应用的版本。示例为了简化在 `main` 启动时执行；生产更推荐把迁移拆成独立的发布 Job，避免多副本并发执行和启动时间不可控。常见工作流：

```sh
# 新建迁移文件
sqlx migrate add add_task_assignee

# 应用到 DATABASE_URL 指向的数据库
sqlx migrate run

# 查看已应用/待应用版本
sqlx migrate info
```

sqlx 有迁移锁，能避免并发重复执行，但“迁移失败时旧版本应用仍在运行”需要单独的发布策略处理。

写迁移的几条规则：

- **向前兼容**：先加列（可空/有默认值），再发布使用新列的代码，最后收紧约束；不要一次性删列再改代码。
- **DDL 也是事务**：PostgreSQL 支持事务性 DDL；迁移失败会回滚，但长时间 `ALTER TABLE` 仍可能锁表，要在低峰执行。
- **大表加索引**：生产用 `CREATE INDEX CONCURRENTLY`；它不能放在事务块里，迁移文件第一行写 `-- no-transaction`，sqlx 就不会把它包进事务。
- **种子数据**：开发种子与结构迁移分开；不要把测试数据写进生产迁移。
- **回滚**：sqlx 默认不做 down migration；需要回滚时写新的前向迁移，或用备份恢复。

`0001` 中的 `IF NOT EXISTS` 是为了让示例在已有库上可重复运行；正式迁移不应依赖它掩盖版本问题。

## 9.4 查询映射与 `query!`

### 9.4.1 模型与 `FromRow`

```rust
{{#include ../../examples/ch09-db/src/model.rs:task_model}}
```

`Task` 同时实现 `Serialize` 与 `sqlx::FromRow`：前者用于响应，后者把查询结果的列按名字映射到字段。`TaskStatus` 用 `sqlx::Type` 映射到 PostgreSQL 的 `TEXT`，数据库再用 `CHECK` 约束兜底。

映射规则要记住：

- 列名与字段名一致；不一致时用 `AS` 别名。
- 可空列映射为 `Option<T>`；非空列映射为 `T`。`query!` 会在编译期检查 nullability，`FromRow` 只在运行期报错。
- 显式列出列，不要 `SELECT *`；表结构变化时 `FromRow` 的错误会更早暴露。
- `FromRow` 不检查列类型，`query!` 会；这是两者最大的差别。

写入参数：

```rust
{{#include ../../examples/ch09-db/src/model.rs:write_params}}
```

应用层先校验标题、优先级和 `version`，数据库 `CHECK` 是最后防线。

### 9.4.2 仓库接口

```rust
{{#include ../../examples/ch09-db/src/repository.rs:repository}}
```

handler 依赖这组方法，而不是具体 SQL。`RepoError` 把 `NotFound`、版本冲突、非法游标与数据库错误分开；HTTP 层再把它们映射成 404 / 409 / 400 / 503。

### 9.4.3 运行时查询与编译期查询

示例的 PostgreSQL 实现使用运行时查询：

```rust
{{#include ../../examples/ch09-db/src/postgres.rs:pg_get}}
```

优点是不需要数据库即可 `cargo build`，动态过滤用 `QueryBuilder` 也自然；缺点是 SQL 错误、列名拼写和类型不匹配只能在运行期发现。

编译期校验用 `query!`：

```rust
{{#include ../../examples/ch09-db/src/query_macro.rs}}
```

`query!` 在编译期连接 `DATABASE_URL` 指向的数据库，或读取 `.sqlx/query-*.json` 离线缓存。工作流：

```sh
export DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/axum_book
sqlx migrate run
cargo sqlx prepare          # 生成 .sqlx/ 缓存
cargo check --features query-macro
```

CI 设置 `SQLX_OFFLINE=true` 后，编译只读缓存，不连接数据库。`.sqlx/` 必须提交到仓库，否则 CI 找不到元数据。

示例默认不编译这个模块，因为本章的 `cargo test` 要求无数据库也能通过；`query-macro` feature 打开后才需要数据库或缓存。真实项目应该：

- 静态查询优先 `query!` / `query_as!`；
- 动态 SQL 用 `query_as` + `QueryBuilder`；
- 在 CI 里跑 `cargo sqlx prepare --check`，防止缓存漂移；
- 数据库 schema 变更后重新生成缓存。

`query_as!` 与 `query!` 的区别是前者映射到指定的结构体，后者返回匿名行结构；两者都做编译期类型检查。

## 9.5 事务与一致性

### 9.5.1 事务：任务与事件一起写

创建任务时同时写一条审计事件：

```rust
{{#include ../../examples/ch09-db/src/postgres.rs:pg_create}}
```

关键点：

- `pool.begin()` 返回 `Transaction<'_, Postgres>`，后续查询用 `&mut *tx` 执行。
- `?` 提前返回时，`tx` 被 drop，sqlx 会安排回滚；但显式 `rollback().await` 能更早释放连接，也便于记录日志。
- `commit()` 消费事务；提交失败同样返回错误。
- 事务内不要做 HTTP 调用、发消息、等用户输入；连接会被一直占用，池很快耗尽。

### 9.5.2 乐观锁：版本号

```rust
{{#include ../../examples/ch09-db/src/postgres.rs:pg_update}}
```

`WHERE ... AND version = $7` 是乐观锁的核心：

- 更新成功时 `version + 1`；
- 0 行受影响时，再查一次任务是否存在：
    - 存在，说明版本不匹配 → 409 Conflict；
    - 不存在或已软删除 → 404 Not Found。

示例用 `COALESCE($4, description)` 更新描述，因此传入 `null`/缺省时保留原值，无法清空非空描述；需要清空时增加 `clear_description` 布尔参数，用 `CASE` 显式写入 `NULL`。

复现：

```sh
$ curl -s -X PATCH http://127.0.0.1:3000/api/v1/tasks/b18932a2-54a9-4557-8f92-5570815615ef \
    -H 'X-Tenant-Id: 33333333-3333-3333-3333-333333333333' \
    -H 'Content-Type: application/json' \
    -d '{"status":"in_progress","version":0}'
{"code":0,"message":"ok","data":{"id":"b18932a2-54a9-4557-8f92-5570815615ef","tenant_id":"33333333-3333-3333-3333-333333333333","title":"design schema","description":null,"status":"in_progress","priority":4,"version":1,"created_at":"2026-12-04T00:32:20.257704Z","updated_at":"2026-12-04T00:32:26.102471Z"}}

$ curl -s -i -X PATCH http://127.0.0.1:3000/api/v1/tasks/b18932a2-54a9-4557-8f92-5570815615ef \
    -H 'X-Tenant-Id: 33333333-3333-3333-3333-333333333333' \
    -H 'Content-Type: application/json' \
    -d '{"title":"stale","version":0}'
HTTP/1.1 409 Conflict

{"code":20003,"message":"conflict: expected version 0, found 1","data":null}
```

乐观锁适合写冲突不高的场景：不加锁、吞吐好，冲突时让客户端重试。缺点是高冲突下重试成本高。

### 9.5.3 悲观锁：`FOR UPDATE SKIP LOCKED`

任务队列的“领取下一个”需要原子性：两个 worker 不能拿到同一条待办任务。

```rust
{{#include ../../examples/ch09-db/src/postgres.rs:claim_next}}
```

`SELECT ... ORDER BY priority DESC, created_at ASC LIMIT 1 FOR UPDATE SKIP LOCKED` 在事务内锁定一行；其他事务会跳过已锁定的行，去取下一行。随后 `UPDATE` 把状态改为 `in_progress`，写事件并提交。

注意 `LIMIT 1` 在 `FOR UPDATE` 之前（PostgreSQL 语法要求）；索引 `(tenant_id, priority DESC, created_at) WHERE status = 'todo' AND deleted_at IS NULL` 与排序一致。

复现：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/tasks/claim \
    -H 'X-Tenant-Id: 33333333-3333-3333-3333-333333333333'
{"code":0,"message":"ok","data":{"id":"a757c95a-4328-4603-8d95-85c45e801038","tenant_id":"33333333-3333-3333-3333-333333333333","title":"write migration","description":null,"status":"in_progress","priority":2,"version":1,"created_at":"2026-12-04T00:32:20.265346Z","updated_at":"2026-12-04T00:32:26.120040Z"}}
```

第二次领取会返回 `data: null`（没有待办任务时），而不是 404。

### 9.5.4 隔离级别与嵌套事务

PostgreSQL 默认隔离级别是 `READ COMMITTED`。乐观锁在 `READ COMMITTED` 下足够防止丢失更新；需要“同一事务内多次读结果一致”时，用 `REPEATABLE READ`：

```sql
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
-- ...
COMMIT;
```

`SERIALIZABLE` 能发现更多并发异常，但需要应用处理序列化失败并重试。不要为了“保险”无脑开到最高级别；先明确业务需要哪种一致性。

sqlx 没有内置的嵌套事务 API。需要保存点时手动执行：

```sql
SAVEPOINT before_optional_step;
-- 可能失败的操作
ROLLBACK TO SAVEPOINT before_optional_step;
-- 或者
RELEASE SAVEPOINT before_optional_step;
```

保存点适合“可选步骤失败但主事务继续”的场景；不要把它当成跨服务分布式事务。

### 9.5.5 乐观锁与悲观锁对比

| 维度     | 乐观锁（version）               | 悲观锁（FOR UPDATE）         |
| -------- | ------------------------------- | ---------------------------- |
| 加锁     | 读取时不加锁，UPDATE 短暂加行锁 | 事务内锁定行                 |
| 冲突处理 | 0 行更新 → 409，客户端重试      | 等待锁或 `SKIP LOCKED` 跳过  |
| 适合场景 | 读多写少、冲突低                | 队列领取、库存扣减、强一致写 |
| 风险     | 高冲突下大量重试                | 长事务、锁等待、死锁         |
| 事务长度 | 可以短                          | 必须短，且锁顺序一致         |

## 9.6 分页与动态查询

### 9.6.1 offset 分页 vs keyset 分页

| 维度       | offset 分页 (`LIMIT/OFFSET`)    | keyset 分页 (`WHERE ... < cursor`)   |
| ---------- | ------------------------------- | ------------------------------------ |
| 跳页       | 支持任意页                      | 只支持顺序翻页（示例只实现向后）     |
| 深分页成本 | 数据库仍要扫描/丢弃前 N 行      | 直接从游标位置开始，成本稳定         |
| 结果稳定性 | 新数据插入/删除会导致重复或漏行 | 以 `(created_at, id)` 为排序键，稳定 |
| 总数       | 可 `COUNT(*)`                   | 通常不返回总数，额外 count 成本高    |
| 适用场景   | 后台管理、小数据量、需要页码    | 信息流、任务列表、无限滚动           |

示例同时提供两个端点：`GET /api/v1/tasks?page=1&page_size=20` 与 `GET /api/v1/tasks/keyset?limit=20&cursor=...`。

### 9.6.2 游标设计

```rust
{{#include ../../examples/ch09-db/src/pagination.rs:cursor}}
```

游标编码为 `created_at 微秒:uuid`，原因：

- `created_at` 单独排序可能在同微秒内并列，必须加 `id` 作为 tie-breaker；
- 排序键必须与索引 `(tenant_id, created_at DESC, id DESC)` 一致；
- 微秒精度与 PostgreSQL `TIMESTAMPTZ` 一致，避免纳秒截断导致跳行；
- 游标对客户端不透明；生产可以 base64 或签名，防止客户端构造任意游标。

分页返回类型：

```rust
{{#include ../../examples/ch09-db/src/pagination.rs:page_types}}
```

### 9.6.3 动态 SQL 与 QueryBuilder

offset 和 keyset 的过滤条件是可选的，用 `QueryBuilder` 拼接，绑定额外参数：

```rust
{{#include ../../examples/ch09-db/src/postgres.rs:list_keyset}}
```

handler 只负责参数校验与游标解析：

```rust
{{#include ../../examples/ch09-db/src/lib.rs:list_keyset_handler}}
```

`QueryBuilder` 的规则：

- 只拼接**固定的 SQL 片段**（`" AND status = "`），值一律 `push_bind`；
- 不要把用户输入 `format!` 进 SQL；
- 排序字段需要白名单，不能直接来自查询参数；
- 动态 SQL 无法用 `query!`，用 `query_as` + `FromRow`；
- 给 `LIMIT` 设上限（示例 100），防止一次拉全表。

运行结果：

```sh
$ curl -s 'http://127.0.0.1:3000/api/v1/tasks?page=1&page_size=1' \
    -H 'X-Tenant-Id: 33333333-3333-3333-3333-333333333333'
{"code":0,"message":"ok","data":{"items":[{"id":"a757c95a-4328-4603-8d95-85c45e801038","tenant_id":"33333333-3333-3333-3333-333333333333","title":"write migration","description":null,"status":"todo","priority":2,"version":0,"created_at":"2026-12-04T00:32:20.265346Z","updated_at":"2026-12-04T00:32:20.265346Z"}],"page":{"page":1,"page_size":1,"total":2}}}

$ curl -s 'http://127.0.0.1:3000/api/v1/tasks/keyset?limit=1' \
    -H 'X-Tenant-Id: 33333333-3333-3333-3333-333333333333'
{"code":0,"message":"ok","data":{"items":[{"id":"a757c95a-4328-4603-8d95-85c45e801038","tenant_id":"33333333-3333-3333-3333-333333333333","title":"write migration","description":null,"status":"todo","priority":2,"version":0,"created_at":"2026-12-04T00:32:20.265346Z","updated_at":"2026-12-04T00:32:20.265346Z"}],"next_cursor":"1796344340265346:a757c95a-4328-4603-8d95-85c45e801038","has_more":true}}

$ curl -s 'http://127.0.0.1:3000/api/v1/tasks/keyset?limit=1&cursor=1796344340265346:a757c95a-4328-4603-8d95-85c45e801038' \
    -H 'X-Tenant-Id: 33333333-3333-3333-3333-333333333333'
{"code":0,"message":"ok","data":{"items":[{"id":"b18932a2-54a9-4557-8f92-5570815615ef","tenant_id":"33333333-3333-3333-3333-333333333333","title":"design schema","description":null,"status":"todo","priority":4,"version":0,"created_at":"2026-12-04T00:32:20.257704Z","updated_at":"2026-12-04T00:32:20.257704Z"}],"next_cursor":"1796344340257704:b18932a2-54a9-4557-8f92-5570815615ef","has_more":false}}
```

`has_more` 通过多取一条（`LIMIT n + 1`）判断，不需要额外 `COUNT`。`next_cursor` 取当前页最后一条；客户端原样带回即可。

### 9.6.4 总数与一致性

offset 分页的 `total` 与 `items` 是两条查询，可能不在同一快照：两次查询之间插入的数据会让 `total` 与页内容不一致。对后台管理通常可以接受；需要严格一致时：

- 把 count 与 list 放进同一个 `REPEATABLE READ` 事务；
- 或用近似 count（`pg_class.reltuples`）并接受误差；
- 或前端只显示“还有更多”而不显示总数。

keyset 分页天然不返回 total；需要总数时单独提供 `/count` 端点，并明确它不是强一致快照。

## 9.7 慢查询排查与索引设计

### 9.7.1 先定位，再优化

排查顺序：

1. **pg_stat_statements**：按总耗时/平均耗时找最贵的 SQL；
2. **慢查询日志**：`log_min_duration_statement = 200ms` 记录超过阈值的语句；
3. **EXPLAIN**：看计划选择了什么扫描、连接方式和行数估计；
4. **EXPLAIN ANALYZE**：实际执行并返回真实耗时与行数，注意它会执行语句；
5. **BUFFERS**：看读了多少共享块/磁盘块，判断是否命中缓存。

```sql
-- 需要 DBA 在 shared_preload_libraries 中加载扩展，并在库中 CREATE EXTENSION;
SELECT query,
       calls,
       round(mean_exec_time::numeric, 2) AS mean_ms,
       round(total_exec_time::numeric, 2) AS total_ms,
       rows
FROM pg_stat_statements
ORDER BY total_exec_time DESC
LIMIT 20;
```

### 9.7.2 EXPLAIN 的正确用法

读查询：

```sql
EXPLAIN (ANALYZE, BUFFERS)
SELECT id, title
FROM tasks
WHERE tenant_id = '...' AND deleted_at IS NULL
ORDER BY created_at DESC, id DESC
LIMIT 20;
```

写查询不要直接在生产执行 `EXPLAIN ANALYZE`，它会真的修改数据。用事务包住并回滚：

```sql
BEGIN;
EXPLAIN (ANALYZE, BUFFERS)
UPDATE tasks SET status = 'done' WHERE tenant_id = '...' AND id = '...';
ROLLBACK;
```

计划里重点看：

| 现象                                   | 可能原因 / 处理                                  |
| -------------------------------------- | ------------------------------------------------ |
| `Seq Scan` 大表 + 高 `rows removed`    | 缺索引或条件不匹配部分索引；检查 WHERE 与索引列  |
| `Index Scan` 但 `actual rows` 远超估计 | 统计信息过期；`ANALYZE` 表，或检查数据倾斜       |
| `Nested Loop` 右侧重复扫描             | 缺连接列索引；考虑 `Hash Join` 或调整查询        |
| `Sort` 落盘                            | 排序无法走索引；让索引顺序与 `ORDER BY` 一致     |
| `Buffers: read` 很高                   | 缓存未命中；检查工作集与索引覆盖                 |
| 估计行数与实际行数差几个数量级         | 统计信息/表达式索引问题；`ANALYZE`，避免函数包列 |

### 9.7.3 索引与查询对齐

示例的索引：

```sql
{{#include ../../examples/ch09-db/migrations/0002_indexes.sql}}
```

三条经验：

1. **复合索引顺序**：等值条件在前，范围/排序在后。`(tenant_id, status, created_at DESC)` 适合“租户 + 状态 + 时间排序”。
2. **部分索引**：`WHERE deleted_at IS NULL` 让索引只覆盖活跃行；查询也必须带同样的条件，否则用不上。
3. **覆盖索引**：`INCLUDE (title, priority)` 可以让只读列表走 index-only scan，但会增加索引大小与写成本；先用 `EXPLAIN` 验证再决定。

不要给每一列都建索引。索引会增加写入延迟、占用磁盘、增加 vacuum 成本；用 `pg_stat_user_indexes.idx_scan` 找出从未使用的索引。

### 9.7.4 N+1 识别

典型 N+1：

```text
1 次查询列出 20 个任务
+ 每个任务 1 次查询查事件/负责人/标签
= 21 次查询
```

识别方法：

- 打开 SQL 日志，观察同一请求内的查询次数；
- 在 `pg_stat_statements` 里看 `calls` 是否远高于请求数；
- 代码审查：循环里调用仓库方法。

修复方式：一次 JOIN、`WHERE id = ANY($1)` 批量查、或 `LATERAL` 子查询。示例的列表端点不查事件，就是为了避免 N+1；需要事件时应在仓库层批量加载，而不是在 handler 里循环。

## 9.8 测试策略：真实 PostgreSQL，不 mock

### 9.8.1 两层测试

- **单元/API 测试**：内存仓库 + `tower::ServiceExt::oneshot`，覆盖校验、分页、乐观锁、错误映射。默认 `cargo test` 不依赖数据库。
- **集成测试**：真实 PostgreSQL，覆盖 SQL 语法、约束、事务、`FOR UPDATE`、索引与迁移。通过环境变量注入连接串。

集成测试的入口：

```rust
{{#include ../../examples/ch09-db/tests/pg_integration.rs:pg_test_setup}}
```

没有 `TEST_DATABASE_URL` 时返回 `None`，测试打印跳过并结束；设置后连接测试库、运行迁移，再用唯一租户执行完整 CRUD 与领取流程。

```sh
TEST_DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/axum_book_test \
    cargo test --test pg_integration
```

### 9.8.2 testcontainers 与 CI

本地可以手动起 PostgreSQL；CI 推荐 testcontainers：测试代码启动一个临时 PostgreSQL 容器，拿到随机端口连接串，测试结束后自动清理。这样不需要在 CI 里维护固定的数据库服务。Rust 侧可以用 `testcontainers` 的 `Postgres` 镜像，启动后读取映射端口拼出连接串，注入 `TEST_DATABASE_URL`。

CI 流程：

1. 启动 Docker（GitHub Actions 的 `ubuntu-latest` 自带）；
2. `cargo test` 跑单元/API 测试；
3. testcontainers 启动 PostgreSQL，设置 `TEST_DATABASE_URL`；
4. `cargo test --test pg_integration` 跑真实 SQL；
5. `SQLX_OFFLINE=true cargo check --features query-macro` 校验离线缓存。

### 9.8.3 测试隔离

- 每个测试用新的 `tenant_id`，避免互相污染；查询天然带租户条件。
- 迁移在测试库执行一次即可；sqlx 迁移锁能处理并发。
- 不要用 `DROP TABLE` 清理，迁移+唯一租户更接近生产。
- 测试失败时保留数据库（或打日志），不要静默忽略。
- 不要把内存仓库当成“数据库测试”；它只验证业务逻辑，不验证 SQL。

`#[sqlx::test]` 是另一种选择：它会为每个测试创建独立数据库并自动迁移；适合测试数量多、需要强隔离的项目。示例用显式连接串，便于在任意 CI 环境注入。

## 9.9 常见坑

1. **用 `format!` 拼 SQL**。`format!("... WHERE id = '{id}'")` 是注入入口；一律 `bind` 或 `push_bind`，动态片段只允许白名单。
2. **`SELECT *` + `FromRow`**。表加列后映射可能错位/报错；显式列名，或用 `AS` 对齐字段。
3. **忘记提交 `.sqlx` 缓存**。本地 `query!` 能编译，CI 设 `SQLX_OFFLINE=true` 后找不到元数据；`cargo sqlx prepare` 后提交 `.sqlx/`。
4. **修改已应用的迁移**。checksum 不匹配，启动直接失败；新增迁移，不改历史。
5. **事务里做网络调用**。连接被长时间占用，池耗尽；事务只包数据库操作。
6. **池大小按 worker 数配置**。数据库连接是 IO 资源；按并发查询与数据库总上限计算，给副本和运维留余量。
7. **深 offset 分页**。`OFFSET 100000` 仍要扫描/丢弃前 10 万行；信息流用 keyset。
8. **keyset 只按 `created_at` 排序**。同微秒并列会跳行/重复；必须加 `id` tie-breaker，并让索引顺序一致。
9. **软删除漏条件**。查询、count、软删除相关的唯一索引都要带 `deleted_at IS NULL`；否则已删除数据仍会出现在列表或阻塞唯一约束。
10. **`FOR UPDATE` 不带 `SKIP LOCKED`**。队列消费者会互相等待；领取任务用 `SKIP LOCKED`，并保持事务短小。
11. **乐观锁忘记 `version` 条件**。两个请求都成功，后写覆盖先写；更新 SQL 必须带 `AND version = $n`。
12. **锁顺序不一致**。两个事务按不同顺序锁多行会死锁；约定全局锁顺序，或减少一次锁多行。
13. **N+1**。列表后在循环里查关联表；用 JOIN、`ANY($1)` 批量查或 `LATERAL`。
14. **`TIMESTAMP` 存事件时间**。没有时区，跨时区/夏令时会错；用 `TIMESTAMPTZ`，Rust 侧用 `DateTime<Utc>`。
15. **把 `RowNotFound` 当数据库故障**。`fetch_one` 的 `RowNotFound` 是业务 404；`fetch_optional` 更明确，别把两者混成 500。
16. **查询漏掉租户条件**。多租户系统里这是数据泄露；仓库层的每个方法都必须带 `tenant_id`，并用测试锁定。

最后说明一个边界：`Path<Uuid>` 与 `Query<T>` 的解析失败发生在进入 handler 之前，axum 默认返回纯文本 400；本章示例没有自定义 rejection。需要统一信封时，按 Ch 5 的提取器错误处理方式实现 `FromRequestParts` 或包装提取器。

## 9.10 小结

> **选型**：sqlx 以 SQL 为中心，原生 async，支持 `query!` 编译期校验与 `QueryBuilder` 动态查询；sea-orm 适合关系模型清晰的 CRUD，diesel 适合强类型 DSL。选择取决于团队对 SQL 的掌控与迁移策略。

> **连接池**：`PgPoolOptions` 的 `max_connections`、`min_connections`、`acquire_timeout`、`idle_timeout`、`max_lifetime` 各有独立作用；池大小按并发查询和数据库总上限计算，停机用 `pool.close().await`。

> **迁移与查询**：迁移文件按版本执行、校验和不可变；静态 SQL 用 `query!` + `.sqlx` 离线缓存，动态 SQL 用 `query_as` + `QueryBuilder`，值一律绑定。

> **事务与锁**：事务把任务与事件原子写入；乐观锁用 `version` 防丢失更新，队列领取用 `FOR UPDATE SKIP LOCKED`。事务要短，锁顺序要一致。

> **分页与测试**：offset 支持跳页但深分页昂贵；keyset 用 `(created_at, id)` 与复合索引稳定翻页。单元测试用内存仓库，集成测试用真实 PostgreSQL；不要 mock 数据库。

下一章进入认证与会话：用户表、密码哈希、JWT 与 `AuthUser` 提取器都会建立在 `PgPool` 与本章的仓库模式之上。届时 `tenant_id` 会从请求头升级为经过认证的租户上下文。

## 9.11 习题

1. 基础题：不设置 `DATABASE_URL`，用内存模式启动服务，创建 5 个任务，分别请求 `page=1&page_size=2` 与 `keyset?limit=2`，记录 `total` 与 `next_cursor`，解释两者语义差异。
2. 基础题：用 Docker 启动 PostgreSQL，设置 `DATABASE_URL` 运行迁移；再执行 `cargo test --test pg_integration`。解释为什么没有 `TEST_DATABASE_URL` 时测试会跳过。
3. 进阶题：增加 `GET /api/v1/tasks/{id}/events`，返回某任务的事件列表，支持 keyset 分页；补迁移索引与集成测试，并用 `EXPLAIN` 验证走了索引。
4. 进阶题：给创建任务增加 `Idempotency-Key` 请求头：同一租户同一 key 重复请求返回第一次创建的任务。需要新增唯一约束、事务与冲突处理。
5. 进阶题：实现 `POST /api/v1/tasks/{id}/complete`，用乐观锁把状态改为 `done` 并写事件；再实现一个 `FOR UPDATE` 版本，比较两者在并发 50 个请求下的行为。
6. 进阶题：把 `claim_next` 改成批量领取 `N` 条任务；注意 `LIMIT`、`FOR UPDATE SKIP LOCKED` 与返回顺序，补集成测试证明两个消费者不会拿到同一行。
7. 思考题：某接口 8 副本、单实例峰值 2000 QPS、平均 SQL 3ms、数据库 `max_connections = 300`。估算每实例池大小，并说明慢查询、事务、PgBouncer 会如何改变结论。
8. 思考题：为什么 keyset 游标要包含 `id`？只用 `created_at` 会在什么情况下重复或漏行？如果业务要求按 `priority` 排序，游标应该怎么设计？
9. 思考题：`query!` 的离线缓存在 CI 中过期会发生什么？你会用哪条命令在 CI 中阻止过期缓存被合并？

## 本章对应代码路径

- `examples/ch09-db/migrations/0001_init.sql`：9.3 的任务与事件表
- `examples/ch09-db/migrations/0002_indexes.sql`：9.3 / 9.6 / 9.7 的部分索引
- `examples/ch09-db/src/model.rs`：9.4 的 `Task`、`TaskStatus`、写入参数与校验（3 个测试）
- `examples/ch09-db/src/repository.rs`：9.4 的 `TaskRepository` 抽象与 `RepoError`
- `examples/ch09-db/src/postgres.rs`：9.2 / 9.5 / 9.6 的 `PgPool`、迁移、事务、乐观锁、领取与分页（1 个测试）
- `examples/ch09-db/src/memory.rs`：9.8 的内存仓库实现（5 个测试）
- `examples/ch09-db/src/pagination.rs`：9.6 的游标与分页类型（2 个测试）
- `examples/ch09-db/src/error.rs`：9.2 的 `AppError` 与错误码映射（3 个测试）
- `examples/ch09-db/src/lib.rs`：路由、租户提取、handler 与 12 个整体测试
- `examples/ch09-db/src/query_macro.rs`：9.4 的 `query!` 编译期校验（`query-macro` feature）
- `examples/ch09-db/src/main.rs`：PostgreSQL / 内存双模式启动、迁移与 `pool.close`
- `examples/ch09-db/tests/pg_integration.rs`：9.8 的真实 PostgreSQL 集成测试
- `examples/ch09-db/README.md`：运行方式、路由表、curl 示例与测试命令
- `src/part2/ch09-database.md`：本章书稿
