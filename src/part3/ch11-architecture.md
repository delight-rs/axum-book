# Ch 11 领域建模与项目骨架

> **本章目标**：把前 10 章的单 crate 示例演进为可长期维护的 `realworld/` workspace：用 `shared` / `domain` / `application` / `infra` / `api` 五个 crate 固定依赖方向，用领域实体与值对象承载业务规则，用用例层与仓库 trait 隔离数据库，用组合根完成依赖注入，并用一份可执行的 migrations v1 落定约束、索引、软删除与 `updated_at` 触发器。读完后你能独立判断一段代码应该放在哪一层，以及为什么。
>
> 上一章我们在 `examples/ch10-auth` 里把认证、SQLite 与 HTTP 放在同一个 crate。单个示例这样写足够清楚，但业务继续增长时，handler 会同时知道 SQL、密码哈希、JWT 和响应格式，任何一处改动都可能牵动全局。本章开始，所有业务代码集中到 `realworld/` workspace，按领域拆分；Ch 12 会在这套骨架上接入完整的用户与认证体系。

## 11.1 workspace 分层：五个 crate

### 11.1.1 分层不是目的，依赖方向才是

“分层”经常被误解为“多写几个 crate”。真正有价值的是**依赖方向**：内层（领域）不知道外层（HTTP、数据库）的存在，外层可以依赖内层，反过来不允许。这样数据库迁移、HTTP 框架升级、测试替身替换都不会穿透到业务规则。

本章采用轻量 DDD 的五个 crate：

```mermaid
flowchart TD
    API[api] --> APP[application]
    API --> INFRA[infra]
    INFRA --> APP
    INFRA --> DOMAIN[domain]
    APP --> DOMAIN
    APP --> SHARED[shared]
    DOMAIN --> SHARED
```

| crate         | 职责                           | 允许依赖                                   | 禁止依赖             |
| ------------- | ------------------------------ | ------------------------------------------ | -------------------- |
| `shared`      | 时间戳、纯工具                 | 无内部依赖                                 | 业务实体、sqlx、axum |
| `domain`      | 实体、值对象、不变量           | `shared`                                   | sqlx、axum、tokio    |
| `application` | 用例编排、仓库 trait、应用错误 | `domain`、`shared`                         | sqlx、axum、具体仓库 |
| `infra`       | SQLite 连接池、迁移、仓库实现  | `application`、`domain`、`shared`          | axum、HTTP DTO       |
| `api`         | 路由、DTO、错误映射、组合根    | `application`、`domain`、`infra`、`shared` | 直接写 SQL           |

注意 `api` 依赖 `infra`：它是组合根，必须知道“用哪个仓库实现”。除此之外，没有任何一层同时知道 HTTP 与 SQL。

### 11.1.2 workspace 清单

```toml
{{#include ../../realworld/Cargo.toml}}
```

几个约定：

- 所有 crate 共享 `edition`、`version` 与依赖版本，避免五个 `Cargo.toml` 各写一套；
- 内部 crate 用 `path` 依赖，外部依赖用 `workspace = true` 继承；
- crate 名就是分层名，`use application::...` 在代码里能直接读出依赖方向；
- 不引入 DI 框架或 ORM。轻量 DDD 的目标是边界清晰，不是堆抽象。

目录结构：

```text
realworld/
├── Cargo.toml
├── migrations/0001_init.sql
├── crates/
│   ├── shared/       # 时间戳
│   ├── domain/       # 实体与值对象
│   ├── application/  # 用例与仓库 trait
│   ├── infra/        # SQLite 实现
│   └── api/          # HTTP 与组合根
└── README.md
```

## 11.2 领域模型：实体与值对象

### 11.2.1 实体与值对象的区别

- **实体（entity）** 有身份（ID），即使所有属性都变了，它仍然是同一个对象。例如任务改标题、换负责人、改状态，`Task` 还是同一个任务。
- **值对象（value object）** 没有独立身份，只由值定义；相等即相同。例如邮箱、项目名、优先级、任务状态。值对象在创建时完成校验，之后不可变。

领域层的两个原则：

1. **构造函数是唯一的校验入口**。外部只能通过 `Email::parse`、`ProjectName::parse` 等函数拿到合法值，拿不到“半合法”的对象。
2. **领域层不读时钟、不查数据库**。时间由调用方传入，仓库由 application 层注入。这样领域测试不需要 tokio、不需要 SQLite，也不会因为 `now()` 而变得不稳定。

### 11.2.2 文本值对象

```rust
{{#include ../../realworld/crates/domain/src/value.rs:text_value_objects}}
```

宏为每个文本类型生成独立的 newtype：`TenantName`、`DisplayName`、`ProjectName`、`TaskTitle`、`CommentBody`。它们不是 `String` 的别名，因此编译器能阻止“把用户昵称传给项目名”这类错误。

`parse` 做三件事：去首尾空白、按字符数检查长度、返回带字段名的 `domain::Error::Validation`。长度用 `chars().count()` 而不是字节数，避免中文被误判。

邮箱需要额外的格式规则：

```rust
{{#include ../../realworld/crates/domain/src/value.rs:email_value}}
```

邮箱保存前统一去空白并转小写，保证 `Alice@Example.COM` 与 `alice@example.com` 在唯一索引上冲突。这里只做“足够拦住明显错误”的校验；真正的一次性验证码、可达性检查属于 Ch 12 的注册流程，不属于值对象。

任务状态是枚举值对象：

```rust
{{#include ../../realworld/crates/domain/src/value.rs:task_status}}
```

`TaskStatus::parse` 只接受数据库 `CHECK` 约束允许的三个值，`as_str` 与解析逻辑集中在一处。API 不需要自己写字符串匹配，仓库也不需要重复映射。

### 11.2.3 实体与不变量

以项目为例：

```rust
{{#include ../../realworld/crates/domain/src/project.rs:project_entity}}
```

几个设计点：

- 字段全部私有，外部只能通过 getter 读取；修改必须走 `rename`、`soft_delete` 等方法，不变量不会被绕过。
- `NewProject` 是创建命令，`Project` 是持久化实体，两者分开，避免“创建时允许的字段”与“更新时允许的字段”混在一起。
- `ProjectSnapshot` 是从数据库恢复时使用的原始数据；`restore` 会重新解析名称与描述，防止历史脏数据直接进入领域对象。
- `Project::new` 只生成 ID；`created_at` / `updated_at` 由调用方传入同一时刻，便于测试与事务一致性。

任务的状态流转用显式方法表达：

```rust
{{#include ../../realworld/crates/domain/src/task.rs:task_transitions}}
```

```mermaid
stateDiagram-v2
    [*] --> Todo
    Todo --> InProgress: start
    Todo --> Done: complete
    InProgress --> Done: complete
    Done --> Done: complete 返回不变量错误
```

“已完成的任务不能再次开始”这条规则写在 `Task::start` 里，而不是写在 handler 或 SQL 里。这样 CLI、后台任务、测试调用同一个方法时都会得到相同结果。

### 11.2.4 五个实体

| 实体      | 关键字段                                                                  | 主要不变量                                     |
| --------- | ------------------------------------------------------------------------- | ---------------------------------------------- |
| `Tenant`  | `id`、`name`、时间戳、`deleted_at`                                        | 名称非空；软删除后不再出现在查询中             |
| `User`    | `id`、`tenant_id`、`email`、`password_hash`、`role`、`disabled`           | 邮箱合法；密码哈希非空；默认启用               |
| `Project` | `id`、`tenant_id`、`owner_id`、`name`、`description`                      | 名称非空；同租户内名称唯一；描述有长度上限     |
| `Task`    | `id`、`tenant_id`、`project_id`、`title`、`status`、`priority`、`version` | 状态只能按合法路径流转；优先级 1–5；版本号非负 |
| `Comment` | `id`、`tenant_id`、`task_id`、`author_id`、`body`                         | 正文非空且有上限；只能编辑未删除的评论         |

`User` 刻意不派生 `Debug`，避免 `password_hash` 被日志或断言打印；这是 Ch 10 已有的安全约定。领域层只检查哈希字符串非空，不关心它来自 Argon2 还是其他算法——算法选择属于认证基础设施。

## 11.3 用例层与仓库边界

### 11.3.1 仓库 trait

```rust
{{#include ../../realworld/crates/application/src/ports.rs}}
```

`ProjectRepository` 只暴露领域需要的操作：

- `insert`：写入完整实体；
- `find`：按租户与 ID 查询，返回 `Option`，让应用层决定 404；
- `list`：按租户列出，带 `limit`；
- `soft_delete`：返回 `bool`，应用层据此区分“删除成功”与“目标不存在”。

trait 使用 `async_trait`，是为了让 `Arc<dyn ProjectRepository>` 能用于运行时替换（SQLite、内存、将来的 PostgreSQL）。Ch 9 也采用同一模式。仓库实现负责 SQL、行映射与错误翻译，应用层看不到 `sqlx::Error`。`Task` 与 `Comment` 暂时只完成领域模型；Ch 13 会按同一模式补仓库 trait、SQLite 实现与用例。

### 11.3.2 应用错误

```rust
{{#include ../../realworld/crates/application/src/error.rs}}
```

`application::Error` 把领域错误与仓库错误收口为用例层可表达的类型，并补充 `NotFound`、`Conflict`、`Forbidden`、`Internal`。它不是 HTTP 错误：没有状态码，也没有响应信封。把 HTTP 映射留给 `api`，应用层才能被 CLI、后台任务或 gRPC 复用。

### 11.3.3 创建项目的用例

```rust
{{#include ../../realworld/crates/application/src/project_service.rs:project_service}}
```

`create_project` 的顺序是固定的：

1. 把命令中的字符串解析为 `ProjectName`；失败直接返回领域校验错误；
2. 用 `Project::new` 构造实体，完成描述长度等不变量检查；
3. 调用仓库 `insert`；
4. 返回实体，由 API 层映射成 DTO。

用例层不直接拼 SQL，也不判断唯一约束；它负责把命令转换成领域对象，并决定调用哪个仓库方法。唯一性由数据库裁决。

查询与删除用例也在同一个 impl 中：`get_project` 把 `None` 转成 `NotFound`，`list_projects` 把 `limit` 限制在 1–100，`delete_project` 用仓库返回的 `bool` 区分 404。Ch 13 会把这里扩展成完整的 CRUD、分页与乐观锁。

应用层用内存仓库做单元测试，不启动 SQLite。`InMemoryProjectRepository` 用 `Vec<Project>` 加 `Mutex` 实现同一个 `ProjectRepository` trait，测试“创建后能列出”“重复名称返回冲突”“软删除后查询不到”这些用例规则，全部在毫秒级完成；真实 SQL 的正确性由 `infra` 的 SQLite 测试覆盖。

## 11.4 依赖注入：手写组合根

### 11.4.1 AppState 与 Router

```rust
{{#include ../../realworld/crates/api/src/lib.rs:app_state}}
```

```rust
{{#include ../../realworld/crates/api/src/lib.rs:router}}
```

`AppState` 只持有 `Arc<ProjectService>`。`Arc` 让每个请求克隆状态时只增加引用计数；`ProjectService` 内部再持有 `Arc<dyn ProjectRepository>`，因此 handler 不关心仓库的具体类型。

> 说明：本章正文按 Ch 11 的最小形态描述；Ch 12 会在 `AppState` 中增加 `auth`，并把项目路由改为权限中间件。`realworld/` 中的最新代码以 Ch 12 为准。

路由表：

| 方法   | 路径                    | 说明               |
| ------ | ----------------------- | ------------------ |
| GET    | `/healthz`              | 健康检查           |
| GET    | `/api/v1/projects`      | 当前租户的项目列表 |
| POST   | `/api/v1/projects`      | 创建项目           |
| GET    | `/api/v1/projects/{id}` | 项目详情           |
| DELETE | `/api/v1/projects/{id}` | 软删除项目         |

### 11.4.2 组合根

```rust
{{#include ../../realworld/crates/api/src/main.rs:composition_root}}
```

这段 `main` 是生产代码中唯一同时出现 `SqliteProjectRepository` 与 `ProjectService` 的地方：

- 读取 `DATABASE_URL` / `BIND_ADDR`；
- 建立连接池并执行迁移；
- 把具体仓库装箱成 `Arc<dyn ProjectRepository>`；
- 构造 `ProjectService`，再放进 `AppState`；
- 启动 axum，Ctrl+C 后关闭连接池。

没有 DI 框架、没有全局单例、没有 `lazy_static`。依赖在启动时显式装配，测试时可以换成内存仓库，生产时可以换成 PostgreSQL 实现；`application` 与 `domain` 的代码一行不改。

### 11.4.3 临时请求上下文

```rust
{{#include ../../realworld/crates/api/src/context.rs}}
```

Ch 11 还没有接入认证，因此暂时从 `X-Tenant-Id` 与 `X-User-Id` 读取租户和用户。这两个头**不是安全边界**：客户端可以伪造。Ch 12 会把它们替换成 Ch 10 的 `AuthUser` 提取器，租户与用户都从签名 token 中得到。本章保留它们，是为了让骨架在没有登录流程时也能联调。

创建项目的 handler：

```rust
{{#include ../../realworld/crates/api/src/handlers.rs:create_project_handler}}
```

handler 只做三件事：读取上下文、调用用例、把实体映射成 DTO。它不构造 SQL，也不校验名称长度——这些都在内层完成。

> 为了让本地演示能直接创建项目，`infra::seed_demo` 会插入一个固定租户与用户（`SEED_DEMO=1` 时）。这是临时脚手架，Ch 12 接入注册后会移除；生产环境不应依赖它。

## 11.5 错误分层：domain → application → api

### 11.5.1 三层错误

| 层            | 类型                 | 关心什么                           | 不关心什么         |
| ------------- | -------------------- | ---------------------------------- | ------------------ |
| `domain`      | `domain::Error`      | 字段格式、长度、业务不变量         | HTTP、SQL、日志    |
| `application` | `application::Error` | 用例失败、仓库失败、未找到、冲突   | HTTP 状态码        |
| `api`         | `api::ApiError`      | 状态码、错误码、响应信封、日志级别 | 业务规则、SQL 细节 |

`domain::Error` 只有两类：`Validation` 与 `Invariant`。前者是输入不合法（400），后者是输入合法但违反业务规则（422）。`application::Error` 用 `#[from]` 包装二者，并增加 `NotFound`、`Conflict`、`Forbidden`、`Internal`。

### 11.5.2 HTTP 映射

```rust
{{#include ../../realworld/crates/api/src/error.rs:api_error_mapping}}
```

映射表：

| 来源                                               | HTTP | 错误码 | 说明                   |
| -------------------------------------------------- | ---- | ------ | ---------------------- |
| `Domain::Validation`                               | 400  | 10000  | 参数格式/长度错误      |
| `Domain::Invariant`                                | 422  | 20002  | 业务规则不允许         |
| `Application::NotFound` / `Repository::NotFound`   | 404  | 20001  | 资源不存在或已软删除   |
| `Application::Conflict` / `Repository::Conflict`   | 409  | 20003  | 唯一约束或外键约束冲突 |
| `Application::Forbidden`                           | 403  | 30003  | 权限不足               |
| `Repository::Unavailable`                          | 503  | 50002  | 数据库不可用           |
| `Repository::Unexpected` / `Application::Internal` | 500  | 50000  | 未预期错误             |

两个细节：

1. **5xx 不返回内部细节**。`public_message` 对数据库不可用、未预期错误统一返回 `internal server error`，完整错误只写服务端日志。4xx 可以返回业务消息，方便客户端修正参数。
2. **错误码分段**沿用全书约定：`1xxxx` 参数、`2xxxx` 业务、`3xxxx` 认证授权、`5xxxx` 内部。客户端可以先看 HTTP 状态，再用 `code` 做程序化分支。

## 11.6 数据库 schema v1

### 11.6.1 迁移文件

```sql
{{#include ../../realworld/migrations/0001_init.sql}}
```

### 11.6.2 表与关系

```mermaid
erDiagram
    TENANTS ||--o{ USERS : contains
    TENANTS ||--o{ PROJECTS : contains
    USERS ||--o{ PROJECTS : owns
    PROJECTS ||--o{ TASKS : contains
    USERS ||--o{ TASKS : assigned
    TASKS ||--o{ COMMENTS : has
    USERS ||--o{ COMMENTS : writes
```

五张表都带 `tenant_id`（`tenants` 自身除外），查询必须同时带租户条件。外键分为两类：容器关系（tenant → users/projects，project → tasks，task → comments）使用 `ON DELETE CASCADE`；`owner_id` / `assignee_id` / `author_id` 等用户引用保持默认 `RESTRICT`，避免删除用户时连带删除业务数据。

引用用户的列使用复合外键，例如 `FOREIGN KEY (tenant_id, owner_id) REFERENCES users (tenant_id, id)`。它同时保证两件事：用户存在，且用户属于同一租户。为此父表需要 `(tenant_id, id)` 唯一索引；子表上的 `(tenant_id, ...)` 前缀索引也继续服务查询。正常路径是软删除：`deleted_at` 置为非空，行仍然保留，便于审计与恢复。

`users` 的 `(tenant_id, email)` 唯一索引带 `WHERE deleted_at IS NULL`。这叫**部分唯一索引**：只对未删除的行生效。没有这个条件，用户软删除后邮箱会被永久占用，无法重新注册。

同样的模式用于 `projects` 的 `(tenant_id, name)`。任务与评论不设唯一约束，但都有 `(tenant_id, ...)` 前缀索引，保证多租户查询能走索引。

### 11.6.3 约束与索引

| 对象                           | 约束/索引                                                     | 目的                         |
| ------------------------------ | ------------------------------------------------------------- | ---------------------------- |
| `users`                        | `role IN ('admin','member')`、`disabled IN (0,1)`             | 枚举与布尔值合法             |
| `projects`                     | `(tenant_id, owner_id) REFERENCES users(tenant_id,id)`        | 项目所有者存在且同租户       |
| `tasks`                        | `status IN (...)`、`priority BETWEEN 1 AND 5`、`version >= 0` | 状态、优先级、乐观锁版本合法 |
| `comments`                     | `length(body) > 0`                                            | 禁止空评论                   |
| `projects`                     | `idx_projects_tenant_created`                                 | 按租户列项目                 |
| `tasks`                        | `idx_tasks_project_status`、`idx_tasks_assignee_status`       | 按项目/负责人筛选任务        |
| `comments`                     | `idx_comments_task_created`                                   | 按任务列评论                 |
| `users` / `projects` / `tasks` | `uniq_*_tenant_id` 唯一索引                                   | 复合外键的父键               |

索引的列顺序与查询条件一致：`(tenant_id, project_id, status, deleted_at, created_at, id)` 既覆盖等值过滤，也覆盖排序与 keyset 游标。Ch 13 会用 `EXPLAIN QUERY PLAN` 验证这些索引是否被使用。

为什么 `projects.owner_id` 不写成单列外键 `REFERENCES users(id)`？单列外键只能保证用户存在，无法保证用户属于当前租户。复合外键 `(tenant_id, owner_id) REFERENCES users(tenant_id, id)` 把租户一致性交给数据库，即使应用层漏掉校验也写不进跨租户数据。代价是父表需要 `(tenant_id, id)` 唯一索引，SQLite 会用它做父键查找。

### 11.6.4 仓库实现：写入、软删除与行映射

软删除的约定：

- `deleted_at IS NULL` 表示有效；
- 查询、计数、唯一索引都带这个条件；
- 删除操作只更新 `deleted_at` 与 `updated_at`，不执行 `DELETE`；
- 需要物理清理时，由离线任务按保留期归档后硬删除。

写入实现：

```rust
{{#include ../../realworld/crates/infra/src/sqlite.rs:project_insert}}
```

`insert` 把实体字段逐列绑定到 SQL；唯一约束与外键约束分别通过 `is_unique_violation()` / `is_foreign_key_violation()` 翻译为 `RepositoryError::Conflict`，其他数据库错误交给 `map_sqlx`。这样应用层只看到“冲突”“不可用”或“未预期错误”，看不到 SQLite 错误码。

软删除实现：

```rust
{{#include ../../realworld/crates/infra/src/sqlite.rs:project_soft_delete}}
```

`rows_affected() > 0` 区分“删除成功”和“目标不存在/已删除”。后一种情况由用例层转成 404，而不是让仓库返回一个模糊的数据库错误。

从数据库行恢复实体：

```rust
{{#include ../../realworld/crates/infra/src/sqlite.rs:project_row_mapping}}
```

`row_to_project` 负责三件事：解析固定宽度时间戳、把原始文本交给 `Project::restore` 重新校验、把任何不一致翻译成 `RepositoryError::Unexpected`。领域层不需要知道行结构，infra 也不需要知道业务错误码。

### 11.6.5 `updated_at` 触发器

SQLite 没有 `ON UPDATE CURRENT_TIMESTAMP`，示例用触发器兜底：

```sql
CREATE TRIGGER trg_projects_updated_at
AFTER UPDATE ON projects
FOR EACH ROW
WHEN NEW.updated_at = OLD.updated_at
BEGIN
    UPDATE projects
    SET updated_at = replace(strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), 'Z', '000Z')
    WHERE id = NEW.id;
END;
```

三个细节：

- `WHEN NEW.updated_at = OLD.updated_at`：应用显式更新 `updated_at` 时触发器不覆盖；只有忘记更新时间才兜底。
- `strftime('%f')` 只输出 3 位小数，`replace(..., 'Z', '000Z')` 补成 6 位，与应用的 `to_rfc3339` 格式一致；否则字符串排序会错。
- 触发器只更新当前行，不递归触发自身（SQLite 默认 `recursive_triggers` 关闭），不会无限循环。

### 11.6.6 连接池与迁移

```rust
{{#include ../../realworld/crates/infra/src/sqlite.rs:sqlite_pool}}
```

```rust
{{#include ../../realworld/crates/infra/src/sqlite.rs:migrations}}
```

- `journal_mode(Wal)` 允许读写并发；写仍然单线程串行，这是 SQLite 的边界（Ch 8 / Ch 9 已讨论）。
- `busy_timeout` 让写锁等待而不是立刻返回 `SQLITE_BUSY`。
- `foreign_keys(true)` 必须每个连接显式打开；SQLite 默认不执行外键。
- `sqlx::migrate!("../../migrations")` 的路径相对于 `infra` crate 的 `Cargo.toml`，不是相对于 `src/`；改目录时要同步修改。
- 迁移是只追加的历史：已应用的 `0001_init.sql` 不要再改，后续变更新增 `0002_*.sql`。

## 11.7 跑通最小链路

### 11.7.1 启动

在 `realworld/` 目录下：

> 提示：本章的项目接口使用 Ch 11 的临时租户/用户请求头；从 Ch 12 起这些头被 `AuthUser` 替换。如果你直接运行最新代码，请先按 Ch 12 的注册、激活、登录流程获取 access token，再用 `Authorization: Bearer <token>` 访问项目接口。

```sh
$ SEED_DEMO=1 cargo run -p api --bin realworld-api
```

```text
INFO realworld_api: seeded demo tenant and user
INFO realworld_api: listening bind_addr=127.0.0.1:3000 database_url=sqlite://realworld.db
```

演示租户与用户是固定 ID：

- tenant：`11111111-1111-1111-1111-111111111111`
- user：`22222222-2222-2222-2222-222222222222`

### 11.7.2 健康检查与创建项目

```sh
$ curl -s http://127.0.0.1:3000/healthz
{"code":0,"message":"ok","data":{"status":"ok"}}

$ curl -s -X POST http://127.0.0.1:3000/api/v1/projects \
    -H 'Content-Type: application/json' \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111' \
    -H 'X-User-Id: 22222222-2222-2222-2222-222222222222' \
    -d '{"name":"Apollo","description":"launch plan"}'
{"code":0,"message":"ok","data":{"id":"176fec1a-f122-40d3-9be6-70107c5c1718","tenant_id":"11111111-1111-1111-1111-111111111111","owner_id":"22222222-2222-2222-2222-222222222222","name":"Apollo","description":"launch plan","created_at":"2026-12-05T14:10:37.077191Z","updated_at":"2026-12-05T14:10:37.077191Z"}}
```

创建返回 201。`created_at` 与 `updated_at` 相同，因为同一个 `now()` 同时传入实体与仓库。

### 11.7.3 列表与冲突

```sh
$ curl -s http://127.0.0.1:3000/api/v1/projects \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111'
{"code":0,"message":"ok","data":[{"id":"176fec1a-f122-40d3-9be6-70107c5c1718","tenant_id":"11111111-1111-1111-1111-111111111111","owner_id":"22222222-2222-2222-2222-222222222222","name":"Apollo","description":"launch plan","created_at":"2026-12-05T14:10:37.077191Z","updated_at":"2026-12-05T14:10:37.077191Z"}]}

$ curl -s -w '\nHTTP %{http_code}\n' -X POST http://127.0.0.1:3000/api/v1/projects \
    -H 'Content-Type: application/json' \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111' \
    -H 'X-User-Id: 22222222-2222-2222-2222-222222222222' \
    -d '{"name":"Apollo"}'
{"code":20003,"message":"project name already exists for this tenant","data":null}
HTTP 409
```

### 11.7.4 软删除与错误映射

```sh
$ curl -s http://127.0.0.1:3000/api/v1/projects/176fec1a-f122-40d3-9be6-70107c5c1718 \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111'
{"code":0,"message":"ok","data":{"id":"176fec1a-f122-40d3-9be6-70107c5c1718","tenant_id":"11111111-1111-1111-1111-111111111111","owner_id":"22222222-2222-2222-2222-222222222222","name":"Apollo","description":"launch plan","created_at":"2026-12-05T14:10:37.077191Z","updated_at":"2026-12-05T14:10:37.077191Z"}}

$ curl -s -X DELETE http://127.0.0.1:3000/api/v1/projects/176fec1a-f122-40d3-9be6-70107c5c1718 \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111'
{"code":0,"message":"ok","data":{"deleted":true}}

$ curl -s -w '\nHTTP %{http_code}\n' \
    http://127.0.0.1:3000/api/v1/projects/176fec1a-f122-40d3-9be6-70107c5c1718 \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111'
{"code":20001,"message":"project 176fec1a-f122-40d3-9be6-70107c5c1718","data":null}
HTTP 404
```

缺少租户头：

```sh
$ curl -s -w '\nHTTP %{http_code}\n' http://127.0.0.1:3000/api/v1/projects
{"code":10000,"message":"validation failed for request: missing x-tenant-id header","data":null}
HTTP 400
```

名称非法：

```sh
$ curl -s -w '\nHTTP %{http_code}\n' -X POST http://127.0.0.1:3000/api/v1/projects \
    -H 'Content-Type: application/json' \
    -H 'X-Tenant-Id: 11111111-1111-1111-1111-111111111111' \
    -H 'X-User-Id: 22222222-2222-2222-2222-222222222222' \
    -d '{"name":"  "}'
{"code":10000,"message":"validation failed for project.name: must be at least 1 characters","data":null}
HTTP 400
```

### 11.7.5 测试

```sh
$ cargo test --workspace
...
running 7 tests    # api 集成测试
test result: ok. 7 passed; 0 failed
running 4 tests    # application 用例测试
test result: ok. 4 passed; 0 failed
running 17 tests   # domain 值对象/实体测试
test result: ok. 17 passed; 0 failed
running 5 tests    # infra SQLite 仓库/迁移测试
test result: ok. 5 passed; 0 failed
running 2 tests    # shared 时间工具
test result: ok. 2 passed; 0 failed
```

共 35 个测试。`infra` 的测试覆盖真实 SQLite：迁移、触发器、插入、查询、软删除、唯一冲突；`api` 的测试覆盖完整请求链与错误码；`domain` 与 `application` 的测试不启动数据库。

按 Ctrl+C 停机，日志会显示：

```text
INFO realworld_api: shutdown signal received
INFO realworld_api: sqlite pool closed
```

## 11.8 常见坑

1. **领域层依赖 sqlx 或 axum**。领域实体一旦引入 `SqlitePool` 或 `Json`，就无法在不启动数据库/HTTP 的情况下测试；依赖方向也会倒置。
2. **应用层直接返回 `sqlx::Error`**。数据库细节会泄漏到 HTTP 层，错误码映射被迫依赖具体驱动；必须在仓库实现内翻译成 `RepositoryError`。
3. **handler 直接调用仓库**。绕过用例层后，权限、事务、幂等、审计会散落在 handler 里；HTTP 与 CLI 的行为也会分叉。
4. **为了分层而分层**。每个实体都写一套 `Repository` + `Service` + `UseCase` + `Mapper`，但没有任何替换需求，是过度设计。先有边界需求，再加抽象。
5. **实体字段公开**。`pub name: String` 会让外部直接赋值，绕过长度与格式校验；字段私有 + 构造/修改方法才能守住不变量。
6. **只在 API 层做校验**。CLI、后台任务、测试直接调用用例时就会写入非法数据；校验应放在值对象与实体构造函数。
7. **领域层自己调用 `now()`**。测试无法控制时间，跨时区/时钟回拨场景难以复现；把 `Timestamp` 作为参数传入。
8. **软删除表用普通唯一索引**。删除后的邮箱/项目名仍占用唯一键，用户无法重新注册或重建同名项目；使用 `WHERE deleted_at IS NULL` 的部分唯一索引。
9. **查询漏掉 `deleted_at IS NULL`**。列表、详情、计数都会返回已删除数据；仓库方法应统一带这个条件。
10. **触发器覆盖显式 `updated_at`**。应用已经写好更新时间，触发器又改成当前时间，审计时间会漂移；用 `WHEN NEW.updated_at = OLD.updated_at` 只在必要时兜底。
11. **时间格式不统一**。触发器输出 3 位小数、应用输出 6 位小数，字符串排序会把 `...123456Z` 排在 `...123Z` 前面；统一固定 6 位。
12. **忘记 `PRAGMA foreign_keys = ON`**。SQLite 默认不执行外键，测试能通过但生产会出现孤儿行；在每个连接上打开。
13. **长事务持有写锁**。SQLite 单写者，事务里做网络调用会阻塞所有写入；事务只包数据库操作。
14. **`Arc<dyn Trait>` 缺少 `Send + Sync`**。axum 的 `State` 要求 `Clone + Send + Sync + 'static`；trait 定义要加 `Send + Sync` 约束。
15. **把 `X-Tenant-Id` 当安全边界**。Ch 11 的临时头可以被伪造；Ch 12 必须换成经过签名的 `AuthUser`。
16. **把演示种子当生产功能**。`seed_demo` 只用于本地联调，且由 `SEED_DEMO=1` 显式开启；生产注册流程接入后应删除。
17. **`sqlite::memory:` 配多连接池**。每个连接一个独立数据库，迁移与查询可能落在不同库；测试限制为单连接。
18. **迁移路径写错**。`sqlx::migrate!` 的路径相对于 crate 根目录；`infra` 在 `crates/infra`，所以是 `../../migrations`。

## 11.9 小结

> **分层**：`shared → domain → application → infra/api` 的依赖方向是骨架的核心；`api` 是唯一同时知道 HTTP 与具体仓库的组合根。

> **领域模型**：实体有身份，值对象由值定义；构造函数完成校验，字段私有；领域层不读时钟、不碰数据库，时间由调用方传入。

> **用例与仓库**：`ProjectRepository` 以 trait 暴露持久化能力，应用服务编排“解析 → 构造实体 → 写入 → 返回”；数据库错误在 infra 翻译成 `RepositoryError`。

> **依赖注入**：手写组合根完成 `SqliteProjectRepository → ProjectService → AppState → Router` 的装配；没有 DI 框架与全局单例。

> **错误分层**：`domain::Error` 表达业务语义，`application::Error` 表达用例失败，`api::ApiError` 负责状态码、错误码与响应信封；5xx 不泄露内部细节。

> **数据库 schema**：UUID 存 BLOB、时间存固定 6 位 RFC3339 TEXT；软删除用 `deleted_at` 与部分唯一索引；`updated_at` 触发器兜底；WAL、`busy_timeout`、`foreign_keys` 在每个连接上设置。

下一章会在骨架上接入完整用户体系：注册、登录、邮箱激活、RBAC 与多租户上下文。Ch 11 的临时 `X-Tenant-Id` / `X-User-Id` 会被 `AuthUser` 替换，`domain::User` 与 `application` 的认证用例也会补齐。

## 11.10 习题

1. 基础题：运行 `cargo test --workspace`，记录五个 crate 的测试数量；指出哪些测试不依赖数据库。
2. 基础题：给 `Tenant` 与 `Comment` 各补一个值对象/实体测试，验证空名称、超长正文会被拒绝。
3. 基础题：把 `ProjectName` 的长度上限从 100 改成 80，运行测试，观察哪些层需要改、哪些层不需要改。
4. 进阶题：为 `Task` 与 `Comment` 定义 `TaskRepository` / `CommentRepository` trait，并在 application 层写内存实现与用例测试。
5. 进阶题：增加 `PATCH /api/v1/projects/{id}` 重命名接口，复用 `Project::rename` 与 `ProjectService`；补 API 测试验证 200、404 与 409。
6. 进阶题：给项目列表增加 `?limit=20&offset=0` 分页，返回 `items` 与 `page` 信封；补 SQL 索引与测试。
7. 进阶题：把 `updated_at` 触发器改成只在 `NEW.updated_at = OLD.updated_at` 时更新，并写一个测试：应用显式传入新时间时触发器不覆盖。
8. 进阶题：把 `seed_demo` 从 `main` 移到独立 bin（如 `cargo run -p api --bin seed-demo`），要求生产启动路径不再包含演示数据。
9. 进阶题：用 Ch 10 的 `AuthUser` 替换 `X-Tenant-Id` / `X-User-Id`，记录需要修改的 crate 与文件；解释为什么 `domain` 与 `application` 基本不需要改。
10. 思考题：如果未来要把 SQLite 换成 PostgreSQL，哪些 crate 需要改？`domain` 为什么不应该改？迁移文件能直接复用吗？
11. 思考题：什么时候应该把 `Arc<dyn ProjectRepository>` 换成泛型 `ProjectService<R>`？动态分发与单态化各自的开销和适用场景是什么？

## 本章对应代码路径

- `realworld/Cargo.toml`：workspace 成员、共享依赖与 edition
- `realworld/crates/shared/src/time.rs`：11.2 / 11.6 的固定宽度 RFC3339 时间戳（2 个测试）
- `realworld/crates/domain/src/value.rs`：11.2 的文本值对象、邮箱、角色、任务状态、优先级（6 个测试）
- `realworld/crates/domain/src/tenant.rs`：11.2 的 `Tenant` 实体（1 个测试）
- `realworld/crates/domain/src/user.rs`：11.2 的 `User` 实体与密码哈希非空约束（2 个测试）
- `realworld/crates/domain/src/project.rs`：11.2 的 `Project`、`NewProject`、`ProjectSnapshot`（3 个测试）
- `realworld/crates/domain/src/task.rs`：11.2 的任务状态流转（3 个测试）
- `realworld/crates/domain/src/comment.rs`：11.2 的 `Comment` 实体与删除后不可编辑约束（2 个测试）
- `realworld/crates/application/src/ports.rs`：11.3 的 `ProjectRepository` 与 `RepositoryError`
- `realworld/crates/application/src/project_service.rs`：11.3 的项目用例与内存仓库测试（4 个测试）
- `realworld/crates/infra/src/sqlite.rs`：11.4 / 11.6 的连接池、迁移、仓库实现与触发器测试（5 个测试）
- `realworld/crates/api/src/lib.rs`：11.4 的 `AppState` 与路由表
- `realworld/crates/api/src/dto.rs`：11.4 的请求/响应 DTO 与实体映射
- `realworld/crates/api/src/context.rs`：11.4 的临时租户/用户请求头
- `realworld/crates/api/src/error.rs`：11.5 的 `ApiResponse` / `ApiError` 映射
- `realworld/crates/api/src/handlers.rs`：11.4 的项目 handler
- `realworld/crates/api/src/main.rs`：11.4 的组合根
- `realworld/crates/api/tests/api.rs`：11.7 的 7 个 API 集成测试
- `realworld/migrations/0001_init.sql`：11.6 的 schema v1、索引与触发器
- `realworld/README.md`：运行方式、路由表、演示 ID 与测试命令
- `src/part3/ch11-architecture.md`：本章书稿
