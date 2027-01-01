use crate::config::Config;
use crate::util::atomic_write;
use serde::{Deserialize, Serialize};
use std::env;
use std::path::{Path, PathBuf};

/// Web-admin settings persisted in the writable state directory.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub protocol: String,
    pub port: u16,
    pub host: String,
    pub public_base_url: String,
    /// Shared folder used for media, extensions and mutable state. On Synology this is
    /// the declared DSM shared folder, exposed at /var/packages/GenTVServer/shares/GenTV.
    pub data_dir: String,
    /// Upstream official API used by the "Sync official resources" button.
    pub official_api: String,
    /// Empty = serve from the shared folder; set = 302 redirect to this resource root (Alist / tvbox-repo style).
    pub external_resource_url: String,
    /// Empty = serve the baked APKs (and update packages) from this server; set = 302 redirect
    /// downloads to `{apk_download_base_url}/gentv-tv.apk`, `.../gentv-phone.apk` and
    /// `.../<release>.apk` for client update packages.
    pub apk_download_base_url: String,
    /// API base written into the generated APK; defaults to public_base_url.
    pub apk_bake_url: String,
    pub signing_cert: String,
    pub signing_key: String,
    pub report_user: String,
    pub report_password_sha256: String,
    pub admin_token: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            protocol: "http".into(),
            port: 18765,
            host: "127.0.0.1".into(),
            public_base_url: String::new(),
            data_dir: String::new(),
            official_api: "https://api.gentv.app/tv".into(),
            external_resource_url: String::new(),
            apk_download_base_url: String::new(),
            apk_bake_url: String::new(),
            signing_cert: String::new(),
            signing_key: String::new(),
            report_user: "admin".into(),
            report_password_sha256: String::new(),
            admin_token: String::new(),
        }
    }
}

impl Settings {
    pub fn file(state: &Path) -> PathBuf { state.join("settings.json") }

    /// Canonical settings file. Synology packages store it under their writable
    /// var directory so changing the shared resource folder never loses settings.
    pub fn file_for(cfg: &Config) -> PathBuf {
        env::var("GENTV_SETTINGS_FILE").ok().filter(|s| !s.trim().is_empty())
            .map(PathBuf::from).unwrap_or_else(|| Self::file(&cfg.state))
    }

    pub fn load(cfg: &Config) -> Self {
        let mut s = fs_read(&Self::file_for(cfg)).unwrap_or_else(|| Self {
            port: cfg.port,
            host: cfg.host.clone(),
            report_user: cfg.report_user.clone(),
            report_password_sha256: cfg.report_password_sha256.clone(),
            ..Default::default()
        });
        if s.protocol.is_empty() { s.protocol = "http".into(); }
        if s.port == 0 { s.port = cfg.port; }
        if s.host.is_empty() { s.host = cfg.host.clone(); }
        if s.official_api.is_empty() { s.official_api = "https://api.gentv.app/tv".into(); }
        if s.report_user.is_empty() { s.report_user = cfg.report_user.clone(); }
        if s.report_password_sha256.is_empty() { s.report_password_sha256 = cfg.report_password_sha256.clone(); }
        s
    }

    pub fn save(&self, state: &Path) -> std::io::Result<()> {
        let body = serde_json::to_vec_pretty(self).unwrap_or_default();
        atomic_write(&Self::file(state), &body, 0o600)
    }

    pub fn save_for_cfg(&self, cfg: &Config) -> std::io::Result<()> {
        let file = Self::file_for(cfg);
        if let Some(parent) = file.parent() { std::fs::create_dir_all(parent)?; }
        let body = serde_json::to_vec_pretty(self).unwrap_or_default();
        atomic_write(&file, &body, 0o600)
    }

    /// The API base the TV client should use, always ending with `/tv/`.
    pub fn api_base(&self) -> String {
        let raw = if !self.apk_bake_url.trim().is_empty() {
            self.apk_bake_url.trim().to_string()
        } else {
            self.public_base_url()
        };
        normalize_base(&raw)
    }

    /// The public API base used in generated catalog URLs.
    pub fn public_base_url(&self) -> String {
        if !self.public_base_url.trim().is_empty() {
            return normalize_base(self.public_base_url.trim());
        }
        let proto = if self.protocol == "https" { "https" } else { "http" };
        let host = self.host.trim();
        if host.is_empty() { return format!("{proto}://127.0.0.1:{}/tv/", self.port); }
        let host = if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host.to_string() };
        let default_port = (proto == "http" && self.port == 80) || (proto == "https" && self.port == 443);
        if default_port { format!("{proto}://{host}/tv/") }
        else { format!("{proto}://{host}:{}/tv/", self.port) }
    }

    pub fn official_root(&self) -> String {
        let raw = self.official_api.trim();
        let raw = if raw.is_empty() { "https://api.gentv.app/tv" } else { raw };
        format!("{}/", raw.trim_end_matches('/'))
    }

    /// When an external resource URL is configured, redirect resource requests there
    /// instead of serving from the shared folder (tvbox-repo / Alist 302 style).
    pub fn external_redirect(&self, subdir: &str, name: &str) -> Option<String> {
        let root = self.external_resource_url.trim().trim_end_matches('/');
        let subdir = subdir.trim_matches('/');
        let allowed = ["wallpapers", "extensions", "releases", "app-icons"];
        if root.is_empty() || !crate::util::path_safe_name(name) || !allowed.contains(&subdir)
            || !(root.starts_with("http://") || root.starts_with("https://")) { return None; }
        let mut out = root.to_string();
        if !subdir.is_empty() {
            out.push('/');
            out.push_str(subdir);
        }
        out.push('/');
        out.push_str(name);
        Some(out)
    }

    /// External APK download root (302 mode), or `None` to serve the baked APKs locally.
    pub fn apk_download_base(&self) -> Option<String> {
        let root = self.apk_download_base_url.trim().trim_end_matches('/');
        if root.is_empty() || !(root.starts_with("http://") || root.starts_with("https://")) { return None; }
        Some(root.to_string())
    }

    /// 302 target for a client update package (`/tv/releases/<name>`) when the APK
    /// download address is external — the same source the public download page uses.
    pub fn apk_download_redirect(&self, name: &str) -> Option<String> {
        let base = self.apk_download_base()?;
        if !crate::util::path_safe_name(name) { return None; }
        Some(format!("{base}/{name}"))
    }
}

fn normalize_base(raw: &str) -> String {
    let mut s = raw.trim().trim_end_matches('/').to_string();
    if !s.ends_with("/tv") && !s.contains("/tv/") { s.push_str("/tv"); }
    s.push('/');
    s
}

fn fs_read(path: &Path) -> Option<Settings> {
    let body = std::fs::read(path).ok()?;
    serde_json::from_slice(&body).ok()
}

pub fn validate(s: &Settings) -> Result<(), String> {
    if s.protocol != "http" && s.protocol != "https" { return Err("协议仅支持 http 或 https".into()); }
    if s.port == 0 || s.port > 65535 { return Err("端口须为 1-65535".into()); }
    let host = s.host.trim();
    if host.is_empty() || host.contains('/') || host.contains(' ') { return Err("服务器地址不正确".into()); }
    for (key, value) in [
        ("public_base_url", &s.public_base_url),
        ("apk_bake_url", &s.apk_bake_url),
        ("official_api", &s.official_api),
        ("external_resource_url", &s.external_resource_url),
        ("apk_download_base_url", &s.apk_download_base_url),
    ] {
        let value = value.trim();
        if !value.is_empty() && !(value.starts_with("http://") || value.starts_with("https://")) {
            return Err(format!("{key} 须以 http:// 或 https:// 开头"));
        }
    }
    Ok(())
}
