# Ch 9 数据库实战（sqlx + SQLite）

> **本章目标**：掌握生产级数据访问全链路。读完这一章，你能用 sqlx 建立并调优 SQLite 连接池，用版本化迁移管理表结构，在 `query!` 编译期校验与运行时 `QueryBuilder` 之间做出选择，正确使用事务与乐观锁，实现 offset / keyset 两种分页，并能用 `EXPLAIN QUERY PLAN` 与真实 SQLite 测试定位问题。
>
> 上一章我们把 `AppState` 里的池占位留在 `ConnectionGate`，并说明了连接池的容量语义；本章把它替换成真正的 `SqlitePool`，把存储抽象 `TaskRepository` 落到 SQLite。Ch 7 的 trait 解耦、Ch 8 的池参数与优雅停机都会在这里汇合：handler 只依赖仓库接口，SQL 与事务集中在 `sqlite.rs`，测试用内存实现跑快速用例，用真实 SQLite 跑集成用例。SQLite 不需要独立数据库进程，因此这一章的示例可以在本地直接跑通全部测试。

## 9.1 选型：sqlx、sea-orm 与 diesel

Rust 生态里主流的数据访问方案可以分成三类：

| 维度       | sqlx                                   | sea-orm                       | diesel                            |
| ---------- | -------------------------------------- | ----------------------------- | --------------------------------- |
| 抽象层级   | SQL-first，查询与结果映射              | 实体/关系 ORM，隐藏部分 SQL   | 类型安全查询 DSL，编译期检查      |
| 异步       | 原生 async                             | 基于 sqlx 的 async            | 同步为主；异步依赖 `diesel-async` |
| 编译期校验 | `query!` 连接数据库或离线缓存          | 实体关系在编译期检查          | DSL 编译期检查，SQL 运行期生成    |
| 动态查询   | `QueryBuilder` 运行时拼接              | `Select` 构造器               | 动态查询需要额外技巧              |
| 迁移       | `sqlx migrate`，SQL 文件               | `sea-orm-cli`，迁移与实体生成 | `diesel migration`，SQL 文件      |
| 学习曲线   | 需要会 SQL，Rust 侧较薄                | 需要理解 ORM 实体关系         | 需要理解 DSL 与 trait             |
| 适合场景   | 复杂查询、需要精确控制 SQL、嵌入式场景 | 关系模型清晰、CRUD 为主的业务 | 强类型、同步/嵌入式场景           |

本书选择 sqlx，原因有三点：

1. **SQL 是一等公民**。本章的 keyset 分页、原子领取、`EXPLAIN QUERY PLAN` 都直接对应 SQL；ORM 的抽象会增加解释成本。
2. **async 与 axum 对齐**。sqlx 的 `SqlitePool` 与 tokio 原生协作，不需要桥接同步驱动。
3. **两种查询模式可以并存**。`query!` 提供编译期校验，`query_as` / `QueryBuilder` 处理动态 SQL；团队可以按场景选择，而不是被迫全用宏或全用运行时。

SQLite 与 PostgreSQL 的定位不同：

| 维度     | SQLite                               | PostgreSQL                                      |
| -------- | ------------------------------------ | ----------------------------------------------- |
| 部署     | 嵌入式，单文件；无独立进程           | 独立服务，需要网络连接                          |
| 并发     | 单写多读；写事务串行                 | 多写并发；支持行级锁与 `FOR UPDATE SKIP LOCKED` |
| 适用场景 | 单机服务、桌面/边缘、测试、读多写少  | 多实例服务、高并发写入、复杂查询                |
| 本章选择 | 示例主数据库，便于本地运行与真实测试 | 需要多写并发时按同一仓库接口替换实现            |

sea-orm 的对照见附录 D；diesel 适合另一类项目，本书不展开。

## 9.2 连接池配置与 `SqlitePool` 注入

### 9.2.1 SQLite 的连接池参数

SQLite 没有独立数据库进程，但连接池仍然有意义：它复用连接、限制并发、统一配置 PRAGMA。示例把参数收在 `DbSettings`：

```rust
{{#include ../../examples/ch09-db/src/sqlite.rs:db_settings}}
```

`from_env` 从环境变量读取并做基本约束（`max_connections >= 1`、`min_connections <= max_connections`）。生产项目应把这段接到 Ch 7 的 `config`，而不是散落的 `env::var`。

建立连接池：

```rust
{{#include ../../examples/ch09-db/src/sqlite.rs:connect_pool}}
```

四个 PRAGMA/选项决定了 SQLite 的并发行为：

- `journal_mode(Wal)`：WAL 允许读事务与写事务并发，写仍然串行；比默认 rollback journal 更适合 Web 服务。
- `synchronous(Normal)`：WAL 下的常用折中；要求更强持久性时可改为 `Full`。
- `busy_timeout`：写锁被占用时等待，而不是立刻返回 `SQLITE_BUSY`（`database is locked`）。
- `foreign_keys(true)`：SQLite 默认不启用外键；每个连接都必须打开。

`connect` 会立即建立连接；数据库文件不存在时由 `create_if_missing(true)` 创建。生产环境要确保目录可写，并给 SQLite 文件所在磁盘留出足够空间。

### 9.2.2 `AppState` 中的仓库与池

```rust
{{#include ../../examples/ch09-db/src/lib.rs:app_state}}
```

handler 只依赖 `Arc<dyn TaskRepository>`；`SqlitePool` 放在 `AppState` 里只用于 `/debug/db` 暴露容量指标。这样做的原因是：**业务代码不应该直接拿池执行 SQL**，否则事务边界、租户条件和错误映射会散落在 handler 里。

`SqlitePool` 克隆只增加引用计数，`AppState` 可以按请求克隆。真实项目还应在这里放入缓存、对象存储等依赖；Ch 11 会把它扩展成完整的应用状态。

运行：

```sh
# 默认使用当前目录下的 ch09.db
$ cargo run

# 指定其他 SQLite 文件
$ DATABASE_URL=sqlite://data/axum_book.db cargo run
```

```sh
$ curl -s http://127.0.0.1:3000/debug/db
{"code":0,"message":"ok","data":{"backend":"sqlite","pool_size":1,"idle":1,"max_connections":5}}
```

`pool_size` 是当前池内连接数，`idle` 是空闲连接数；启动后只有一个连接时它们都是 1。

### 9.2.3 池参数速查

| 参数              | 建议                                                              |
| ----------------- | ----------------------------------------------------------------- |
| `max_connections` | 主要限制并发读者；SQLite 写入始终串行，不要指望靠加大它提升写吞吐 |
| `min_connections` | 设为 1 保持连接；SQLite 连接便宜，预热收益有限                    |
| `acquire_timeout` | 小于上游请求超时，让池等待变成 503 而不是拖住请求                 |
| `idle_timeout`    | 空闲连接回收；SQLite 连接开销小，可按默认值                       |
| `max_lifetime`    | 文件被替换/迁移后让旧连接退出；常规单文件场景可保留默认值         |
| `busy_timeout`    | 写锁等待上限；应小于请求超时，避免请求在数据库层长时间挂起        |
| `foreign_keys`    | 必须为 `ON`；否则外键约束不生效                                   |

停机时调用 `pool.close().await`，它会等待连接归还并关闭；示例的 `main` 在 `serve` 返回后执行这一步。信号处理只演示了 Ctrl+C，生产应按 Ch 8 同时监听 SIGTERM。

> 示例的 sqlx 依赖启用 `runtime-tokio`、`sqlite`、`macros`、`derive`、`migrate`、`json`、`chrono`、`uuid`；完整清单见 `examples/ch09-db/Cargo.toml`。

## 9.3 Migrations：版本化表结构

### 9.3.1 迁移文件

把迁移想成数据库的 Git 历史（概念类比）：每个迁移是一个只追加的提交，已应用的提交不能被改写；回滚不是删除提交，而是再提交一个反向变更。

SQLite 使用动态类型；示例的约定是：

- UUID 主键存 `BLOB`（sqlx 的 `Uuid` 编码为 16 字节）；
- 状态、标题、描述存 `TEXT`；
- 时间存固定宽度的 RFC3339 `TEXT`（6 位小数），保证字典序等于时间顺序；
- 计数、版本存 `INTEGER`；JSON 事件载荷存 `TEXT`。

初始表结构：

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
{{#include ../../examples/ch09-db/src/sqlite.rs:run_migrations}}
```

`migrate!` 在编译期把 `migrations/` 目录嵌入二进制，运行期只执行尚未应用的版本。示例为了简化在 `main` 启动时执行；生产更推荐把迁移拆成独立的发布步骤，避免多副本同时启动时重复执行和启动时间不可控。常见工作流：

```sh
# 新建迁移文件
sqlx migrate add add_task_assignee

# 应用到 DATABASE_URL 指向的数据库
sqlx migrate run

# 查看已应用/待应用版本
sqlx migrate info
```

SQLite 迁移的几条规则：

- **先加列再改代码**：SQLite 的 `ALTER TABLE` 能力有限（不能直接删除/修改约束），常用做法是新建表、复制数据、改名；迁移要向前兼容。
- **DDL 也在事务里**：SQLite 支持事务性 DDL；失败会回滚。但大表重建仍会锁库，要在低峰执行。
- **索引**：SQLite 没有 `CREATE INDEX CONCURRENTLY`；建索引会持有写锁，尽量在低峰或维护窗口执行。
- **VACUUM 不能放在事务里**：需要单独执行，且会锁库。
- **回滚**：sqlx 默认不做 down migration；需要回滚时写新的前向迁移，或用文件备份恢复。

`0001` 中的 `IF NOT EXISTS` 是为了让示例在已有库上可重复运行；正式迁移不应依赖它掩盖版本问题。

## 9.4 查询映射与 `query!`

### 9.4.1 模型与 `FromRow`

```rust
{{#include ../../examples/ch09-db/src/model.rs:task_model}}
```

`Task` 同时实现 `Serialize` 与 `sqlx::FromRow`：前者用于响应，后者把查询结果的列按名字映射到字段。`TaskStatus` 用 `sqlx::Type` 映射到 SQLite 的 `TEXT`，数据库再用 `CHECK` 约束兜底。

SQLite 的类型映射要记住：

- `Uuid` 编码为 `BLOB`（16 字节）；列声明为 `BLOB`。
- `DateTime<Utc>` 编码为 RFC3339 `TEXT`；示例统一用固定 6 位小数，避免字典序错乱。
- 可空列映射为 `Option<T>`；非空列映射为 `T`。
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

示例的 SQLite 实现使用运行时查询：

```rust
{{#include ../../examples/ch09-db/src/sqlite.rs:sqlite_get}}
```

优点是不需要数据库即可 `cargo build`，动态过滤用 `QueryBuilder` 也自然；缺点是 SQL 错误、列名拼写和类型不匹配只能在运行期发现。

编译期校验用 `query!`：

```rust
{{#include ../../examples/ch09-db/src/query_macro.rs}}
```

`query!` 在编译期连接 `DATABASE_URL` 指向的 SQLite 文件，或读取 `.sqlx/query-*.json` 离线缓存。工作流：

```sh
export DATABASE_URL=sqlite://ch09.db
sqlx migrate run
cargo sqlx prepare          # 生成 .sqlx/ 缓存
cargo check --features query-macro
```

CI 设置 `SQLX_OFFLINE=true` 后，编译只读缓存，不连接数据库。`.sqlx/` 必须提交到仓库，否则 CI 找不到元数据。

示例默认不编译这个模块，因为本章的 `cargo test` 要求无外部数据库也能通过；`query-macro` feature 打开后才需要 SQLite 文件或缓存。真实项目应该：

- 静态查询优先 `query!` / `query_as!`；
- 动态 SQL 用 `query_as` + `QueryBuilder`；
- 在 CI 里跑 `cargo sqlx prepare --check`，防止缓存漂移；
- 数据库 schema 变更后重新生成缓存。

`query_as!` 与 `query!` 的区别是前者映射到指定的结构体，后者返回匿名行结构；两者都做编译期类型检查。

## 9.5 事务与一致性

### 9.5.1 事务：任务与事件一起写

创建任务时同时写一条审计事件：

```rust
{{#include ../../examples/ch09-db/src/sqlite.rs:create}}
```

关键点：

- `pool.begin()` 返回 `Transaction<'_, Sqlite>`，后续查询用 `&mut *tx` 执行。
- `?` 提前返回时，`tx` 被 drop，sqlx 会安排回滚；但显式 `rollback().await` 能更早释放连接，也便于记录日志。
- `commit()` 消费事务；提交失败同样返回错误。
- 事务内不要做 HTTP 调用、发消息、等用户输入；SQLite 写事务会持有数据库写锁，长事务会阻塞其他写入。

### 9.5.2 乐观锁：版本号

```rust
{{#include ../../examples/ch09-db/src/sqlite.rs:sqlite_update}}
```

`WHERE ... AND version = ?` 是乐观锁的核心：

- 更新成功时 `version + 1`；
- 0 行受影响时，再查一次任务是否存在：
    - 存在，说明版本不匹配 → 409 Conflict；
    - 不存在或已软删除 → 404 Not Found。

示例用 `COALESCE(?, description)` 更新描述，因此传入 `null`/缺省时保留原值，无法清空非空描述；需要清空时增加 `clear_description` 布尔参数，用 `CASE` 显式写入 `NULL`。

复现：

```sh
$ curl -s -X PATCH http://127.0.0.1:3000/api/v1/tasks/e6e26214-767e-4411-b54d-d0cefca2c71a \
    -H 'X-Tenant-Id: 33333333-3333-3333-3333-333333333333' \
    -H 'Content-Type: application/json' \
    -d '{"status":"in_progress","version":0}'
{"code":0,"message":"ok","data":{"id":"e6e26214-767e-4411-b54d-d0cefca2c71a","tenant_id":"33333333-3333-3333-3333-333333333333","title":"design schema","description":null,"status":"in_progress","priority":4,"version":1,"created_at":"2026-12-04T00:45:48.203755Z","updated_at":"2026-12-04T00:45:54.087074Z"}}

$ curl -s -i -X PATCH http://127.0.0.1:3000/api/v1/tasks/e6e26214-767e-4411-b54d-d0cefca2c71a \
    -H 'X-Tenant-Id: 33333333-3333-3333-3333-333333333333' \
    -H 'Content-Type: application/json' \
    -d '{"title":"stale","version":0}'
HTTP/1.1 409 Conflict

{"code":20003,"message":"conflict: expected version 0, found 1","data":null}
```

乐观锁适合写冲突不高的场景：不加显式行锁、吞吐好，冲突时让客户端重试。缺点是高冲突下重试成本高。

### 9.5.3 SQLite 的并发模型与原子领取

SQLite 不支持 PostgreSQL 的 `FOR UPDATE SKIP LOCKED`，也没有行级锁。它采用**单写多读**：

- 多个连接可以同时读；
- 同一时刻只有一个写事务；
- 写事务持锁时，其他写会等待 `busy_timeout`，超时后返回 `SQLITE_BUSY`。

因此“领取下一个任务”不能先 SELECT 再 UPDATE（两个连接可能选中同一行）。示例用一条原子 `UPDATE ... WHERE id = (SELECT ...)`：

```rust
{{#include ../../examples/ch09-db/src/sqlite.rs:claim_next}}
```

`UPDATE` 的子查询与更新在同一个语句中完成；SQLite 会为这个写操作加写锁，两个并发领取者会串行执行，后一个看到的 `status` 已经是 `in_progress`，因此不会重复领取。

复现：

```sh
$ curl -s -X POST http://127.0.0.1:3000/api/v1/tasks/claim \
    -H 'X-Tenant-Id: 33333333-3333-3333-3333-333333333333'
{"code":0,"message":"ok","data":{"id":"2c090fbb-c078-4c51-90d7-33f4a8b44cae","tenant_id":"33333333-3333-3333-3333-333333333333","title":"write migration","description":null,"status":"in_progress","priority":2,"version":1,"created_at":"2026-12-04T00:45:48.211339Z","updated_at":"2026-12-04T00:45:54.101674Z"}}
```

第二次领取会返回 `data: null`（没有待办任务时），而不是 404。

如果业务需要在事务里先读后写，建议用 `BEGIN IMMEDIATE` 直接获取写锁，避免“先读后升级写锁”带来的 `SQLITE_BUSY`。sqlx 的 `pool.begin()` 默认是 deferred 事务；示例的写操作第一步就是写，所以不需要手动升级。

### 9.5.4 隔离级别与嵌套事务

SQLite 的事务是串行化的：写事务之间不会并发。它没有 PostgreSQL 的 `SERIALIZABLE` / `REPEATABLE READ` 选项；需要一致读时，在同一个事务里完成多次读取。

sqlx 没有内置的嵌套事务 API。需要保存点时手动执行：

```sql
SAVEPOINT before_optional_step;
-- 可能失败的操作
ROLLBACK TO SAVEPOINT before_optional_step;
-- 或者
RELEASE SAVEPOINT before_optional_step;
```

保存点适合“可选步骤失败但主事务继续”的场景；不要把它当成跨服务分布式事务。

### 9.5.5 乐观锁与 SQLite 写锁对比

| 维度     | 乐观锁（version）             | SQLite 写锁                              |
| -------- | ----------------------------- | ---------------------------------------- |
| 加锁     | 读取时不加锁，UPDATE 短暂加锁 | 写事务期间持有数据库写锁                 |
| 冲突处理 | 0 行更新 → 409，客户端重试    | `busy_timeout` 等待，超时报错            |
| 适合场景 | 读多写少、冲突低              | 单机、低并发写、嵌入式                   |
| 风险     | 高冲突下大量重试              | 长事务阻塞所有写入；`database is locked` |
| 事务长度 | 可以短                        | 必须短                                   |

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
- 时间以固定 6 位小数的 RFC3339 TEXT 存储，字典序与时间顺序一致；
- 游标对客户端不透明；生产可以 base64 或签名，防止客户端构造任意游标。

分页返回类型：

```rust
{{#include ../../examples/ch09-db/src/pagination.rs:page_types}}
```

### 9.6.3 动态 SQL 与 QueryBuilder

offset 和 keyset 的过滤条件是可选的，用 `QueryBuilder` 拼接，绑定额外参数：

```rust
{{#include ../../examples/ch09-db/src/sqlite.rs:list_keyset}}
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

SQLite 支持行值比较 `(created_at, id) < (?, ?)`；时间列是固定宽度 TEXT，UUID 是 BLOB，组合排序与索引一致。

运行结果：

```sh
$ curl -s 'http://127.0.0.1:3000/api/v1/tasks?page=1&page_size=1' \
    -H 'X-Tenant-Id: 33333333-3333-3333-3333-333333333333'
{"code":0,"message":"ok","data":{"items":[{"id":"2c090fbb-c078-4c51-90d7-33f4a8b44cae","tenant_id":"33333333-3333-3333-3333-333333333333","title":"write migration","description":null,"status":"todo","priority":2,"version":0,"created_at":"2026-12-04T00:45:48.211339Z","updated_at":"2026-12-04T00:45:48.211339Z"}],"page":{"page":1,"page_size":1,"total":2}}}

$ curl -s 'http://127.0.0.1:3000/api/v1/tasks/keyset?limit=1' \
    -H 'X-Tenant-Id: 33333333-3333-3333-3333-333333333333'
{"code":0,"message":"ok","data":{"items":[{"id":"2c090fbb-c078-4c51-90d7-33f4a8b44cae","tenant_id":"33333333-3333-3333-3333-333333333333","title":"write migration","description":null,"status":"todo","priority":2,"version":0,"created_at":"2026-12-04T00:45:48.211339Z","updated_at":"2026-12-04T00:45:48.211339Z"}],"next_cursor":"1796345148211339:2c090fbb-c078-4c51-90d7-33f4a8b44cae","has_more":true}}

$ curl -s 'http://127.0.0.1:3000/api/v1/tasks/keyset?limit=1&cursor=1796345148211339:2c090fbb-c078-4c51-90d7-33f4a8b44cae' \
    -H 'X-Tenant-Id: 33333333-3333-3333-3333-333333333333'
{"code":0,"message":"ok","data":{"items":[{"id":"e6e26214-767e-4411-b54d-d0cefca2c71a","tenant_id":"33333333-3333-3333-3333-333333333333","title":"design schema","description":null,"status":"todo","priority":4,"version":0,"created_at":"2026-12-04T00:45:48.203755Z","updated_at":"2026-12-04T00:45:48.203755Z"}],"next_cursor":"1796345148203755:e6e26214-767e-4411-b54d-d0cefca2c71a","has_more":false}}
```

`has_more` 通过多取一条（`LIMIT n + 1`）判断，不需要额外 `COUNT`。`next_cursor` 取当前页最后一条；客户端原样带回即可。

### 9.6.4 总数与一致性

offset 分页的 `total` 与 `items` 是两条查询，可能不在同一快照：两次查询之间插入的数据会让 `total` 与页内容不一致。对后台管理通常可以接受；需要严格一致时：

- 把 count 与 list 放进同一个事务；
- 或前端只显示“还有更多”而不显示总数。

keyset 分页天然不返回 total；需要总数时单独提供 `/count` 端点，并明确它不是强一致快照。

## 9.7 慢查询排查与索引设计

### 9.7.1 SQLite 的查询计划

SQLite 没有 `EXPLAIN ANALYZE` 和 `BUFFERS`；它提供 `EXPLAIN QUERY PLAN` 看访问路径，`ANALYZE` 收集统计信息：

```sql
-- 看计划：SCAN 表示全表扫描，SEARCH ... USING INDEX 表示走索引
EXPLAIN QUERY PLAN
SELECT id, title
FROM tasks
WHERE tenant_id = ? AND deleted_at IS NULL
ORDER BY created_at DESC, id DESC
LIMIT 20;

-- 收集统计信息，写入 sqlite_stat1
ANALYZE;

-- 让 SQLite 重新评估索引使用
PRAGMA optimize;
```

在 `sqlite3` CLI 里可以用 `.timer on` 看语句耗时；应用侧用 `tracing` span 或 `Instant` 记录仓库方法耗时，再结合请求日志定位。SQLite 没有 `pg_stat_statements`，慢查询统计要靠应用层埋点或代理层。

计划里重点看：

| 现象                              | 可能原因 / 处理                            |
| --------------------------------- | ------------------------------------------ |
| `SCAN tasks`                      | 全表扫描；检查 WHERE 是否能走索引          |
| `SEARCH tasks USING INDEX ...`    | 走索引；确认用的是期望的索引               |
| `USE TEMP B-TREE FOR ORDER BY`    | 排序没有走索引；让索引顺序与 ORDER BY 一致 |
| `SCAN tasks USING COVERING INDEX` | 覆盖索引；只读所需列可减少回表             |
| 估计/实际差异大                   | `ANALYZE` 过期；重新收集统计信息           |

### 9.7.2 索引与查询对齐

示例的索引：

```sql
{{#include ../../examples/ch09-db/migrations/0002_indexes.sql}}
```

三条经验：

1. **复合索引顺序**：等值条件在前，范围/排序在后。`(tenant_id, status, created_at DESC)` 适合“租户 + 状态 + 时间排序”。
2. **部分索引**：`WHERE deleted_at IS NULL` 让索引只覆盖活跃行；查询也必须带同样的条件，否则用不上。
3. **覆盖索引**：把 SELECT 需要的列放进索引，可以走 covering index，但会增加索引大小与写成本；先用 `EXPLAIN QUERY PLAN` 验证再决定。

不要给每一列都建索引。索引会增加写入延迟、占用磁盘；SQLite 的写本来就串行，过多索引会放大写放大。

### 9.7.3 N+1 识别

典型 N+1：

```text
1 次查询列出 20 个任务
+ 每个任务 1 次查询查事件/负责人/标签
= 21 次查询
```

识别方法：

- 应用层记录每个请求执行的 SQL 数量；
- 在仓库方法上打 tracing span，观察同一请求的查询次数；
- 代码审查：循环里调用仓库方法。

修复方式：一次 JOIN、`WHERE id IN (...)` 批量查、或 `LATERAL` 子查询（PostgreSQL）。SQLite 没有 `ANY($1)` 数组绑定，批量查要动态构造占位符或使用临时表。示例的列表端点不查事件，就是为了避免 N+1；需要事件时应在仓库层批量加载，而不是在 handler 里循环。

## 9.8 测试策略：真实 SQLite，不 mock

### 9.8.1 两层测试

- **单元/API 测试**：内存仓库 + `tower::ServiceExt::oneshot`，覆盖校验、分页、乐观锁、错误映射。
- **集成测试**：真实 SQLite 执行迁移与 SQL，覆盖约束、事务、乐观锁、原子领取与分页。

SQLite 是嵌入式的，所以集成测试不需要 Docker、testcontainers 或外部服务；默认 `cargo test` 就会跑真实 SQL。

集成测试的入口：

```rust
{{#include ../../examples/ch09-db/tests/sqlite_integration.rs:sqlite_test_setup}}
```

关键点：`sqlite::memory:` 默认是“每个连接一个独立数据库”，必须把池限制为单连接，迁移和查询才在同一个库上。测试结束调用 `pool.close().await`。

```sh
cargo test --test sqlite_integration
```

### 9.8.2 并发测试

SQLite 的写是串行的，很多并发 bug 不会像 PostgreSQL 那样暴露；但仍要测试：

- 两个并发 `claim_next` 不返回同一行；
- 两个并发更新同一 `version`，只有一个成功；
- 写事务持有期间，另一个请求在 `busy_timeout` 内等待而不是立即失败；
- 软删除后，查询、count、keyset 都不再返回该行。

示例的集成测试覆盖了乐观锁冲突与领取；习题会要求补并发领取测试。

### 9.8.3 测试隔离

- 每个测试用独立的 `sqlite::memory:` 池，互不影响。
- 迁移在每个测试库执行一次；`migrate!` 的版本表保证幂等。
- 不要用 mock 数据库驱动；SQL 语法、约束、`RETURNING` 行为只有真实 SQLite 能验证。
- 需要持久化调试时，用临时文件 `sqlite:///tmp/...db`，测试后删除。
- 内存仓库只验证业务逻辑，不验证 SQL。

## 9.9 常见坑

1. **用 `format!` 拼 SQL**。`format!("... WHERE id = '{id}'")` 是注入入口；一律 `bind` 或 `push_bind`，动态片段只允许白名单。
2. **`SELECT *` + `FromRow`**。表加列后映射可能错位/报错；显式列名，或用 `AS` 对齐字段。
3. **忘记提交 `.sqlx` 缓存**。本地 `query!` 能编译，CI 设 `SQLX_OFFLINE=true` 后找不到元数据；`cargo sqlx prepare` 后提交 `.sqlx/`。
4. **修改已应用的迁移**。checksum 不匹配，启动直接失败；新增迁移，不改历史。
5. **忘记 `PRAGMA foreign_keys = ON`**。SQLite 默认不执行外键约束；必须在每个连接上打开。
6. **`database is locked`**。写锁等待超过 `busy_timeout`；检查长事务、未提交事务、并发写入，必要时增大 `busy_timeout` 或减少写事务长度。
7. **用 `:memory:` 配多连接池**。每个连接一个独立数据库，迁移看似成功但查询找不到表；测试用单连接或共享缓存。
8. **时间以默认格式存 TEXT**。RFC3339 的小数位数不一致会破坏字典序；统一固定 6 位小数，或存 INTEGER 时间戳。
9. **UUID 列类型不一致**。sqlx 把 `Uuid` 编码为 BLOB；列声明 `BLOB`，游标和索引才稳定。
10. **深 offset 分页**。`OFFSET 100000` 仍要扫描/丢弃前 10 万行；信息流用 keyset。
11. **keyset 只按 `created_at` 排序**。同微秒并列会跳行/重复；必须加 `id` tie-breaker，并让索引顺序一致。
12. **软删除漏条件**。查询、count、软删除相关的唯一索引都要带 `deleted_at IS NULL`；否则已删除数据仍会出现在列表或阻塞唯一约束。
13. **先 SELECT 再 UPDATE 领取任务**。两个连接可能选中同一行；用单条原子 `UPDATE ... WHERE id = (SELECT ...)`，或 `BEGIN IMMEDIATE` 包住读改写。
14. **长事务持有写锁**。SQLite 单写者，长事务会阻塞所有写入；事务只包数据库操作，不要做网络调用。
15. **乐观锁忘记 `version` 条件**。两个请求都成功，后写覆盖先写；更新 SQL 必须带 `AND version = ?`。
16. **把 `RowNotFound` 当数据库故障**。`fetch_one` 的 `RowNotFound` 是业务 404；`fetch_optional` 更明确，别把两者混成 500。
17. **查询漏掉租户条件**。多租户系统里这是数据泄露；仓库层的每个方法都必须带 `tenant_id`，并用测试锁定。

最后说明一个边界：`Path<Uuid>` 与 `Query<T>` 的解析失败发生在进入 handler 之前，axum 默认返回纯文本 400；本章示例没有自定义 rejection。需要统一信封时，按 Ch 5 的提取器错误处理方式实现 `FromRequestParts` 或包装提取器。

## 9.10 小结

> **选型**：sqlx 以 SQL 为中心，原生 async，支持 `query!` 编译期校验与 `QueryBuilder` 动态查询；SQLite 适合单机、嵌入式、测试与读多写少场景，写入由单写者串行化。

> **连接池**：`SqlitePoolOptions` 的 `max_connections`、`min_connections`、`acquire_timeout`、`idle_timeout`、`max_lifetime` 与 `busy_timeout` 各有独立作用；WAL 允许读写并发，`foreign_keys` 必须显式开启，停机用 `pool.close().await`。

> **迁移与查询**：迁移文件按版本执行、校验和不可变；静态 SQL 用 `query!` + `.sqlx` 离线缓存，动态 SQL 用 `query_as` + `QueryBuilder`，值一律绑定。

> **事务与并发**：事务把任务与事件原子写入；乐观锁用 `version` 防丢失更新；SQLite 没有行级锁，领取任务用单条原子 `UPDATE ... WHERE id = (SELECT ...)`，并用 `busy_timeout` 控制写锁等待。

> **分页与测试**：offset 支持跳页但深分页昂贵；keyset 用 `(created_at, id)` 与复合索引稳定翻页。单元测试用内存仓库，集成测试用真实 SQLite；SQLite 嵌入式特性让 `cargo test` 无需外部服务。

下一章进入认证与会话：用户表、密码哈希、JWT 与 `AuthUser` 提取器都会建立在 `SqlitePool` 与本章的仓库模式之上。届时 `tenant_id` 会从请求头升级为经过认证的租户上下文。

## 9.11 习题

1. 基础题：启动服务，创建 5 个任务，分别请求 `page=1&page_size=2` 与 `keyset?limit=2`，记录 `total` 与 `next_cursor`，解释两者语义差异。
2. 基础题：执行 `cargo test --test sqlite_integration`，观察真实 SQLite 测试；再把池改成 `max_connections(2)` 且使用 `sqlite::memory:`，解释为什么测试可能找不到表。
3. 进阶题：增加 `GET /api/v1/tasks/{id}/events`，返回某任务的事件列表，支持 keyset 分页；补迁移索引与集成测试，并用 `EXPLAIN QUERY PLAN` 验证走了索引。
4. 进阶题：给创建任务增加 `Idempotency-Key` 请求头：同一租户同一 key 重复请求返回第一次创建的任务。需要新增唯一约束、事务与冲突处理。
5. 进阶题：实现 `POST /api/v1/tasks/{id}/complete`，用乐观锁把状态改为 `done` 并写事件；再实现一个 `BEGIN IMMEDIATE` 版本，比较两者在并发 50 个请求下的行为。
6. 进阶题：把 `claim_next` 改成批量领取 `N` 条任务；SQLite 没有 `FOR UPDATE SKIP LOCKED`，需要一条原子 `UPDATE ... WHERE id IN (SELECT ...)`，补集成测试证明两个消费者不会拿到同一行。
7. 思考题：某接口 8 副本、单实例峰值 2000 QPS、平均 SQL 3ms，但所有副本共享一个 SQLite 文件（网络文件系统）。这个架构会有什么问题？如果换成每实例本地 SQLite，又会带来什么一致性问题？
8. 思考题：为什么 keyset 游标要包含 `id`？只用 `created_at` 会在什么情况下重复或漏行？如果业务要求按 `priority` 排序，游标应该怎么设计？
9. 思考题：`query!` 的离线缓存在 CI 中过期会发生什么？你会用哪条命令在 CI 中阻止过期缓存被合并？

## 本章对应代码路径

- `examples/ch09-db/migrations/0001_init.sql`：9.3 的任务与事件表
- `examples/ch09-db/migrations/0002_indexes.sql`：9.3 / 9.6 / 9.7 的部分索引
- `examples/ch09-db/src/model.rs`：9.4 的 `Task`、`TaskStatus`、写入参数与校验（3 个测试）
- `examples/ch09-db/src/repository.rs`：9.4 的 `TaskRepository` 抽象与 `RepoError`
- `examples/ch09-db/src/sqlite.rs`：9.2 / 9.5 / 9.6 的 `SqlitePool`、迁移、事务、乐观锁、领取与分页（2 个测试）
- `examples/ch09-db/src/memory.rs`：9.8 的内存仓库实现（5 个测试）
- `examples/ch09-db/src/pagination.rs`：9.6 的游标与分页类型（2 个测试）
- `examples/ch09-db/src/error.rs`：9.2 的 `AppError` 与错误码映射（3 个测试）
- `examples/ch09-db/src/lib.rs`：路由、租户提取、handler 与 12 个整体测试
- `examples/ch09-db/src/query_macro.rs`：9.4 的 `query!` 编译期校验（`query-macro` feature）
- `examples/ch09-db/src/main.rs`：SQLite 启动、迁移与 `pool.close`
- `examples/ch09-db/tests/sqlite_integration.rs`：9.8 的真实 SQLite 集成测试
- `examples/ch09-db/README.md`：运行方式、路由表、curl 示例与测试命令
- `src/part2/ch09-database.md`：本章书稿
