use crate::config::Config;
use crate::settings::Settings;
use crate::util::atomic_write;
use serde::Serialize;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub const ASSET: &str = "assets/gentv_fixed_api_url.txt";
const DEFAULT_PASS: &str = "gentv";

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
        let here = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let target = std::env::var("GENTV_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|_| here.clone());
        let tmp = std::env::var("TMPDIR").map(PathBuf::from).unwrap_or_else(|_| cfg.state.join("tmp"));
        Self {
            data: cfg.state.clone(),
            java: find_java(),
            apksigner: std::env::var("GENTV_APKSIGNER_JAR")
                .map(PathBuf::from)
                .unwrap_or_else(|_| target.join("apktool").join("apksigner.jar")),
            signapk_jar: target.join("apktool").join("SignApk").join("signapk.jar"),
            target,
            tmp,
        }
    }

    pub fn template(&self) -> PathBuf {
        std::env::var("GENTV_APK_TEMPLATE").map(PathBuf::from)
            .unwrap_or_else(|_| self.target.join("client").join("gentv-tv.apk"))
    }
    pub fn output(&self) -> PathBuf { self.data.join("gentv-tv-baked.apk") }
    pub fn marker(&self) -> PathBuf { self.data.join(".baked-api-url") }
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
    pub fn can_bake(&self, s: &Settings) -> bool {
        self.template().is_file() && !self.java.is_empty()
            && (self.apksigner.is_file() || (self.signapk_jar.is_file() && self.cert(s).is_file()
                && self.signing_dir().join("key.pk8").is_file()))
    }
}

fn find_java() -> String {
    if let Ok(home) = std::env::var("JAVA_HOME") {
        let p = Path::new(&home).join("bin").join("java");
        if p.is_file() { return p.to_string_lossy().to_string(); }
    }
    let bundled = std::env::var("GENTV_TARGET_DIR").map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
        .join("jre").join("bin").join("java");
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
    pub url: String,
    pub phase: String,
    pub percent: i32,
    pub message: String,
    pub error: String,
    pub updated_at: i64,
}

impl Default for BakeStatus {
    fn default() -> Self {
        Self { running: false, url: String::new(), phase: "idle".into(), percent: 0,
               message: "空闲".into(), error: String::new(), updated_at: 0 }
    }
}

#[derive(Default)]
struct BakeInner {
    status: BakeStatus,
    pending: Option<(Paths, Settings, String)>,
}

#[derive(Clone, Default)]
pub struct BakeJob(Arc<Mutex<BakeInner>>);

impl BakeJob {
    pub fn status(&self) -> BakeStatus {
        self.0.lock().map(|s| s.status.clone()).unwrap_or_default()
    }
    fn set(&self, mut f: impl FnMut(&mut BakeStatus)) {
        if let Ok(mut guard) = self.0.lock() {
            f(&mut guard.status);
            guard.status.percent = guard.status.percent.clamp(0, 100);
            guard.status.updated_at = chrono::Utc::now().timestamp_millis();
        }
    }
    pub fn start(&self, paths: Paths, settings: Settings, url: String) -> Result<(), String> {
        let mut url = url.trim().to_string();
        if url.is_empty() { return Err("请先配置服务器地址".into()); }
        if !url.ends_with('/') { url.push('/'); }
        if !paths.can_bake(&settings) { return Err("缺少 APK 模板或签名工具".into()); }
        {
            let mut guard = self.0.lock().map_err(|_| "任务状态不可用".to_string())?;
            if guard.status.running {
                if guard.status.url == url { return Ok(()); }
                guard.pending = Some((paths, settings, url));
                guard.status.message = "当前任务结束后自动按最新配置重烤…".into();
                return Ok(());
            }
            guard.pending = None;
            guard.status = BakeStatus { running: true, url: url.clone(), phase: "queue".into(),
                percent: 0, message: "排队中…".into(), error: String::new(),
                updated_at: chrono::Utc::now().timestamp_millis() };
        }
        self.spawn(paths, settings, url);
        Ok(())
    }
    fn spawn(&self, paths: Paths, settings: Settings, url: String) {
        let job = self.clone();
        std::thread::spawn(move || {
            let result = bake_sync(&paths, &settings, &url, &job);
            let next = if let Ok(mut guard) = job.0.lock() {
                guard.status.running = false;
                match &result {
                    Ok(()) => { guard.status.phase = "done".into(); guard.status.percent = 100;
                        guard.status.message = "生成完成".into(); guard.status.error.clear(); }
                    Err(e) => { guard.status.phase = "error".into(); guard.status.message = e.clone();
                        guard.status.error = e.clone(); }
                }
                guard.status.updated_at = chrono::Utc::now().timestamp_millis();
                guard.pending.take()
            } else { None };
            let _ = result;
            if let Some((p, s, u)) = next {
                let _ = job.start(p, s, u);
            }
        });
    }
}

pub fn bake_sync(paths: &Paths, settings: &Settings, url: &str, job: &BakeJob) -> Result<(), String> {
    let template = paths.template();
    let output = paths.output();
    if !template.is_file() { return Err(format!("缺少 APK 模板：{}", template.display())); }
    std::fs::create_dir_all(&paths.tmp).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&paths.data).map_err(|e| e.to_string())?;
    let work = paths.tmp.join("gentv-apk-bake");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;

    let unsigned = work.join("unsigned.apk");
    job.set(|s| { s.phase = "rewrite".into(); s.percent = 10; s.message = "写入服务器地址…".into(); });
    rewrite_apk(&template, &unsigned, &(url.to_string() + "\n"))
        .map_err(|e| format!("改写 APK 失败：{e}"))?;

    let signed = work.join("signed.apk");
    job.set(|s| { s.phase = "sign".into(); s.percent = 55; s.message = "签名 APK…".into(); });
    sign_apk(paths, settings, &unsigned, &signed)?;

    job.set(|s| { s.phase = "install".into(); s.percent = 90; s.message = "写入成品…".into(); });
    std::fs::rename(&signed, &output)
        .or_else(|_| std::fs::copy(&signed, &output).map(|_| ()))
        .map_err(|e| format!("保存 APK 失败：{e}"))?;
    atomic_write(&paths.marker(), url.as_bytes(), 0o644).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_dir_all(&work);
    Ok(())
}

/// Rewrite the pinned API URL asset, dropping stale v1 signatures and keeping native .so uncompressed.
pub fn rewrite_apk(src: &Path, dst: &Path, content: &str) -> std::io::Result<()> {
    let mut zin = ZipArchive::new(std::fs::File::open(src)?)?;
    let mut zout = ZipWriter::new(std::fs::File::create(dst)?);
    let mut found = false;
    for i in 0..zin.len() {
        let mut entry = zin.by_index(i)?;
        let name = entry.name().to_string();
        if name.starts_with("META-INF/") { continue; }
        let method = if name.starts_with("lib/") && name.ends_with(".so") {
            CompressionMethod::Stored
        } else { entry.compression() };
        let mut opts: zip::write::FileOptions<'_, ()> = zip::write::FileOptions::default()
            .compression_method(method)
            .unix_permissions(entry.unix_mode().unwrap_or(0o644));
        if let Some(mtime) = entry.last_modified() { opts = opts.last_modified_time(mtime); }
        if name == ASSET {
            let asset_opts: zip::write::FileOptions<'_, ()> = zip::write::FileOptions::default()
                .compression_method(CompressionMethod::Deflated);
            zout.start_file(name, asset_opts)?;
            zout.write_all(content.as_bytes())?;
            found = true;
        } else {
            zout.start_file(name, opts)?;
            std::io::copy(&mut entry, &mut zout)?;
        }
    }
    if !found {
        let asset_opts: zip::write::FileOptions<'_, ()> = zip::write::FileOptions::default()
            .compression_method(CompressionMethod::Deflated);
        zout.start_file(ASSET, asset_opts)?;
        zout.write_all(content.as_bytes())?;
    }
    zout.finish()?;
    Ok(())
}

fn sign_apk(paths: &Paths, settings: &Settings, unsigned: &Path, signed: &Path) -> Result<(), String> {
    if paths.apksigner.is_file() {
        let ks = paths.keystore(settings);
        if !ks.is_file() { return Err(format!("缺少签名密钥库：{}（请先点击“生成签名”）", ks.display())); }
        let pass = paths.pass();
        let out = Command::new(&paths.java)
            .arg("-jar").arg(&paths.apksigner)
            .arg("sign")
            .arg("--ks").arg(&ks)
            .arg("--ks-key-alias").arg("gentv")
            .arg("--ks-pass").arg(format!("pass:{pass}"))
            .arg("--key-pass").arg(format!("pass:{pass}"))
            .arg("--v1-signing-enabled").arg("true")
            .arg("--v2-signing-enabled").arg("true")
            .arg("--v3-signing-enabled").arg("true")
            .arg("--out").arg(signed)
            .arg(unsigned)
            .output().map_err(|e| format!("无法启动 Java 签名：{e}"))?;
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
        let out = Command::new("openssl").args(&args).output()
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
        "-name", "gentv", "-passout", &format!("pass:{pass}")])?;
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

pub fn baked_info(paths: &Paths) -> (bool, u64, String) {
    match std::fs::metadata(paths.output()) {
        Ok(m) if m.is_file() && m.len() > 0 => {
            let url = std::fs::read_to_string(paths.marker()).unwrap_or_default().trim().to_string();
            (true, m.len(), url)
        }
        _ => (false, 0, String::new()),
    }
}

/// Silent startup bake so the downloadable APK matches the saved server address.
pub fn bake_if_configured(paths: &Paths, settings: &Settings, job: &BakeJob) {
    if !paths.can_bake(settings) || !paths.keystore(settings).is_file() { return; }
    let url = settings.api_base();
    let (ready, _, prev) = baked_info(paths);
    if ready && prev == url { return; }
    let _ = job.start(paths.clone(), settings.clone(), url);
}
