use crate::settings::{Settings, SYNO_PACKAGE_DIR};
use crate::util::atomic_write;
use std::collections::HashMap;
use std::path::PathBuf;

/// Runtime configuration derived exclusively from `settings.json`.
/// No runtime environment variables are read (they conflict with DSM's package UI).
#[derive(Clone, Debug)]
pub struct Config {
    pub media: PathBuf,
    /// Shared resource root when running as a Synology package
    /// (/var/packages/GenTVServer/shares/GenTV, the declared DSM shared folder).
    pub shared_root: Option<PathBuf>,
    pub base: String,
    pub state: PathBuf,
    pub extensions: PathBuf,
    /// Package installation target (bin/, jre/, client/, apktool/).
    pub target: PathBuf,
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

impl Config {
    pub fn resource_root(settings: &Settings) -> Option<PathBuf> {
        let syno = PathBuf::from(SYNO_PACKAGE_DIR);
        match settings.data_dir.trim() {
            "" if syno.is_dir() => Some(syno.join("shares/GenTV")),
            "" => None,
            path => Some(PathBuf::from(path)),
        }
    }

    pub fn from_settings(settings: &Settings) -> Self {
        let here = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let syno = PathBuf::from(SYNO_PACKAGE_DIR);
        let on_syno = syno.is_dir();
        let package_var = if on_syno { syno.join("var") } else { here.join("var") };
        let shared = Self::resource_root(settings);
        // Shared folder layout mirrors the official /tv/ resource paths so the same
        // directory can be published directly through Alist or another 302 target.
        let media = shared.as_ref().map(|d| d.join("wallpapers"))
            .unwrap_or_else(|| here.join("wallpaper").join("media"));
        let state = shared.as_ref().map(|d| d.join("state"))
            .unwrap_or_else(|| package_var.join("state"));
        let extensions = shared.as_ref().map(|d| d.join("extensions"))
            .unwrap_or_else(|| here.join("wallpaper").join("extensions"));
        let target = if on_syno { syno.join("target") } else { here.clone() };
        Self {
            media,
            shared_root: shared,
            base: settings.public_base_url(),
            state,
            extensions,
            target,
            // Always bind all interfaces so LAN clients can reach the server.
            host: "0.0.0.0".into(),
            port: settings.port,
            amap_key: String::new(),
            analytics_key_files: HashMap::new(),
            report_users_json: "{}".into(),
            report_password_sha256: settings.report_password_sha256.clone(),
            report_user: settings.report_user.clone(),
            app_icon_source_url: "http://zmapi.dangbei.net/v2/appinfo?2".into(),
            app_icon_image_hosts: vec!["imgzm.qun7.com".into()],
            github_token: String::new(),
            require_all_db: false,
            backup_dir: package_var.join("backups"),
            keep_snapshots: 14,
            analytics_flush_interval: 15.0,
            analytics_flush_bytes: 256 * 1024,
            analytics_max_spool_bytes: 16 * 1024 * 1024,
            analytics_max_events_per_device: 60,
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

    /// Create the directories used by a shared resource root before publishing
    /// that root as the active runtime configuration.
    pub fn ensure_resource_dirs(&self) -> std::io::Result<()> {
        if let Some(root) = &self.shared_root {
            for dir in ["wallpapers", "extensions", "releases", "app-icons", "extension-mirror", "state"] {
                std::fs::create_dir_all(root.join(dir))?;
            }
        }
        Ok(())
    }

    /// DSM's web UI reads this small file to discover the package's current
    /// HTTP port. A failed write must happen before a listener handover.
    pub fn publish_ui_port(port: u16) -> std::io::Result<()> {
        if PathBuf::from(SYNO_PACKAGE_DIR).is_dir() {
            let file = Settings::canonical_file().with_file_name("ui-port.txt");
            atomic_write(&file, format!("{port}\n").as_bytes(), 0o644)?;
        }
        Ok(())
    }
}
