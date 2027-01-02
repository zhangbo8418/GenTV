use crate::analytics::Flusher;
use crate::apk::BakeJob;
use crate::config::Config;
use crate::location::LocationCache;
use crate::rate_limit::RateLimiter;
use crate::settings::Settings;
use crate::sync::SyncJob;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

const PROGRESS_TOKEN_TTL: i64 = 900;

#[derive(Clone)]
pub struct Runtime {
    pub cfg: Config,
    pub settings: Settings,
}

pub struct Reload {
    pub listeners: tokio::sync::mpsc::Sender<tokio::net::TcpListener>,
    pub directory: std::path::PathBuf,
    pub dsm: bool,
}

impl Reload {
    pub fn publish_port(&self, port: u16) -> std::io::Result<()> {
        if self.dsm {
            let file = self.directory.join("ui-port.txt");
            crate::util::atomic_write(&file, format!("{port}\n").as_bytes(), 0o644)?;
        }
        Ok(())
    }
}

pub struct AppState {
    // A request takes exactly one snapshot, then releases the lock before I/O.
    pub runtime: RwLock<Runtime>,
    // Serialize writes, signing and job starts without blocking ordinary readers.
    pub changes: Mutex<()>,
    pub reload: Option<Reload>,
    pub bake: BakeJob,
    pub baked: crate::baked::Cache,
    pub sync: SyncJob,
    pub catalogs: crate::external::Catalogs,
    pub rate: RateLimiter,
    pub location: LocationCache,
    progress_tokens: RwLock<HashMap<String, i64>>,
    flusher: Option<Flusher>,
}

impl AppState {
    pub fn new(cfg: Config, settings: Settings, with_flusher: bool) -> Arc<Self> {
        Self::new_with_reload(cfg, settings, with_flusher, None)
    }

    pub fn new_with_reload(
        cfg: Config,
        settings: Settings,
        with_flusher: bool,
        reload: Option<Reload>,
    ) -> Arc<Self> {
        let flusher = with_flusher.then(|| Flusher::start(&cfg));
        Arc::new(Self {
            runtime: RwLock::new(Runtime { cfg, settings }),
            changes: Mutex::new(()),
            reload,
            bake: BakeJob::default(),
            baked: Default::default(),
            sync: SyncJob::default(),
            catalogs: Default::default(),
            rate: RateLimiter::new(),
            location: LocationCache::new(),
            progress_tokens: RwLock::new(HashMap::new()),
            flusher,
        })
    }

    pub fn snapshot(&self) -> Runtime {
        self.runtime.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn cfg_snapshot(&self) -> Config {
        self.runtime.read().unwrap_or_else(|e| e.into_inner()).cfg.clone()
    }

    pub fn apply(&self, cfg: Config, settings: Settings) {
        let mut current = self.runtime.write().unwrap_or_else(|e| e.into_inner());
        if current.settings.external_resource_url != settings.external_resource_url
            || current.settings.public_base_url_2 != settings.public_base_url_2
            || current.settings.apk_bake_url != settings.apk_bake_url {
            self.catalogs.clear();
        }
        if current.cfg.state != cfg.state {
            if let Some(flusher) = &self.flusher { flusher.switch(&cfg); }
        }
        *current = Runtime { cfg, settings };
    }

    pub fn kick_flusher(&self, cfg: &Config) {
        if let Some(f) = &self.flusher { f.kick(cfg); }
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
