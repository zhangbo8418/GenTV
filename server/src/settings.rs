use crate::config::Config;
use crate::util::atomic_write;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Synology package writable directory. All runtime configuration lives in
/// `settings.json` there — no runtime environment variables are used.
pub const SYNO_PACKAGE_DIR: &str = "/var/packages/GenTVServer";

/// Web-admin settings persisted as JSON (the single source of runtime configuration).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub protocol: String,
    pub port: u16,
    pub host: String,
    /// Primary public API base (e.g. `https://a.example.com/tv/` or `http://192.168.1.10:20270/tv/`).
    pub public_base_url: String,
    /// Secondary public API base; clients automatically fail over after verifying the API identity.
    pub public_base_url_2: String,
    /// Shared folder used for media, extensions and mutable state. On Synology this is
    /// the declared DSM shared folder, exposed at /var/packages/GenTVServer/shares/GenTV.
    pub data_dir: String,
    /// Upstream official API used by the "Sync official resources" button.
    pub official_api: String,
    /// Optional backup official API tried when the primary cannot be reached.
    pub official_api_2: String,
    /// Optional HTTP(S) proxy for outbound sync requests (config file, not env vars).
    pub proxy_url: String,
    /// Empty = serve from the shared folder; set = 302 redirect to this resource root (Alist / tvbox-repo style).
    pub external_resource_url: String,
    /// Empty = serve the baked APKs (and update packages) from this server; set = 302 redirect
    /// downloads to `{apk_download_base_url}/gentv-tv.apk`, `.../gentv-phone.apk` and
    /// `.../<release>.apk` for client update packages.
    pub apk_download_base_url: String,
    /// API base written into the generated APK; overrides public_base_url as the primary candidate.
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
            port: 20270,
            host: "127.0.0.1".into(),
            public_base_url: String::new(),
            public_base_url_2: String::new(),
            data_dir: String::new(),
            official_api: "https://api.gentv.app/tv".into(),
            official_api_2: String::new(),
            proxy_url: String::new(),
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

    /// Canonical settings file. Only used for runtime configuration; DSM's
    /// environment-variable panel is never written or read by the service.
    pub fn canonical_file() -> PathBuf {
        let syno = PathBuf::from(SYNO_PACKAGE_DIR).join("var/settings.json");
        if Path::new(SYNO_PACKAGE_DIR).is_dir() { return syno; }
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("var/settings.json")
    }

    pub fn file_for(_cfg: &Config) -> PathBuf { Self::canonical_file() }

    pub fn load_file(path: &Path) -> Self {
        let mut s = fs_read(path).unwrap_or_default();
        if s.protocol.is_empty() { s.protocol = "http".into(); }
        if s.port == 0 { s.port = 20270; }
        if s.host.is_empty() { s.host = "127.0.0.1".into(); }
        if s.official_api.is_empty() { s.official_api = "https://api.gentv.app/tv".into(); }
        if s.report_user.is_empty() { s.report_user = "admin".into(); }
        s
    }

    pub fn load(cfg: &Config) -> Self {
        let mut s = Self::load_file(&Self::canonical_file());
        // When no settings file exists yet, seed from the compiled defaults.
        if !Self::canonical_file().is_file() {
            s.port = cfg.port;
            s.report_user = cfg.report_user.clone();
            s.report_password_sha256 = cfg.report_password_sha256.clone();
        }
        s
    }

    pub fn save(&self, state: &Path) -> std::io::Result<()> {
        let body = serde_json::to_vec_pretty(self).unwrap_or_default();
        atomic_write(&Self::file(state), &body, 0o600)
    }

    pub fn save_for_cfg(&self, _cfg: &Config) -> std::io::Result<()> {
        let file = Self::canonical_file();
        if let Some(parent) = file.parent() { std::fs::create_dir_all(parent)?; }
        let body = serde_json::to_vec_pretty(self).unwrap_or_default();
        atomic_write(&file, &body, 0o600)
    }

    /// Ordered API candidates baked into the client APK (primary first, then backup).
    pub fn api_bases(&self) -> Vec<String> {
        let mut out = Vec::new();
        let first = if !self.apk_bake_url.trim().is_empty() {
            self.apk_bake_url.trim().to_string()
        } else {
            self.public_base_url()
        };
        for raw in [first, self.public_base_url_2.trim().to_string()] {
            if raw.is_empty() { continue; }
            let base = normalize_base(&raw);
            if !out.contains(&base) { out.push(base); }
        }
        if out.is_empty() { out.push(format!("http://127.0.0.1:{}/tv/", self.port)); }
        out
    }

    /// Primary API base written into the generated APK.
    pub fn api_base(&self) -> String { self.api_bases().remove(0) }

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

    pub fn official_root(&self) -> String { self.official_roots().remove(0) }

    /// Ordered upstream official API roots for resource sync (primary + optional backup).
    pub fn official_roots(&self) -> Vec<String> {
        let mut out = Vec::new();
        for raw in [self.official_api.trim(), self.official_api_2.trim()] {
            let raw = if raw.is_empty() { "https://api.gentv.app/tv" } else { raw };
            let root = format!("{}/", raw.trim_end_matches('/'));
            if !out.contains(&root) { out.push(root); }
        }
        out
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
        ("public_base_url_2", &s.public_base_url_2),
        ("apk_bake_url", &s.apk_bake_url),
        ("official_api", &s.official_api),
        ("official_api_2", &s.official_api_2),
        ("proxy_url", &s.proxy_url),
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
