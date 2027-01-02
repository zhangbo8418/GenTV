use crate::state::AppState;
use crate::util::{canonical_uuid, sqlite_conn, Response};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use base64::Engine;
use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

static VERSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]+(?:\.[0-9]+){0,2}(?:-[a-zA-Z0-9.]+)?$").unwrap());

fn read_json(body: &[u8], limit: usize) -> Result<Value, ()> {
    if body.is_empty() || body.len() > limit { return Err(()); }
    serde_json::from_slice(body).map_err(|_| ())
}

fn read_body(body: &[u8], limit: usize) -> Result<&[u8], ()> {
    if body.is_empty() || body.len() > limit { return Err(()); }
    Ok(body)
}

pub fn analytics(st: &AppState, headers: &HeaderMap, body: &[u8], peer: &str) -> Response {
    if st.rate.limited("events", headers, peer) {
        return json_error(StatusCode::TOO_MANY_REQUESTS, &[]);
    }
    match crate::analytics::ingest(st, headers, body) {
        Ok(()) => json_error(StatusCode::NO_CONTENT, &[]),
        Err(crate::analytics::IngestError::Signature) => json_error(StatusCode::UNAUTHORIZED, &[]),
        Err(crate::analytics::IngestError::BadRequest) => json_error(StatusCode::BAD_REQUEST, &[]),
        Err(crate::analytics::IngestError::Unavailable) => json_error(StatusCode::SERVICE_UNAVAILABLE, &[]),
    }
}

fn events(st: &AppState, body: &[u8]) -> Result<(), ()> {
    let batch = read_json(body, 65536)?;
    let obj = batch.as_object().ok_or(())?;
    let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    keys.sort();
    if keys != ["android_sdk", "app", "app_version", "events", "schema_version", "session_id"] { return Err(()); }
    if batch["schema_version"].as_i64() != Some(1) || batch["app"] != "gentv_mobile" { return Err(()); }
    canonical_uuid(batch["session_id"].as_str().ok_or(())?).ok_or(())?;
    let version = batch["app_version"].as_str().ok_or(())?;
    if version.len() > 40 || !VERSION.is_match(version) { return Err(()); }
    let sdk = batch["android_sdk"].as_i64().ok_or(())?;
    if !(26..=100).contains(&sdk) { return Err(()); }
    let rows = batch["events"].as_array().ok_or(())?;
    if rows.is_empty() || rows.len() > 50 { return Err(()); }
    let now = crate::util::now_ms();
    let mut validated = Vec::new();
    for row in rows {
        let r = row.as_object().ok_or(())?;
        let mut k: Vec<&str> = r.keys().map(String::as_str).collect();
        k.sort();
        if k != ["event_id", "name", "occurred_at", "value"] { return Err(()); }
        let id = canonical_uuid(r["event_id"].as_str().ok_or(())?).ok_or(())?;
        let at = r["occurred_at"].as_i64().ok_or(())?;
        if !r["occurred_at"].is_i64() || at < now - 2 * 86400000 || at > now + 300000 { return Err(()); }
        let name = r["name"].as_str().ok_or(())?;
        let value = r["value"].as_str().ok_or(())?;
        if !crate::analytics::valid_event("gentv_mobile", name, value) { return Err(()); }
        validated.push((id, at, now, version.to_string(), name.to_string(), value.to_string()));
    }
    let cfg = st.cfg_snapshot();
    let conn = sqlite_conn(&cfg.state.join("mobile.sqlite3")).map_err(|_| ())?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS events(id TEXT PRIMARY KEY, occurred INTEGER, received INTEGER, version TEXT, name TEXT, value TEXT);
         CREATE TABLE IF NOT EXISTS totals(day TEXT, version TEXT, name TEXT, value TEXT, count INTEGER, PRIMARY KEY(day,version,name,value));"
    ).map_err(|_| ())?;
    for row in validated {
        let changed = conn.execute("INSERT OR IGNORE INTO events VALUES(?1,?2,?3,?4,?5,?6)",
            rusqlite::params![row.0, row.1, row.2, row.3, row.4, row.5]).map_err(|_| ())?;
        if changed > 0 {
            let day = DateTime::from_timestamp_millis(row.1).ok_or(())?.with_timezone(&Utc).format("%Y-%m-%d").to_string();
            conn.execute("INSERT INTO totals VALUES(?1,?2,?3,?4,1) ON CONFLICT(day,version,name,value) DO UPDATE SET count=count+1",
                rusqlite::params![day, row.3, row.4, row.5]).map_err(|_| ())?;
        }
    }
    conn.execute("DELETE FROM events WHERE received < ?1", [now - 30 * 86400000]).map_err(|_| ())?;
    Ok(())
}

fn feedback(st: &AppState, body: &[u8]) -> Result<(StatusCode, &'static str), ()> {
    let data = read_json(body, 2 * 1024 * 1024)?;
    let obj = data.as_object().ok_or(())?;
    let required = ["app", "type", "feedback", "page", "platform", "version", "device", "os", "email", "user_id", "source"];
    if !required.iter().all(|k| obj.contains_key(*k)) { return Err(()); }
    if obj.keys().any(|k| !required.contains(&k.as_str()) && k != "screenshot_base64") { return Err(()); }
    if obj.values().any(|v| !v.is_string()) { return Err(()); }
    if obj["app"] != "GenTV" || obj["platform"] != "android" || obj["source"] != "in-app" { return Err(()); }
    if !matches!(obj["type"].as_str(), Some("bug" | "feature" | "praise" | "question")) { return Err(()); }
    let message = obj["feedback"].as_str().ok_or(())?;
    if message.trim().is_empty() || message.chars().count() > 24000 { return Err(()); }
    for key in required.iter().filter(|k| **k != "feedback") {
        if obj[*key].as_str().ok_or(())?.len() > 256 { return Err(()); }
    }
    if let Some(shot) = obj.get("screenshot_base64") {
        let bytes = base64::engine::general_purpose::STANDARD.decode(shot.as_str().ok_or(())?).map_err(|_| ())?;
        if bytes.len() > 1024 * 1024 || !(bytes.starts_with(b"\xff\xd8\xff") || bytes.starts_with(b"\x89PNG\r\n\x1a\n")) {
            return Err(());
        }
    }
    let cfg = st.cfg_snapshot();
    let conn = sqlite_conn(&cfg.state.join("feedback.sqlite3")).map_err(|_| ())?;
    conn.execute_batch("CREATE TABLE IF NOT EXISTS feedback(id TEXT PRIMARY KEY, received INTEGER, payload TEXT)").map_err(|_| ())?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
    conn.execute("DELETE FROM feedback WHERE received < ?1", [now - 30 * 86400]).map_err(|_| ())?;
    let count: i64 = conn.query_row("SELECT count(*) FROM feedback", [], |r| r.get(0)).map_err(|_| ())?;
    if count >= 10000 { return Ok((StatusCode::SERVICE_UNAVAILABLE, "{\"success\":false}")); }
    conn.execute("INSERT INTO feedback VALUES(?1,?2,?3)",
        rusqlite::params![uuid::Uuid::new_v4().to_string(), now, serde_json::to_string(&data).unwrap_or_default()])
        .map_err(|_| ())?;
    Ok((StatusCode::CREATED, "{\"success\":true}"))
}

fn json_error(status: StatusCode, body: &[u8]) -> Response {
    let mut out = Response::new(axum::body::Body::from(body.to_vec()));
    *out.status_mut() = status;
    out.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    out.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    out
}

pub fn handle(st: &AppState, method: &Method, path: &str, headers: &HeaderMap,
              body: &[u8], peer: &str) -> Response {
    if method != Method::POST {
        let mut out = Response::new(axum::body::Body::empty());
        *out.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
        out.headers_mut().insert(header::ALLOW, HeaderValue::from_static("POST"));
        return out;
    }
    let kind = path.rsplit('/').next().unwrap_or("");
    if st.rate.limited(kind, headers, peer) {
        return json_error(StatusCode::TOO_MANY_REQUESTS, &[]);
    }
    let result = if kind == "events" { events(st, body).map(|_| (StatusCode::NO_CONTENT, "")) }
    else { feedback(st, body) };
    match result {
        Ok((status, text)) => json_error(status, text.as_bytes()),
        Err(()) => json_error(StatusCode::BAD_REQUEST, b"{\"success\":false}"),
    }
}
