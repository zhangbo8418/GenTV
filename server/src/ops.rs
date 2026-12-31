use crate::config::Config;
use crate::util::{atomic_write, sha256_hex, sqlite_conn};
use base64::Engine;
use chrono::Utc;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

static SNAPSHOT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d{8}T\d{12}Z$").unwrap());
pub const REQUIRED: &[(&str, &[&str])] = &[
    ("analytics.sqlite3", &["activity", "device_aliases", "device_secret", "events", "installs", "sessions"]),
    ("feedback.sqlite3", &["feedback"]),
    ("mobile.sqlite3", &["events", "totals"]),
    ("share_codes.sqlite3", &["codes"]),
    ("stats.sqlite3", &["daily"]),
];

fn required_tables(name: &str) -> &'static [&'static str] {
    REQUIRED.iter().find(|(n, _)| *n == name).map(|(_, t)| *t).unwrap_or(&[])
}

fn digest(path: &Path) -> Result<String, ()> {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    let mut f = File::open(path).map_err(|_| ())?;
    let mut buf = [0u8; 1024 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|_| ())?;
        if n == 0 { break; }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

fn vacuum_into(source: &Path, dest: &Path) -> Result<(), ()> {
    let conn = rusqlite::Connection::open_with_flags(source,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI).map_err(|_| ())?;
    let escaped = dest.to_string_lossy().replace('\'', "''");
    conn.execute_batch(&format!("VACUUM INTO '{escaped}'")).map_err(|_| ())?;
    Ok(())
}

fn snapshot(source: &Path, stage: &Path) -> Result<Value, ()> {
    let raw = stage.join(source.file_name().unwrap());
    vacuum_into(source, &raw)?;
    let mut target = raw.clone();
    let restored = stage.join(format!(".restore-{}", source.file_name().unwrap().to_string_lossy()));
    if source.file_name().unwrap() == "analytics.sqlite3" {
        target = stage.join("analytics.sqlite3.gz");
        let mut encoder = GzEncoder::new(File::create(&target).map_err(|_| ())?, Compression::new(1));
        std::io::copy(&mut File::open(&raw).map_err(|_| ())?, &mut encoder).map_err(|_| ())?;
        encoder.finish().map_err(|_| ())?;
        let mut decoder = GzDecoder::new(File::open(&target).map_err(|_| ())?);
        std::io::copy(&mut decoder, &mut File::create(&restored).map_err(|_| ())?).map_err(|_| ())?;
        if digest(&raw)? != digest(&restored)? { return Err(()); }
        fs::remove_file(&raw).map_err(|_| ())?;
    } else {
        fs::copy(&raw, &restored).map_err(|_| ())?;
    }
    let conn = rusqlite::Connection::open_with_flags(&restored,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI)
        .map_err(|_| ())?;
    let integrity: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0)).map_err(|_| ())?;
    if integrity != "ok" { return Err(()); }
    let fk: Option<String> = conn.query_row("PRAGMA foreign_key_check", [], |r| r.get(0)).ok();
    if fk.is_some() { return Err(()); }
    let tables: HashSet<String> = conn.prepare("SELECT name FROM sqlite_master WHERE type='table'").map_err(|_| ())?
        .query_map([], |r| r.get(0)).map_err(|_| ())?.flatten().collect();
    let required = required_tables(&source.file_name().unwrap().to_string_lossy());
    if (source.file_name().unwrap() == "analytics.sqlite3" || cfg_require_all())
        && !required.iter().all(|t| tables.contains(*t)) { return Err(()); }
    let mut rows = std::collections::BTreeMap::new();
    for table in required {
        if tables.contains(*table) {
            let count: i64 = conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).map_err(|_| ())?;
            rows.insert(*table, count);
        }
    }
    fs::remove_file(&restored).map_err(|_| ())?;
    Ok(json!({"file": target.file_name().unwrap().to_string_lossy(), "size": fs::metadata(&target).map_err(|_| ())?.len(),
        "sha256": digest(&target)?, "rows": rows}))
}

fn cfg_require_all() -> bool { std::env::var("GENTV_REQUIRE_ALL_DB").as_deref() == Ok("1") }

pub fn backup(cfg: &Config) -> Result<(), ()> {
    let state = &cfg.state;
    let root = &cfg.backup_dir;
    fs::create_dir_all(root).map_err(|_| ())?;
    let mut sources: Vec<PathBuf> = fs::read_dir(state).into_iter().flatten().flatten()
        .map(|e| e.path()).filter(|p| p.extension().and_then(|s| s.to_str()) == Some("sqlite3")).collect();
    sources.sort();
    if cfg.require_all_db && !required_tables("feedback.sqlite3").is_empty() {
        for (name, _) in REQUIRED {
            if !sources.iter().any(|p| p.file_name().unwrap() == *name) { return Err(()); }
        }
    }
    let stamp = Utc::now().format("%Y%m%dT%H%M%S%fZ").to_string();
    let stage = root.join(format!(".{stamp}"));
    fs::create_dir(&stage).map_err(|_| ())?;
    let result = (|| -> Result<(), ()> {
        let mut databases = serde_json::Map::new();
        for source in &sources {
            databases.insert(source.file_name().unwrap().to_string_lossy().into_owned(), snapshot(source, &stage)?);
        }
        for entry in fs::read_dir(state).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("update") && name.ends_with(".json") {
                let data = fs::read(entry.path()).map_err(|_| ())?;
                let _: Value = serde_json::from_slice(&data).map_err(|_| ())?;
                fs::copy(entry.path(), stage.join(&name)).map_err(|_| ())?;
            }
        }
        let manifest = json!({"version": 1, "verifiedAt": crate::util::now_sec(), "databases": databases});
        atomic_write(&stage.join("verified.json"), &serde_json::to_vec(&manifest).unwrap_or_default(), 0o600).map_err(|_| ())?;
        fs::rename(&stage, root.join(&stamp)).map_err(|_| ())?;
        Ok(())
    })();
    if result.is_err() { let _ = fs::remove_dir_all(&stage); }
    result?;
    let mut snaps: Vec<PathBuf> = fs::read_dir(root).into_iter().flatten().flatten().map(|e| e.path())
        .filter(|p| p.is_dir() && !p.is_symlink())
        .filter(|p| p.file_name().and_then(|s| s.to_str()).map(|s| SNAPSHOT.is_match(s)).unwrap_or(false))
        .collect();
    snaps.sort();
    for old in snaps.iter().take(snaps.len().saturating_sub(cfg.keep_snapshots)) {
        let _ = fs::remove_dir_all(old);
    }
    println!("Verified {} complete databases in {stamp}", sources.len());
    Ok(())
}

pub fn health(cfg: &Config) -> Result<(), ()> {
    let mut status = json!({"ok": false, "checkedAt": crate::util::now_sec()});
    let check = || -> Result<i64, ()> {
        let feed = crate::wallpaper::rotation_catalog(cfg);
        if feed.get("wallpapers").and_then(Value::as_array).map(|a| a.is_empty()).unwrap_or(true) {
            return Err(());
        }
        let mut snaps: Vec<PathBuf> = fs::read_dir(&cfg.backup_dir).into_iter().flatten().flatten().map(|e| e.path())
            .filter(|p| p.is_dir() && !p.is_symlink() && p.file_name().and_then(|s| s.to_str()).map(|s| SNAPSHOT.is_match(s)).unwrap_or(false))
            .collect();
        snaps.sort();
        let latest = snaps.last().ok_or(())?;
        let manifest: Value = serde_json::from_slice(&fs::read(latest.join("verified.json")).map_err(|_| ())?).map_err(|_| ())?;
        let verified_at = manifest["verifiedAt"].as_i64().ok_or(())?;
        let now = crate::util::now_sec();
        if manifest["version"] != 1 || !(0..48 * 3600).contains(&(now - verified_at)) { return Err(()); }
        let mut live: Vec<PathBuf> = fs::read_dir(&cfg.state).into_iter().flatten().flatten().map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("sqlite3")).collect();
        live.sort();
        if cfg.require_all_db {
            for (name, _) in REQUIRED {
                if !live.iter().any(|p| p.file_name().unwrap() == *name) { return Err(()); }
            }
        }
        for source in live {
            let name = source.file_name().unwrap().to_string_lossy().into_owned();
            let item = manifest.get("databases").and_then(|d| d.get(&name)).ok_or(())?;
            let target = latest.join(item["file"].as_str().ok_or(())?);
            if target.parent() != Some(latest.as_path()) || !target.is_file() || target.is_symlink()
                || fs::metadata(&target).map_err(|_| ())?.len() != item["size"].as_u64().ok_or(())? { return Err(()); }
            let conn = rusqlite::Connection::open_with_flags(&source,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI).map_err(|_| ())?;
            for table in required_tables(&name) {
                if !item["rows"].get(*table).is_some() { return Err(()); }
                let _: Option<i64> = conn.query_row(&format!("SELECT 1 FROM {table} LIMIT 1"), [], |r| r.get(0)).ok();
            }
        }
        let spool = cfg.state.join("analytics-spool");
        if fs::read_dir(&spool).into_iter().flatten().flatten()
            .any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("rejected")) { return Err(()); }
        for entry in fs::read_dir(&spool).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("jsonl") { continue; }
            let meta = entry.metadata().ok();
            if let Some(meta) = meta {
                let age = crate::util::now_sec() - meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
                if meta.len() > 0 && age > 300 { return Err(()); }
            }
        }
        Ok(verified_at)
    };
    if let Ok(at) = check() { status["backupVerifiedAt"] = json!(at); status["ok"] = json!(true); }
    atomic_write(&cfg.state.join("health.json"), &serde_json::to_vec(&status).unwrap_or_default(), 0o600).map_err(|_| ())?;
    Ok(())
}

pub fn retention(cfg: &Config) -> Result<(), ()> {
    let now = crate::util::now_sec();
    for (name, column, cutoff) in [
        ("mobile.sqlite3", "received", now * 1000 - 30 * 86400 * 1000),
        ("feedback.sqlite3", "received", now - 30 * 86400),
    ] {
        let path = cfg.state.join(name);
        if !path.is_file() { continue; }
        if let Ok(conn) = sqlite_conn(&path) {
            let table = if name == "mobile.sqlite3" { "events" } else { "feedback" };
            let exists: Option<String> = conn.query_row("SELECT name FROM sqlite_master WHERE type='table' AND name=?1", [table], |r| r.get(0)).ok();
            if exists.is_some() {
                let _ = conn.execute(&format!("DELETE FROM {table} WHERE {column} < ?1"), [cutoff]);
            }
        }
    }
    let analytics = cfg.state.join("analytics.sqlite3");
    if analytics.is_file() {
        if let Ok(conn) = sqlite_conn(&analytics) {
            crate::analytics::prune(&conn, crate::util::now_ms());
        }
        let previous = analytics.with_extension("sqlite3.before-compact");
        if let Ok(meta) = fs::metadata(&previous) {
            let age = crate::util::now_sec() - meta.modified().ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
            if age > 7 * 86400 { let _ = fs::remove_file(&previous); }
        }
    }
    Ok(())
}

pub fn flush(cfg: &Config) -> Result<usize, ()> {
    crate::analytics::flush_spool(&cfg.state, cfg.analytics_max_events_per_device)
}
pub fn compact(cfg: &Config) -> Result<bool, ()> {
    crate::analytics::compact(&cfg.state.join("analytics.sqlite3"))
}

pub fn authed(auth: Option<&str>, cfg: &Config) -> bool {
    let Some(auth) = auth else { return false; };
    let Some((scheme, value)) = auth.split_once(' ') else { return false; };
    if scheme.to_lowercase() != "basic" { return false; }
    let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(value.trim()) else { return false; };
    let Ok(credentials) = String::from_utf8(decoded) else { return false; };
    let Some((user, password)) = credentials.split_once(':') else { return false; };
    let users: Value = serde_json::from_str(&cfg.report_users_json).unwrap_or_else(|_| json!({}));
    if let Some(encoded) = users.get(user).and_then(Value::as_str) {
        let mut parts = encoded.split('$');
        let (Some(alg), Some(rounds), Some(salt), Some(expected)) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return false; };
        if alg != "pbkdf2_sha256" { return false; }
        let Ok(rounds) = rounds.parse::<u32>() else { return false; };
        if !(100000..=2000000).contains(&rounds) { return false; }
        let Ok(salt_bytes) = hex::decode(salt) else { return false; };
        let mut out = [0u8; 32];
        let _ = pbkdf2_hmac_sha256(password.as_bytes(), &salt_bytes, rounds, &mut out);
        return hex::encode(out) == expected;
    }
    cfg.report_password_sha256.len() == 64 && user == cfg.report_user
        && crate::util::sha256_hex(password.as_bytes()) == cfg.report_password_sha256
}

fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], rounds: u32, out: &mut [u8; 32]) -> Result<(), ()> {
    use hmac::{Hmac, Mac};
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(password).map_err(|_| ())?;
    mac.update(salt);
    mac.update(&1u32.to_be_bytes());
    let mut u = mac.finalize().into_bytes();
    out.copy_from_slice(&u);
    for _ in 1..rounds {
        let mut m = Hmac::<sha2::Sha256>::new_from_slice(password).map_err(|_| ())?;
        m.update(&u);
        u = m.finalize().into_bytes();
        for (o, b) in out.iter_mut().zip(u.iter()) { *o ^= *b; }
    }
    Ok(())
}

pub fn report(cfg: &Config, auth: Option<&str>, path: &str, query: &str) -> axum::response::Response {
    crate::report::render(cfg, auth, path, query)
}

/// Run the extension mirror sync: GitHub metadata, verified APK download, snapshot persistence.
pub fn sync_extensions(cfg: &Config) -> Result<Value, ()> {
    use std::time::{Duration, Instant};
    let dir = cfg.mirror_dir();
    let apks = dir.join("apks");
    fs::create_dir_all(&apks).map_err(|_| ())?;
    let client = reqwest::blocking::Client::builder().timeout(Duration::from_secs(20)).build().map_err(|_| ())?;
    let previous: Value = fs::read(dir.join("index.json")).ok()
        .and_then(|d| serde_json::from_slice::<Value>(&d).ok()).unwrap_or_else(|| json!({}));
    let catalog = crate::extensions::catalog_entries(&cfg.extensions_root()).map_err(|_| ())?;
    let now = crate::util::now_sec();
    let budget_path = dir.join("requests.json");
    let mut budget: Value = fs::read(&budget_path).ok()
        .and_then(|d| serde_json::from_slice::<Value>(&d).ok())
        .filter(|v| v.get("recent").and_then(Value::as_array).is_some())
        .unwrap_or_else(|| json!({"recent": [], "pauseUntil": 0, "rateFailures": 0}));
    budget["recent"] = Value::Array(budget["recent"].as_array().unwrap().iter()
        .filter(|v| v.as_i64().map(|t| t > now - 3600).unwrap_or(false)).cloned().collect());
    let mut entries = serde_json::Map::new();
    let mut requests = 0usize;
    let mut failures = serde_json::Map::new();
    for raw in catalog {
        let Some(repo) = raw.get("repository").and_then(Value::as_str) else { continue; };
        let key = raw.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        let Some(cert) = raw.get("signingCertificateSha256").and_then(Value::as_str) else { continue; };
        let Some(package) = raw.get("package").and_then(Value::as_str) else { continue; };
        let mut item = previous.get(&key).and_then(Value::as_object).cloned()
            .filter(|old| old.get("identity").and_then(Value::as_object)
                .and_then(|i| i.get("upstream")).and_then(Value::as_str) == Some(repo))
            .unwrap_or_else(|| {
                let mut m = serde_json::Map::new();
                m.insert("identity".into(), json!({"upstream": repo, "package": package, "certificate": cert,
                    "pinned": raw.get("apk").is_some()}));
                m
            });
        if raw.get("apk").is_none() && requests < 4 && budget["recent"].as_array().unwrap().len() < 48 {
            let url = format!("https://api.github.com/repos/{repo}/releases/latest");
            let mut req = client.get(&url).header("User-Agent", "GenTV-Extensions/1.0")
                .header("Accept", "application/vnd.github+json");
            if !cfg.github_token.is_empty() { req = req.bearer_auth(&cfg.github_token); }
            if let Some(etag) = item.get("release").and_then(|r| r.get("etag")).and_then(Value::as_str) {
                req = req.header("If-None-Match", etag);
            }
            budget["recent"].as_array_mut().unwrap().push(json!(now));
            atomic_write(&budget_path, &serde_json::to_vec(&budget).unwrap_or_default(), 0o600).map_err(|_| ())?;
            requests += 1;
            match req.send() {
                Ok(resp) if resp.status() == 200 => {
                    if let Ok(release) = resp.json::<Value>() {
                        if release.get("draft") != Some(&json!(false)) && release.get("prerelease") != Some(&json!(false)) {
                            failures.insert(format!("{key}:release"), json!("not a stable public release"));
                        } else {
                            let apks_list = release["assets"].as_array().into_iter().flatten()
                                .filter(|a| a["name"].as_str().map(|n| n.to_lowercase().ends_with(".apk")).unwrap_or(false))
                                .collect::<Vec<_>>();
                            if apks_list.len() == 1 {
                                let asset = apks_list[0];
                                let Some(sha) = asset.get("digest").and_then(Value::as_str)
                                    .and_then(|d| d.strip_prefix("sha256:")) else { continue; };
                                let Some(size) = asset.get("size").and_then(Value::as_u64) else { continue; };
                                let Some(url) = asset.get("browser_download_url").and_then(Value::as_str) else { continue; };
                                let name = format!("gentv-ext-{sha}.apk");
                                let target = apks.join(&name);
                                let mut ok = false;
                                if !target.is_file() {
                                    let deadline = Instant::now() + Duration::from_secs(300);
                                    if let Ok(mut resp) = client.get(url).header("User-Agent", "GenTV-Extensions/1.0").send() {
                                        let mut out = Vec::new();
                                        let mut buf = [0u8; 65536];
                                        loop {
                                            if Instant::now() > deadline { break; }
                                            let n = match resp.read(&mut buf) { Ok(n) => n, Err(_) => break };
                                            if n == 0 { break; }
                                            out.extend_from_slice(&buf[..n]);
                                            if out.len() as u64 > crate::extensions::MAX_APK_BYTES { break; }
                                        }
                                        if out.len() as u64 == size && sha256_hex(&out) == sha {
                                            let _ = atomic_write(&target, &out, 0o644);
                                            ok = true;
                                        }
                                    }
                                } else { ok = true; }
                                if ok && verify_apk(&target, package, cert).is_ok() {
                                    item.insert("apk".into(), json!({"file": name, "size": size, "sha256": sha,
                                        "versionName": release.get("tag_name").and_then(Value::as_str).unwrap_or(""),
                                        "publishedAt": release.get("published_at").and_then(Value::as_str).unwrap_or("")}));
                                } else {
                                    failures.insert(format!("{key}:apk"), json!("verification failed"));
                                }
                            }
                        }
                    }
                }
                Ok(resp) if resp.status() == 304 => {}
                Ok(resp) => { failures.insert(format!("{key}:release"), json!(format!("HTTP {}", resp.status()))); }
                Err(e) => { failures.insert(format!("{key}:release"), json!(e.to_string())); }
            }
        }
        entries.insert(key, Value::Object(item));
    }
    let count = entries.len();
    atomic_write(&dir.join("index.json"), &serde_json::to_vec(&Value::Object(entries)).unwrap_or_default(), 0o600).map_err(|_| ())?;
    Ok(json!({"requests": requests, "repositories": count, "failures": Value::Object(failures)}))
}

fn verify_apk(path: &Path, package: &str, cert: &str) -> Result<(), ()> {
    let signers = std::process::Command::new("apksigner")
        .args(["verify", "--print-certs"]).arg(path).output().map_err(|_| ())?;
    if !signers.status.success() { return Err(()); }
    let out = String::from_utf8_lossy(&signers.stdout);
    let re = Regex::new(r"(?m)^Signer #\d+ certificate SHA-256 digest: ([a-f0-9]{64})\s*$").unwrap();
    let found: Vec<&str> = re.captures_iter(&out).filter_map(|c| c.get(1).map(|m| m.as_str())).collect();
    if found != [cert] { return Err(()); }
    let badging = std::process::Command::new("aapt").args(["dump", "badging"]).arg(path).output().map_err(|_| ())?;
    if !badging.status.success() { return Err(()); }
    let text = String::from_utf8_lossy(&badging.stdout);
    let pkg = Regex::new(r"(?m)^package: name='([^']+)' versionCode='([0-9]+)'").unwrap();
    let cap = pkg.captures(&text).ok_or(())?;
    if &cap[1] != package || cap[2].parse::<i64>().unwrap_or(0) <= 0 { return Err(()); }
    Ok(())
}
