use crate::analytics::Flusher;
use crate::apk::BakeJob;
use crate::config::Config;
use crate::location::LocationCache;
use crate::rate_limit::RateLimiter;
use crate::settings::Settings;
use crate::sync::SyncJob;
use std::sync::{Arc, RwLock};

pub struct AppState {
    pub cfg: Config,
    pub settings: RwLock<Settings>,
    pub bake: BakeJob,
    pub sync: SyncJob,
    pub rate: RateLimiter,
    pub location: LocationCache,
    flusher: Option<Flusher>,
}

impl AppState {
    pub fn new(cfg: Config, with_flusher: bool) -> Arc<Self> {
        let settings = Settings::load(&cfg);
        let flusher = with_flusher.then(|| Flusher::start(cfg.clone()));
        Arc::new(Self {
            cfg,
            settings: RwLock::new(settings),
            bake: BakeJob::default(),
            sync: SyncJob::default(),
            rate: RateLimiter::new(),
            location: LocationCache::new(),
            flusher,
        })
    }
    pub fn kick_flusher(&self) {
        if let Some(f) = &self.flusher { f.kick(); }
    }
}
