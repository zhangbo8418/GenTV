use crate::config::Config;
use crate::baked::{Release, HOME, HOME_MANIFEST};
use crate::settings::Settings;
use crate::util::atomic_write;
use serde::Serialize;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub const ASSET: &str = "assets/gentv_fixed_api_url.txt";
/// Same pinned URL written at the APK root so the Android class loader
/// (`getResourceAsStream("gentv_fixed_api_url.txt")`) can always find it.
pub const ASSET_ROOT: &str = "gentv_fixed_api_url.txt";
const DEFAULT_PASS: &str = "gentv";

/// Which client APK is being baked. Both share the same template -> rewrite ->
/// sign -> verify -> install pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ApkKind {
    Tv,
    Phone,
}

impl ApkKind {
    pub const ALL: [ApkKind; 2] = [ApkKind::Tv, ApkKind::Phone];

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tv" => Some(Self::Tv),
            "phone" | "mobile" => Some(Self::Phone),
            _ => None,
        }
    }
    pub fn key(self) -> &'static str {
        match self { Self::Tv => "tv", Self::Phone => "phone" }
    }
    pub fn label(self) -> &'static str {
        match self { Self::Tv => "电视端 APK", Self::Phone => "手机端 APK" }
    }
    /// Template file inside the package `client/` directory.
    pub fn template_name(self) -> &'static str {
        match self { Self::Tv => "gentv-tv.apk", Self::Phone => "gentv-phone.apk" }
    }
    /// Baked APK stored in the writable state directory.
    pub fn output_name(self) -> &'static str {
        match self { Self::Tv => "gentv-tv-baked.apk", Self::Phone => "gentv-phone-baked.apk" }
    }
    /// Public download file name (also the path used for external 302 targets).
    pub fn download_name(self) -> &'static str {
        match self { Self::Tv => "gentv-tv.apk", Self::Phone => "gentv-phone.apk" }
    }
    pub fn marker_name(self) -> &'static str {
        match self { Self::Tv => ".baked-api-url", Self::Phone => ".baked-api-url-phone" }
    }
}

#[derive(Clone, Debug)]
pub struct Paths {
    pub data: PathBuf,
    pub target: PathBuf,
    pub tmp: PathBuf,
    pub java: String,
    pub apksigner: PathBuf,
    pub signapk_jar: PathBuf,
}

impl Paths {
    pub fn from_cfg(cfg: &Config) -> Self {
        // JRE / apktool paths may be overridden by the DSM package environment
        // (JAVA_HOME, GENTV_TARGET_DIR); runtime settings still come from settings.json.
        let target = std::env::var("GENTV_TARGET_DIR").ok().map(PathBuf::from)
            .filter(|p| p.is_dir()).unwrap_or_else(|| cfg.target.clone());
        let tmp = std::env::var("TMPDIR").ok().map(PathBuf::from)
            .filter(|p| p.is_dir()).unwrap_or_else(|| cfg.state.join("tmp"));
        Self {
            data: cfg.state.clone(),
            java: find_java(&target),
            apksigner: target.join("apktool").join("apksigner.jar"),
            signapk_jar: target.join("apktool").join("SignApk").join("signapk.jar"),
            tmp,
            target,
        }
    }

    pub fn template(&self, kind: ApkKind) -> PathBuf {
        self.target.join("client").join(kind.template_name())
    }
    pub fn output(&self, kind: ApkKind) -> PathBuf { self.data.join(kind.output_name()) }
    pub fn marker(&self, kind: ApkKind) -> PathBuf { self.data.join(kind.marker_name()) }
    pub fn signing_dir(&self) -> PathBuf { self.data.join("signing") }
    pub fn keystore(&self, s: &Settings) -> PathBuf {
        if !s.signing_key.trim().is_empty() { return PathBuf::from(s.signing_key.trim()); }
        self.signing_dir().join("signing.p12")
    }
    pub fn cert(&self, s: &Settings) -> PathBuf {
        if !s.signing_cert.trim().is_empty() { return PathBuf::from(s.signing_cert.trim()); }
        self.signing_dir().join("certificate.pem")
    }
    pub fn pass(&self) -> String {
        std::fs::read_to_string(self.signing_dir().join("pass.txt"))
            .map(|s| s.trim().to_string()).ok().filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_PASS.to_string())
    }
    pub fn can_bake(&self, s: &Settings, kind: ApkKind) -> bool {
        self.template(kind).is_file() && !self.java.is_empty()
            && (self.apksigner.is_file() || (self.signapk_jar.is_file() && self.cert(s).is_file()
                && self.signing_dir().join("key.pk8").is_file()))
    }
}

fn find_java(target: &Path) -> String {
    if let Ok(home) = std::env::var("JAVA_HOME") {
        let p = Path::new(&home).join("bin").join("java");
        if p.is_file() { return p.to_string_lossy().to_string(); }
    }
    let bundled = target.join("jre").join("bin").join("java");
    if bundled.is_file() { return bundled.to_string_lossy().to_string(); }
    for cand in [
        "/var/packages/GenTVServer/target/jre/bin/java",
        "/var/packages/KOTV/target/runtime/jre/bin/java",
        "/usr/bin/java", "/usr/local/bin/java", "/opt/java/openjdk/bin/java",
    ] {
        if Path::new(cand).is_file() { return cand.to_string(); }
    }
    "java".to_string()
}

#[derive(Clone, Debug, Serialize)]
pub struct BakeStatus {
    pub running: bool,
    /// "tv" | "phone" for the current/last job.
    pub kind: String,
    pub url: String,
    pub phase: String,
    pub percent: i32,
    pub message: String,
    pub error: String,
    pub updated_at: i64,
    pub started_at: i64,
    pub finished_at: i64,
    pub elapsed_ms: i64,
    pub logs: Vec<String>,
}

impl Default for BakeStatus {
    fn default() -> Self {
        Self { running: false, kind: String::new(), url: String::new(), phase: "idle".into(), percent: 0,
               message: "空闲".into(), error: String::new(), updated_at: 0,
               started_at: 0, finished_at: 0, elapsed_ms: 0, logs: Vec::new() }
    }
}

fn stamp() -> String { chrono::Local::now().format("%H:%M:%S").to_string() }

fn push_log(status: &mut BakeStatus, line: impl Into<String>) {
    status.logs.push(format!("[{}] {}", stamp(), line.into()));
    if status.logs.len() > 60 {
        let drop = status.logs.len() - 60;
        status.logs.drain(0..drop);
    }
}

struct QueuedBake {
    paths: Paths,
    settings: Settings,
    url: String,
    kind: ApkKind,
}

#[derive(Default)]
struct BakeInner {
    status: BakeStatus,
    queue: Vec<QueuedBake>,
}

#[derive(Clone, Default)]
pub struct BakeJob(Arc<Mutex<BakeInner>>);

impl BakeJob {
    pub fn status(&self) -> BakeStatus {
        let mut s = self.0.lock().map(|s| s.status.clone()).unwrap_or_default();
        let now = chrono::Utc::now().timestamp_millis();
        if s.started_at > 0 {
            let end = if s.finished_at > 0 { s.finished_at } else { now };
            s.elapsed_ms = (end - s.started_at).max(0);
        }
        s
    }
    fn set(&self, mut f: impl FnMut(&mut BakeStatus)) {
        if let Ok(mut guard) = self.0.lock() {
            f(&mut guard.status);
            guard.status.percent = guard.status.percent.clamp(0, 100);
            guard.status.updated_at = chrono::Utc::now().timestamp_millis();
        }
    }
    /// Update the visible stage: phase key, percentage, message and a log line.
    fn stage(&self, phase: &str, percent: i32, message: impl Into<String>) {
        let message = message.into();
        self.set(|s| {
            s.phase = phase.to_string();
            s.percent = percent;
            push_log(s, message.clone());
            s.message = message.clone();
        });
    }
    /// Advance only the percentage/message without writing a log line.
    fn progress(&self, percent: i32, message: impl Into<String>) {
        let message = message.into();
        self.set(|s| {
            s.percent = percent;
            s.message = message.clone();
        });
    }
    /// Queue a bake for one APK kind. When another job is running the request is
    /// queued (replacing any older queued request for the same kind).
    pub fn start(&self, paths: Paths, settings: Settings, url: String, kind: ApkKind) -> Result<(), String> {
        let url = normalize_baked_urls(&url)?;
        if !paths.can_bake(&settings, kind) {
            return Err(format!("缺少{}模板或签名工具（{}）", kind.label(), paths.template(kind).display()));
        }
        let immediate = {
            let mut guard = self.0.lock().map_err(|_| "任务状态不可用".to_string())?;
            if guard.status.running {
                let same_running = guard.status.kind == kind.key() && guard.status.url == url;
                guard.queue.retain(|q| q.kind != kind);
                if same_running { return Ok(()); }
                guard.queue.push(QueuedBake { paths, settings, url, kind });
                guard.status.message = format!("{}排队中，当前任务结束后自动开始…", kind.label());
                return Ok(());
            }
            let next = QueuedBake { paths, settings, url, kind };
            Self::prepare(&mut guard, &next);
            next
        };
        self.spawn(immediate);
        Ok(())
    }
    fn prepare(guard: &mut BakeInner, job: &QueuedBake) {
        let now = chrono::Utc::now().timestamp_millis();
        let mut status = BakeStatus { running: true, kind: job.kind.key().to_string(),
            url: job.url.clone(), phase: "queue".into(), percent: 1,
            message: format!("{}排队中…", job.kind.label()), error: String::new(),
            updated_at: now, started_at: now, finished_at: 0, elapsed_ms: 0, logs: Vec::new() };
        push_log(&mut status, format!("开始生成{}，目标地址 {}", job.kind.label(), job.url));
        guard.status = status;
    }
    fn spawn(&self, job: QueuedBake) {
        let worker = self.clone();
        std::thread::spawn(move || {
            let result = bake_sync(&job.paths, &job.settings, &job.url, job.kind, &worker);
            let next = if let Ok(mut guard) = worker.0.lock() {
                let now = chrono::Utc::now().timestamp_millis();
                guard.status.running = false;
                guard.status.finished_at = now;
                guard.status.updated_at = now;
                match &result {
                    Ok(()) => {
                        guard.status.phase = "done".into();
                        guard.status.percent = 100;
                        let elapsed = (now - guard.status.started_at).max(0);
                        guard.status.message = format!("{}生成完成", job.kind.label());
                        guard.status.error.clear();
                        push_log(&mut guard.status, format!("生成完成，用时 {:.1}s", elapsed as f64 / 1000.0));
                    }
                    Err(e) => {
                        guard.status.phase = "error".into();
                        guard.status.message = e.clone();
                        guard.status.error = e.clone();
                        push_log(&mut guard.status, format!("失败：{e}"));
                    }
                }
                if guard.queue.is_empty() { None } else {
                    let next = guard.queue.remove(0);
                    Self::prepare(&mut guard, &next);
                    Some(next)
                }
            } else { None };
            if let Some(next) = next {
                worker.spawn(next);
            }
        });
    }
}

pub fn bake_sync(paths: &Paths, settings: &Settings, url: &str, kind: ApkKind, job: &BakeJob) -> Result<(), String> {
    let template = paths.template(kind);
    let output = paths.output(kind);
    let label = kind.label();
    job.stage("prepare", 3, format!("检查{label}模板：{}", template.display()));
    if !template.is_file() { return Err(format!("缺少{label}模板：{}", template.display())); }
    std::fs::create_dir_all(&paths.tmp).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&paths.data).map_err(|e| e.to_string())?;
    let work = tempfile::tempdir_in(&paths.tmp).map_err(|e| e.to_string())?;
    let home = if kind == ApkKind::Phone {
        let tv = paths.output(ApkKind::Tv);
        let release = Release::inspect(paths, &tv, ApkKind::Tv)
            .map_err(|e| format!("请先生成并验证电视端 APK：{e}"))?;
        if release.bases != url { return Err("电视端成品地址不同，请先重新生成电视端".into()); }
        Some((tv, release))
    } else { None };

    let tpl_size = std::fs::metadata(&template).map(|m| m.len()).unwrap_or(0);
    job.stage("rewrite", 6, format!("读取{label}模板（{} KB），准备写入服务器地址", (tpl_size + 1023) / 1024));

    let unsigned = work.path().join("unsigned.apk");
    rewrite_apk_progress(&template, &unsigned, &(url.to_string() + "\n"), home.as_ref(), |done, total| {
        let pct = 8 + ((done * 40) / total.max(1)) as i32;
        job.progress(pct, format!("写入服务器地址… 条目 {done}/{total}"));
    }).map_err(|e| format!("改写 APK 失败：{e}"))?;
    job.stage("rewrite", 50, format!("服务器地址已写入{label}：{url}"));

    job.stage("keystore", 54, "准备签名密钥与工具");
    if !paths.keystore(settings).is_file() && paths.apksigner.is_file() {
        return Err(format!("缺少签名密钥库：{}（请先点击“生成签名”）", paths.keystore(settings).display()));
    }

    // Always stage on the destination filesystem, even if TMPDIR is another volume.
    let stage = tempfile::tempdir_in(&paths.data).map_err(|e| e.to_string())?;
    let signed = stage.path().join("signed.apk");
    job.stage("sign", 58, "调用 apksigner 签名（v1 + v2 + v3）…");
    sign_apk(paths, settings, &unsigned, &signed, job)?;
    job.stage("sign", 86, "APK 签名完成");

    job.stage("verify", 90, "校验签名结果…");
    let release = Release::inspect(paths, &signed, kind)?;
    if release.bases != url { return Err("成品服务器地址与任务不匹配".into()); }
    if let Some((_, tv)) = &home {
        if release.signer != tv.signer { return Err("电视与手机成品签名不一致".into()); }
    }
    job.stage("verify", 94, format!("校验通过，{} 字节", std::fs::metadata(&signed).map_err(|e| e.to_string())?.len()));

    job.stage("install", 96, format!("写入{label}成品并更新下载页…"));
    std::fs::rename(&signed, &output).map_err(|e| format!("保存 APK 失败：{e}"))?;
    atomic_write(&paths.marker(kind), url.as_bytes(), 0o644).map_err(|e| e.to_string())?;
    let hash = crate::util::file_sha256(&template).map_err(|e| e.to_string())?;
    atomic_write(&paths.marker(kind).with_extension("sha256"), hash.as_bytes(), 0o644).map_err(|e| e.to_string())?;
    Ok(())
}

/// Rewrite the pinned API URL asset, dropping stale v1 signatures and keeping native .so uncompressed.
pub fn rewrite_apk(src: &Path, dst: &Path, content: &str) -> std::io::Result<()> {
    rewrite_apk_progress(src, dst, content, None, |_, _| {})
}

/// Same as [`rewrite_apk`] but reports `(processed_entries, total_entries)` so the
/// admin console can show a live progress bar while the zip is rewritten.
/// The pinned URL is written both to `assets/gentv_fixed_api_url.txt` and to the
/// APK root `gentv_fixed_api_url.txt` (the name Android's class loader resolves).
fn rewrite_apk_progress(
    src: &Path, dst: &Path, content: &str, home: Option<&(PathBuf, Release)>, mut on_progress: impl FnMut(usize, usize),
) -> std::io::Result<()> {
    let mut zin = ZipArchive::new(std::fs::File::open(src)?)?;
    let total = zin.len();
    let mut zout = ZipWriter::new(std::fs::File::create(dst)?);
    let mut found = false;
    let mut found_root = false;
    let asset_opts: zip::write::FileOptions<'_, ()> = zip::write::FileOptions::default()
        .compression_method(CompressionMethod::Deflated);
    for i in 0..total {
        let mut entry = zin.by_index(i)?;
        let name = entry.name().to_string();
        // Keep runtime service descriptors and licences. Only old JAR signatures are stale.
        let signature = name.strip_prefix("META-INF/").is_some_and(|file| {
            !file.contains('/') && (file == "MANIFEST.MF" || file.starts_with("SIG-")
                || [".SF", ".RSA", ".DSA", ".EC"].iter().any(|ext| file.ends_with(ext)))
        });
        if signature || (home.is_some() && matches!(name.as_str(), HOME | HOME_MANIFEST)) { continue; }
        let method = if name.starts_with("lib/") && name.ends_with(".so") {
            CompressionMethod::Stored
        } else { entry.compression() };
        let mut opts: zip::write::FileOptions<'_, ()> = zip::write::FileOptions::default()
            .compression_method(method)
            .unix_permissions(entry.unix_mode().unwrap_or(0o644));
        if method == CompressionMethod::Stored {
            opts = opts.with_alignment(if name.ends_with(".so") { 16384 } else { 4 });
        }
        if let Some(mtime) = entry.last_modified() { opts = opts.last_modified_time(mtime); }
        if name == ASSET || name == ASSET_ROOT {
            if name == ASSET { found = true; } else { found_root = true; }
            zout.start_file(name, asset_opts)?;
            zout.write_all(content.as_bytes())?;
        } else {
            zout.start_file(name, opts)?;
            std::io::copy(&mut entry, &mut zout)?;
        }
        if i % 8 == 0 || i + 1 == total { on_progress(i + 1, total); }
    }
    if !found {
        zout.start_file(ASSET, asset_opts)?;
        zout.write_all(content.as_bytes())?;
    }
    if !found_root {
        zout.start_file(ASSET_ROOT, asset_opts)?;
        zout.write_all(content.as_bytes())?;
    }
    if let Some((tv, release)) = home {
        // The installer reads both assets. Never ship a debug or unsigned launcher inside the phone.
        use sha2::{Digest, Sha256};
        zout.start_file(HOME, zip::write::SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored).with_alignment(4))?;
        let mut digest = Sha256::new();
        let mut input = std::fs::File::open(tv)?;
        let mut buf = [0; 65536];
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 { break; }
            digest.update(&buf[..n]);
            zout.write_all(&buf[..n])?;
        }
        if hex::encode(digest.finalize()) != release.hash {
            return Err(std::io::Error::other("电视端成品已更换，请重试"));
        }
        zout.start_file(HOME_MANIFEST, asset_opts)?;
        let metadata = json!({"sourceBuilt":true, "signing":"self-hosted", "sha256":{"gentv-home.apk":release.hash}});
        serde_json::to_writer(&mut zout, &metadata)?;
    }
    zout.finish()?;
    on_progress(total.max(1), total.max(1));
    Ok(())
}

pub(crate) fn verify_apk(paths: &Paths, signed: &Path) -> Result<String, String> {
    if !paths.apksigner.is_file() { return Err("缺少 apksigner，无法校验成品".into()); }
    let out = Command::new(&paths.java)
        .arg("-jar").arg(&paths.apksigner)
        .arg("verify").arg("--print-certs-pem").arg(signed)
        .output().map_err(|e| format!("无法启动签名校验：{e}"))?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("APK 签名校验失败：{detail}"));
    }
    verified_certificate_sha256(&out.stdout)
}

// Human-readable labels vary between build-tools versions. Hash the DER bytes
// supplied by a successful apksigner verification, just as the Android client does.
fn verified_certificate_sha256(output: &[u8]) -> Result<String, String> {
    use base64::Engine;
    let text = String::from_utf8_lossy(output);
    let mut blocks = text.split("-----BEGIN CERTIFICATE-----").skip(1);
    let (block, _) = blocks.next().and_then(|b| b.split_once("-----END CERTIFICATE-----"))
        .ok_or("无法读取签名证书")?;
    if blocks.next().is_some() { return Err("APK 签名证书不唯一".into()); }
    let encoded = block.split_ascii_whitespace().collect::<String>();
    let der = base64::engine::general_purpose::STANDARD.decode(encoded)
        .map_err(|_| "签名证书编码无效")?;
    if der.is_empty() { return Err("缺少签名证书".into()); }
    Ok(crate::util::sha256_hex(&der))
}

#[cfg(test)]
#[test]
fn certificate_digest_is_independent_of_tool_labels_and_rejects_ambiguity() {
    let block = "-----BEGIN CERTIFICATE-----\r\nYWJj\r\n-----END CERTIFICATE-----";
    assert_eq!(verified_certificate_sha256(format!("Signer details:\n{block}").as_bytes()).unwrap(),
        crate::util::sha256_hex(b"abc"));
    assert!(verified_certificate_sha256(block.repeat(2).as_bytes()).is_err());
    assert!(verified_certificate_sha256(b"no certificate").is_err());
    assert!(verified_certificate_sha256(block.replace("YWJj", "???").as_bytes()).is_err());
}

fn sign_apk(paths: &Paths, settings: &Settings, unsigned: &Path, signed: &Path, job: &BakeJob) -> Result<(), String> {
    if paths.apksigner.is_file() {
        let ks = paths.keystore(settings);
        if !ks.is_file() { return Err(format!("缺少签名密钥库：{}（请先点击“生成签名”）", ks.display())); }
        let pass = paths.pass();
        let stop = Arc::new(AtomicBool::new(false));
        let ticker = {
            let job = job.clone();
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut pct = 60;
                while !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(std::time::Duration::from_millis(350));
                    if stop.load(Ordering::Relaxed) { break; }
                    if pct < 84 { pct += 2; }
                    job.progress(pct, "调用 apksigner 签名（v1 + v2 + v3）…");
                }
            })
        };
        let out = Command::new(&paths.java)
            .arg("-jar").arg(&paths.apksigner)
            .arg("sign")
            .arg("--ks").arg(&ks)
            .arg("--ks-key-alias").arg("gentv")
            .env("GENTV_SIGNING_PASS", &pass)
            .arg("--ks-pass").arg("env:GENTV_SIGNING_PASS")
            .arg("--key-pass").arg("env:GENTV_SIGNING_PASS")
            .arg("--v1-signing-enabled").arg("true")
            .arg("--v2-signing-enabled").arg("true")
            .arg("--v3-signing-enabled").arg("true")
            .arg("--out").arg(signed)
            .arg(unsigned)
            .output();
        stop.store(true, Ordering::Relaxed);
        let _ = ticker.join();
        let out = out.map_err(|e| format!("无法启动 Java 签名：{e}"))?;
        if !out.status.success() {
            return Err(format!("APK 签名失败：{}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        return Ok(());
    }
    // Fallback: KOTV SignApk (v1 only; Android 11+ with targetSdk 34 requires v2).
    let jar = &paths.signapk_jar;
    let cert = paths.cert(settings);
    let key = paths.signing_dir().join("key.pk8");
    if !jar.is_file() || !cert.is_file() || !key.is_file() {
        return Err("缺少 apksigner.jar 或 SignApk 签名工具".into());
    }
    let out = Command::new(&paths.java)
        .arg("-jar").arg(jar).arg(&cert).arg(&key).arg(unsigned).arg(signed)
        .output().map_err(|e| format!("无法启动 Java 签名：{e}"))?;
    if !out.status.success() {
        return Err(format!("APK 签名失败：{}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

/// Generate a fresh RSA-2048 self-signed signing key and PKCS#12 keystore; returns its SHA-256 fingerprint.
pub fn generate_signing(paths: &Paths, settings: &Settings) -> Result<Value, String> {
    let dir = paths.signing_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let key_pem = dir.join("key.pem");
    let cert = paths.cert(settings);
    let pk8 = dir.join("key.pk8");
    let ks = paths.keystore(settings);
    let pass = paths.pass();
    let run = |args: Vec<&str>| -> Result<(), String> {
        let out = Command::new("openssl").args(&args).env("GENTV_SIGNING_PASS", &pass).output()
            .map_err(|e| format!("无法调用 openssl：{e}"))?;
        if !out.status.success() {
            return Err(format!("openssl {} 失败：{}", args.first().copied().unwrap_or(""),
                String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(())
    };
    let subj = format!("/CN=GenTV Self-Hosted/O=GenTV");
    run(vec!["req", "-x509", "-newkey", "rsa:2048", "-nodes",
        "-keyout", key_pem.to_str().unwrap_or(""), "-out", cert.to_str().unwrap_or(""),
        "-days", "10000", "-subj", &subj])?;
    run(vec!["pkcs8", "-topk8", "-nocrypt", "-inform", "PEM", "-outform", "DER",
        "-in", key_pem.to_str().unwrap_or(""), "-out", pk8.to_str().unwrap_or("")])?;
    run(vec!["pkcs12", "-export", "-inkey", key_pem.to_str().unwrap_or(""),
        "-in", cert.to_str().unwrap_or(""), "-out", ks.to_str().unwrap_or(""),
        "-name", "gentv", "-passout", "env:GENTV_SIGNING_PASS"])?;
    let _ = std::fs::remove_file(&key_pem);
    let fp = cert_fingerprint(&cert)?;
    Ok(json!({ "ok": true, "fingerprint": fp, "keystore": ks.to_string_lossy(), "certificate": cert.to_string_lossy() }))
}

pub fn cert_fingerprint(cert: &Path) -> Result<String, String> {
    if !cert.is_file() { return Err("尚未生成签名证书".into()); }
    let out = Command::new("openssl").arg("x509").arg("-in").arg(cert)
        .arg("-noout").arg("-fingerprint").arg("-sha256").output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() { return Err("读取证书指纹失败".into()); }
    let text = String::from_utf8_lossy(&out.stdout);
    let hex = text.split('=').nth(1).unwrap_or("").trim().replace(':', "").to_lowercase();
    if hex.len() != 64 { return Err("证书指纹格式不正确".into()); }
    Ok(hex)
}

pub fn baked_info(paths: &Paths, kind: ApkKind) -> (bool, u64, String) {
    match std::fs::metadata(paths.output(kind)) {
        Ok(m) if m.is_file() && m.len() > 0 => {
            let url = std::fs::read_to_string(paths.marker(kind)).unwrap_or_default().trim().to_string();
            (true, m.len(), url)
        }
        _ => (false, 0, String::new()),
    }
}

/// Timestamp (ms) of the baked APK for `kind`, or 0 when absent.
pub fn baked_updated_at(paths: &Paths, kind: ApkKind) -> i64 {
    std::fs::metadata(paths.output(kind)).ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Normalize one or more newline-separated API base URLs for baking into client APKs.
pub fn normalize_baked_urls(raw: &str) -> Result<String, String> {
    let mut out: Vec<String> = Vec::new();
    for line in raw.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if !(line.starts_with("http://") || line.starts_with("https://")) {
            return Err(format!("服务器地址须以 http:// 或 https:// 开头：{line}"));
        }
        let parsed = url::Url::parse(line).map_err(|_| "服务器地址无效")?;
        if !parsed.has_host() || !parsed.username().is_empty() || parsed.password().is_some()
            || parsed.fragment().is_some() || parsed.query().is_some() || line.contains(['%', '\\'])
            || line.chars().any(char::is_whitespace) || line.split('/').any(|p| p == "." || p == "..") {
            return Err("请填写不含凭据、查询参数或片段的服务器地址".into());
        }
        let mut s = line.trim_end_matches('/').to_string();
        if !s.ends_with("/tv") && !s.contains("/tv/") { s.push_str("/tv"); }
        s.push('/');
        if !out.contains(&s) { out.push(s); }
    }
    if out.is_empty() { return Err("请先配置服务器地址".into()); }
    Ok(out.join("\n"))
}

/// Silent startup bake so the downloadable APKs match the saved server addresses.
/// A rebuilt template (new SPK with client fixes) also triggers a re-bake.
pub fn bake_if_configured(paths: &Paths, settings: &Settings, job: &BakeJob) {
    if settings.external_enabled() || !paths.keystore(settings).is_file() { return; }
    let Ok(url) = normalize_baked_urls(&settings.api_bases().join("\n")) else { return; };
    // A quick A -> B -> A save must also supersede B if A is still on disk.
    let status = job.status();
    let mut refresh_phone = status.running && status.url != url;
    for kind in ApkKind::ALL {
        if !paths.can_bake(settings, kind) { continue; }
        let (ready, _, prev) = baked_info(paths, kind);
        let prior = std::fs::read_to_string(paths.marker(kind).with_extension("sha256")).ok();
        let same_template = prior.is_some() && crate::util::file_sha256(&paths.template(kind)).ok() == prior;
        if ready && prev == url && same_template && !refresh_phone { continue; }
        if kind == ApkKind::Tv { refresh_phone = true; }
        let _ = job.start(paths.clone(), settings.clone(), url.clone(), kind);
    }
}
