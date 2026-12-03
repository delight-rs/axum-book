# Ch 7 应用状态与配置管理

> **本章目标**：掌握状态注入与 12-factor 配置。读完这一章，你能设计一个由配置、连接池、存储抽象组成的 `AppState`，用 `State<T>` 与 `FromRef` 把子状态注入 handler，能在 `RwLock` 与 `ArcSwap` 之间做出有依据的选型，能用 `config` 搭出 `base → profile → 环境变量` 的分层配置，并让服务在监听端口之前完成配置校验与依赖初始化。
>
> 上一章结尾留了一句话：中间件侧的状态要放在 `Layer` 里随克隆共享，而 handler 侧的 `State<T>` 提取器、`Router::with_state` 注入、`RwLock` / `ArcSwap` 选型，是本章的主题。本章就来兑现它：先讲清 `AppState` 的组成与注入机制，再讨论状态内部可变性，然后把硬编码的值换成真正的分层配置，最后用 trait 解耦存储层，并把整条启动顺序串起来。

## 7.1 `State<T>` 注入：共享不可变状态

### 7.1.1 心智模型：`AppState` 是服务的配电箱

一个真实的后端服务，几乎每个 handler 都需要一些「全局」资源：配置、数据库连接池、缓存客户端、存储实现。它们有两个共同点：

1. **创建代价高**，不能每个请求新建一份；
2. **生命周期长**，要覆盖任意一个请求，直到进程退出。

把 `AppState` 想成机房的配电箱（概念类比）：启动时把配置、连接池、存储实现这些「线路」接进配电箱；请求进来后，handler 通过 `State<T>` 提取器领取自己需要的那一路「电」——有的 handler 只用配置，有的只用连接池，有的只用存储抽象。配电箱内部的接线在运行期不改变，请求之间共享同一份资源。

```mermaid
flowchart TB
  subgraph boot["启动期"]
    C[AppConfig] --> S[AppState]
    P[DbPool] --> S
    R[存储 trait 对象] --> S
    F[FeatureFlags] --> S
    W[ReloadableRuntime] --> S
  end
  S -->|with_state| RT[Router]
  RT -->|每个请求| H[handler]
  H -->|State 提取| SUB[State 子状态]
```

这个模型对应两条精确的规则：

- `Router` 带一个状态类型参数 `S`。`Router<AppState>` 表示「这个路由表还需要一份 `AppState` 才能运行」；调用 `.with_state(state)` 之后类型变成 `Router<()>`，才能交给 `axum::serve`。
- handler 通过 `State<T>` 从 `&AppState` 中提取 `T`。提取动作是克隆，因此 `T` 必须实现 `Clone`；克隆是否便宜，取决于 `T` 内部是否用 `Arc` 共享了真正的数据。

### 7.1.2 `AppState` 的组成

先看本章示例的状态定义：

```rust
{{#include ../../examples/ch07-state-config/src/state.rs:app_state}}
```

五个字段对应五类资源：

| 字段      | 类型                      | 说明                                                         |
| --------- | ------------------------- | ------------------------------------------------------------ |
| `config`  | `Arc<AppConfig>`          | 启动时加载的有效配置，运行期只读                             |
| `pool`    | `DbPool`                  | 连接池占位，内部是 `Arc<PoolInner>`，Ch 9 换成 sqlx `PgPool` |
| `tasks`   | `Arc<dyn TaskRepository>` | 存储抽象，运行期可替换实现（7.5）                            |
| `flags`   | `FeatureFlags`            | 读多写少的特性开关，内部是 `ArcSwap`（7.2）                  |
| `runtime` | `ReloadableRuntime`       | 可整体替换的运行期设置，内部是 `tokio::sync::RwLock`（7.2）  |

所有字段的克隆代价都很小：`Arc<AppConfig>` 只增加引用计数；`DbPool`、`FeatureFlags`、`ReloadableRuntime` 内部同样持有 `Arc`；`Arc<dyn TaskRepository>` 克隆的是 trait 对象的引用计数。因此 `AppState` 可以放心实现 `Clone`，每个请求克隆一份也不会复制配置内容或连接池。

`DbPool` 的占位实现如下。它保留了真实连接池的异步与可失败形状，Ch 9 只需要替换方法体。示例不建立真实连接，`user` 与 `password` 只用于演示配置分层与脱敏：

```rust
{{#include ../../examples/ch07-state-config/src/state.rs:db_pool}}
```

`AppState::new` 是异步的，返回 `Result`：真实项目在启动期连接数据库，失败就中止启动。本章示例不连接任何外部服务，但保留了这条错误路径，后续替换实现时不需要改调用方。

`with_state` 对状态类型有一组硬性约束，编译器会逐个检查：

| 约束      | 原因                                                                         |
| --------- | ---------------------------------------------------------------------------- |
| `Clone`   | `State<T>` 每次提取都要克隆一份 `T`                                          |
| `Send`    | 状态会跨 worker 线程移动                                                     |
| `Sync`    | 多个请求线程同时持有 `&AppState`                                             |
| `'static` | `Router` 被交给 `axum::serve` 后，其生命周期持续到进程结束，状态不能借用请求 |

这四条也是「状态里只放 `Arc`、连接池、配置，不放请求级数据」的根本原因：请求级数据既不需要跨请求共享，也通常不满足 `'static`。

### 7.1.3 `State<T>` 提取与 `FromRef` 子状态

handler 不一定要提取整个 `AppState`。本章示例的 `/api/v1/state` 一次提取了五种子状态：

```rust
{{#include ../../examples/ch07-state-config/src/lib.rs:show_state}}
```

五个 `State<T>` 参数的 `T` 各不相同：`Arc<AppConfig>`、`DbPool`、`Arc<dyn TaskRepository>`、`FeatureFlags`、`ReloadableRuntime`。axum 之所以知道如何从 `AppState` 得到它们，靠的是 `FromRef` trait：

```rust
{{#include ../../examples/ch07-state-config/src/state.rs:from_ref}}
```

`FromRef<AppState> for T` 只有一个方法 `from_ref(&AppState) -> T`。axum 为 `T: Clone` 提供了「自己提取自己」的默认实现，所以 `State<AppState>` 总是可用；要让 handler 能写 `State<DbPool>`，就必须显式告诉 axum「如何从 `AppState` 得到 `DbPool`」。上面的五个实现都是克隆对应的 `Arc` 或内部持有 `Arc` 的结构。

> **提示**：axum 也提供 `#[derive(FromRef)]`，可以为结构体的每个字段自动生成实现。手写实现的好处是机制透明，而且能避免「两个字段类型相同导致实现冲突」的问题——派生宏会为每个字段生成一个 `FromRef`，同类型字段无法区分。

`State<T>` 实现的是 `FromRequestParts`，只读取请求的「非 body 部分」，因此可以放在 `Json<T>`、`Bytes` 这类消费 body 的提取器之前，顺序不受限制。反过来，`State<T>` 不能提供可选语义：`Option<State<T>>` 不成立，Router 缺少状态是编译错误，不是运行期 400。

### 7.1.4 运行结果

启动 dev 服务：

```sh
cd examples/ch07-state-config
cargo run
```

```sh
$ curl http://127.0.0.1:3000/api/v1/state
{"code":0,"message":"ok","data":{"profile":"dev","bind":"127.0.0.1:3000","db_url":"postgres://127.0.0.1:5432/axum_book","db_max_connections":10,"repository":"in-memory","flags":{"beta_search":true,"new_task_ui":false},"greeting":"hello from dev"}}
```

这一个响应同时证明了五件事：`profile` 来自 `APP_ENV`；`bind` 来自配置文件；连接池参数来自 `database` 表；`repository` 来自 trait 对象的 `backend()`；`flags` 与 `greeting` 分别来自 `ArcSwap` 与 `RwLock` 的初始值。7.5 把存储实现换掉之后，同一个 handler 会返回 `"repository":"always-failing"`，而 handler 代码一行都不用改。

## 7.2 状态内部可变性：`RwLock` 与 `ArcSwap`

### 7.2.1 为什么不可变状态还需要修改

`AppState` 本身是只读的：请求处理器获取的是克隆，不能替换 `Router` 里的字段。但有些数据确实需要在运行期变化，例如运维接口修改的分页大小、灰度开关。处理方式有两类：

1. **放到进程外**：数据库、Redis、配置中心。跨实例一致，但有网络开销，适合权威数据。
2. **放到进程内，用内部可变性**：`RwLock`、`ArcSwap`、原子类型。读取快，但只对当前进程生效。

本节讨论第二类。两种最常用的形态是 `tokio::sync::RwLock` 与 `arc_swap::ArcSwap`，它们解决的是不同形状的问题。

### 7.2.2 `tokio::sync::RwLock`：读写都要等待

先看运行期设置的类型与容器：

```rust
{{#include ../../examples/ch07-state-config/src/mutable.rs:runtime_settings}}
```

```rust
{{#include ../../examples/ch07-state-config/src/mutable.rs:reloadable_runtime}}
```

`ReloadableRuntime` 内部是 `Arc<RwLock<RuntimeSettings>>`。`Arc` 让 `AppState` 的克隆共享同一把锁；`RwLock` 允许任意多个读者并发持有读 guard，或一个写者独占写 guard。

`snapshot` 的写法值得逐行看：

```rust
self.inner.read().await.clone()
```

这一行包含三个动作：`read().await` 获取读 guard；`clone()` 复制一份 `RuntimeSettings`；语句结束时 guard 被释放。guard 的持有范围只覆盖一次克隆，不覆盖后续的业务逻辑或网络调用。这是使用任何锁的基本原则：**临界区只保护数据访问，不保护慢操作**。

`replace` 获取写 guard 后整体赋值，guard 在函数结束时释放。写操作与读操作由 `RwLock` 互斥，读者要么看到替换前的完整值，要么看到替换后的完整值。

Tokio 的 `RwLock` 采用公平策略，并偏向写者：当一个写者在排队时，后来的读者不会插队，从而避免写者饥饿。代价是读请求可能需要在 `.await` 上等待。对本章这种「管理接口偶尔写、业务接口频繁读」的场景，这个代价可以接受。

handler 侧只需要 `State<ReloadableRuntime>`：

```rust
{{#include ../../examples/ch07-state-config/src/lib.rs:runtime_handlers}}
```

`reload_runtime` 先做参数校验，校验通过后才调用 `replace().await`。这样非法的请求不会获取写锁，也不会把并发读请求一起阻塞。

```sh
$ curl -X PUT http://127.0.0.1:3000/api/v1/admin/runtime \
    -H 'content-type: application/json' \
    -d '{"greeting":"hello after reload","page_size":50}'
{"code":0,"message":"ok","data":{"greeting":"hello after reload","page_size":50}}

$ curl http://127.0.0.1:3000/api/v1/runtime
{"code":0,"message":"ok","data":{"greeting":"hello after reload","page_size":50}}
```

### 7.2.3 为什么不能随便用 `std::sync::RwLock`

`std::sync::RwLock` 的 guard 不是 `Send`。如果它在 `.await` 期间仍然存活，整个 `Future` 就不是 `Send`，而 axum 的 handler 要求返回的 `Future` 是 `Send`，于是编译失败。下面这段代码是反例，仅用于说明错误形状，不参与编译：

```rust,ignore
// 反例：读 guard 跨过 .await，Future 不是 Send，无法作为 axum handler
async fn bad_lock_usage(lock: &std::sync::RwLock<String>) -> String {
    let guard = lock.read().unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    guard.clone()
}
```

编译器给出的错误大意是 `future cannot be sent between threads safely`，并指出 guard 类型没有实现 `Send`。两种修正方式：

- 用 `tokio::sync::RwLock`，它的 guard 允许跨 `.await` 存活；
- 用 `std::sync::RwLock`，但把 guard 的作用域压缩到不含 `.await` 的同步代码块内。

本章的 `InMemoryTaskRepository` 选择第二种：它在 `async fn` 内部使用 `std::sync::Mutex`，临界区内只有几行内存操作，没有任何 `.await`，因此 guard 不会跨 await 点，`Future` 仍然是 `Send`。这条规则同样适用于 `std::sync::Mutex`：**同步锁不是不能用，而是不能跨 `.await` 持有**。

### 7.2.4 `ArcSwap`：读路径无锁

`ArcSwap` 面向读多写少、写操作可以整体替换的场景。本章用它保存特性开关：

```rust
{{#include ../../examples/ch07-state-config/src/mutable.rs:feature_flags}}
```

`ArcSwap<BTreeMap<String, bool>>` 内部保存一个 `Arc` 指针。读路径的 `load_full()` 返回当前 `Arc` 的克隆：一次原子操作，不获取锁，不需要 `.await`。读者持有的快照是不可变的，即使写者随后替换了指针，旧快照仍然有效，直到最后一个引用被释放。

写路径在 `write_lock` 保护下分三步：

1. 通过 `snapshot()` 读取当前 `Arc`，克隆其中的 `BTreeMap`；
2. 修改克隆出的 map；
3. 用 `store` 原子替换指针。

这是典型的 copy-on-write（写时复制）。写操作的成本与 map 的大小成正比，因此 `ArcSwap` 适合「数据量小、读远多于写」的场景，不适合频繁修改的大集合。

注意 `write_lock` 字段。`ArcSwap` 只保证单次 `load` 或 `store` 是原子的，不保证「读取—修改—写回」这个复合操作是原子的。两个并发的 `set` 可能都读到同一份旧快照，各自插入一个键，后写回的覆盖先写回的，导致一个更新丢失。示例用 `std::sync::Mutex<()>` 把写路径串行化：

```rust
let _guard = self.inner.write_lock.lock().expect("...");
```

临界区内没有 `.await`，所以这里用同步锁是合适的。`concurrent_writers_do_not_lose_updates` 测试并发启动 8 个写任务，断言最终 map 中 8 个键全部存在，验证了这条串行化规则。

handler 侧：

```rust
{{#include ../../examples/ch07-state-config/src/lib.rs:flag_handlers}}
```

```sh
$ curl http://127.0.0.1:3000/api/v1/flags
{"code":0,"message":"ok","data":{"beta_search":true,"new_task_ui":false}}

$ curl -X PUT http://127.0.0.1:3000/api/v1/admin/flags/beta_search \
    -H 'content-type: application/json' -d '{"enabled":false}'
{"code":0,"message":"ok","data":{"name":"beta_search","enabled":false,"flags":{"beta_search":false,"new_task_ui":false}}}

$ curl http://127.0.0.1:3000/api/v1/flags
{"code":0,"message":"ok","data":{"beta_search":false,"new_task_ui":false}}
```

### 7.2.5 选型对比

| 维度       | `tokio::sync::RwLock`                  | `ArcSwap`                                |
| ---------- | -------------------------------------- | ---------------------------------------- |
| 读路径     | `read().await`，可能需要排队           | `load()` / `load_full()`，原子读，无等待 |
| 写路径     | 原地修改，适合较大的结构               | 复制快照后替换指针，成本与数据量成正比   |
| 并发写     | 锁本身互斥                             | 需要额外串行化（示例用 `Mutex<()>`）     |
| 读者一致性 | 读 guard 期间写者等待                  | 读者持有旧快照，天然一致                 |
| 适用场景   | 读写都有、结构较大、写操作需要原地更新 | 读多写少、结构较小、每次写都能整体替换   |

再加两条经验：

- **简单计数用原子类型**。`Arc<AtomicU64>` 的 `fetch_add` / `load` 比任何锁都轻，第 6 章的请求计数器就是这么做的。
- **跨进程一致的数据不要放进程内**。多副本部署时，每个进程各有一份 `ArcSwap`，改一个实例不影响其他实例。权威数据应放数据库或 Redis，进程内只做缓存，并明确缓存失效策略。

## 7.3 分层配置：`config` + 环境变量覆盖

### 7.3.1 心智模型：配置是一摞透明胶片

把配置想成一摞透明胶片（概念类比）：最底下是 `base.toml`，写着所有环境共享的默认值；中间是 `dev.toml` / `test.toml` / `prod.toml`，只写当前环境的差异；最上面是 `APP_` 前缀的环境变量，由部署系统在启动容器时注入。三层叠在一起，上层覆盖下层的同名键，最终得到一份有效配置。

```mermaid
flowchart BT
  B[base.toml 全环境默认] --> P[profile.toml 环境差异]
  P --> E[APP_ 环境变量 部署覆盖]
  E --> V[validate 启动期校验]
  V --> C[AppConfig 有效配置]
```

这套做法来自 12-factor app 的第三条：**配置存放在环境中，而不是代码里**。它带来两个直接收益：

1. **同一份构建产物可以部署到所有环境**。镜像里不含环境差异，dev / test / prod 的差别全部由配置文件和启动时的环境变量决定。
2. **敏感信息不进入版本库**。数据库口令、JWT 密钥通过 `APP_DATABASE__PASSWORD` 这类环境变量注入，仓库里只保留开发用的占位值。

### 7.3.2 选型：为什么全书统一用 `config`

Rust 生态里两个常见的配置库是 `config` 与 `figment`。本章的选型是 **`config` 0.15**，并把它固化为全书约定，后续章节不再重复讨论。

| 维度     | `config`                                                      | `figment`                                     |
| -------- | ------------------------------------------------------------- | --------------------------------------------- |
| 分层方式 | `Config::builder().add_source(...)`，后加入的源覆盖先加入的源 | `Figment::merge(provider)`，配合 profile 选择 |
| 环境变量 | `Environment::with_prefix(...).separator("__")`               | `Env::prefixed(...).split("__")`              |
| 测试注入 | `Environment::source(Some(map))` 直接替换环境变量字典         | 需要 `Jail` 或自定义 provider                 |
| 多环境   | 显式加载 `config/{profile}.toml`                              | 内置 `Profile`，按 TOML 中的 profile 段合并   |
| 生态     | 使用广泛，TOML / JSON / YAML 等格式可选                       | Rocket 生态的标准选择                         |

选择 `config` 的主要理由是**优先级显式、测试友好**：`add_source` 的调用顺序就是覆盖顺序，读代码即可知道谁覆盖谁；`Environment::source(Some(map))` 允许测试注入环境变量字典，不需要修改进程级环境变量。`figment` 的 profile 机制更「自动化」，但也更隐晦，理解成本更高。

### 7.3.3 配置结构体与 `Secret`

配置在 Rust 里落成一组实现了 `Deserialize` 的结构体：

```rust
{{#include ../../examples/ch07-state-config/src/config.rs:config_structs}}
```

几个设计决定值得说明：

- **`profile` 字段被 `#[serde(skip)]`**。它由 `APP_ENV` 决定，不允许配置文件篡改。加载完成后由 `AppConfig::load` 显式写入。
- **大多数字段没有 `#[serde(default)]`**。缺少必填键时 `try_deserialize` 直接报错，进程在启动期退出，而不是带着空字符串或 0 运行。只有 `password` 与 `flags` 允许缺省：前者由环境变量在部署时提供，后者可以是空表。
- **`flags` 用 `BTreeMap`**。序列化时键按字典序输出，测试与 curl 输出可重复，便于书稿与 CI 比对。
- **`database.url` 不含口令**。口令单独放在 `password` 字段，避免通过 URL 进入日志或错误信息。

`password` 的类型是 `Secret<String>`：

```rust
{{#include ../../examples/ch07-state-config/src/config.rs:secret}}
```

`Secret<T>` 做了三件事：

1. `Deserialize` 仍然读取原值，配置加载不受影响；
2. `Debug` 输出固定的 `Secret(***)`，把整个 `AppConfig` 写进日志也不会泄漏口令；
3. `Serialize` 输出 `"***"`，即使把配置直接作为 API 响应返回，敏感字段也已脱敏。

原值只能通过 `expose()` 读取。这是一个显式的「我知道我在做什么」标记：正常业务代码不应该调用它，只有建立连接、生成签名这类真正需要凭据的地方才调用。`Secret` 没有实现 `Display`，避免误用 `{}` 把原值格式化进日志。`is_empty()` 只在启动期校验中使用，用来判断 prod 是否提供了口令。

`base.toml` 保存所有环境的共同默认值：

```toml
{{#include ../../examples/ch07-state-config/config/base.toml}}
```

环境变量的映射规则是：

- 前缀 `APP` 加 `_`，即 `APP_`；
- 嵌套键用 `__` 分隔，例如 `APP_SERVER__PORT` 对应 `server.port`；
- 键名在读取时统一转成小写，因此 `APP_SERVER__PORT` 与 `app_server__port` 等价；
- `try_parsing(true)` 会把 `"8080"`、`"true"` 解析成整数与布尔值，否则它们会以字符串形式参与反序列化，导致类型错误。

### 7.3.4 加载流程

```rust
{{#include ../../examples/ch07-state-config/src/config.rs:load}}
```

逐段解释：

1. **`File::new("config/base.toml", FileFormat::Toml)`** 加载必选的默认值文件。路径相对于进程的工作目录，`cargo run` 与 `cargo test` 都以 crate 根目录为工作目录，所以示例可以直接写相对路径。容器部署时工作目录可能不同，届时改用绝对路径或把默认值嵌入二进制（Ch 20）。
2. **`config/{profile}.toml` 设为 `required(false)`**。profile 文件可以只覆盖少量键，也可以完全不存在；缺失时仅使用 `base.toml` 与环境变量。这个设计让「新增一个环境」不需要先创建文件。
3. **`Environment` 最后加入**，因此优先级最高。`source(Some(env_vars))` 使用调用方传入的字典，`main` 传 `std::env::vars().collect()`，测试传构造好的 `HashMap`。这样测试不需要 `set_var`，也不会因为测试并行而互相干扰。
4. **`try_deserialize`** 把合并后的键值树反序列化成 `AppConfig`。缺字段、类型不匹配都会在这里报错。
5. **`validate`** 检查跨字段的业务约束：`page_size` 必须在 1 到 100 之间，连接数不能为 0，prod 必须有口令。校验失败返回 `ConfigError::Message`，错误信息直接告诉运维该设置哪个环境变量。
6. **`config.profile = profile`** 补上被 `serde(skip)` 跳过的字段。

`validate` 中 prod 口令校验的报错是：

```text
database.password is required in prod; set APP_DATABASE__PASSWORD
```

这比 serde 的 `missing field password` 更有操作性：看到错误的人立刻知道下一步该做什么。启动期校验的价值就在这里——**在绑定端口之前返回错误**。

### 7.3.5 环境变量覆盖演示

用环境变量改端口和口令，其余配置仍来自 `base.toml` 与 `dev.toml`：

```sh
$ APP_SERVER__PORT=18080 APP_DATABASE__PASSWORD=local-secret cargo run
INFO ch07_state_config: configuration loaded profile=dev bind=127.0.0.1:18080 db=postgres://127.0.0.1:5432/axum_book max_connections=10
```

```sh
$ curl http://127.0.0.1:18080/api/v1/state
{"code":0,"message":"ok","data":{"profile":"dev","bind":"127.0.0.1:18080","db_url":"postgres://127.0.0.1:5432/axum_book","db_max_connections":10,"repository":"in-memory","flags":{"beta_search":true,"new_task_ui":false},"greeting":"hello from dev"}}
```

`bind` 变成了 `127.0.0.1:18080`，`profile` 仍是 `dev`，`greeting` 仍是 dev 文件中的值。这说明覆盖是逐键进行的，环境变量只改它指定的键，不会把整份 profile 配置替换掉。

管理接口返回的配置已经过脱敏（下面的输出来自默认端口 3000 的进程；改用 18080 时只有 `server.port` 不同）：

```sh
$ curl http://127.0.0.1:3000/api/v1/admin/config
{"code":0,"message":"ok","data":{"config":{"database":{"max_connections":10,"password":"***","url":"postgres://127.0.0.1:5432/axum_book","user":"axum"},"features":{"enable_admin":true},"flags":{"beta_search":true,"new_task_ui":false},"log":{"filter":"ch07_state_config=debug,tower_http=info"},"runtime":{"greeting":"hello from dev","page_size":20},"server":{"host":"127.0.0.1","port":3000,"request_timeout_ms":5000}},"profile":"dev"}}
```

注意 `password` 是 `"***"`，而不是 dev 文件里的 `dev-only-password`。另外，这里的 `flags` 是启动时的初始值；运行期通过 `PUT /admin/flags/...` 修改的是 `FeatureFlags` 持有的快照，不会回写 `AppConfig`。这正是 7.2 与 7.4.2 强调的边界：配置只读，运行期状态单独管理。`admin_config` 的代码只有一行序列化，脱敏是 `Secret` 类型自带的保证：

```rust
{{#include ../../examples/ch07-state-config/src/lib.rs:admin_config}}
```

## 7.4 多环境：dev / test / prod

### 7.4.1 profile 文件只写差异

`dev.toml` 与 `prod.toml` 都只写与 `base.toml` 不同的键：

```toml
{{#include ../../examples/ch07-state-config/config/dev.toml}}
```

```toml
{{#include ../../examples/ch07-state-config/config/prod.toml}}
```

三套环境的差异可以压缩成一张表：

| 配置项                     | dev                                       | test                 | prod                                     |
| -------------------------- | ----------------------------------------- | -------------------- | ---------------------------------------- |
| `server.port`              | 3000                                      | 3000                 | 8080                                     |
| `log.filter`               | `ch07_state_config=debug,tower_http=info` | `off`                | `ch07_state_config=info,tower_http=info` |
| `features.enable_admin`    | `true`                                    | `true`               | `false`                                  |
| `database.max_connections` | 10                                        | 2                    | 20                                       |
| `database.password`        | `dev-only-password`                       | `test-only-password` | 必须由环境变量提供                       |
| `runtime.greeting`         | `hello from dev`                          | `hello from test`    | `hello from prod`                        |
| `flags.beta_search`        | `true`                                    | 继承 base（`false`） | 继承 base（`false`）                     |

选择哪个 profile 由 `APP_ENV` 决定，默认 `dev`。`Profile` 只接受 `dev`、`test`、`prod` 三个值，其他值在启动期报错：

```rust
{{#include ../../examples/ch07-state-config/src/config.rs:profile}}
```

### 7.4.2 结构性差异：按配置装配路由

有些配置影响的是**运行时行为**，例如分页大小、特性开关；有些配置影响的是**服务的结构**，例如某组路由是否存在。后者只能在启动时读取一次：

```rust
{{#include ../../examples/ch07-state-config/src/lib.rs:app}}
```

`enable_admin` 的读取发生在 `app(state)` 组装路由表时。`prod` 的 `enable_admin = false`，因此 `admin_routes()` 根本不会被 `merge`。`TraceLayer` 沿用 Ch 6 的配置，为每个请求记录状态码与耗时。

管理路由的注册集中在：

```rust
{{#include ../../examples/ch07-state-config/src/lib.rs:admin_routes}}
```

访问不存在的管理路由，得到的是 Router 的 fallback 404，而不是 403。这是有意的：**不暴露管理接口的存在**。如果返回 403，攻击者至少知道这个路径上有东西；返回 404，攻击面信息更少。

对应的测试 `admin_routes_are_absent_in_prod` 断言 prod 下 `GET /api/v1/admin/config` 返回 404，同时 `GET /api/v1/state` 正常返回 prod 的配置。

这里有一条重要的边界：

- **启动期配置**：端口、日志过滤器、路由结构、连接池大小。修改后必须重启进程。
- **运行期状态**：`RuntimeSettings`、`FeatureFlags`。可以借助 `PUT` 接口即时修改，只影响当前进程。

不要指望修改 `prod.toml` 后进程自动生效；本章没有实现配置热加载。需要热加载时，应当像 7.2 那样设计显式的重载接口，并明确「只影响本实例」的语义。

### 7.4.3 prod 启动与校验

先验证缺少口令时的行为：

```sh
$ APP_ENV=prod cargo run
Error: database.password is required in prod; set APP_DATABASE__PASSWORD
```

进程在绑定端口之前退出，退出码非零。`main` 返回 `Err`，Rust 的标准运行时把错误打印到 stderr。

再提供口令，并把端口改成 18080（避开本机已占用的 8080）：

```sh
$ APP_ENV=prod APP_DATABASE__PASSWORD=prod-secret APP_SERVER__PORT=18080 cargo run
INFO ch07_state_config: configuration loaded profile=prod bind=127.0.0.1:18080 db=postgres://127.0.0.1:5432/axum_book max_connections=20
INFO ch07_state_config: listening on http://127.0.0.1:18080
```

```sh
$ curl http://127.0.0.1:18080/api/v1/state
{"code":0,"message":"ok","data":{"profile":"prod","bind":"127.0.0.1:18080","db_url":"postgres://127.0.0.1:5432/axum_book","db_max_connections":20,"repository":"in-memory","flags":{"beta_search":false,"new_task_ui":false},"greeting":"hello from prod"}}

$ curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:18080/api/v1/admin/config
404
```

`profile` 是 `prod`，连接池上限是 20，`beta_search` 回到 `false`，管理路由返回 404。同一份二进制、同一份代码，只换了启动时的环境变量（`APP_ENV` 决定加载哪个 profile 文件）。

## 7.5 可替换抽象：用 trait 解耦存储层

### 7.5.1 为什么 handler 不应该依赖具体存储

如果 handler 直接依赖 `PgPool`，会产生三个问题：

1. **测试必须连数据库**。单元测试为了验证「参数校验」也要起一个 PostgreSQL。
2. **换存储要改 handler**。从 PostgreSQL 换成 SQLite、从数据库换成远程服务，所有 handler 都要改。
3. **业务逻辑与 SQL 细节混在一起**。Ch 11 的领域层需要的是「任务仓库」这个行为，而不是某条 SQL。

trait 在这里起的是「插座标准」的作用（概念类比）：handler 只认插头形状（方法签名），不关心墙里是市电还是发电机（具体实现）。把 `Arc<dyn TaskRepository>` 放进 `AppState`，启动时插上内存实现，生产环境插上 PostgreSQL 实现，测试时插上失败实现。这是 Ch 11 依赖倒置与 DDD 分层的雏形。

### 7.5.2 `TaskRepository` 抽象

```rust
{{#include ../../examples/ch07-state-config/src/storage.rs:task_types}}
```

```rust
{{#include ../../examples/ch07-state-config/src/storage.rs:repository_trait}}
```

几点说明：

- **`Send + Sync` 是 supertrait**。`Arc<dyn TaskRepository>` 会被多个 worker 线程共享，trait 对象必须满足这两个约束。
- **方法接收 `&self`**。仓库实例是共享的，不能要求 `&mut self`；需要修改内部数据时，由具体实现自己选择锁或原子类型。
- **`backend()` 是同步方法**，只返回一个静态字符串，用于日志与 `/state` 展示，便于确认当前挂载的是哪个实现。
- **`StorageError` 与 `AppError` 分离**。存储层只描述「任务不存在」或「存储不可用」，不知道 HTTP 状态码。翻译发生在 `impl From<StorageError> for AppError`：

```rust
{{#include ../../examples/ch07-state-config/src/error.rs:from_storage_error}}
```

这是分层的基本纪律：**内层不知道外层的表示形式**。存储层不 import axum，领域层不 import sqlx，HTTP 相关的映射集中在 API 层。

`#[async_trait]` 需要单独解释。Rust 原生支持在 trait 里写 `async fn`（async fn in trait，AFIT），但原生 AFIT 的 dyn 兼容性受对象安全限制；在需要 `Arc<dyn TaskRepository>` 的场景，最通用的做法仍是 `#[async_trait]`：它把每个 `async fn` 改写成返回装箱 `Future` 的普通方法，使 trait 具备对象安全性（dyn-compatible）。代价是每次调用多一次堆分配，相对于一次数据库 IO 可以忽略。如果某个 trait 只用于泛型静态派发，不需要 `dyn`，直接用原生 `async fn` 即可，不必引入这个宏。

### 7.5.3 内存实现

```rust
{{#include ../../examples/ch07-state-config/src/storage.rs:in_memory_repository}}
```

`InMemoryTaskRepository` 用 `Arc<Mutex<Store>>` 保存任务列表。这里用的是 `std::sync::Mutex`，理由在 7.2.3 已经说明：三个方法的临界区都只有内存读写，没有任何 `.await`，guard 不会跨 await 点，因此生成的 `Future` 仍然是 `Send`。

`lock()` 把 poisoned 错误转换成 `StorageError::Unavailable`，而不是 `panic`。锁中毒说明某个持锁线程 panic 了，对调用方来说这就是「存储不可用」，应当走 5xxxx 错误路径，而不是让 handler panic。

handler 只依赖 trait：

```rust
{{#include ../../examples/ch07-state-config/src/lib.rs:task_handlers}}
```

三个 handler 都通过 `State<Arc<dyn TaskRepository>>` 访问存储；除此之外只有 `Path` 与 `Json` 这类通用提取器，没有任何 PostgreSQL、SQL 或内存 map 的痕迹。`AppState` 的 `FromRef` 实现负责把 trait 对象取出来。

```sh
$ curl -X POST http://127.0.0.1:3000/api/v1/tasks \
    -H 'content-type: application/json' -d '{"title":"write ch07"}'
{"code":0,"message":"ok","data":{"id":1,"title":"write ch07","done":false}}

$ curl http://127.0.0.1:3000/api/v1/tasks
{"code":0,"message":"ok","data":[{"id":1,"title":"write ch07","done":false}]}

$ curl -X PATCH http://127.0.0.1:3000/api/v1/tasks/1 \
    -H 'content-type: application/json' -d '{"done":true}'
{"code":0,"message":"ok","data":{"id":1,"title":"write ch07","done":true}}
```

不存在的 id 会经过 `StorageError::NotFound` 变成 404：

```sh
$ curl -i -X PATCH http://127.0.0.1:3000/api/v1/tasks/99 \
    -H 'content-type: application/json' -d '{"done":true}'
HTTP/1.1 404 Not Found
content-type: application/json

{"code":20001,"message":"resource not found: task 99","data":null}
```

### 7.5.4 替换实现

可替换性要用测试证明。示例提供了一个始终失败的实现：

```rust
{{#include ../../examples/ch07-state-config/src/storage.rs:failing_repository}}
```

测试 `repository_replacement_changes_behavior` 用 `AppState::with_repository` 把它换进去，然后对同一份路由表发请求。测试中的构造方式（省略断言）：

```rust,ignore
// 测试中的构造方式（省略导入与断言）
let state = AppState::new(config).await.expect("app state");
let state = state.with_repository(Arc::new(AlwaysFailingTaskRepository));
let app = app(state);
```

断言结果是：

```text
GET /api/v1/tasks         -> 502 Bad Gateway，{"code":50001,"message":"upstream service unavailable","data":null}
GET /api/v1/state         -> 200，data.repository == "always-failing"
```

handler 代码没有变，错误映射没有变，变的只有 `AppState` 里的一个 `Arc`。这就是「依赖抽象而不是依赖实现」的可验证含义。

生产环境替换成 PostgreSQL 实现时，只需要新写一个 `impl TaskRepository for PgTaskRepository`，在启动时构造并传给 `with_repository` 或直接初始化 `AppState`。Ch 9 会给出真实实现，Ch 11 会在此基础上拆出领域层与用例层。

## 7.6 优雅启动流程：配置 → 连接池 → 中间件 → 监听

### 7.6.1 顺序与失败处理

启动流程的每一步都可能失败，顺序的原则是：**先做便宜且基础的检查，再做昂贵且依赖外部服务的初始化，最后才接收流量**。

```mermaid
flowchart TD
  A[读取 APP_ENV] --> B[加载 base 与 profile 配置]
  B -->|失败| X[打印错误并以非零码退出]
  B --> C[初始化 tracing]
  C --> D[创建连接池]
  D -->|失败| X
  D --> E[构建 AppState]
  E --> F[构建 Router 与中间件]
  F --> G[绑定监听端口]
  G -->|失败| X
  G --> H[axum::serve 处理请求]
```

各步骤的理由：

1. **配置最先加载**。日志过滤器本身来自配置，必须先有配置才能初始化日志。配置错误直接写 stderr，不依赖日志系统。
2. **日志第二**。后续步骤的失败信息都通过 `tracing` 输出，所以要在连接池之前完成初始化。`RUST_LOG` 有效时覆盖配置中的过滤器，符合「环境变量优先级更高」的约定。
3. **连接池第三**。数据库不可用应当在启动期暴露，而不是等第一个请求到达才报错。Kubernetes 等编排系统会把启动失败当作「实例未就绪」，重启或回滚；如果延迟到首个请求，故障会以 5xx 响应的形式出现在业务请求中，定位成本高得多。
4. **`AppState` 与 Router 第四**。状态先于路由，因为路由的组装需要读取 `enable_admin` 等配置；中间件最后挂载，确保覆盖所有已注册路由。
5. **绑定端口第五**。端口被占用、权限不足都会在这里失败。
6. **`axum::serve` 最后**。到这里才真正接收请求。优雅停机（graceful shutdown）是 Ch 8 的主题，本章只做「启动顺序」。

### 7.6.2 `main` 的完整代码

```rust
{{#include ../../examples/ch07-state-config/src/main.rs}}
```

逐段说明：

- **`Profile::from_env()?`**：读取 `APP_ENV`，缺失时默认 `dev`，非法值返回错误。这一步发生在日志初始化之前，错误直接由 `main` 的 `Err` 打印。
- **`AppConfig::load(profile, std::env::vars().collect())`**：把真实环境变量字典传给加载器。测试则传入构造好的 `HashMap`，两条路径共用同一份加载逻辑。
- **`EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(&config.log.filter))`**：`RUST_LOG` 优先；没有设置时使用配置中的过滤器。`EnvFilter::new` 对非法指令采用 lossy 解析，不会让进程因为一条日志配置而崩溃。
- **`try_init()?`**：初始化全局 subscriber。失败通常意味着已经初始化过，返回错误而不是 panic。
- **`tracing::debug!(config = ?config, ...)`**：在连接池之前记录有效配置。即使后续连接池失败，日志里也能看到本次启动使用的配置；`Secret` 的 `Debug` 保证口令显示为 `***`。
- **`AppState::new(config).await?`**：创建连接池与状态。示例中的 `DbPool::connect` 不访问网络，但保留 `async` 与 `Result`，Ch 9 替换方法体后调用方无需修改。
- **`let bind_addr = state.config.bind_addr();`**：在把 `state` 移动进 `app(state)` 之前取出监听地址。
- **启动摘要日志**：`profile`、`bind`、`db`、`max_connections` 四个字段足以确认「这个实例用的是哪套配置」。
- **`app(state)`**：组装路由与全局中间件。
- **`TcpListener::bind` + `axum::serve`**：绑定失败返回 `io::Error`，由 `?` 装箱后退出。
- **返回类型 `Box<dyn Error + Send + Sync>`**：启动期的错误类型不止一种（`ConfigError`、`StorageError`、`io::Error`，以及 `try_init` 返回的装箱错误），统一装箱。加上 `Send + Sync` 是为了让错误值在需要时能跨线程传递，例如未来把启动逻辑放进 `tokio::spawn`。

### 7.6.3 启动日志与健康检查

dev 环境启动后的日志：

```text
DEBUG ch07_state_config: effective configuration config=AppConfig { profile: Dev, server: ServerConfig { host: "127.0.0.1", port: 3000, request_timeout_ms: 5000 }, database: DatabaseConfig { url: "postgres://127.0.0.1:5432/axum_book", user: "axum", password: Secret(***), max_connections: 10 }, log: LogConfig { filter: "ch07_state_config=debug,tower_http=info" }, features: FeatureConfig { enable_admin: true }, runtime: RuntimeConfig { greeting: "hello from dev", page_size: 20 }, flags: {"beta_search": true, "new_task_ui": false} }
INFO ch07_state_config: configuration loaded profile=dev bind=127.0.0.1:3000 db=postgres://127.0.0.1:5432/axum_book max_connections=10
INFO ch07_state_config: listening on http://127.0.0.1:3000
```

第一行里的 `password: Secret(***)` 是 `Secret` 的 `Debug` 实现；`DEBUG` 级别只在 dev 的过滤器下可见，prod 的 `info` 过滤器会把它隐藏。

健康检查不依赖任何外部资源，只证明进程正在处理请求：

```sh
$ curl http://127.0.0.1:3000/healthz
{"code":0,"message":"ok","data":{"status":"ok"}}
```

真正用于编排系统的 readiness 检查应当验证连接池可用性，liveness 检查只验证进程存活。两者的区别与实现是 Ch 17 / Ch 20 的话题。

## 7.7 常见坑

1. **Router 的状态类型不匹配**。`Router<AppState>` 直接交给 `axum::serve` 会编译失败，必须调用 `.with_state(state)` 得到 `Router<()>`；handler 写了 `State<AppState>`，但 Router 注入的是别的类型，也会在编译期报错。先看 `with_state` 的位置，再看状态类型是否一致。
2. **`State<T>` 克隆了整个大对象**。`T` 的每次提取都是一次克隆；把大配置结构体直接放进 `AppState` 而不包 `Arc`，每个请求都会复制一遍字符串。状态字段优先用 `Arc`、连接池或内部持有 `Arc` 的类型。
3. **`std::sync` 的 guard 跨 `.await`**。`std::sync::Mutex` / `RwLock` 的 guard 不是 `Send`，跨 await 持有会让 handler 的 `Future` 不满足 `Send`，编译报 `future cannot be sent between threads safely`。改用 `tokio::sync` 的锁，或把临界区压缩到不含 `.await` 的同步代码块。
4. **`ArcSwap` 的读—改—写不是原子操作**。两个并发 `set` 可能互相覆盖。`ArcSwap` 只保证单次 `load` / `store` 原子；复合写操作要用 `Mutex` 串行化，或者改用真正的锁。
5. **环境变量映射写错**。`APP_SERVER_PORT` 不会映射到 `server.port`，嵌套键必须用双下划线 `APP_SERVER__PORT`；数字与布尔值需要 `try_parsing(true)`，否则 `"8080"` 会以字符串参与反序列化。
6. **敏感信息进入日志或响应**。不要把口令拼进 `database.url`，不要给 `Secret` 加 `Display`，不要用 `#[derive(Debug, Serialize)]` 直接暴露原始字符串。示例的 `Secret` 在 `Debug` 与 `Serialize` 两处都做了脱敏。
7. **配置文件路径依赖工作目录**。`config/base.toml` 是相对路径，从其他目录启动会找不到文件。容器部署时用绝对路径，或把默认值嵌入二进制；测试要在 crate 根目录运行。
8. **以为改配置文件会热加载**。`AppConfig` 在启动时读取一次，运行期只读。修改文件后必须重启；需要热加载时，设计显式的重载接口，并明确只影响当前实例。
9. **用 `#[serde(default)]` 掩盖拼写错误**。给所有字段加默认值后，`server.prot` 这种拼写错误不会报错，只会静默使用默认端口。只在确实可选的字段上使用默认值，其余字段让启动期反序列化失败。

## 7.8 小结

> **状态注入**：`AppState` 组合配置、连接池、存储抽象与内部可变状态；`Router<S>` 通过 `.with_state(state)` 得到 `Router<()>`；handler 用 `State<T>` 提取，`FromRef<AppState> for T` 决定能提取哪些子状态。状态必须满足 `Clone + Send + Sync + 'static`，字段用 `Arc` 共享以降低克隆成本。

> **内部可变性**：`tokio::sync::RwLock` 适合读写都可能等待、结构较大的场景，guard 可以跨 `.await`；`ArcSwap` 适合读多写少的小快照，读路径无锁，写路径复制后原子替换，复合写操作需要额外串行化。`std::sync` 的锁可以用，但 guard 不能跨 `.await`。

> **配置与启动**：`base.toml → profile.toml → APP_ 环境变量` 逐层覆盖，`config` 库负责合并，`Secret` 负责脱敏，`validate` 在绑定端口之前返回错误。存储层用 trait 解耦，`AppState` 持有 `Arc<dyn Trait>`，测试与生产可以替换实现。启动顺序固定为：配置 → 日志 → 连接池 → 状态 → 路由 → 绑定 → 服务。

下一章进入异步运行时与并发模型：本章出现的 `tokio::sync::RwLock`、`ArcSwap`、`std::sync::Mutex` 会放到 worker 线程、任务调度与背压的背景下重新审视；7.6 中暂缺的优雅停机也会在 Ch 8 补上。

## 7.9 习题

1. 基础题：新增 `GET /api/v1/config/summary`，只提取 `State<Arc<AppConfig>>`，返回 `profile`、`bind`、`request_timeout_ms` 三个字段。补一个 `oneshot` 测试，断言 dev 与 prod 的 `bind` 不同。
2. 基础题：用 `APP_SERVER__PORT=18080 APP_FEATURES__ENABLE_ADMIN=false cargo run` 启动 dev，验证 `/api/v1/state` 的 `bind` 变成 18080、`/api/v1/admin/config` 返回 404。解释为什么 `APP_FEATURES__ENABLE_ADMIN` 能覆盖 `dev.toml` 中的 `true`。
3. 进阶题：把 `ReloadableRuntime` 从 `tokio::sync::RwLock` 改成 `ArcSwap<RuntimeSettings>`，保持 `show_runtime` 与 `reload_runtime` 的行为不变。比较两种实现的读路径与写路径成本，并在书稿外记录你的结论。
4. 进阶题：实现 `LoggingTaskRepository<R: TaskRepository>` 装饰器，在 `list`、`create`、`set_done` 前后各记一行 `tracing` 日志，然后委托给内部的 `R`。用 `InMemoryTaskRepository` 作为内层实现，补测试证明行为不变。
5. 进阶题：给 `Secret<T>` 增加一个 `Debug` 测试：构造 `Secret::from("top-secret".to_owned())`，断言 `format!("{:?}", secret)` 不含原值。再解释为什么不应该为 `Secret` 实现 `Display`。
6. 思考题：`ArcSwap` 的 `set` 如果去掉 `write_lock`，在 8 个并发写任务下可能出现什么结果？用 `concurrent_writers_do_not_lose_updates` 的写法构造一个会失败的测试，说明「原子指针替换」与「原子复合操作」的区别。
7. 思考题：启动时连接池失败与首个请求时连接池失败，对编排系统、监控告警、用户体验分别有什么影响？如果数据库在运行期短暂不可用，readiness 检查应该返回什么？

## 本章对应代码路径

- `examples/ch07-state-config/src/config.rs`：7.3 / 7.4 的 `Profile`、`Secret`、`AppConfig` 与加载、校验流程（7 个测试）
- `examples/ch07-state-config/config/base.toml`：全环境共享的默认配置
- `examples/ch07-state-config/config/dev.toml`：开发环境差异
- `examples/ch07-state-config/config/test.toml`：测试环境差异
- `examples/ch07-state-config/config/prod.toml`：生产环境差异
- `examples/ch07-state-config/src/state.rs`：7.1 的 `DbPool`、`AppState`、`FromRef` 子状态（4 个测试）
- `examples/ch07-state-config/src/mutable.rs`：7.2 的 `ReloadableRuntime`、`FeatureFlags`（5 个测试）
- `examples/ch07-state-config/src/storage.rs`：7.5 的 `TaskRepository`、内存实现与失败实现（4 个测试）
- `examples/ch07-state-config/src/error.rs`：本章裁剪版 `AppError` 与存储错误映射（2 个测试）
- `examples/ch07-state-config/src/lib.rs`：`app()` 组装、状态/配置/存储 handler 与 13 个整体测试
- `examples/ch07-state-config/src/main.rs`：7.6 的启动流程（配置 → 日志 → 连接池 → 路由 → 监听）
- `examples/ch07-state-config/README.md`：运行方式、路由表与 curl 示例
- `src/part2/ch07-state-config.md`：本章书稿
