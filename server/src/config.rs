use std::collections::HashMap;
use std::env;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Config {
    pub media: PathBuf,
    /// Shared resource root when running as a Synology package
    /// (/var/packages/GenTVServer/shares/GenTV, the declared DSM shared folder).
    pub shared_root: Option<PathBuf>,
    pub base: String,
    pub state: PathBuf,
    pub extensions: PathBuf,
    pub host: String,
    pub port: u16,
    pub amap_key: String,
    pub analytics_key_files: HashMap<String, PathBuf>,
    pub report_users_json: String,
    pub report_password_sha256: String,
    pub report_user: String,
    pub app_icon_source_url: String,
    pub app_icon_image_hosts: Vec<String>,
    pub github_token: String,
    pub require_all_db: bool,
    pub backup_dir: PathBuf,
    pub keep_snapshots: usize,
    pub analytics_flush_interval: f64,
    pub analytics_flush_bytes: usize,
    pub analytics_max_spool_bytes: usize,
    pub analytics_max_events_per_device: usize,
}

fn env_path(name: &str, default: PathBuf) -> PathBuf {
    env::var(name).map(PathBuf::from).unwrap_or(default)
}

impl Config {
    pub fn load() -> Self {
        let here = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let shared = env::var("GENTV_DATA_DIR").ok().filter(|s| !s.trim().is_empty()).map(PathBuf::from);
        // Shared folder layout mirrors the official /tv/ resource paths so the same
        // directory can be published directly through Alist or another 302 target.
        let media = shared.as_ref().map(|d| d.join("wallpapers"))
            .unwrap_or_else(|| env_path("WALLPAPER_DIR", here.join("wallpaper").join("media")));
        let state = shared.as_ref().map(|d| d.join("state"))
            .unwrap_or_else(|| env_path("GENTV_STATE_DIR", PathBuf::from("/var/lib/gentv-tv")));
        let extensions = shared.as_ref().map(|d| d.join("extensions"))
            .unwrap_or_else(|| env_path("EXTENSIONS_DIR", here.join("wallpaper").join("extensions")));
        let base = env::var("PUBLIC_BASE_URL")
            .unwrap_or_else(|_| "https://api.gentv.app/tv".to_string())
            .trim_end_matches('/')
            .to_string();
        let mut analytics_key_files = HashMap::new();
        for app in ["GENTV_TV", "GENTV_MOBILE", "GENTV_AGENT"] {
            if let Ok(path) = env::var(format!("GENTV_ANALYTICS_{app}_KEY_FILE")) {
                analytics_key_files.insert(app.to_lowercase(), PathBuf::from(path));
            }
        }
        let app_icon_image_hosts = env::var("APP_ICON_IMAGE_HOSTS")
            .unwrap_or_else(|_| "imgzm.qun7.com".to_string())
            .split(',')
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        Self {
            media,
            shared_root: shared,
            base,
            state,
            extensions,
            host: env::var("GENTV_HOST").unwrap_or_else(|_| "127.0.0.1".to_string()),
            port: env::var("PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(18765),
            amap_key: env::var("AMAP_WEB_SERVICE_KEY").unwrap_or_default().trim().to_string(),
            analytics_key_files,
            report_users_json: env::var("GENTV_REPORT_USERS_JSON").unwrap_or_else(|_| "{}".to_string()),
            report_password_sha256: env::var("GENTV_REPORT_PASSWORD_SHA256").unwrap_or_default(),
            report_user: env::var("GENTV_REPORT_USER").unwrap_or_else(|_| "admin".to_string()),
            app_icon_source_url: env::var("APP_ICON_SOURCE_URL")
                .unwrap_or_else(|_| "http://zmapi.dangbei.net/v2/appinfo?2".to_string()),
            app_icon_image_hosts,
            github_token: env::var("GENTV_GITHUB_TOKEN").unwrap_or_default().trim().to_string(),
            require_all_db: env::var("GENTV_REQUIRE_ALL_DB").as_deref() == Ok("1"),
            backup_dir: env_path("GENTV_BACKUP_DIR", PathBuf::from("/var/backups/gentv-tv")),
            keep_snapshots: env::var("GENTV_KEEP_SNAPSHOTS")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(14).max(1),
            analytics_flush_interval: env::var("GENTV_ANALYTICS_FLUSH_INTERVAL")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(15.0),
            analytics_flush_bytes: env::var("GENTV_ANALYTICS_FLUSH_BYTES")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(256 * 1024),
            analytics_max_spool_bytes: env::var("GENTV_ANALYTICS_MAX_SPOOL_BYTES")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(16 * 1024 * 1024),
            analytics_max_events_per_device: env::var("GENTV_ANALYTICS_MAX_EVENTS_PER_DEVICE")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(60),
        }
    }
    pub fn extensions_root(&self) -> PathBuf { self.extensions.clone() }
    pub fn releases_dir(&self) -> PathBuf {
        self.shared_root.as_ref().map(|d| d.join("releases"))
            .unwrap_or_else(|| self.state.join("releases"))
    }
    pub fn mirror_dir(&self) -> PathBuf {
        self.shared_root.as_ref().map(|d| d.join("extension-mirror"))
            .unwrap_or_else(|| self.state.join("extension-mirror"))
    }
    pub fn app_icons_dir(&self) -> PathBuf {
        self.shared_root.as_ref().map(|d| d.join("app-icons"))
            .unwrap_or_else(|| self.state.join("app-icons"))
    }
}
