use crate::config::Config;
use crate::settings::Settings;
use crate::util::atomic_write;
use serde::Serialize;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
/// Idle read timeout: a stalled connection fails in 25s instead of hanging the sync forever.
const READ_TIMEOUT: Duration = Duration::from_secs(25);
const JSON_TIMEOUT: Duration = Duration::from_secs(45);
const TIMEOUT: Duration = Duration::from_secs(600);
const MAX_LOG_LINES: usize = 24;
const MAX_JSON: usize = 8 * 1024 * 1024;
const MAX_MEDIA: usize = 120 * 1024 * 1024;
const MAX_APK: usize = 300 * 1024 * 1024;
const MAX_IMAGE: usize = 8 * 1024 * 1024;
/// Bounded parallelism avoids a single slow host stalling the whole sync.
const DOWNLOAD_WORKERS: usize = 8;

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
    /// Currently active upstream official API root.
    pub api: String,
    /// Recent progress and failure reasons shown in the admin console.
    pub logs: Vec<String>,
}

impl Default for SyncStatus {
    fn default() -> Self {
        Self { running: false, phase: "idle".into(), percent: 0, message: "空闲".into(),
               files: 0, bytes: 0, errors: 0, updated_at: 0, api: String::new(), logs: Vec::new() }
    }
}

#[derive(Clone, Default)]
pub struct SyncJob {
    status: Arc<Mutex<SyncStatus>>,
    cancel: Arc<AtomicBool>,
}

impl SyncJob {
    pub fn status(&self) -> SyncStatus {
        self.status.lock().map(|s| s.clone()).unwrap_or_default()
    }
    fn set(&self, mut f: impl FnMut(&mut SyncStatus)) {
        if let Ok(mut s) = self.status.lock() {
            f(&mut s);
            s.percent = s.percent.clamp(0, 100);
            s.updated_at = chrono::Utc::now().timestamp_millis();
        }
    }
    pub fn log(&self, msg: String) {
        if let Ok(mut s) = self.status.lock() {
            s.logs.push(msg);
            let n = s.logs.len();
            if n > MAX_LOG_LINES { s.logs.drain(0..n - MAX_LOG_LINES); }
            s.updated_at = chrono::Utc::now().timestamp_millis();
        }
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.log("正在停止同步…".into());
    }
    fn cancelled(&self) -> bool { self.cancel.load(Ordering::Relaxed) }
    pub fn start(&self, cfg: Config, settings: Settings) -> Result<(), String> {
        {
            let mut guard = self.status.lock().map_err(|_| "同步状态不可用".to_string())?;
            if guard.running { return Err("正在同步官方资源，请稍后重试".into()); }
            *guard = SyncStatus { running: true, phase: "queue".into(), percent: 0,
                message: "准备同步…".into(), api: settings.official_root(),
                updated_at: chrono::Utc::now().timestamp_millis(), ..Default::default() };
        }
        self.cancel.store(false, Ordering::Relaxed);
        let job = self.clone();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()
                .map_err(|e| e.to_string());
            let result = match rt {
                Ok(rt) => rt.block_on(sync_all(&cfg, &settings, &job)),
                Err(e) => Err(e),
            };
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
            let summary = job.status().message;
            job.log(summary);
        });
        Ok(())
    }
}

fn client(proxy: &str, timeout: Duration) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .timeout(timeout)
        .pool_max_idle_per_host(DOWNLOAD_WORKERS * 2)
        .tcp_nodelay(true)
        .user_agent("GenTV-Sync/1.0");
    if !proxy.trim().is_empty() {
        builder = builder.proxy(reqwest::Proxy::all(proxy.trim()).map_err(|e| format!("代理地址无效：{e}"))?);
    }
    builder.build().map_err(|e| e.to_string())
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

async fn fetch_json(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    let body = client.get(url).send().await
        .map_err(|e| format!("{url}: {}", err_chain(&e)))?
        .error_for_status().map_err(|e| format!("{url}: {e}"))?
        .bytes().await.map_err(|e| format!("{url}: {}", err_chain(&e)))?;
    if body.len() > MAX_JSON { return Err(format!("{url}: 响应过大")); }
    serde_json::from_slice(&body).map_err(|e| format!("{url}: JSON 无效: {e}"))
}

/// Try each official API root in order and require the expected JSON structure,
/// so a 200 OK from a captive portal / wrong server is never accepted.
async fn fetch_manifest(
    client: &reqwest::Client, roots: &[String], path: &str,
    expected: &[&str], job: &SyncJob,
) -> Result<(String, Value), String> {
    let mut last = String::new();
    for root in roots {
        if job.cancelled() { return Err("同步已取消".into()); }
        let url = format!("{root}{path}");
        match fetch_json(client, &url).await {
            Ok(value) => {
                let valid = value.is_object()
                    && (expected.is_empty() || expected.iter().any(|key| value.get(key).is_some()));
                if !valid {
                    last = format!("{url}: 响应不是有效的 GenTV API 数据（缺少 {}）", expected.join("/"));
                    job.log(last.clone());
                    continue;
                }
                if root != &roots[0] { job.log(format!("主官方 API 不可用，已切换备用：{root}")); }
                job.set(|s| s.api = root.clone());
                return Ok((root.clone(), value));
            }
            Err(e) => { last = e; job.log(last.clone()); }
        }
    }
    Err(last)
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

#[derive(Default)]
struct Counter { files: usize, bytes: u64, errors: usize }

#[derive(Clone)]
struct DownloadTask { url: String, path: PathBuf, limit: usize }

/// Stream one URL to `path` (via a `.part` file) without buffering the whole body in memory.
async fn fetch_to_file(client: &reqwest::Client, url: &str, path: &Path, limit: usize) -> Result<u64, String> {
    let mut resp = client.get(url).send().await.map_err(|e| err_chain(&e))?;
    let status = resp.status();
    if !status.is_success() { return Err(format!("HTTP {status}")); }
    if let Some(len) = resp.content_length() {
        if len > limit as u64 { return Err(format!("文件过大（{len} 字节）")); }
    }
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("download");
    let tmp = path.with_file_name(format!(".{name}.part"));
    let mut file = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    let mut total: u64 = 0;
    loop {
        let chunk = match resp.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(e) => { drop(file); let _ = std::fs::remove_file(&tmp); return Err(format!("读取超时或中断: {}", err_chain(&e))); }
        };
        total += chunk.len() as u64;
        if total > limit as u64 {
            drop(file); let _ = std::fs::remove_file(&tmp);
            return Err("文件超过大小上限".into());
        }
        if let Err(e) = file.write_all(&chunk) {
            drop(file); let _ = std::fs::remove_file(&tmp);
            return Err(e.to_string());
        }
    }
    drop(file);
    if total == 0 { let _ = std::fs::remove_file(&tmp); return Err("空响应".into()); }
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(total)
}

async fn download_one(
    client: &reqwest::Client, task: &DownloadTask, counter: &Arc<Mutex<Counter>>, job: &SyncJob,
) {
    if matches!(crate::util::regular_size(&task.path), Ok(n) if n > 0 && n <= task.limit as u64) {
        counter.lock().map(|mut c| c.files += 1).ok();
        return;
    }
    let mut last = String::new();
    for attempt in 0..2 {
        if job.cancelled() { return; }
        match fetch_to_file(client, &task.url, &task.path, task.limit).await {
            Ok(bytes) => {
                if let Ok(mut c) = counter.lock() { c.files += 1; c.bytes += bytes; }
                return;
            }
            Err(e) => {
                last = e;
                if attempt == 0 { tokio::time::sleep(Duration::from_secs(1)).await; }
            }
        }
    }
    counter.lock().map(|mut c| c.errors += 1).ok();
    job.log(format!("下载失败 {}: {last}", task.url));
}

/// Download many files with bounded concurrency and live progress reporting.
async fn download_all(
    client: &reqwest::Client, tasks: Vec<DownloadTask>,
    phase: &str, pct_from: i32, pct_to: i32, counter: &Arc<Mutex<Counter>>, job: &SyncJob,
) {
    let total = tasks.len();
    if total == 0 { return; }
    job.set(|s| { s.phase = phase.into(); s.percent = pct_from; s.message = format!("{phase} 0/{total}…"); });
    let done = Arc::new(AtomicUsize::new(0));
    let permit = Arc::new(tokio::sync::Semaphore::new(DOWNLOAD_WORKERS));
    let mut set = tokio::task::JoinSet::new();
    for task in tasks {
        if job.cancelled() { break; }
        let client = client.clone();
        let counter = counter.clone();
        let job = job.clone();
        let done = done.clone();
        let permit = permit.clone();
        let phase = phase.to_string();
        set.spawn(async move {
            let _guard = permit.acquire_owned().await;
            download_one(&client, &task, &counter, &job).await;
            let n = done.fetch_add(1, Ordering::Relaxed) + 1;
            if n % 3 == 0 || n == total {
                let name = task.path.file_name().and_then(|s| s.to_str()).unwrap_or("");
                job.set(|s| {
                    s.phase = phase.clone();
                    s.percent = pct_from + ((pct_to - pct_from) * n as i32 / total as i32);
                    s.message = format!("{phase} {n}/{total} · {name}");
                });
            }
        });
    }
    while set.join_next().await.is_some() {}
}

fn save_json(path: &Path, value: &Value) {
    if let Some(parent) = path.parent() { let _ = std::fs::create_dir_all(parent); }
    let _ = atomic_write(path, &serde_json::to_vec_pretty(value).unwrap_or_default(), 0o644);
}

async fn sync_all(cfg: &Config, settings: &Settings, job: &SyncJob) -> Result<(usize, u64, usize), String> {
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
    let roots = settings.official_roots();
    let base = settings.public_base_url();
    let download_client = client(&settings.proxy_url, TIMEOUT)?;
    let json_client = client(&settings.proxy_url, JSON_TIMEOUT)?;
    let counter = Arc::new(Mutex::new(Counter::default()));
    job.log(format!("开始从官方 API 同步：{}", roots.join(" / ")));
    let mut seen = std::collections::HashSet::new();

    // 1. Wallpapers (catalog + rotation)
    job.set(|s| { s.phase = "wallpaper".into(); s.percent = 3; s.message = "读取壁纸目录…".into(); });
    let mut wallpaper_urls: Vec<String> = Vec::new();
    for (path, expected, keys) in [
        ("wallpaper?view=catalog", &["categories"][..], &["path", "preview"][..]),
        ("wallpaper", &["wallpapers"][..], &["url"][..]),
    ] {
        match fetch_manifest(&json_client, &roots, path, expected, job).await {
            Ok((api, value)) => {
                if let Some(groups) = value.get("categories").and_then(Value::as_array) {
                    for group in groups {
                        for item in group.get("items").and_then(Value::as_array).into_iter().flatten() {
                            for key in keys {
                                if let Some(u) = item.get(key).and_then(Value::as_str) {
                                    if let Some(full) = resolve_url(&api, u) { wallpaper_urls.push(full); }
                                }
                            }
                        }
                    }
                }
                if let Some(list) = value.get("wallpapers").and_then(Value::as_array) {
                    for item in list {
                        for key in keys {
                            if let Some(u) = item.get(key).and_then(Value::as_str) {
                                if let Some(full) = resolve_url(&api, u) { wallpaper_urls.push(full); }
                            }
                        }
                    }
                }
            }
            Err(e) => { counter.lock().map(|mut c| c.errors += 1).ok(); job.log(format!("获取壁纸目录失败: {e}")); }
        }
    }
    let mut tasks = Vec::new();
    for url in wallpaper_urls {
        if let Some(name) = basename(&url) {
            let path = cfg.media.join(&name);
            if seen.insert(path.clone()) { tasks.push(DownloadTask { url, path, limit: MAX_MEDIA }); }
        }
    }
    download_all(&download_client, tasks, "下载壁纸", 5, 30, &counter, job).await;
    if job.cancelled() { return Err("同步已取消".into()); }

    // 2. Gen Extensions catalogue, screenshots, icons and APKs
    job.set(|s| { s.phase = "extensions".into(); s.percent = 30; s.message = "同步 Gen 扩展目录…".into(); });
    let (api, raw_ext) = fetch_manifest(&json_client, &roots, "extensions", &["extensions"], job).await
        .map_err(|e| format!("获取 Gen 扩展目录失败: {e}"))?;
    save_json(&cfg.extensions.join("catalog_raw.json"), &raw_ext);
    let entries = raw_ext.get("extensions").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut transformed = Vec::new();
    let mut ext_tasks: Vec<DownloadTask> = Vec::new();
    let mut push_task = |url: String, path: PathBuf, limit: usize| {
        if seen.insert(path.clone()) { ext_tasks.push(DownloadTask { url, path, limit }); }
    };
    for raw in &entries {
        let mut out = raw.clone();
        if let Some(icon) = raw.get("icon").and_then(Value::as_str) {
            if let (Some(full), Some(name)) = (resolve_url(&api, icon), basename(icon)) {
                push_task(full, cfg.extensions.join(&name), MAX_IMAGE);
                out["icon"] = json!(name);
            }
        }
        if let Some(shots) = raw.get("screenshots").and_then(Value::as_array) {
            let mut fixed = Vec::new();
            for shot in shots {
                let mut item = shot.clone();
                if let Some(url) = shot.get("url").and_then(Value::as_str) {
                    if let (Some(full), Some(name)) = (resolve_url(&api, url), basename(url)) {
                        push_task(full, cfg.extensions.join(&name), MAX_IMAGE);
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
                if let (Some(full), Some(name)) = (resolve_url(&api, url), basename(url)) {
                    push_task(full, cfg.releases_dir().join(&name), MAX_APK);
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
    download_all(&download_client, ext_tasks, "同步扩展资源", 32, 70, &counter, job).await;
    save_json(&cfg.extensions.join("catalog.json"), &json!({"extensions": transformed}));
    let mirror = cfg.mirror_dir();
    std::fs::create_dir_all(&mirror).ok();
    save_json(&mirror.join("index.json"), &json!({}));
    if job.cancelled() { return Err("同步已取消".into()); }

    // 3. App icon mirror
    job.set(|s| { s.phase = "app-icons".into(); s.percent = 70; s.message = "同步应用图标目录…".into(); });
    match fetch_manifest(&json_client, &roots, "app-icons", &["icons"], job).await {
        Ok((icon_api, icons)) => {
            let list = icons.get("icons").and_then(Value::as_array).cloned().unwrap_or_default();
            let mut icon_tasks = Vec::new();
            let mut icon_entries = Vec::new();
            for row in list {
                let Some(url) = row.get("url").and_then(Value::as_str) else { continue; };
                let Some(name) = basename(url) else { continue; };
                let Some(full) = resolve_url(&icon_api, url) else { continue; };
                let target = cfg.app_icons_dir().join("files").join(&name);
                if seen.insert(target.clone()) {
                    icon_tasks.push(DownloadTask { url: full, path: target, limit: MAX_IMAGE });
                }
                icon_entries.push(json!({
                    "package": row.get("package").and_then(Value::as_str).unwrap_or(""),
                    "file": name,
                    "sha256": name.rsplit('.').next().unwrap_or(""),
                    "width": row.get("width").and_then(Value::as_i64).unwrap_or(640),
                    "height": row.get("height").and_then(Value::as_i64).unwrap_or(360),
                    "source": url,
                }));
            }
            download_all(&download_client, icon_tasks, "同步应用图标", 72, 88, &counter, job).await;
            save_json(&cfg.app_icons_dir().join("index.json"), &json!({"source": icon_api, "icons": icon_entries}));
        }
        Err(e) => {
            counter.lock().map(|mut c| c.errors += 1).ok();
            job.log(format!("获取应用图标目录失败: {e}"));
        }
    }
    if job.cancelled() { return Err("同步已取消".into()); }

    // 4. Update manifests and release APKs
    job.set(|s| { s.phase = "updates".into(); s.percent = 88; s.message = "同步更新清单…".into(); });
    let mut update_tasks = Vec::new();
    for (platform, file, url_key) in [
        ("tv", "update.json", "url"),
        ("mobile", "update-mobile.json", "apk_url"),
    ] {
        match fetch_manifest(&json_client, &roots, &format!("update?platform={platform}"), &["versionCode"], job).await {
            Ok((_, mut value)) => {
                if let Some(url) = value.get(url_key).and_then(Value::as_str).map(|s| s.to_string()) {
                    if let Some(name) = basename(&url) {
                        let path = cfg.releases_dir().join(&name);
                        if seen.insert(path.clone()) {
                            update_tasks.push(DownloadTask { url, path, limit: MAX_APK });
                        }
                        value[url_key] = json!(format!("{}releases/{}", base, name));
                    }
                }
                save_json(&cfg.state.join(file), &value);
            }
            Err(e) => {
                counter.lock().map(|mut c| c.errors += 1).ok();
                job.log(format!("获取 {platform} 更新清单失败: {e}"));
            }
        }
    }
    download_all(&download_client, update_tasks, "同步更新包", 90, 99, &counter, job).await;
    let c = counter.lock().map(|c| (c.files, c.bytes, c.errors)).unwrap_or_default();
    Ok(c)
}

fn resolve_url(api: &str, raw: &str) -> Option<String> {
    if raw.starts_with("http://") || raw.starts_with("https://") { return Some(raw.to_string()); }
    let clean = raw.trim_start_matches('/');
    if clean.is_empty() { return None; }
    Some(format!("{api}{clean}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn serve_once(body: &'static str) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(), body
            );
            let _ = stream.write_all(reply.as_bytes());
        });
        format!("http://{addr}/tv/")
    }

    #[test]
    fn manifest_failover_rejects_wrong_200_and_uses_backup() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let bad = serve_once(r#"{"message":"wrong server returning 200"}"#);
            let good = serve_once(r#"{"extensions":[]}"#);
            let roots = vec![bad, good.clone()];
            let job = SyncJob::default();
            let client = client("", JSON_TIMEOUT).unwrap();
            let (used, value) = fetch_manifest(&client, &roots, "extensions", &["extensions"], &job).await.unwrap();
            assert_eq!(used, good);
            assert_eq!(value["extensions"].as_array().unwrap().len(), 0);
            assert!(job.status().logs.iter().any(|l| l.contains("不是有效的 GenTV API")));
        });
    }
}
