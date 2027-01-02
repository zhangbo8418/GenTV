use crate::state::AppState;
use crate::util::{canonical_uuid, now_ms, sha256_hex, sqlite_conn};
use axum::http::HeaderMap;
use chrono::{DateTime, Datelike, TimeZone, Utc};
use hmac::{Hmac, Mac};
use regex::Regex;
use serde_json::{json, Value};
use sha2::Sha256;
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex};
use std::thread;
use std::time::Duration;
use std::sync::LazyLock;

const SPOOL_DIR: &str = "analytics-spool";
const DAY_MS: i64 = 86400000;
const EVENT_DAYS: i64 = 30;
const SHORT_DAYS: i64 = 3;
const INLINE_COMPACT_BYTES: u64 = 32 * 1024 * 1024;
const APPS: &[&str] = &["gentv_tv", "gentv_mobile", "gentv_agent"];
const MIN_SDK: &[(&str, i64)] = &[("gentv_tv", 17), ("gentv_mobile", 26)];
const SCREENS: &[&str] = &["welcome", "unsupported", "get_ready", "connect", "hub", "review", "tidying", "home_screen", "done", "remote", "send_files", "check", "rescue", "space", "ads", "apps", "settings", "desktop", "home", "inputs", "launcher_settings", "quick_settings", "update", "app_library", "screensaver", "privacy", "other"];
const ACTIONS: &[&str] = &["launch_app", "open_inputs", "switch_input", "open_network", "open_settings", "reorder", "open_module", "edit_dock", "remote_key", "download_update", "install_update"];
const AGENT_SCREENS: &[&str] = &["chat", "devices", "restore", "settings"];
const QUESTION_TOPICS: &[&str] = &["network", "performance", "picture", "audio", "resources", "launcher", "install", "ads", "caches", "privacy", "restore", "health", "remote", "screenshot", "other"];
const QUESTION_RESULTS: &[&str] = &["answered", "clarify", "needs_connection", "unsupported", "awaiting_action", "partial", "failed", "cancelled"];
static VERSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]+(?:\.[0-9]+){0,2}(?:-[a-zA-Z0-9.]+)?$").unwrap());
static MAC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{12}$").unwrap());
static SIGNATURE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-f0-9]{64}$").unwrap());

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS device_secret(id INTEGER PRIMARY KEY CHECK(id=1), value BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS device_aliases(app TEXT,traffic TEXT,install TEXT,device TEXT, PRIMARY KEY(app,traffic,install));
CREATE TABLE IF NOT EXISTS installs(app TEXT, traffic TEXT, install TEXT, first_day TEXT, last_day TEXT, PRIMARY KEY(app,traffic,install));
CREATE TABLE IF NOT EXISTS activity(day TEXT,app TEXT,traffic TEXT,install TEXT,version TEXT,seconds INTEGER DEFAULT 0, sessions INTEGER DEFAULT 0,events INTEGER DEFAULT 0,android_sdk INTEGER, PRIMARY KEY(day,app,traffic,install,version));
CREATE TABLE IF NOT EXISTS sessions(id INTEGER PRIMARY KEY,app TEXT,traffic TEXT,install TEXT,session TEXT, started INTEGER,last_seen INTEGER,version TEXT, UNIQUE(app,traffic,install,session));
CREATE TABLE IF NOT EXISTS events(stream INTEGER NOT NULL,sequence INTEGER NOT NULL,id BLOB NOT NULL,occurred INTEGER, received INTEGER,expires INTEGER NOT NULL,version TEXT,name TEXT,value TEXT,seconds INTEGER, PRIMARY KEY(stream,sequence)) WITHOUT ROWID;
CREATE UNIQUE INDEX IF NOT EXISTS events_id ON events(stream,id);
CREATE INDEX IF NOT EXISTS events_expires ON events(expires);
CREATE INDEX IF NOT EXISTS sessions_expiry ON sessions(last_seen);
CREATE INDEX IF NOT EXISTS activity_expiry ON activity(day);
CREATE INDEX IF NOT EXISTS installs_expiry ON installs(last_day);
CREATE INDEX IF NOT EXISTS activity_range ON activity(app,traffic,day);
CREATE INDEX IF NOT EXISTS installs_cohort ON installs(app,traffic,first_day);
CREATE VIEW IF NOT EXISTS event_details AS SELECT s.app AS app,
 CASE typeof(e.id) WHEN 'blob' THEN lower(substr(hex(e.id),1,8)||'-'||substr(hex(e.id),9,4)||'-'||substr(hex(e.id),13,4)
  ||'-'||substr(hex(e.id),17,4)||'-'||substr(hex(e.id),21)) ELSE e.id END AS id,
 s.traffic AS traffic,s.install AS install,s.session AS session,e.occurred AS occurred,e.received AS received,
 e.sequence AS sequence,e.version AS version,e.name AS name,e.value AS value,e.seconds AS seconds
 FROM events e JOIN sessions s ON s.id=e.stream;
"#;

fn vocabulary() -> HashMap<&'static str, HashSet<&'static str>> {
    let mut results: HashMap<&str, HashSet<&str>> = HashMap::new();
    let empty: HashSet<&str> = [""].into_iter().collect();
    results.insert("app_open", empty.clone());
    results.insert("heartbeat", empty.clone());
    results.insert("session_duration", empty.clone());
    results.insert("tidy_complete", empty.clone());
    results.insert("screen_view", SCREENS.iter().copied().collect());
    results.insert("action", ACTIONS.iter().copied().collect());
    results.insert("connection_result", ["connected", "denied", "unreachable", "failed"].into_iter().collect());
    results.insert("file_send_result", ["sent", "failed", "no_space", "cancelled"].into_iter().collect());
    results.insert("update_check", ["current", "available", "failed", "unconfigured"].into_iter().collect());
    results.insert("feedback_submit", ["success", "failed", "unconfigured"].into_iter().collect());
    results
}

pub fn valid_event(app: &str, name: &str, value: &str) -> bool {
    if app == "gentv_agent" {
        if name == "screen_view" { return AGENT_SCREENS.contains(&value); }
        if name == "action" {
            return ["new_chat", "connect_device", "execute_plan", "disconnect_device"].contains(&value)
                || value.strip_prefix("feature_").map(|f| [
                    "health", "install", "launcher", "desktop", "restore", "ads", "caches",
                    "performance", "network", "picture", "resources"].contains(&f)).unwrap_or(false);
        }
        if name == "question" {
            let Some((topic, outcome)) = value.split_once(':') else { return false; };
            return QUESTION_TOPICS.contains(&topic) && QUESTION_RESULTS.contains(&outcome);
        }
        return matches!(name, "app_open" | "heartbeat" | "session_duration" | "connection_result")
            && vocabulary().get(name).map(|s| s.contains(value)).unwrap_or(false);
    }
    vocabulary().get(name).map(|s| s.contains(value)).unwrap_or(false)
}

fn event_days(app: &str, name: &str) -> i64 {
    if app == "gentv_tv" || matches!(name, "heartbeat" | "session_duration") { SHORT_DAYS } else { EVENT_DAYS }
}
fn expiry(app: &str, name: &str, received: i64) -> i64 { received + event_days(app, name) * DAY_MS }
fn day_ms(ms: i64) -> String {
    Utc.timestamp_millis_opt(ms).single().map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default()
}

fn normalize_mac(value: &str) -> Option<String> {
    let compact: String = value.trim().chars().filter(|c| *c != ':' && *c != '-').flat_map(|c| c.to_lowercase()).collect();
    if !MAC.is_match(&compact) { return Some(String::new()); }
    let bytes = hex::decode(&compact).ok()?;
    if bytes.iter().all(|b| *b == 0) || bytes[0] & 3 != 0 { return Some(String::new()); }
    Some(bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":"))
}

fn resolve_traffic(cfg: &crate::config::Config, app: &str, claimed: &str, raw: &[u8], signature: &str) -> Result<&'static str, ()> {
    if signature.is_empty() { return Ok(if claimed == "test" { "test" } else { "unverified" }); }
    if claimed != "production" || !SIGNATURE.is_match(signature) { return Err(()); }
    let Some(file) = cfg.analytics_key_files.get(app) else { return Err(()); };
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(file).map_err(|_| ())?;
    if !meta.file_type().is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 { return Err(()); }
    let key = fs::read(file).map_err(|_| ())?;
    let key: Vec<u8> = key.iter().copied().filter(|b| *b != b'\n' && *b != b'\r' && *b != b' ').collect();
    if key.len() < 32 { return Err(()); }
    let mut mac = Hmac::<Sha256>::new_from_slice(&key).map_err(|_| ())?;
    mac.update(raw);
    let expected = hex::encode(mac.finalize().into_bytes());
    if expected != signature { return Err(()); }
    Ok("production")
}

fn spool_dir(state: &Path) -> PathBuf {
    let dir = state.join(SPOOL_DIR);
    let _ = fs::create_dir_all(&dir);
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    dir
}

// An appending request must finish before the worker rotates its open file.
static SPOOL_LOCK: Mutex<()> = Mutex::new(());

fn append_spool(cfg: &crate::config::Config, record: &Value) -> Result<(), ()> {
    let _lock = SPOOL_LOCK.lock().map_err(|_| ())?;
    let dir = spool_dir(&cfg.state);
    let line = format!("{}\n", serde_json::to_string(record).map_err(|_| ())?);
    let mut pending = OpenOptions::new().read(true).write(true).create(true).mode(0o600)
        .open(dir.join("pending.jsonl")).map_err(|_| ())?;
    let size = pending.metadata().map_err(|_| ())?.len();
    let mut bytes = line.into_bytes();
    if size > 0 {
        use std::io::{Read, Seek, SeekFrom};
        pending.seek(SeekFrom::Start(size - 1)).map_err(|_| ())?;
        let mut last = [0u8; 1];
        pending.read_exact(&mut last).map_err(|_| ())?;
        if last[0] != b'\n' { bytes.insert(0, b'\n'); }
    }
    let used: u64 = fs::read_dir(&dir).into_iter().flatten().flatten()
        .filter(|e| matches!(e.path().extension().and_then(|s| s.to_str()), Some("jsonl" | "rejected")))
        .filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum();
    if used + bytes.len() as u64 > cfg.analytics_max_spool_bytes as u64 { return Err(()); }
    use std::io::Seek;
    pending.seek(std::io::SeekFrom::End(0)).map_err(|_| ())?;
    pending.write_all(&bytes).and_then(|_| pending.flush()).map_err(|_| ())?;
    Ok(())
}

fn ensure_db_ready(path: &Path) -> Result<(), ()> {
    if let Some(parent) = path.parent() { let _ = fs::create_dir_all(parent); }
    let conn = sqlite_conn(path).map_err(|_| ())?;
    let needs = conn.prepare("PRAGMA table_info(events)").map(|mut s| {
        s.query_map([], |r| r.get::<_, String>(1)).into_iter().flatten().flatten().any(|n| n == "app")
    }).unwrap_or(false);
    if needs {
        if fs::metadata(path).map(|m| m.len()).unwrap_or(0) > INLINE_COMPACT_BYTES { return Err(()); }
        compact(path)?;
    }
    conn.execute_batch(SCHEMA).map_err(|_| ())?;
    Ok(())
}

fn device_secret(state: &Path) -> Result<Vec<u8>, ()> {
    let path = state.join("analytics.sqlite3");
    ensure_db_ready(&path)?;
    let conn = sqlite_conn(&path).map_err(|_| ())?;
    conn.execute_batch("BEGIN IMMEDIATE").map_err(|_| ())?;
    let mut secret = [0u8; 32];
    crate::rate_limit::fill_random(&mut secret);
    conn.execute("INSERT OR IGNORE INTO device_secret VALUES(1,?1)", [secret.as_slice()]).map_err(|_| ())?;
    let result: Vec<u8> = conn.query_row("SELECT value FROM device_secret WHERE id=1", [], |r| r.get(0)).map_err(|_| ())?;
    conn.execute_batch("COMMIT").map_err(|_| ())?;
    Ok(result)
}

pub enum IngestError { Signature, BadRequest, Unavailable }

pub fn ingest(st: &AppState, headers: &HeaderMap, raw: &[u8]) -> Result<(), IngestError> {
    let cfg = st.cfg_snapshot();
    if raw.is_empty() || raw.len() > 65536 { return Err(IngestError::BadRequest); }
    let batch: Value = serde_json::from_slice(raw).map_err(|_| IngestError::BadRequest)?;
    let obj = batch.as_object().ok_or(IngestError::BadRequest)?;
    let app = obj.get("app").and_then(Value::as_str).ok_or(IngestError::BadRequest)?;
    let claimed = obj.get("traffic").and_then(Value::as_str).ok_or(IngestError::BadRequest)?;
    if !APPS.contains(&app) || !matches!(claimed, "production" | "test") { return Err(IngestError::BadRequest); }
    let signature = headers.get("x-gentv-analytics-signature").and_then(|v| v.to_str().ok()).unwrap_or("");
    let traffic = resolve_traffic(&cfg, app, claimed, raw, signature).map_err(|_| IngestError::Signature)?;
    let schema = obj.get("schema_version").and_then(Value::as_i64).ok_or(IngestError::BadRequest)?;
    let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    keys.sort();
    let sdk = if app == "gentv_agent" {
        if schema != 4 || keys != ["app", "app_version", "events", "install_id", "schema_version", "session_id", "traffic"] {
            return Err(IngestError::BadRequest);
        }
        None
    } else {
        let mut agent_fields = vec!["app", "android_sdk", "app_version", "events", "install_id", "schema_version", "session_id", "traffic"];
        if schema == 3 { agent_fields.push("mac_address"); }
        if !matches!(schema, 2 | 3) || keys != agent_fields { return Err(IngestError::BadRequest); }
        let sdk = obj.get("android_sdk").and_then(Value::as_i64).ok_or(IngestError::BadRequest)?;
        let minimum = MIN_SDK.iter().find(|(a, _)| *a == app).map(|(_, m)| *m).unwrap_or(17);
        if !(minimum..=100).contains(&sdk) { return Err(IngestError::BadRequest); }
        Some(sdk)
    };
    let mac = if schema == 3 { normalize_mac(obj.get("mac_address").and_then(Value::as_str).unwrap_or("")).unwrap_or_default() }
        else { String::new() };
    let version = obj.get("app_version").and_then(Value::as_str).ok_or(IngestError::BadRequest)?;
    if version.len() > 40 || !VERSION.is_match(version) { return Err(IngestError::BadRequest); }
    let install = sha256_hex(format!("{app}:{}", canonical_uuid(obj.get("install_id").and_then(Value::as_str).ok_or(IngestError::BadRequest)?).ok_or(IngestError::BadRequest)?).as_bytes());
    let session = canonical_uuid(obj.get("session_id").and_then(Value::as_str).ok_or(IngestError::BadRequest)?).ok_or(IngestError::BadRequest)?;
    let rows = obj.get("events").and_then(Value::as_array).ok_or(IngestError::BadRequest)?;
    if rows.is_empty() || rows.len() > 50 { return Err(IngestError::BadRequest); }
    let now = now_ms();
    let mut validated = Vec::new();
    for r in rows {
        let ev = r.as_object().ok_or(IngestError::BadRequest)?;
        let mut k: Vec<&str> = ev.keys().map(String::as_str).collect();
        k.sort();
        if k != ["event_id", "foreground_seconds", "name", "occurred_at", "sequence", "value"] { return Err(IngestError::BadRequest); }
        let eid = canonical_uuid(ev["event_id"].as_str().ok_or(IngestError::BadRequest)?).ok_or(IngestError::BadRequest)?;
        let at = ev["occurred_at"].as_i64().ok_or(IngestError::BadRequest)?;
        let seq = ev["sequence"].as_i64().ok_or(IngestError::BadRequest)?;
        let name = ev["name"].as_str().ok_or(IngestError::BadRequest)?;
        let value = ev["value"].as_str().ok_or(IngestError::BadRequest)?;
        let seconds = ev["foreground_seconds"].as_i64().ok_or(IngestError::BadRequest)?;
        if !ev["occurred_at"].is_i64() || at < now - 2 * DAY_MS || at > now + 300000 { return Err(IngestError::BadRequest); }
        if !ev["sequence"].is_i64() || !(0..=i32::MAX as i64).contains(&seq) { return Err(IngestError::BadRequest); }
        if !valid_event(app, name, value) { return Err(IngestError::BadRequest); }
        if !ev["foreground_seconds"].is_i64() || !(0..=120).contains(&seconds)
            || (seconds > 0 && !matches!(name, "heartbeat" | "session_duration")) { return Err(IngestError::BadRequest); }
        validated.push(json!([eid, at, seq, name, value, seconds]));
    }
    ensure_db_ready(&cfg.state.join("analytics.sqlite3")).map_err(|_| IngestError::Unavailable)?;
    let device = if mac.is_empty() { String::new() } else {
        let secret = device_secret(&cfg.state).map_err(|_| IngestError::Unavailable)?;
        let mut signer = Hmac::<Sha256>::new_from_slice(&secret).map_err(|_| IngestError::Unavailable)?;
        signer.update(format!("{app}:{mac}").as_bytes());
        hex::encode(signer.finalize().into_bytes())
    };
    let record = json!({"a": app, "t": traffic, "v": version, "k": sdk, "i": install,
        "s": session, "d": device, "n": now, "e": validated});
    append_spool(&cfg, &record).map_err(|_| IngestError::Unavailable)?;
    st.kick_flusher(&cfg);
    Ok(())
}

fn pack_id(value: &str) -> Vec<u8> {
    uuid::Uuid::parse_str(value).map(|u| u.as_bytes().to_vec()).unwrap_or_else(|_| value.as_bytes().to_vec())
}

fn flush_records_to_db(path: &Path, records: &[Value]) -> Result<usize, ()> {
    if records.is_empty() { return Ok(0); }
    ensure_db_ready(path)?;
    let conn = sqlite_conn(path).map_err(|_| ())?;
    conn.execute_batch("PRAGMA temp_store=MEMORY; PRAGMA cache_size=-8192; BEGIN IMMEDIATE").map_err(|_| ())?;
    let mut inserted = 0usize;
    let result = (|| -> Result<(), ()> {
        for rec in records {
            let app = rec["a"].as_str().unwrap_or("");
            let traffic = rec["t"].as_str().unwrap_or("");
            let install = rec["i"].as_str().unwrap_or("");
            let version = rec["v"].as_str().unwrap_or("");
            let sdk = rec["k"].as_i64();
            let session = rec["s"].as_str().unwrap_or("");
            let recv = rec["n"].as_i64().unwrap_or(0);
            if let Some(alias) = rec["d"].as_str().filter(|s| !s.is_empty()) {
                conn.execute("INSERT OR IGNORE INTO device_aliases VALUES(?1,?2,?3,?4)",
                    rusqlite::params![app, traffic, install, alias]).map_err(|_| ())?;
            }
            let stream: Option<i64> = conn.query_row(
                "SELECT id FROM sessions WHERE app=?1 AND traffic=?2 AND install=?3 AND session=?4",
                rusqlite::params![app, traffic, install, session], |r| r.get(0)).ok();
            let mut stream = stream;
            let mut started: Option<i64> = conn.query_row(
                "SELECT started FROM sessions WHERE app=?1 AND traffic=?2 AND install=?3 AND session=?4",
                rusqlite::params![app, traffic, install, session], |r| r.get(0)).ok();
            let mut last_seen: Option<i64> = conn.query_row(
                "SELECT last_seen FROM sessions WHERE app=?1 AND traffic=?2 AND install=?3 AND session=?4",
                rusqlite::params![app, traffic, install, session], |r| r.get(0)).ok();
            let mut sess_ver: Option<String> = conn.query_row(
                "SELECT version FROM sessions WHERE app=?1 AND traffic=?2 AND install=?3 AND session=?4",
                rusqlite::params![app, traffic, install, session], |r| r.get(0)).ok();
            let mut act_deltas: HashMap<(String, String), (f64, i64, i64, Option<i64>, Option<i64>)> = HashMap::new();
            let mut install_min: Option<String> = None;
            let mut install_max: Option<String> = None;
            let mut dirty = false;
            for ev in rec["e"].as_array().into_iter().flatten() {
                let Some(arr) = ev.as_array() else { continue; };
                if arr.len() != 6 { continue; }
                let eid = arr[0].as_str().unwrap_or("");
                let at = arr[1].as_i64().unwrap_or(0);
                let seq = arr[2].as_i64().unwrap_or(0);
                let name = arr[3].as_str().unwrap_or("");
                let value = arr[4].as_str().unwrap_or("");
                let seconds = arr[5].as_i64().unwrap_or(0);
                let fresh = if stream.is_none() {
                    conn.execute("INSERT INTO sessions(app,traffic,install,session,started,last_seen,version) VALUES(?1,?2,?3,?4,?5,?5,?6)",
                        rusqlite::params![app, traffic, install, session, at, version]).map_err(|_| ())?;
                    stream = Some(conn.last_insert_rowid());
                    started = Some(at); last_seen = Some(at); sess_ver = Some(version.to_string());
                    1
                } else { 0 };
                let changed = conn.execute(
                    "INSERT OR IGNORE INTO events(stream,sequence,id,occurred,received,expires,version,name,value,seconds) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                    rusqlite::params![stream.unwrap(), seq, pack_id(eid), at, recv, expiry(app, name, recv), version, name, value, seconds]
                ).map_err(|_| ())?;
                if changed == 0 { continue; }
                inserted += 1;
                let d = day_ms(at);
                install_min = Some(install_min.as_deref().map(|m| m.min(&d)).unwrap_or(&d).to_string());
                install_max = Some(install_max.as_deref().map(|m| m.max(&d)).unwrap_or(&d).to_string());
                if let Some(s) = started { if at < s { started = Some(at); dirty = true; } }
                if let Some(s) = last_seen { if at > s { last_seen = Some(at); dirty = true; } }
                let entry = act_deltas.entry((d.clone(), version.to_string())).or_insert((0.0, 0, 0, None, None));
                entry.1 += fresh; entry.2 += 1; entry.3 = sdk;
                let mut cursor = at - seconds * 1000;
                while cursor < at {
                    let dt: DateTime<Utc> = Utc.timestamp_millis_opt(cursor).single().unwrap_or_else(Utc::now);
                    let next_midnight = (dt + chrono::Duration::days(1)).date_naive().and_hms_opt(0, 0, 0).unwrap();
                    let midnight_ms = Utc.from_utc_datetime(&next_midnight).timestamp_millis();
                    let stop = at.min(midnight_ms);
                    let amount = (stop - cursor) as f64 / 1000.0;
                    let cd = day_ms(cursor);
                    install_min = Some(install_min.as_deref().map(|m| m.min(&cd)).unwrap_or(&cd).to_string());
                    let centry = act_deltas.entry((cd, version.to_string())).or_insert((0.0, 0, 0, None, None));
                    centry.0 += amount;
                    if centry.4.is_none() { centry.4 = sdk; }
                    cursor = stop;
                }
            }
            if let Some(sid) = stream {
                if dirty {
                    conn.execute("UPDATE sessions SET version=?,started=?,last_seen=? WHERE id=?",
                        rusqlite::params![sess_ver.unwrap_or_default(), started.unwrap_or(0), last_seen.unwrap_or(0), sid])
                        .map_err(|_| ())?;
                }
            }
            if let (Some(first), Some(last)) = (install_min, install_max) {
                conn.execute("INSERT INTO installs VALUES(?1,?2,?3,?4,?5) ON CONFLICT(app,traffic,install) DO UPDATE SET first_day=MIN(first_day,excluded.first_day),last_day=MAX(last_day,excluded.last_day)",
                    rusqlite::params![app, traffic, install, first, last]).map_err(|_| ())?;
            }
            for ((ad, av), (dsec, dsess, devts, sdk_ovr, sdk_fb)) in act_deltas {
                if devts > 0 {
                    conn.execute("INSERT INTO activity(day,app,traffic,install,version,seconds,sessions,events,android_sdk) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9) ON CONFLICT(day,app,traffic,install,version) DO UPDATE SET seconds=seconds+excluded.seconds,sessions=sessions+excluded.sessions,events=events+excluded.events,android_sdk=excluded.android_sdk",
                        rusqlite::params![ad, app, traffic, install, av, dsec, dsess, devts, sdk_ovr]).map_err(|_| ())?;
                } else {
                    conn.execute("INSERT INTO activity(day,app,traffic,install,version,seconds,sessions,events,android_sdk) VALUES(?1,?2,?3,?4,?5,?6,0,0,?7) ON CONFLICT(day,app,traffic,install,version) DO UPDATE SET seconds=seconds+excluded.seconds,android_sdk=COALESCE(activity.android_sdk,excluded.android_sdk)",
                        rusqlite::params![ad, app, traffic, install, av, dsec, sdk_fb]).map_err(|_| ())?;
                }
            }
        }
        Ok(())
    })();
    match result {
        Ok(()) => { conn.execute_batch("COMMIT").map_err(|_| ())?; Ok(inserted) }
        Err(e) => { let _ = conn.execute_batch("ROLLBACK"); Err(e) }
    }
}

pub fn flush_spool(state: &Path, max_events_per_device: usize) -> Result<usize, ()> {
    let dir = state.join(SPOOL_DIR);
    {
        let _lock = SPOOL_LOCK.lock().map_err(|_| ())?;
        let pending = dir.join("pending.jsonl");
        if fs::metadata(&pending).is_ok_and(|m| m.len() > 0) {
            let rotated = dir.join(format!("flush-{:013}-{}.jsonl", now_ms(), uuid::Uuid::new_v4()));
            fs::rename(&pending, &rotated).map_err(|_| ())?;
        }
    }
    let mut files: Vec<PathBuf> = fs::read_dir(&dir).into_iter().flatten().flatten()
        .map(|e| e.path()).filter(|p| p.file_name().and_then(|s| s.to_str()).map(|n| n.starts_with("flush-") && n.ends_with(".jsonl")).unwrap_or(false))
        .collect();
    files.sort();
    let mut inserted = 0;
    for source in files {
        let reader = BufReader::new(fs::File::open(&source).map_err(|_| ())?);
        let mut records: Vec<Value> = Vec::new();
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut total = 0usize;
        let mut malformed = 0usize;
        for line in reader.lines().flatten() {
            let Ok(rec) = serde_json::from_str::<Value>(&line) else { malformed += 1; continue; };
            if !rec.is_object() || rec.get("a").is_none() || rec.get("e").and_then(Value::as_array).is_none()
                || rec.get("v").is_none() || rec.get("k").is_none() || rec.get("s").is_none() || rec.get("n").is_none() {
                malformed += 1; continue;
            }
            let n = rec["e"].as_array().unwrap().len();
            let key = format!("{}:{}:{}", rec["a"], rec["t"], rec["i"]);
            if !records.is_empty() && (total + n > 5000 || (max_events_per_device > 0 && counts.get(&key).copied().unwrap_or(0) + n > max_events_per_device)) {
                inserted += flush_records_to_db(&state.join("analytics.sqlite3"), &records)?;
                records.clear(); counts.clear(); total = 0;
            }
            records.push(rec); total += n; *counts.entry(key).or_insert(0) += n;
        }
        inserted += flush_records_to_db(&state.join("analytics.sqlite3"), &records)?;
        if malformed > 0 {
            let rejected = source.with_extension("rejected");
            let _ = fs::rename(&source, &rejected);
        } else {
            let _ = fs::remove_file(&source);
        }
    }
    Ok(inserted)
}

pub fn needs_compaction(conn: &rusqlite::Connection) -> bool {
    conn.prepare("PRAGMA table_info(events)").ok().and_then(|mut s| {
        s.query_map([], |r| r.get::<_, String>(1)).ok().map(|rows| rows.flatten().any(|n| n == "app"))
    }).unwrap_or(false)
}

pub fn has_verified_traffic(conn: &rusqlite::Connection) -> bool {
    if !needs_compaction(conn) { return true; }
    conn.prepare("PRAGMA table_info(events)").ok().and_then(|mut s| {
        s.query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, i64>(5)?)))
            .ok().map(|rows| rows.flatten().any(|(n, k)| n == "traffic" && k > 0))
    }).unwrap_or(false)
}

/// Rewrite an older database into the current layout; the original is kept as *.before-compact.
pub fn compact(path: &Path) -> Result<bool, ()> {
    let conn = sqlite_conn(path).map_err(|_| ())?;
    conn.execute_batch("BEGIN IMMEDIATE").map_err(|_| ())?;
    if !needs_compaction(&conn) { let _ = conn.execute_batch("ROLLBACK"); return Ok(false); }
    let verified = has_verified_traffic(&conn);
    let target = path.with_extension("sqlite3.compacting");
    let _ = fs::remove_file(&target);
    let now = now_ms();
    {
        let out = sqlite_conn(&target).map_err(|_| ())?;
        out.create_scalar_function("pack_id", 1, rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC, |ctx| {
            let s = ctx.get::<String>(0)?;
            Ok(uuid::Uuid::parse_str(&s).map(|u| rusqlite::types::Value::Blob(u.as_bytes().to_vec()))
                .unwrap_or(rusqlite::types::Value::Text(s)))
        }).map_err(|_| ())?;
        out.create_scalar_function("expiry", 3, rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC, |ctx| {
            let app = ctx.get::<String>(0)?;
            let name = ctx.get::<String>(1)?;
            let received = ctx.get::<i64>(2)?;
            Ok(received + event_days(&app, &name) * DAY_MS)
        }).map_err(|_| ())?;
        out.execute_batch(&format!("PRAGMA cache_size=-65536; {SCHEMA}")).map_err(|_| ())?;
        let uri = format!("file:{}?mode=ro", path.canonicalize().map_err(|_| ())?.display());
        out.execute("ATTACH ?1 AS old", [uri]).map_err(|_| ())?;
        out.execute_batch("BEGIN").map_err(|_| ())?;
        let traffic = if verified { "traffic" } else { "CASE traffic WHEN 'production' THEN 'unverified' ELSE traffic END" };
        for table in ["device_secret", "device_aliases", "installs", "activity", "sessions"] {
            let cols: Vec<String> = out.prepare(&format!("PRAGMA old.table_info({table})")).map_err(|_| ())?
                .query_map([], |r| r.get(1)).into_iter().flatten().flatten().collect();
            if cols.is_empty() { continue; }
            let values = cols.iter().map(|c| if c == "traffic" { traffic } else { c.as_str() }).collect::<Vec<_>>().join(",");
            out.execute_batch(&format!("INSERT INTO main.{table}({}) SELECT {} FROM old.{table}", cols.join(","), values))
                .map_err(|_| ())?;
        }
        let kept = format!("expiry(app,name,received)>={now}");
        let traffic_expr = if verified { "'production'" } else { "CASE traffic WHEN 'production' THEN 'unverified' ELSE traffic END" };
        let src = format!("(SELECT *,{traffic_expr} AS source FROM old.events WHERE {kept})");
        let match_sql = "s.app=e.app AND s.traffic=e.source AND s.install=e.install AND s.session=e.session";
        out.execute_batch(&format!(
            "INSERT INTO main.sessions(app,traffic,install,session,started,last_seen,version)
             SELECT e.app,e.source,e.install,e.session,min(e.occurred),max(e.occurred),max(e.version) FROM {src} e
             WHERE NOT EXISTS(SELECT 1 FROM main.sessions s WHERE {match_sql}) GROUP BY 1,2,3,4"
        )).map_err(|_| ())?;
        out.execute_batch(&format!(
            "INSERT INTO main.events(stream,sequence,id,occurred,received,expires,version,name,value,seconds)
             SELECT s.id,e.sequence,pack_id(e.id),e.occurred,e.received,expiry(e.app,e.name,e.received),e.version,e.name,e.value,e.seconds
             FROM {src} e JOIN main.sessions s ON {match_sql}"
        )).map_err(|_| ())?;
        out.execute_batch("COMMIT").map_err(|_| ())?;
    }
    let previous = path.with_extension("sqlite3.before-compact");
    let _ = fs::remove_file(&previous);
    fs::hard_link(path, &previous).map_err(|_| ())?;
    fs::rename(&target, path).map_err(|_| ())?;
    let _ = conn.execute_batch("ROLLBACK");
    Ok(true)
}

pub fn prune(conn: &rusqlite::Connection, now: i64) {
    if needs_compaction(conn) { return; }
    let _ = conn.execute("DELETE FROM events WHERE expires < ?1", [now]);
    let _ = conn.execute("DELETE FROM sessions WHERE last_seen < ?1 AND NOT EXISTS (SELECT 1 FROM events e WHERE e.stream=sessions.id)", [now - EVENT_DAYS * DAY_MS]);
    let cutoff = day_ms(now - 400 * DAY_MS);
    let _ = conn.execute("DELETE FROM activity WHERE day < ?1", [&cutoff]);
    let _ = conn.execute("DELETE FROM installs WHERE last_day < ?1", [&cutoff]);
    let _ = conn.execute("DELETE FROM device_aliases WHERE NOT EXISTS (SELECT 1 FROM installs i WHERE i.app=device_aliases.app AND i.traffic=device_aliases.traffic AND i.install=device_aliases.install)", []);
}

type Target = (PathBuf, usize);

enum Flush {
    Pending(Target),
    Switch(Target, Duration),
}

pub struct Flusher(mpsc::Sender<Flush>);

impl Flusher {
    fn target(cfg: &crate::config::Config) -> Target {
        (cfg.state.clone(), cfg.analytics_max_events_per_device)
    }

    fn interval(cfg: &crate::config::Config) -> Duration {
        Duration::from_secs_f64(cfg.analytics_flush_interval.max(0.1))
    }

    pub fn start(cfg: &crate::config::Config) -> Self {
        let (tx, rx) = mpsc::channel();
        let mut current = Self::target(cfg);
        let mut interval = Self::interval(cfg);
        thread::spawn(move || {
            let mut pending = HashSet::new();
            loop {
                match rx.recv_timeout(interval) {
                    Ok(Flush::Pending(target)) => { pending.insert(target); }
                    Ok(Flush::Switch(next, delay)) => {
                        pending.insert(current);
                        current = next;
                        interval = delay;
                        pending.insert(current.clone());
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => { pending.insert(current.clone()); }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                // A request already in flight can append to the previous directory
                // after the switch. Its notification carries that exact target.
                pending.retain(|(path, limit)| flush_spool(path, *limit).is_err());
            }
        });
        Self(tx)
    }

    pub fn switch(&self, cfg: &crate::config::Config) {
        let _ = self.0.send(Flush::Switch(Self::target(cfg), Self::interval(cfg)));
    }

    pub fn kick(&self, cfg: &crate::config::Config) {
        let _ = self.0.send(Flush::Pending(Self::target(cfg)));
    }
}
