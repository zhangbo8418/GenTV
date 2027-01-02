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
    pub cfg: Config,
    pub settings: RwLock<Settings>,
    pub bake: BakeJob,
    pub baked: crate::baked::Cache,
    pub sync: SyncJob,
    pub rate: RateLimiter,
    pub location: LocationCache,
    progress_tokens: RwLock<HashMap<String, i64>>,
    flusher: Option<Flusher>,
}

impl AppState {
    pub fn new(cfg: Config, settings: Settings, with_flusher: bool) -> Arc<Self> {
        let flusher = with_flusher.then(|| Flusher::start(cfg.clone()));
        Arc::new(Self {
            cfg,
            settings: RwLock::new(settings),
            bake: BakeJob::default(),
            baked: Default::default(),
            sync: SyncJob::default(),
            rate: RateLimiter::new(),
            location: LocationCache::new(),
            progress_tokens: RwLock::new(HashMap::new()),
            flusher,
        })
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
