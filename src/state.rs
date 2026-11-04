use dashmap::DashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use crate::config::{AppConfig, AutoreadMode, BotMode, WarmupMode};

const MAX_TRACKED_ENTRIES: usize = 20_000;

struct TrackedEntry<T> {
    value: T,
    last_touch: AtomicU64,
}

pub enum ConfigKey {
    Mode,
    Prefixes,
    Warmup,
    Autoread,
    ShowOnline,
    Store,
    AntiDeleteTarget,
    AntiViewOnceTarget,
    AutoRvo,
}

pub enum ConfigValue {
    Text(String),
    List(Vec<String>),
    Bool(bool),
}

pub struct AppState {
    pub http_client: reqwest::Client,
    pub cache: DashMap<String, String>,
    expirations: DashMap<String, TrackedEntry<u32>>,
    touch_counter: AtomicU64,
    pub start_time: Instant,
    #[allow(dead_code)]
    pub config: Arc<AppConfig>,
    pub mode: AtomicU8,
    pub prefixes: RwLock<Arc<Vec<String>>>,
    pub warmup: AtomicU8,
    pub autoread: AtomicU8,
    pub show_online: AtomicBool,
    pub store_enabled: AtomicBool,
    pub antidelete_target: RwLock<String>,
    pub antiviewonce_target: RwLock<String>,
    pub auto_rvo: AtomicBool,
    auto_rvo_processed: DashMap<String, Instant>,
    pub store: Arc<dyn crate::store::MessageStore>,
}

impl AppState {
    pub fn load(config: Arc<AppConfig>) -> Arc<Self> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let start_time = Instant::now();
        let cache = DashMap::new();
        let expirations = DashMap::new();
        let store = crate::store::JsonlStore::new("database/store/messages.jsonl");
        let store_enabled = AtomicBool::new(config.store);
        let antidelete_target = RwLock::new(config.antidelete_target.clone());
        let antiviewonce_target = RwLock::new(config.antiviewonce_target.clone());
        let auto_rvo = AtomicBool::new(config.auto_rvo);
        let auto_rvo_processed = DashMap::new();
        let http_client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(8)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let state = Arc::new(Self {
            http_client,
            cache,
            expirations,
            touch_counter: AtomicU64::new(0),
            start_time,
            prefixes: RwLock::new(Arc::new(config.prefixes.clone())),
            mode: AtomicU8::new(u8::from(config.mode)),
            warmup: AtomicU8::new(u8::from(config.warmup)),
            autoread: AtomicU8::new(u8::from(config.autoread)),
            show_online: AtomicBool::new(config.show_online),
            store_enabled,
            antidelete_target,
            antiviewonce_target,
            auto_rvo,
            auto_rvo_processed,
            store,
            config,
        });

        let sweep_state = Arc::clone(&state);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(600));
            loop {
                interval.tick().await;
                sweep_state.evict_stale_expirations();
                sweep_state
                    .auto_rvo_processed
                    .retain(|_, instant| instant.elapsed() < Duration::from_secs(3600));
            }
        });

        state
    }

    fn evict_stale_expirations(&self) {
        let len = self.expirations.len();
        if len <= MAX_TRACKED_ENTRIES {
            return;
        }

        let overflow = len - MAX_TRACKED_ENTRIES;
        let mut touches: Vec<(String, u64)> = self
            .expirations
            .iter()
            .map(|e| {
                (
                    e.key().clone(),
                    e.value().last_touch.load(Ordering::Relaxed),
                )
            })
            .collect();
        touches.sort_unstable_by_key(|(_, t)| *t);

        for (key, _) in touches.into_iter().take(overflow) {
            self.expirations.remove(&key);
        }
    }

    pub fn set_expiration(&self, jid: String, seconds: u32) {
        let tick = self.touch_counter.fetch_add(1, Ordering::Relaxed);
        self.expirations.insert(
            jid,
            TrackedEntry {
                value: seconds,
                last_touch: AtomicU64::new(tick),
            },
        );
    }

    pub fn get_expiration(&self, jid: &str) -> u32 {
        let tick = self.touch_counter.fetch_add(1, Ordering::Relaxed);
        if let Some(entry) = self.expirations.get(jid) {
            entry.last_touch.store(tick, Ordering::Relaxed);
            entry.value
        } else {
            0
        }
    }

    pub fn get_mode(&self) -> BotMode {
        BotMode::from(self.mode.load(Ordering::Relaxed))
    }

    pub fn set_mode(&self, mode: BotMode) {
        self.mode.store(u8::from(mode), Ordering::Relaxed);
    }

    pub fn get_prefixes(&self) -> Arc<Vec<String>> {
        self.prefixes
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn get_warmup(&self) -> WarmupMode {
        WarmupMode::from(self.warmup.load(Ordering::Relaxed))
    }

    pub fn set_warmup(&self, warmup: WarmupMode) {
        self.warmup.store(u8::from(warmup), Ordering::Relaxed);
    }

    pub fn get_autoread(&self) -> AutoreadMode {
        AutoreadMode::from(self.autoread.load(Ordering::Relaxed))
    }

    pub fn set_autoread(&self, autoread: AutoreadMode) {
        self.autoread.store(u8::from(autoread), Ordering::Relaxed);
    }

    pub fn get_show_online(&self) -> bool {
        self.show_online.load(Ordering::Relaxed)
    }

    pub fn get_store(&self) -> bool {
        self.store_enabled.load(Ordering::Relaxed)
    }

    pub fn get_antidelete_target(&self) -> String {
        self.antidelete_target
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn get_antiviewonce_target(&self) -> String {
        self.antiviewonce_target
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    #[inline]
    pub fn get_auto_rvo(&self) -> bool {
        self.auto_rvo.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_auto_rvo(&self, val: bool) {
        self.auto_rvo.store(val, Ordering::Relaxed);
    }

    pub fn is_auto_rvo_processed(&self, id: &str) -> bool {
        if let Some(entry) = self.auto_rvo_processed.get(id)
            && entry.elapsed() < Duration::from_secs(3600)
        {
            return true;
        }
        false
    }

    pub fn mark_auto_rvo_processed(&self, id: String) {
        self.auto_rvo_processed.insert(id, Instant::now());
    }

    pub fn set_cache(&self, key: &str, value: &str) {
        self.cache.insert(key.to_string(), value.to_string());
    }

    pub fn has_cache(&self, key: &str) -> bool {
        self.cache.contains_key(key)
    }

    pub fn del_cache(&self, key: &str) {
        self.cache.remove(key);
    }

    pub fn set_config(&self, key: ConfigKey, value: ConfigValue) -> Result<(), &'static str> {
        match (key, value) {
            (ConfigKey::Mode, ConfigValue::Text(val)) => {
                let mode = if val.to_lowercase() == "self" {
                    BotMode::SelfMode
                } else {
                    BotMode::Public
                };
                self.set_mode(mode);
                Ok(())
            }
            (ConfigKey::Prefixes, ConfigValue::List(val)) => {
                let mut prefixes = self
                    .prefixes
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *prefixes = val.into();
                Ok(())
            }
            (ConfigKey::Warmup, ConfigValue::Text(val)) => {
                self.set_warmup(WarmupMode::from(val.as_str()));
                Ok(())
            }
            (ConfigKey::Autoread, ConfigValue::Text(val)) => {
                self.set_autoread(AutoreadMode::from(val.as_str()));
                Ok(())
            }
            (ConfigKey::ShowOnline, ConfigValue::Bool(val)) => {
                self.show_online.store(val, Ordering::Relaxed);
                Ok(())
            }
            (ConfigKey::Store, ConfigValue::Bool(val)) => {
                self.store_enabled.store(val, Ordering::Relaxed);
                Ok(())
            }
            (ConfigKey::AntiDeleteTarget, ConfigValue::Text(val)) => {
                let mut target = self
                    .antidelete_target
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *target = val;
                Ok(())
            }
            (ConfigKey::AntiViewOnceTarget, ConfigValue::Text(val)) => {
                let mut target = self
                    .antiviewonce_target
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *target = val;
                Ok(())
            }
            (ConfigKey::AutoRvo, ConfigValue::Bool(val)) => {
                self.set_auto_rvo(val);
                Ok(())
            }
            _ => Err("invalid datatype for this field"),
        }
    }
}
