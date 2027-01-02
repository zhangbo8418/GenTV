use crate::config::Config;
use crate::settings::Settings;
use crate::util::atomic_write;
use serde::Serialize;
use serde_json::{json, Value};
use std::io::Write;
use sha2::{Digest, Sha256};
#[cfg(test)]
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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

#[derive(Clone)]
pub struct SyncJob {
    status: Arc<Mutex<SyncStatus>>,
    cancel: tokio::sync::watch::Sender<bool>,
}

impl Default for SyncJob {
    fn default() -> Self {
        Self { status: Default::default(), cancel: tokio::sync::watch::channel(false).0 }
    }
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
        self.cancel.send_replace(true);
        self.log("正在停止同步…".into());
    }
    fn cancelled(&self) -> bool { *self.cancel.borrow() }
    pub fn start(&self, cfg: Config, settings: Settings) -> Result<(), String> {
        {
            let mut guard = self.status.lock().map_err(|_| "同步状态不可用".to_string())?;
            if guard.running { return Err("正在同步官方资源，请稍后重试".into()); }
            self.cancel.send_replace(false);
            *guard = SyncStatus { running: true, phase: "queue".into(), percent: 0,
                message: "准备同步…".into(), api: settings.official_root(),
                updated_at: chrono::Utc::now().timestamp_millis(), ..Default::default() };
        }
        let job = self.clone();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()
                    .map_err(|e| e.to_string())?;
                rt.block_on(async {
                    // Drop all requests (including idle sockets) and their temporary files on stop.
                    let mut stop = job.cancel.subscribe();
                    tokio::select! {
                        biased;
                        _ = stop.wait_for(|cancel| *cancel) => Err("同步已取消".into()),
                        result = sync_all(&cfg, &settings, &job) => result,
                    }
                })
            })).unwrap_or_else(|_| Err("同步任务异常中止，请检查当前阶段的上游数据".into()));
            job.set(|s| {
                s.running = false;
                match &result {
                    Ok((files, bytes, errors)) => {
                        s.percent = 100; s.files = *files; s.bytes = *bytes; s.errors = *errors;
                        if *errors > 0 {
                            s.phase = "error".into();
                            s.message = format!("同步结束：{files} 个文件成功，{errors} 项失败，请查看错误日志");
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
    let mut response = client.get(url).send().await
        .map_err(|e| format!("{url}: {}", err_chain(&e.without_url())))?
        .error_for_status().map_err(|e| format!("{url}: {}", e.without_url()))?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| format!("{url}: {}", err_chain(&e.without_url())))? {
        if body.len() + chunk.len() > MAX_JSON { return Err(format!("{url}: 响应过大")); }
        body.extend_from_slice(&chunk);
    }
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

struct Progress<'a> {
    job: &'a SyncJob,
    phase: &'a str,
    done: &'a AtomicUsize,
    total: usize,
}

struct ExpectedApk {
    size: u64,
    hash: String,
}

/// The temporary file is removed on error, cancellation or failed rename.
async fn fetch_to_file(
    client: &reqwest::Client, task: &DownloadTask, progress: &Progress<'_>, expected: Option<&ExpectedApk>,
) -> Result<u64, String> {
    let path = &task.path;
    let limit = task.limit;
    let mut resp = client.get(&task.url).send().await.map_err(|e| err_chain(&e.without_url()))?;
    let status = resp.status();
    if !status.is_success() { return Err(format!("HTTP {status}")); }
    if let Some(len) = resp.content_length() {
        if len > limit as u64 { return Err(format!("文件过大（{len} 字节）")); }
    }
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("download");
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap()).map_err(|e| e.to_string())?;
    let mut downloaded = 0u64;
    let mut digest = Sha256::new();
    let mut last_progress = Instant::now();
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("读取超时或中断: {}", err_chain(&e.without_url())))? {
        downloaded += chunk.len() as u64;
        if downloaded > limit as u64 { return Err("文件超过大小上限".into()); }
        file.write_all(&chunk).map_err(|e| e.to_string())?;
        if expected.is_some() { digest.update(&chunk); }
        if last_progress.elapsed() >= Duration::from_secs(1) {
            let completed = progress.done.load(Ordering::Relaxed);
            progress.job.set(|s| {
                s.phase = progress.phase.into();
                s.message = format!("{} {completed}/{} · {name} ({:.1} MiB)",
                    progress.phase, progress.total, downloaded as f64 / 1048576.0);
            });
            last_progress = Instant::now();
        }
    }
    if downloaded == 0 { return Err("空响应".into()); }
    if let Some(expected) = expected {
        if downloaded != expected.size { return Err("更新包大小不匹配".into()); }
        if hex::encode(digest.finalize()) != expected.hash { return Err("更新包 SHA-256 不匹配".into()); }
    }
    if progress.job.cancelled() { return Err("同步已取消".into()); }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file().set_permissions(std::fs::Permissions::from_mode(0o644)).map_err(|e| e.to_string())?;
    }
    file.persist(path).map_err(|e| e.error.to_string())?;
    Ok(downloaded)
}

async fn download_one(
    client: &reqwest::Client, task: &DownloadTask, progress: &Progress<'_>, expected: Option<&ExpectedApk>,
) -> Result<u64, String> {
    if let Ok(size) = crate::util::regular_size(&task.path) {
        let cached = match expected {
            Some(apk) => size == apk.size && crate::util::file_sha256(&task.path).is_ok_and(|h| h == apk.hash),
            None => size > 0 && size <= task.limit as u64,
        };
        if cached { return Ok(0); }
    }
    let mut last = String::new();
    for attempt in 0..2 {
        if progress.job.cancelled() { return Err("同步已取消".into()); }
        match fetch_to_file(client, task, progress, expected).await {
            Ok(bytes) => return Ok(bytes),
            Err(e) => {
                last = e;
                if attempt == 0 { tokio::time::sleep(Duration::from_secs(1)).await; }
            }
        }
    }
    Err(format!("下载失败 {}: {last}", task.path.display()))
}

impl Counter {
    fn record(&mut self, result: Result<u64, String>, job: &SyncJob) {
        match result {
            Ok(bytes) => { self.files += 1; self.bytes += bytes; }
            Err(e) => { self.errors += 1; job.log(e); }
        }
    }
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
            let progress = Progress { job: &job, phase: &phase, done: &done, total };
            let result = download_one(&client, &task, &progress, None).await;
            if let Ok(mut c) = counter.lock() { c.record(result, &job); }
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
    while let Some(result) = set.join_next().await {
        if let Err(e) = result {
            if let Ok(mut c) = counter.lock() { c.record(Err(format!("下载任务中断: {e}")), job); }
        }
    }
}

fn save_json(path: &Path, value: &Value) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    atomic_write(path, &bytes, 0o644).map_err(|e| format!("写入 {} 失败: {e}", path.display()))
}

pub(crate) fn update_manifest_contract(platform: &str) -> (&'static str, &'static str, &'static str) {
    match platform {
        "tv" => ("update.json", "url", "versionCode"),
        "mobile" => ("update-mobile.json", "apk_url", "version_code"),
        _ => unreachable!("unsupported update platform"),
    }
}

pub(crate) fn update_metadata(platform: &str, value: &Value, external: bool) -> Option<(u64, String, usize)> {
    let (_, _, version_key) = update_manifest_contract(platform);
    let tv = platform == "tv";
    let valid_hash = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    let version = value[version_key].as_u64()?;
    let version_name = value[if tv { "versionName" } else { "version" }].as_str()?;
    let sdk = value[if tv { "minSdk" } else { "min_sdk" }].as_u64()?;
    let hash = value["sha256"].as_str()?.to_ascii_lowercase();
    let size = value[if tv { "sizeBytes" } else { "size_bytes" }].as_u64()?;
    let limit = (if tv { 128 } else { 200 }) * 1024 * 1024;
    if !valid_hash(&hash) || version == 0 || size == 0 || size > limit as u64
        || version_name.is_empty() || sdk == 0 { return None; }
    if tv {
        if value["packageName"] != "com.gentv.tv" || !valid_hash(value["signingCertificateSha256"].as_str()?)
            || value.get("minSupportedVersionCode").is_some_and(|v| v.as_u64().is_none_or(|n| n > version)) {
            return None;
        }
    } else if sdk < 26 || value.get("packageName").is_some_and(|p|
        p != "com.gentv.mobile" && !(external && p == "com.gentv.mobile.debug"))
        || !crate::update::numeric_version(version_name) || value["draft"] == true || value["prerelease"] == true {
        return None;
    }
    if value.get("signingCertificateSha256").is_some_and(|v| !v.as_str().is_some_and(valid_hash)) {
        return None;
    }
    Some((size, hash, limit))
}

fn update_task(cfg: &Config, root: &str, platform: &str, value: &Value) -> Option<(DownloadTask, ExpectedApk)> {
    let (_, url_key, _) = update_manifest_contract(platform);
    let (size, hash, limit) = update_metadata(platform, value, false)?;
    let url = url::Url::parse(root).ok()?.join(value[url_key].as_str()?).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() { return None; }
    let name = url.path_segments()?.next_back()?;
    if !name.ends_with(".apk") || name.len() <= 4 || name.starts_with(crate::baked::PREFIX)
        || !name.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)) { return None; }
    let mut path = cfg.releases_dir().join(name);
    // Upstreams can reuse a name for a different build. Never overwrite the APK
    // referenced by a previous manifest before its replacement commits.
    if let Ok(old) = std::fs::read(cfg.state.join(update_manifest_contract(platform).0)) {
        if let Ok(previous) = serde_json::from_slice::<Value>(&old) {
            if previous[url_key].as_str().and_then(basename).as_deref() == Some(name)
                && !previous["sha256"].as_str().is_some_and(|h| h.eq_ignore_ascii_case(&hash)) {
                path = cfg.releases_dir().join(format!("gentv-{platform}-{hash}.apk"));
            }
        }
    }
    Some((DownloadTask { url: url.into(), path, limit }, ExpectedApk { size, hash }))
}

// Each platform commits its own manifest only after the referenced payload is complete.
// A bad upstream or interrupted download must leave the last usable release in place.
async fn sync_update(
    cfg: &Config, roots: &[String], platform: &str, json_client: &reqwest::Client,
    download_client: &reqwest::Client, progress: &Progress<'_>,
) -> Result<u64, String> {
    let (file, url_key, _) = update_manifest_contract(platform);
    let job = progress.job;
    for root in roots {
        if job.cancelled() { return Err("同步已取消".into()); }
        let url = format!("{root}update?platform={platform}");
        let mut value = match fetch_json(json_client, &url).await {
            Ok(v) => v,
            Err(e) => { job.log(e); continue; }
        };
        let Some((task, expected)) = update_task(cfg, root, platform, &value) else {
            job.log(format!("{platform} 更新清单无效，检查版本、包名、地址、大小和摘要"));
            continue;
        };
        let bytes = match download_one(download_client, &task, progress, Some(&expected)).await {
            Ok(bytes) => bytes,
            Err(e) => { job.log(e); continue; }
        };
        if job.cancelled() { return Err("同步已取消".into()); }
        let name = task.path.file_name().unwrap().to_string_lossy();
        value[url_key] = json!(format!("{}releases/{name}", cfg.base));
        // Only the synchronizer owns this URL. Leave hand-maintained and legacy channels intact.
        value["_gentv_mirror_file"] = json!(name);
        save_json(&cfg.state.join(file), &value)?;
        // Publish only the portable manifest. A static mirror never needs state/signing.
        value.as_object_mut().unwrap().remove("_gentv_mirror_file");
        value[url_key] = json!(format!("releases/{name}"));
        save_json(&cfg.releases_dir().join(file), &value)?;
        job.log(format!("{platform} 更新清单已就绪：{name}"));
        return Ok(bytes);
    }
    Err(format!("{platform} 更新同步失败，未替换清单"))
}

async fn sync_extensions(
    cfg: &Config, roots: &[String], json_client: &reqwest::Client, download_client: &reqwest::Client,
    counter: &Arc<Mutex<Counter>>, job: &SyncJob, seen: &mut std::collections::HashSet<PathBuf>,
) -> Result<(), String> {
    job.set(|s| { s.phase = "extensions".into(); s.percent = 30; s.message = "同步 Gen 扩展目录…".into(); });
    let (api, raw_ext) = fetch_manifest(json_client, roots, "extensions", &["extensions"], job).await
        .map_err(|e| format!("获取 Gen 扩展目录失败: {e}"))?;
    save_json(&cfg.extensions.join("catalog_raw.json"), &raw_ext)?;
    let entries = raw_ext["extensions"].as_array().ok_or("Gen 扩展目录格式无效")?;
    let mut transformed = Vec::new();
    let mut ext_tasks: Vec<DownloadTask> = Vec::new();
    let mut push_task = |url: String, path: PathBuf, limit: usize| {
        if seen.insert(path.clone()) { ext_tasks.push(DownloadTask { url, path, limit }); }
    };
    for raw in entries {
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
                    fixed.insert("file".into(), json!(name));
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
        transformed.push(out);
    }
    download_all(download_client, ext_tasks, "同步扩展资源", 32, 70, counter, job).await;
    if job.cancelled() { return Err("同步已取消".into()); }
    save_json(&cfg.extensions.join("catalog.json"), &json!({"extensions": transformed}))?;
    save_json(&cfg.mirror_dir().join("index.json"), &json!({}))
}

async fn sync_all(cfg: &Config, settings: &Settings, job: &SyncJob) -> Result<(usize, u64, usize), String> {
    let roots = settings.official_roots();
    let download_client = client(&settings.proxy_url, TIMEOUT)?;
    let json_client = client(&settings.proxy_url, JSON_TIMEOUT)?;
    let counter = Arc::new(Mutex::new(Counter::default()));
    job.log(format!("开始从官方 API 同步：{}", roots.join(" / ")));
    let mut seen = std::collections::HashSet::new();

    job.set(|s| { s.phase = "updates".into(); s.percent = 1; s.message = "同步电视和手机更新…".into(); });
    let mut current = cfg.clone();
    current.base = settings.api_base();
    let done = AtomicUsize::new(0);
    let progress = Progress { job, phase: "同步更新包", done: &done, total: 2 };
    let sync_platform = async |platform: &str| {
        let result = sync_update(&current, &roots, platform, &json_client, &download_client, &progress).await;
        if let Ok(mut c) = counter.lock() { c.record(result, job); }
        done.fetch_add(1, Ordering::Relaxed);
    };
    tokio::join!(sync_platform("tv"), sync_platform("mobile"));
    if job.cancelled() { return Err("同步已取消".into()); }

    // Wallpapers (catalog + rotation)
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

    if let Err(e) = save_json(&cfg.media.join("index.json"), &crate::wallpaper::export_index(cfg)) {
        if let Ok(mut c) = counter.lock() { c.record(Err(e), job); }
    }

    if let Err(e) = sync_extensions(cfg, &roots, &json_client, &download_client, &counter, job, &mut seen).await {
        if let Ok(mut c) = counter.lock() { c.record(Err(e), job); }
    }
    if job.cancelled() { return Err("同步已取消".into()); }

    // App icon mirror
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
            download_all(&download_client, icon_tasks, "同步应用图标", 72, 99, &counter, job).await;
            if let Err(e) = save_json(&cfg.app_icons_dir().join("index.json"), &json!({"source": icon_api, "icons": icon_entries})) {
                if let Ok(mut c) = counter.lock() { c.record(Err(e), job); }
            }
        }
        Err(e) => {
            counter.lock().map(|mut c| c.errors += 1).ok();
            job.log(format!("获取应用图标目录失败: {e}"));
        }
    }
    if job.cancelled() { return Err("同步已取消".into()); }

    let c = counter.lock().map_err(|_| "无法读取同步结果")?;
    Ok((c.files, c.bytes, c.errors))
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

    #[test]
    fn update_manifests_use_their_platform_field_names() {
        assert_eq!(update_manifest_contract("tv"), ("update.json", "url", "versionCode"));
        assert_eq!(update_manifest_contract("mobile"), ("update-mobile.json", "apk_url", "version_code"));
    }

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

#[cfg(test)]
mod behavior;
