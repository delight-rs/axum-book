//! 7.3 / 7.4 分层配置。
//!
//! 优先级从低到高：
//! 1. `config/base.toml`：所有环境共享的默认值；
//! 2. `config/{profile}.toml`：dev / test / prod 的差异；
//! 3. `APP_` 前缀的环境变量：部署时的最后覆盖（12-factor）。
//!
//! 全书约定：配置库使用 `config`，不使用 figment。

use std::{collections::BTreeMap, collections::HashMap, env, fmt, str::FromStr};

use config::{Config, ConfigError, Environment, File, FileFormat};
use serde::{Deserialize, Serialize, Serializer};

// ---- 7.4 运行环境 ----
// ANCHOR: profile
/// 运行环境。由环境变量 `APP_ENV` 选择，默认 `dev`。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Profile {
    #[default]
    Dev,
    Test,
    Prod,
}

impl Profile {
    /// 读取 `APP_ENV`；变量缺失时返回 `dev`，变量值非法时返回错误。
    pub fn from_env() -> Result<Self, ConfigError> {
        match env::var("APP_ENV") {
            Ok(value) => value.parse(),
            Err(_) => Ok(Self::Dev),
        }
    }

    /// profile 对应的短名称，同时用于配置文件名与日志。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Test => "test",
            Self::Prod => "prod",
        }
    }
}

impl FromStr for Profile {
    type Err = ConfigError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "dev" => Ok(Self::Dev),
            "test" => Ok(Self::Test),
            "prod" => Ok(Self::Prod),
            other => Err(ConfigError::Message(format!(
                "unknown APP_ENV `{other}`; expected one of dev, test, prod"
            ))),
        }
    }
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
// ANCHOR_END: profile

// ---- 7.3 敏感信息 ----
// ANCHOR: secret
/// 敏感配置的包装类型。
///
/// 原值只能通过 [`Secret::expose`] 读取；`Debug` 与 `Serialize` 都输出 `***`，
/// 因此把配置结构体整体写进日志或 API 响应也不会泄漏口令。
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct Secret<T>(T);

impl<T> Secret<T> {
    /// 显式暴露内部值。调用点应只出现在真正需要凭据的地方。
    pub fn expose(&self) -> &T {
        &self.0
    }

    /// 原值是否为空。用于启动期校验必填密钥。
    pub fn is_empty(&self) -> bool
    where
        T: AsRef<str>,
    {
        self.0.as_ref().is_empty()
    }
}

impl<T: Default> Default for Secret<T> {
    fn default() -> Self {
        Self(T::default())
    }
}

impl<T> fmt::Debug for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl<T> Serialize for Secret<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str("***")
    }
}

impl<T> From<T> for Secret<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}
// ANCHOR_END: secret

// ---- 7.3 配置结构体 ----
// ANCHOR: config_structs
/// 合并后的有效配置。字段与 TOML 中的表一一对应。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AppConfig {
    /// 由 `APP_ENV` 决定，不从配置文件读取。
    #[serde(skip)]
    pub profile: Profile,
    pub server: ServerConfig,
    pub database: DatabaseConfig,
    pub log: LogConfig,
    pub features: FeatureConfig,
    pub runtime: RuntimeConfig,
    /// 运行期特性开关的初始值，之后由 `FeatureFlags` 持有并允许修改。
    #[serde(default)]
    pub flags: BTreeMap<String, bool>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub request_timeout_ms: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DatabaseConfig {
    /// 不含口令的连接串，例如 `postgres://127.0.0.1:5432/axum_book`。
    pub url: String,
    pub user: String,
    #[serde(default)]
    pub password: Secret<String>,
    pub max_connections: u32,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LogConfig {
    pub filter: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FeatureConfig {
    pub enable_admin: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RuntimeConfig {
    pub greeting: String,
    pub page_size: u32,
}
// ANCHOR_END: config_structs

// ---- 7.3 加载流程 ----
// ANCHOR: load
impl AppConfig {
    /// 按 `base → profile → 环境变量` 的顺序合并配置，并做启动期校验。
    ///
    /// `env_vars` 由调用方注入：`main` 传入 `std::env::vars().collect()`，
    /// 测试传入构造好的字典，从而避免修改进程级环境变量。
    pub fn load(profile: Profile, env_vars: HashMap<String, String>) -> Result<Self, ConfigError> {
        let merged = Config::builder()
            .add_source(File::new("config/base.toml", FileFormat::Toml))
            .add_source(
                File::new(&format!("config/{profile}.toml"), FileFormat::Toml).required(false),
            )
            .add_source(
                Environment::with_prefix("APP")
                    .prefix_separator("_")
                    .separator("__")
                    .try_parsing(true)
                    .source(Some(env_vars)),
            )
            .build()?;

        let mut config: Self = merged.try_deserialize()?;
        config.profile = profile;
        config.validate()?;
        Ok(config)
    }

    /// 启动期校验：不合法就返回错误，让进程在监听端口之前退出。
    fn validate(&self) -> Result<(), ConfigError> {
        if self.server.host.trim().is_empty() {
            return Err(ConfigError::Message(
                "server.host must not be empty".to_owned(),
            ));
        }
        if self.database.max_connections == 0 {
            return Err(ConfigError::Message(
                "database.max_connections must be greater than 0".to_owned(),
            ));
        }
        if !(1..=100).contains(&self.runtime.page_size) {
            return Err(ConfigError::Message(
                "runtime.page_size must be within 1..=100".to_owned(),
            ));
        }
        if self.profile == Profile::Prod && self.database.password.is_empty() {
            return Err(ConfigError::Message(
                "database.password is required in prod; set APP_DATABASE__PASSWORD".to_owned(),
            ));
        }
        Ok(())
    }

    /// 监听地址，例如 `127.0.0.1:3000`。
    pub fn bind_addr(&self) -> String {
        format!("{}:{}", self.server.host, self.server.port)
    }
}
// ANCHOR_END: load

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    /// 7.4：profile 文件覆盖 base 中的同名键。
    #[test]
    fn profile_file_overrides_base() {
        let dev = AppConfig::load(Profile::Dev, env(&[])).expect("dev config");
        assert_eq!(dev.profile, Profile::Dev);
        assert_eq!(dev.server.port, 3000);
        assert!(dev.features.enable_admin);
        assert_eq!(dev.runtime.greeting, "hello from dev");
        assert_eq!(dev.flags.get("beta_search"), Some(&true));

        let prod = AppConfig::load(
            Profile::Prod,
            env(&[("APP_DATABASE__PASSWORD", "prod-secret")]),
        )
        .expect("prod config");
        assert_eq!(prod.server.port, 8080);
        assert!(!prod.features.enable_admin);
        assert_eq!(prod.runtime.greeting, "hello from prod");
        assert_eq!(prod.database.max_connections, 20);
    }

    /// 7.3：环境变量的优先级高于所有文件，且按 `__` 映射到嵌套键。
    #[test]
    fn env_vars_override_files() {
        let config = AppConfig::load(
            Profile::Dev,
            env(&[
                ("APP_SERVER__PORT", "18080"),
                ("APP_RUNTIME__GREETING", "hello from env"),
                ("APP_FLAGS__BETA_SEARCH", "false"),
                ("APP_DATABASE__PASSWORD", "env-secret"),
            ]),
        )
        .expect("env override config");

        assert_eq!(config.server.port, 18080);
        assert_eq!(config.runtime.greeting, "hello from env");
        assert_eq!(config.flags.get("beta_search"), Some(&false));
        assert_eq!(config.database.password.expose(), "env-secret");
    }

    /// 7.3：`try_parsing` 把环境变量字符串解析成目标类型；非法值在启动期报错。
    #[test]
    fn invalid_env_value_is_rejected() {
        let error = AppConfig::load(Profile::Dev, env(&[("APP_SERVER__PORT", "not-a-number")]))
            .expect_err("port must be numeric");
        let message = error.to_string();
        assert!(
            message.contains("server.port") || message.contains("invalid type"),
            "unexpected error: {message}"
        );
    }

    /// 7.4：prod 必须由环境变量提供口令。
    #[test]
    fn prod_requires_password_from_env() {
        let error = AppConfig::load(Profile::Prod, env(&[])).expect_err("password is required");
        assert!(
            error.to_string().contains("APP_DATABASE__PASSWORD"),
            "unexpected error: {error}"
        );

        let config = AppConfig::load(Profile::Prod, env(&[("APP_DATABASE__PASSWORD", "s3cr3t")]))
            .expect("prod config with password");
        assert_eq!(config.database.password.expose(), "s3cr3t");
    }

    /// 7.3：敏感字段在 Debug 与 JSON 中都被脱敏。
    #[test]
    fn secret_is_redacted_in_debug_and_json() {
        let config = AppConfig::load(Profile::Prod, env(&[("APP_DATABASE__PASSWORD", "s3cr3t")]))
            .expect("prod config");

        let debug = format!("{config:?}");
        assert!(debug.contains("Secret(***)"));
        assert!(!debug.contains("s3cr3t"));

        let json = serde_json::to_value(&config).expect("config is serializable");
        assert_eq!(json["database"]["password"], "***");
        assert!(!json.to_string().contains("s3cr3t"));
    }

    /// 7.4：`APP_ENV` 只接受 dev / test / prod。
    #[test]
    fn unknown_profile_is_rejected() {
        let error = "staging".parse::<Profile>().expect_err("unknown profile");
        assert!(error.to_string().contains("APP_ENV"));
    }

    /// 7.3：启动期校验拦截明显不合法的值。
    #[test]
    fn validation_rejects_bad_page_size() {
        let error = AppConfig::load(Profile::Dev, env(&[("APP_RUNTIME__PAGE_SIZE", "0")]))
            .expect_err("page_size 0 is invalid");
        assert!(error.to_string().contains("page_size"));
    }
}
