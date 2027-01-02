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
    /// Empty = serve from the shared folder. Otherwise use only external catalogs and files
    /// (Alist / tvbox-repo style). Multiple roots may be separated by newline, comma or semicolon.
    pub external_resource_url: String,
    /// Optional external download location. In local resource mode this redirects
    /// downloads to `{apk_download_base_url}/gentv-tv.apk`, `.../gentv-phone.apk` and
    /// `.../<release>.apk` for client update packages. Multiple roots supported.
    pub apk_download_base_url: String,
    /// Time window (seconds) during which identical external resource paths always get
    /// the same 302 target; 0 = default 300s. Selection rotates between windows.
    pub external_resource_sticky_sec: u64,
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
            external_resource_sticky_sec: 300,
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

    pub fn load_file(path: &Path) -> std::io::Result<Self> {
        use std::io::{Error, ErrorKind};
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        let mut s: Self = serde_json::from_slice(&bytes).map_err(|e| {
            Error::new(ErrorKind::InvalidData,
                format!("invalid settings.json at line {}, column {}", e.line(), e.column()))
        })?;
        if s.official_api.is_empty() { s.official_api = Self::default().official_api; }
        if s.report_user.is_empty() { s.report_user = Self::default().report_user; }
        validate(&s).map_err(|e| Error::new(ErrorKind::InvalidData, e))?;
        Ok(s)
    }

    // The installer supplies wizard fields only once. Runtime settings always come from disk.
    pub fn from_wizard(field: impl Fn(&str) -> String) -> Result<Self, String> {
        let mut s = Self::default();
        let port = field("wizard_port");
        if !port.trim().is_empty() {
            s.port = port.trim().parse().map_err(|_| "端口须为 1-65535")?;
        }
        for (key, dest) in [
            ("wizard_protocol", &mut s.protocol),
            ("wizard_host", &mut s.host),
            ("wizard_public_base_url", &mut s.public_base_url),
            ("wizard_data_dir", &mut s.data_dir),
            ("wizard_official_api", &mut s.official_api),
            ("wizard_external_resource_url", &mut s.external_resource_url),
        ] {
            let value = field(key);
            if !value.trim().is_empty() { *dest = value.trim().to_string(); }
        }
        validate(&s)?;
        Ok(s)
    }

    pub fn save(&self, state: &Path) -> std::io::Result<()> {
        let body = serde_json::to_vec_pretty(self)?;
        atomic_write(&Self::file(state), &body, 0o600)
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
        let primary = self.official_api.trim();
        let primary = if primary.is_empty() { Self::default().official_api } else { primary.to_owned() };
        for raw in [primary.as_str(), self.official_api_2.trim()] {
            if raw.is_empty() { continue; }
            let root = format!("{}/", raw.trim_end_matches('/'));
            if !out.contains(&root) { out.push(root); }
        }
        out
    }

    pub fn external_enabled(&self) -> bool { !self.external_resource_url.trim().is_empty() }

    /// Only the separately configured public API may back up live resources.
    /// The official sync endpoints are never implicit fallbacks.
    pub fn backup_api(&self) -> Option<String> {
        if self.public_base_url_2.trim().is_empty() { return None; }
        let base = normalize_base(self.public_base_url_2.trim());
        (base != self.public_base_url() && base != self.api_base()).then_some(base)
    }

    /// Configured external resource roots (newline / comma / semicolon separated).
    pub fn external_roots(&self) -> Vec<String> { split_roots(&self.external_resource_url) }

    pub fn external_downloads(&self) -> bool {
        self.external_enabled() || !self.apk_download_base_url.trim().is_empty()
    }

    /// Configured external APK download roots.
    pub fn apk_download_roots(&self) -> Vec<String> { split_roots(&self.apk_download_base_url) }

    /// Effective 302 stickiness window in seconds (default 300s, max 24h).
    pub fn sticky_window_sec(&self) -> u64 {
        if self.external_resource_sticky_sec == 0 { 300 } else { self.external_resource_sticky_sec.min(86400) }
    }

    /// Stable root selection for `key` within a time window. Identical requests
    /// receive the same 302 target throughout the window; the selection rotates
    /// deterministically when the window advances so multiple mirrors share load.
    pub fn sticky_root<'a>(roots: &'a [String], key: &str, now_sec: i64, window_sec: u64) -> Option<&'a str> {
        if roots.is_empty() { return None; }
        let window = (now_sec.max(0) as u64) / window_sec.max(1);
        let idx = (fnv1a(key).wrapping_add(window) as usize) % roots.len();
        Some(roots[idx].as_str())
    }

    /// When an external resource URL is configured, redirect resource requests there
    /// instead of serving from the shared folder (tvbox-repo / Alist 302 style).
    pub fn external_redirect(&self, subdir: &str, name: &str) -> Option<String> {
        self.external_redirect_at(subdir, name, crate::util::now_sec())
    }

    /// Same as `external_redirect`, with an explicit clock for deterministic testing.
    pub fn external_redirect_at(&self, subdir: &str, name: &str, now_sec: i64) -> Option<String> {
        let subdir = subdir.trim_matches('/');
        let allowed = ["wallpapers", "extensions", "releases", "app-icons"];
        let index = name == "index.json" && matches!(subdir, "" | "extension-mirror");
        if !crate::util::path_safe_name(name) || (!index && !allowed.contains(&subdir))
            || matches!(name, "." | "..") || name.contains(['?', '#', '%']) { return None; }
        let roots = self.external_roots();
        let root = Self::sticky_root(&roots, &format!("{subdir}/{name}"),
            now_sec, self.sticky_window_sec())?;
        let mut out = root.to_string();
        if !subdir.is_empty() {
            out.push('/');
            out.push_str(subdir);
        }
        out.push('/');
        out.push_str(name);
        Some(out)
    }

    /// Primary external APK download root (302 mode), or `None` to serve locally.
    pub fn apk_download_base(&self) -> Option<String> {
        self.apk_download_roots().into_iter().next()
    }

    /// 302 target for a client update package (`/tv/releases/<name>`) when the APK
    /// download address is external — the same source the public download page uses.
    pub fn apk_download_redirect(&self, name: &str) -> Option<String> {
        self.apk_download_redirect_at(name, crate::util::now_sec())
    }

    /// Same as `apk_download_redirect`, with an explicit clock for deterministic testing.
    pub fn apk_download_redirect_at(&self, name: &str, now_sec: i64) -> Option<String> {
        if !crate::util::path_safe_name(name) { return None; }
        let roots = self.apk_download_roots();
        let base = Self::sticky_root(&roots, &format!("apk/{name}"),
            now_sec, self.sticky_window_sec())?;
        Some(format!("{base}/{name}"))
    }
}

fn split_roots(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split(|c: char| c == '\n' || c == ',' || c == ';') {
        let root = part.trim().trim_end_matches('/').to_string();
        if !root.is_empty() && (root.starts_with("http://") || root.starts_with("https://"))
            && !out.contains(&root) {
            out.push(root);
        }
    }
    out
}

fn fnv1a(value: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in value.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn normalize_base(raw: &str) -> String {
    let mut s = raw.trim().trim_end_matches('/').to_string();
    if !s.ends_with("/tv") && !s.contains("/tv/") { s.push_str("/tv"); }
    s.push('/');
    s
}

fn http_url(value: &str) -> bool {
    (value.starts_with("https://") || value.starts_with("http://"))
        && !value.chars().any(char::is_whitespace)
        && url::Url::parse(value).is_ok_and(|u| u.has_host())
}

pub fn validate(s: &Settings) -> Result<(), String> {
    if s.protocol != "http" && s.protocol != "https" { return Err("协议仅支持 http 或 https".into()); }
    if s.port == 0 { return Err("端口须为 1-65535".into()); }
    let host = s.host.trim();
    let ipv6 = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(host);
    if ipv6.parse::<std::net::Ipv6Addr>().is_err()
        && (host.is_empty() || host.contains([':', '/', '\\', '@', '#', '?', '[', ']'])
            || host.chars().any(char::is_whitespace) || url::Host::parse(host).is_err()) {
        return Err("服务器地址应为 IP 或域名，不含协议和端口".into());
    }
    for (key, value) in [
        ("public_base_url", &s.public_base_url),
        ("public_base_url_2", &s.public_base_url_2),
        ("apk_bake_url", &s.apk_bake_url),
        ("official_api", &s.official_api),
        ("official_api_2", &s.official_api_2),
        ("proxy_url", &s.proxy_url),
    ] {
        let value = value.trim();
        if !value.is_empty() && !http_url(value) {
            return Err(format!("{key} 须为有效的 http:// 或 https:// 地址"));
        }
    }
    for (key, raw) in [
        ("external_resource_url", &s.external_resource_url),
        ("apk_download_base_url", &s.apk_download_base_url),
    ] {
        for part in raw.split(|c: char| c == '\n' || c == ',' || c == ';') {
            let root = part.trim();
            if !root.is_empty() && !http_url(root) {
                return Err(format!("{key} 须为有效的 http:// 或 https:// 地址"));
            }
        }
    }
    if !s.apk_download_base_url.trim().is_empty() && (s.apk_download_roots().is_empty()
        || s.apk_download_roots().iter().any(|root| url::Url::parse(root).map_or(true, |url|
            url.path().to_ascii_lowercase().ends_with(".apk") || url.query().is_some() || url.fragment().is_some()
            || !url.username().is_empty() || url.password().is_some()))) {
        return Err("请填写 APK 所在目录的直链，不含文件名、凭据、查询参数和片段".into());
    }
    if s.external_enabled() && s.external_roots().is_empty() {
        return Err("请填写有效的外部资源地址，或清空以使用本地目录".into());
    }
    if s.external_resource_sticky_sec > 86400 {
        return Err("302 粘性窗口不能超过 86400 秒".into());
    }
    Ok(())
}
