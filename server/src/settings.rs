use crate::config::Config;
use crate::util::atomic_write;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Web-admin settings persisted in the writable state directory.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub protocol: String,
    pub port: u16,
    pub host: String,
    pub public_base_url: String,
    pub resource_mode: String,
    pub alist_url: String,
    pub alist_path: String,
    pub alist_token: String,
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
            resource_mode: "local".into(),
            alist_url: String::new(),
            alist_path: "/GenTV".into(),
            alist_token: String::new(),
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

    pub fn load(cfg: &Config) -> Self {
        let mut s = fs_read(&Self::file(&cfg.state)).unwrap_or_else(|| Self {
            port: cfg.port,
            host: cfg.host.clone(),
            report_user: cfg.report_user.clone(),
            report_password_sha256: cfg.report_password_sha256.clone(),
            ..Default::default()
        });
        if s.protocol.is_empty() { s.protocol = "http".into(); }
        if s.port == 0 { s.port = cfg.port; }
        if s.host.is_empty() { s.host = cfg.host.clone(); }
        if s.report_user.is_empty() { s.report_user = cfg.report_user.clone(); }
        if s.report_password_sha256.is_empty() { s.report_password_sha256 = cfg.report_password_sha256.clone(); }
        s
    }

    pub fn save(&self, state: &Path) -> std::io::Result<()> {
        let body = serde_json::to_vec_pretty(self).unwrap_or_default();
        atomic_write(&Self::file(state), &body, 0o600)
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

    pub fn is_alist(&self) -> bool {
        self.resource_mode.eq_ignore_ascii_case("alist") && !self.alist_url.trim().is_empty()
    }

    /// Build a 302 redirect target for a resource path served under `/tv/...`.
    pub fn alist_redirect(&self, subdir: &str, name: &str) -> Option<String> {
        if !self.is_alist() || !crate::util::path_safe_name(name) { return None; }
        let root = self.alist_url.trim().trim_end_matches('/');
        let path = self.alist_path.trim().trim_matches('/');
        let mut out = root.to_string();
        if !out.contains("/d/") && !path.is_empty() {
            out.push_str("/d/");
            out.push_str(path);
        }
        if !subdir.is_empty() {
            out.push('/');
            out.push_str(subdir.trim_matches('/'));
        }
        out.push('/');
        out.push_str(name);
        Some(out)
    }
}

fn normalize_base(raw: &str) -> String {
    let mut s = raw.trim().trim_end_matches('/').to_string();
    if !s.ends_with("/tv") { s.push_str("/tv"); }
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
    for key in ["public_base_url", "apk_bake_url", "alist_url"] {
        let value = match key { "public_base_url" => &s.public_base_url, "apk_bake_url" => &s.apk_bake_url, _ => &s.alist_url };
        let value = value.trim();
        if !value.is_empty() && !(value.starts_with("http://") || value.starts_with("https://")) {
            return Err(format!("{key} 须以 http:// 或 https:// 开头"));
        }
    }
    if s.resource_mode != "local" && s.resource_mode != "alist" { return Err("资源模式仅支持 local 或 alist".into()); }
    Ok(())
}
