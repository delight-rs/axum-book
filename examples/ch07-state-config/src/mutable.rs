//! 7.2 状态内部可变性：`tokio::sync::RwLock` 与 `ArcSwap`。
//!
//! 两者都允许在 `AppState` 保持不可变的前提下修改内部数据，
//! 区别在读路径是否需要等待、写路径的代价，以及适用场景。

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use arc_swap::ArcSwap;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::config::RuntimeConfig;

// ---- 7.2 tokio::sync::RwLock ----
// ANCHOR: runtime_settings
/// 运行期可整体替换的设置。`GET` 与 `PUT` 都会访问它。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct RuntimeSettings {
    pub greeting: String,
    pub page_size: u32,
}

impl From<&RuntimeConfig> for RuntimeSettings {
    fn from(config: &RuntimeConfig) -> Self {
        Self {
            greeting: config.greeting.clone(),
            page_size: config.page_size,
        }
    }
}
// ANCHOR_END: runtime_settings

// ANCHOR: reloadable_runtime
/// 用 `tokio::sync::RwLock` 保护的运行期设置。
///
/// 读路径 `read().await`、写路径 `write().await`，适合读写都可能有等待、
/// 且写操作修改的是较大结构的场景。
#[derive(Clone)]
pub struct ReloadableRuntime {
    inner: Arc<RwLock<RuntimeSettings>>,
}

impl ReloadableRuntime {
    pub fn new(initial: RuntimeSettings) -> Self {
        Self {
            inner: Arc::new(RwLock::new(initial)),
        }
    }

    /// 读取一份一致性快照。读锁只覆盖 `clone`，随后立即释放。
    pub async fn snapshot(&self) -> RuntimeSettings {
        self.inner.read().await.clone()
    }

    /// 整体替换设置。写锁在赋值完成后释放。
    pub async fn replace(&self, next: RuntimeSettings) {
        let mut guard = self.inner.write().await;
        *guard = next;
    }
}
// ANCHOR_END: reloadable_runtime

// ---- 7.2 ArcSwap ----
// ANCHOR: feature_flags
/// 读多写少的特性开关：读路径无锁，写路径复制快照后原子替换。
#[derive(Clone)]
pub struct FeatureFlags {
    inner: Arc<FeatureFlagsInner>,
}

struct FeatureFlagsInner {
    flags: ArcSwap<BTreeMap<String, bool>>,
    /// `ArcSwap` 只保证单次 load / store 原子，不保证 read-modify-write 整体原子。
    /// 写锁把 `set` 串行化，避免并发写相互覆盖。
    write_lock: Mutex<()>,
}

impl FeatureFlags {
    pub fn new(initial: BTreeMap<String, bool>) -> Self {
        Self {
            inner: Arc::new(FeatureFlagsInner {
                flags: ArcSwap::from_pointee(initial),
                write_lock: Mutex::new(()),
            }),
        }
    }

    /// 读路径：一次原子 `load`，不获取锁，也不需要 `.await`。
    pub fn snapshot(&self) -> Arc<BTreeMap<String, bool>> {
        self.inner.flags.load_full()
    }

    /// 读取单个开关；键不存在时返回 `None`。
    pub fn get(&self, name: &str) -> Option<bool> {
        self.inner.flags.load().get(name).copied()
    }

    /// 写路径：持写锁复制当前快照、插入新值、原子替换指针。
    ///
    /// 返回写入后的新快照。已经持有旧快照的读者继续读到旧值，
    /// 不会观察到修改到一半的 map。
    pub fn set(&self, name: &str, enabled: bool) -> Arc<BTreeMap<String, bool>> {
        let _guard = self
            .inner
            .write_lock
            .lock()
            .expect("feature flag write lock poisoned");

        let mut next = (*self.snapshot()).clone();
        next.insert(name.to_owned(), enabled);

        let next = Arc::new(next);
        self.inner.flags.store(Arc::clone(&next));
        next
    }
}
// ANCHOR_END: feature_flags

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(greeting: &str, page_size: u32) -> RuntimeSettings {
        RuntimeSettings {
            greeting: greeting.to_owned(),
            page_size,
        }
    }

    /// 7.2：`RwLock` 的写操作对后续读操作可见。
    #[tokio::test]
    async fn rwlock_replace_is_visible() {
        let runtime = ReloadableRuntime::new(settings("hello", 20));
        assert_eq!(runtime.snapshot().await.page_size, 20);

        runtime.replace(settings("hi", 50)).await;
        let current = runtime.snapshot().await;
        assert_eq!(current.greeting, "hi");
        assert_eq!(current.page_size, 50);
    }

    /// 7.2：`RwLock` 允许多个读任务并发持锁。
    #[tokio::test]
    async fn rwlock_allows_concurrent_readers() {
        let runtime = ReloadableRuntime::new(settings("hello", 20));

        let readers: Vec<_> = (0..8)
            .map(|_| {
                let runtime = runtime.clone();
                tokio::spawn(async move { runtime.snapshot().await.greeting })
            })
            .collect();

        for reader in readers {
            assert_eq!(reader.await.expect("reader task"), "hello");
        }
    }

    /// 7.2：`ArcSwap` 的写操作产生新快照；旧快照保持不变。
    #[test]
    fn arc_swap_keeps_old_snapshot_consistent() {
        let flags = FeatureFlags::new(BTreeMap::from([("beta_search".to_owned(), false)]));

        let old = flags.snapshot();
        assert_eq!(old.get("beta_search"), Some(&false));

        let new = flags.set("beta_search", true);
        assert_eq!(new.get("beta_search"), Some(&true));

        // 修改前取得的快照仍是旧值，说明读者看到的始终是一致的快照。
        assert_eq!(old.get("beta_search"), Some(&false));
        assert_eq!(flags.get("beta_search"), Some(true));
    }

    /// 7.2：`set` 可以新增键。
    #[test]
    fn arc_swap_can_add_new_flag() {
        let flags = FeatureFlags::new(BTreeMap::new());
        assert_eq!(flags.get("new_task_ui"), None);

        flags.set("new_task_ui", true);
        assert_eq!(flags.get("new_task_ui"), Some(true));
    }

    /// 7.2：写锁把 read-modify-write 串行化，并发写不会互相覆盖。
    #[tokio::test]
    async fn concurrent_writers_do_not_lose_updates() {
        let flags = FeatureFlags::new(BTreeMap::new());

        let writers: Vec<_> = (0..8)
            .map(|index| {
                let flags = flags.clone();
                tokio::spawn(async move {
                    flags.set(&format!("flag_{index}"), true);
                })
            })
            .collect();

        for writer in writers {
            writer.await.expect("writer task");
        }

        assert_eq!(flags.snapshot().len(), 8);
    }
}
