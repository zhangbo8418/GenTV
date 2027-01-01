use crate::config::Config;
use crate::settings::Settings;
use crate::util::atomic_write;
use serde::Serialize;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const TIMEOUT: Duration = Duration::from_secs(600);
const USER_AGENT: &str = "GenTV-Sync/1.0";
const MAX_LOG_LINES: usize = 12;
const MAX_JSON: usize = 8 * 1024 * 1024;
const MAX_MEDIA: usize = 120 * 1024 * 1024;
const MAX_APK: usize = 300 * 1024 * 1024;
const MAX_IMAGE: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, Serialize)]
pub struct SyncStatus {
    pub running: bool,
    pub phase: String,
    pub percent: i32,
    pub message: String,
    pub files: usize,
    pub bytes: u64,
    pub errors: usize,
    pub updated_at: i64,
    /// Most recent failure reasons (URL + error) so the admin console can show why a sync failed.
    pub logs: Vec<String>,
}

impl Default for SyncStatus {
    fn default() -> Self {
        Self { running: false, phase: "idle".into(), percent: 0, message: "空闲".into(),
               files: 0, bytes: 0, errors: 0, updated_at: 0, logs: Vec::new() }
    }
}

#[derive(Clone, Default)]
pub struct SyncJob(Arc<Mutex<SyncStatus>>);

impl SyncJob {
    pub fn status(&self) -> SyncStatus {
        self.0.lock().map(|s| s.clone()).unwrap_or_default()
    }
    fn set(&self, mut f: impl FnMut(&mut SyncStatus)) {
        if let Ok(mut s) = self.0.lock() {
            f(&mut s);
            s.percent = s.percent.clamp(0, 100);
            s.updated_at = chrono::Utc::now().timestamp_millis();
        }
    }
    pub fn log(&self, msg: String) {
        if let Ok(mut s) = self.0.lock() {
            s.logs.push(msg);
            let n = s.logs.len();
            if n > MAX_LOG_LINES { s.logs.drain(0..n - MAX_LOG_LINES); }
            s.updated_at = chrono::Utc::now().timestamp_millis();
        }
    }
    pub fn start(&self, cfg: Config, settings: Settings) -> Result<(), String> {
        {
            let mut guard = self.0.lock().map_err(|_| "同步状态不可用".to_string())?;
            if guard.running { return Err("正在同步官方资源，请稍后重试".into()); }
            *guard = SyncStatus { running: true, phase: "queue".into(), percent: 0,
                message: "准备同步…".into(), updated_at: chrono::Utc::now().timestamp_millis(), ..Default::default() };
        }
        let job = self.clone();
        std::thread::spawn(move || {
            let result = sync_all(&cfg, &settings, &job);
            job.set(|s| {
                s.running = false;
                match &result {
                    Ok((files, bytes, errors)) => {
                        s.percent = 100; s.files = *files; s.bytes = *bytes; s.errors = *errors;
                        if *files == 0 && *errors > 0 {
                            s.phase = "error".into();
                            s.message = format!("同步失败：{errors} 个请求全部失败，请查看错误日志（官方 API 无法访问或地址填写错误）");
                        } else {
                            s.phase = "done".into();
                            s.message = format!("同步完成：{files} 个文件，{:.1} MB，{errors} 个失败", *bytes as f64 / 1048576.0);
                        }
                    }
                    Err(e) => { s.phase = "error".into(); s.message = e.clone(); }
                }
            });
        });
        Ok(())
    }
}

fn client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(TIMEOUT)
        .build()
        .map_err(|e| e.to_string())
}

/// Flatten an error's source chain ("error sending request: dns error: failed to lookup address").
fn err_chain(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut src = e.source();
    while let Some(s) = src {
        let text = s.to_string();
        if !out.contains(&text) { out.push_str(": "); out.push_str(&text); }
        src = s.source();
    }
    out
}

fn fetch_json(client: &reqwest::blocking::Client, url: &str) -> Result<Value, String> {
    let body = client.get(url).header("User-Agent", USER_AGENT)
        .send().map_err(|e| format!("{url}: {}", err_chain(&e)))?
        .error_for_status().map_err(|e| format!("{url}: {e}"))?
        .bytes().map_err(|e| e.to_string())?;
    if body.len() > MAX_JSON { return Err(format!("{url}: 响应过大")); }
    serde_json::from_slice(&body).map_err(|e| format!("{url}: JSON 无效: {e}"))
}

fn basename(url: &str) -> Option<String> {
    let path = url.split('?').next().unwrap_or(url).trim_end_matches('/');
    let name = path.rsplit('/').next()?;
    let name = percent_decode(name);
    crate::util::path_safe_name(&name).then_some(name)
}

fn percent_decode(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(v) = u8::from_str_radix(hex, 16) { out.push(v); i += 3; continue; }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

struct Counter { files: usize, bytes: u64, errors: usize }

/// Stream one URL to `path` (via a `.part` file) without buffering the whole body in memory.
fn fetch_to_file(client: &reqwest::blocking::Client, url: &str, path: &Path, limit: usize) -> Result<u64, String> {
    let mut resp = client.get(url).header("User-Agent", USER_AGENT).send().map_err(|e| err_chain(&e))?;
    let status = resp.status();
    if !status.is_success() { return Err(format!("HTTP {status}")); }
    if let Some(len) = resp.content_length() {
        if len > limit as u64 { return Err(format!("文件过大（{len} 字节）")); }
    }
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("download");
    let tmp = path.with_file_name(format!(".{name}.part"));
    let mut file = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = match resp.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => { drop(file); let _ = std::fs::remove_file(&tmp); return Err(e.to_string()); }
        };
        total += n as u64;
        if total > limit as u64 {
            drop(file); let _ = std::fs::remove_file(&tmp);
            return Err("文件超过大小上限".into());
        }
        if let Err(e) = file.write_all(&buf[..n]) {
            drop(file); let _ = std::fs::remove_file(&tmp);
            return Err(e.to_string());
        }
    }
    drop(file);
    if total == 0 { let _ = std::fs::remove_file(&tmp); return Err("空响应".into()); }
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(total)
}

fn download(client: &reqwest::blocking::Client, url: &str, path: &Path, limit: usize, counter: &mut Counter, job: &SyncJob) {
    if matches!(crate::util::regular_size(path), Ok(n) if n > 0 && n <= limit as u64) {
        counter.files += 1;
        return;
    }
    let mut last = String::new();
    for attempt in 0..2 {
        match fetch_to_file(client, url, path, limit) {
            Ok(bytes) => { counter.files += 1; counter.bytes += bytes; return; }
            Err(e) => {
                last = e;
                if attempt == 0 { std::thread::sleep(Duration::from_secs(1)); }
            }
        }
    }
    counter.errors += 1;
    job.log(format!("下载失败 {url}: {last}"));
}

fn save_json(path: &Path, value: &Value) {
    if let Some(parent) = path.parent() { let _ = std::fs::create_dir_all(parent); }
    let _ = atomic_write(path, &serde_json::to_vec_pretty(value).unwrap_or_default(), 0o644);
}

fn sync_all(cfg: &Config, settings: &Settings, job: &SyncJob) -> Result<(usize, u64, usize), String> {
    let mut cfg = cfg.clone();
    if !settings.data_dir.trim().is_empty() {
        let root = PathBuf::from(settings.data_dir.trim());
        cfg.shared_root = Some(root.clone());
        cfg.media = root.join("wallpapers");
        cfg.extensions = root.join("extensions");
        cfg.state = root.join("state");
    }
    for dir in [&cfg.media, &cfg.extensions, &cfg.state, &cfg.releases_dir(), &cfg.app_icons_dir().join("files")] {
        std::fs::create_dir_all(dir).map_err(|e| format!("无法创建目录 {}: {e}", dir.display()))?;
    }
    let api = settings.official_root();
    let base = settings.public_base_url();
    let client = client()?;
    let mut counter = Counter { files: 0, bytes: 0, errors: 0 };

    // 1. Wallpapers (catalog + rotation)
    job.set(|s| { s.phase = "wallpaper".into(); s.percent = 5; s.message = "同步壁纸目录…".into(); });
    let mut wallpaper_urls: Vec<String> = Vec::new();
    let catalog_url = format!("{api}wallpaper?view=catalog");
    match fetch_json(&client, &catalog_url) {
        Ok(catalog) => {
            for group in catalog.get("categories").and_then(Value::as_array).into_iter().flatten() {
                for item in group.get("items").and_then(Value::as_array).into_iter().flatten() {
                    for key in ["path", "preview"] {
                        if let Some(u) = item.get(key).and_then(Value::as_str) {
                            if let Some(full) = resolve_url(&api, u) { wallpaper_urls.push(full); }
                        }
                    }
                }
            }
        }
        Err(e) => { counter.errors += 1; job.log(format!("获取壁纸目录失败: {e}")); }
    }
    let rotation_url = format!("{api}wallpaper");
    match fetch_json(&client, &rotation_url) {
        Ok(rotation) => {
            for item in rotation.get("wallpapers").and_then(Value::as_array).into_iter().flatten() {
                if let Some(u) = item.get("url").and_then(Value::as_str) {
                    if let Some(full) = resolve_url(&api, u) { wallpaper_urls.push(full); }
                }
            }
        }
        Err(e) => { counter.errors += 1; job.log(format!("获取壁纸轮播失败: {e}")); }
    }
    let total = wallpaper_urls.len().max(1);
    for (i, url) in wallpaper_urls.iter().enumerate() {
        if i % 10 == 0 {
            job.set(|s| { s.percent = 5 + (25 * i / total) as i32; s.message = format!("下载壁纸 {}/{}…", i + 1, total); });
        }
        if let Some(name) = basename(url) {
            download(&client, url, &cfg.media.join(&name), MAX_MEDIA, &mut counter, job);
        }
    }

    // 2. Gen Extensions catalogue, screenshots, icons and APKs
    job.set(|s| { s.phase = "extensions".into(); s.percent = 32; s.message = "同步 Gen 扩展目录…".into(); });
    let ext_url = format!("{api}extensions");
    let raw_ext = match fetch_json(&client, &ext_url) {
        Ok(v) => v,
        Err(e) => { job.log(format!("获取 Gen 扩展目录失败: {e}")); return Err(format!("获取 Gen 扩展目录失败: {e}")); }
    };
    save_json(&cfg.extensions.join("catalog_raw.json"), &raw_ext);
    let entries = raw_ext.get("extensions").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut transformed = Vec::new();
    for raw in &entries {
        let mut out = raw.clone();
        if let Some(icon) = raw.get("icon").and_then(Value::as_str) {
            if let Some(name) = basename(icon) {
                download(&client, icon, &cfg.extensions.join(&name), MAX_IMAGE, &mut counter, job);
                out["icon"] = json!(name);
            }
        }
        if let Some(shots) = raw.get("screenshots").and_then(Value::as_array) {
            let mut fixed = Vec::new();
            for shot in shots {
                let mut item = shot.clone();
                if let Some(url) = shot.get("url").and_then(Value::as_str) {
                    if let Some(name) = basename(url) {
                        download(&client, url, &cfg.extensions.join(&name), MAX_IMAGE, &mut counter, job);
                        item["file"] = json!(name);
                        item.as_object_mut().map(|m| m.remove("url"));
                    }
                }
                fixed.push(item);
            }
            out["screenshots"] = json!(fixed);
        }
        if let Some(apk) = raw.get("apk").and_then(Value::as_object) {
            if let Some(url) = apk.get("url").and_then(Value::as_str) {
                if let Some(name) = basename(url) {
                    download(&client, url, &cfg.releases_dir().join(&name), MAX_APK, &mut counter, job);
                    let mut fixed = apk.clone();
                    fixed["file"] = json!(name);
                    fixed.remove("url");
                    if let Some(cert) = fixed.remove("signingCertificateSha256") {
                        if out.get("signingCertificateSha256").is_none() { out["signingCertificateSha256"] = cert; }
                    }
                    out["apk"] = Value::Object(fixed);
                }
            }
        }
        if let Some(repo) = raw.get("repository").and_then(Value::as_object) {
            if let Some(full) = repo.get("fullName").and_then(Value::as_str) {
                out["repository"] = json!(full);
            }
        }
        out.as_object_mut().map(|m| m.remove("minHostVersion"));
        transformed.push(out);
    }
    save_json(&cfg.extensions.join("catalog.json"), &json!({"extensions": transformed}));
    let mirror = cfg.mirror_dir();
    std::fs::create_dir_all(&mirror).ok();
    save_json(&mirror.join("index.json"), &json!({}));

    // 3. App icon mirror
    job.set(|s| { s.phase = "app-icons".into(); s.percent = 72; s.message = "同步应用图标…".into(); });
    let mut icon_entries = Vec::new();
    if let Ok(icons) = fetch_json(&client, &format!("{api}app-icons")) {
        let list = icons.get("icons").and_then(Value::as_array).cloned().unwrap_or_default();
        for row in list {
            let Some(url) = row.get("url").and_then(Value::as_str) else { continue; };
            let Some(name) = basename(url) else { continue; };
            let target = cfg.app_icons_dir().join("files").join(&name);
            download(&client, url, &target, MAX_IMAGE, &mut counter, job);
            if crate::util::regular_size(&target).is_ok() {
                icon_entries.push(json!({
                    "package": row.get("package").and_then(Value::as_str).unwrap_or(""),
                    "file": name,
                    "sha256": name.rsplit('.').next().unwrap_or(""),
                    "width": row.get("width").and_then(Value::as_i64).unwrap_or(640),
                    "height": row.get("height").and_then(Value::as_i64).unwrap_or(360),
                    "source": url,
                }));
            }
        }
    } else {
        counter.errors += 1;
        job.log(format!("获取应用图标目录失败: {api}app-icons"));
    }
    save_json(&cfg.app_icons_dir().join("index.json"), &json!({"source": api, "icons": icon_entries}));

    // 4. Update manifests and release APKs
    job.set(|s| { s.phase = "updates".into(); s.percent = 90; s.message = "同步更新清单…".into(); });
    if let Ok(mut tv) = fetch_json(&client, &format!("{api}update?platform=tv")) {
        if let Some(url) = tv.get("url").and_then(Value::as_str).map(|s| s.to_string()) {
            if let Some(name) = basename(&url) {
                download(&client, &url, &cfg.releases_dir().join(&name), MAX_APK, &mut counter, job);
                tv["url"] = json!(format!("{}releases/{}", base, name));
            }
        }
        save_json(&cfg.state.join("update.json"), &tv);
    } else {
        counter.errors += 1;
        job.log(format!("获取 TV 更新清单失败: {api}update?platform=tv"));
    }
    if let Ok(mut mobile) = fetch_json(&client, &format!("{api}update?platform=mobile")) {
        if let Some(url) = mobile.get("apk_url").and_then(Value::as_str).map(|s| s.to_string()) {
            if let Some(name) = basename(&url) {
                download(&client, &url, &cfg.releases_dir().join(&name), MAX_APK, &mut counter, job);
                mobile["apk_url"] = json!(format!("{}releases/{}", base, name));
            }
        }
        save_json(&cfg.state.join("update-mobile.json"), &mobile);
    } else {
        counter.errors += 1;
        job.log(format!("获取手机端更新清单失败: {api}update?platform=mobile"));
    }

    Ok((counter.files, counter.bytes, counter.errors))
}

fn resolve_url(api: &str, raw: &str) -> Option<String> {
    if raw.starts_with("http://") || raw.starts_with("https://") { return Some(raw.to_string()); }
    let clean = raw.trim_start_matches('/');
    if clean.is_empty() { return None; }
    Some(format!("{api}{clean}"))
}
