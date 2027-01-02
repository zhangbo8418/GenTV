use crate::analytics::Flusher;
use crate::apk::BakeJob;
use crate::config::Config;
use crate::location::LocationCache;
use crate::rate_limit::RateLimiter;
use crate::settings::Settings;
use crate::sync::SyncJob;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

const PROGRESS_TOKEN_TTL: i64 = 900;

pub struct AppState {
    /// Configuration used by code that has not yet migrated to snapshots.
    /// New request and background paths should call `cfg_snapshot` instead.
    pub cfg: Config,
    /// Mutable runtime configuration. Settings are persisted separately, while
    /// this snapshot lets a running service switch resource directories and
    /// other derived paths without restarting the process.
    pub runtime_cfg: Arc<RwLock<Config>>,
    pub settings: RwLock<Settings>,
    pub bake: BakeJob,
    pub baked: crate::baked::Cache,
    pub sync: SyncJob,
    pub rate: RateLimiter,
    pub location: LocationCache,
    progress_tokens: RwLock<HashMap<String, i64>>,
    flusher: Option<Flusher>,
    reload_tx: Option<tokio::sync::mpsc::Sender<ReloadCommand>>,
}

pub struct ReloadCommand {
    pub listener: std::net::TcpListener,
    pub cfg: Config,
}

impl AppState {
    pub fn new(cfg: Config, settings: Settings, with_flusher: bool) -> Arc<Self> {
        Self::new_with_reload(cfg, settings, with_flusher, None)
    }

    /// Construct state with a replaceable runtime configuration. `cfg` remains
    /// as a compatibility snapshot for callers that have not moved to
    /// `cfg_snapshot` yet.
    pub fn new_with_reload(
        cfg: Config,
        settings: Settings,
        with_flusher: bool,
        reload_tx: Option<tokio::sync::mpsc::Sender<ReloadCommand>>,
    ) -> Arc<Self> {
        let runtime_cfg = Arc::new(RwLock::new(cfg.clone()));
        let flusher = with_flusher.then(|| Flusher::start(runtime_cfg.clone()));
        Arc::new(Self {
            cfg,
            runtime_cfg,
            settings: RwLock::new(settings),
            bake: BakeJob::default(),
            baked: Default::default(),
            sync: SyncJob::default(),
            rate: RateLimiter::new(),
            location: LocationCache::new(),
            progress_tokens: RwLock::new(HashMap::new()),
            flusher,
            reload_tx,
        })
    }

    /// Return the current derived configuration without holding the lock in a
    /// caller. A poisoned lock still contains the last complete config, so use
    /// it rather than falling back to a stale startup-only snapshot.
    pub fn cfg_snapshot(&self) -> Config {
        self.runtime_cfg.read()
            .map(|cfg| cfg.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
    }

    /// Atomically publish a newly derived runtime configuration. Wake the
    /// analytics flusher so a directory or interval change is observed without
    /// waiting for the previous interval to expire.
    pub fn apply_cfg(&self, cfg: Config) {
        match self.runtime_cfg.write() {
            Ok(mut current) => *current = cfg,
            Err(poisoned) => *poisoned.into_inner() = cfg,
        }
        self.kick_flusher();
    }

    pub fn reload_sender(&self) -> Option<tokio::sync::mpsc::Sender<ReloadCommand>> {
        self.reload_tx.clone()
    }
    pub fn kick_flusher(&self) {
        if let Some(f) = &self.flusher { f.kick(); }
    }

    /// Short-lived bearer token issued after a DSM-CGI-authenticated admin request,
    /// letting the admin page poll job progress at 2-3s without spawning DSM's
    /// `authenticate.cgi` on every tick.
    pub fn issue_progress_token(&self) -> String {
        let token = uuid::Uuid::new_v4().simple().to_string();
        let now = crate::util::now_sec();
        if let Ok(mut map) = self.progress_tokens.write() {
            map.retain(|_, exp| *exp > now);
            if map.len() > 128 { map.clear(); }
            map.insert(token.clone(), now + PROGRESS_TOKEN_TTL);
        }
        token
    }

    pub fn valid_progress_token(&self, token: &str) -> bool {
        if token.len() < 16 { return false; }
        let now = crate::util::now_sec();
        if let Ok(mut map) = self.progress_tokens.write() {
            map.retain(|_, exp| *exp > now);
            if let Some(exp) = map.get_mut(token) {
                *exp = now + PROGRESS_TOKEN_TTL;
                return true;
            }
        }
        false
    }
}
