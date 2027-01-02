use crate::util::{sqlite_conn, Response};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use regex::Regex;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

const DIGITS: &[u8] = b"0123456789";
const LETTERS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ";
const LENGTH: usize = 4;
const NAME_LIMIT: usize = 15;
const URL_LIMIT: usize = 2048;
const PER_OWNER: i64 = 4;
const TOTAL: i64 = 200000;
static CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9A-HJ-NP-Z]{4}$").unwrap());
static OWNER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{64}$").unwrap());

fn tier_size(letters: usize) -> i64 {
    let mut size: i64 = 1;
    for i in 0..LENGTH { size *= if i < letters { LETTERS.len() as i64 } else { DIGITS.len() as i64 }; }
    let mut count: i64 = 1;
    for i in 0..letters { count = count * (LENGTH - i) as i64 / (i + 1) as i64; }
    size * count
}

fn random_code(letters: usize) -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    let mut places = [false; LENGTH];
    let mut chosen = 0;
    while chosen < letters {
        let idx = rng.gen_range(0..LENGTH);
        if !places[idx] { places[idx] = true; chosen += 1; }
    }
    (0..LENGTH).map(|i| {
        let pool = if places[i] { LETTERS } else { DIGITS };
        pool[rng.gen_range(0..pool.len())] as char
    }).collect()
}

fn tier_codes(letters: usize) -> Vec<String> {
    let mut out = Vec::new();
    for mask in 0..(1usize << LENGTH) {
        if mask.count_ones() as usize != letters { continue; }
        let pools: Vec<&[u8]> = (0..LENGTH).map(|i| if mask & (1 << i) != 0 { LETTERS } else { DIGITS }).collect();
        for i in pools[0] { for j in pools[1] { for k in pools[2] { for l in pools[3] {
            out.push(format!("{}{}{}{}", *i as char, *j as char, *k as char, *l as char));
        } } } }
    }
    out
}

fn allocate(conn: &rusqlite::Connection) -> Result<String, String> {
    for letters in 0..=LENGTH {
        let taken: i64 = conn.query_row("SELECT count(*) FROM codes WHERE letters=?1", [letters as i64], |r| r.get(0))
            .unwrap_or(0);
        if taken >= tier_size(letters) { continue; }
        for _ in 0..64 {
            let code = random_code(letters);
            let exists: i64 = conn.query_row("SELECT count(*) FROM codes WHERE code=?1", [&code], |r| r.get(0))
                .unwrap_or(0);
            if exists == 0 { return Ok(code); }
        }
        let mut stmt = conn.prepare("SELECT code FROM codes WHERE letters=?1").map_err(|e| e.to_string())?;
        let used: std::collections::HashSet<String> = stmt.query_map([letters as i64], |r| r.get(0))
            .map_err(|e| e.to_string())?.flatten().collect();
        let free: Vec<String> = tier_codes(letters).into_iter().filter(|c| !used.contains(c)).collect();
        if let Some(code) = free.first() { return Ok(code.clone()); }
    }
    Err("No share code left".into())
}

fn owner_digest(value: &str) -> Result<String, ()> {
    if !OWNER.is_match(value) { return Err(()); }
    Ok(crate::util::sha256_hex(value.as_bytes()))
}

fn web_url(value: &str) -> Result<String, ()> {
    if value.is_empty() || value.len() > URL_LIMIT || value.chars().any(char::is_whitespace) { return Err(()); }
    let parsed = url::Url::parse(value).map_err(|_| ())?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none()
        || parsed.username() != "" || parsed.password().is_some() || parsed.port().is_some() { return Err(()); }
    Ok(format!("{}{}", parsed.scheme(), &value[parsed.scheme().len()..]))
}

fn valid_name(value: &str) -> Result<String, ()> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().count() > NAME_LIMIT
        || trimmed.chars().any(|c| (c as u32) < 32 || ((c as u32) >= 127 && (c as u32) < 160)) { return Err(()); }
    Ok(trimmed.to_string())
}

fn connect(state: &Path) -> Result<rusqlite::Connection, String> {
    let conn = sqlite_conn(&state.join("share_codes.sqlite3")).map_err(|e| e.to_string())?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS codes(code TEXT PRIMARY KEY, letters INTEGER NOT NULL, owner TEXT NOT NULL, name TEXT NOT NULL, url TEXT NOT NULL, created INTEGER NOT NULL);
         CREATE INDEX IF NOT EXISTS codes_owner ON codes(owner);
         CREATE INDEX IF NOT EXISTS codes_letters ON codes(letters);"
    ).map_err(|e| e.to_string())?;
    Ok(conn)
}

fn create(cfg: &crate::config::Config, headers: &HeaderMap, body: &[u8]) -> Result<(StatusCode, Option<Value>), StatusCode> {
    if body.is_empty() || body.len() > 8192 { return Err(StatusCode::BAD_REQUEST); }
    let data: Value = serde_json::from_slice(body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let obj = data.as_object().ok_or(StatusCode::BAD_REQUEST)?;
    if obj.len() != 3 || !obj.contains_key("owner") || !obj.contains_key("name") || !obj.contains_key("url") {
        return Err(StatusCode::BAD_REQUEST);
    }
    let owner = owner_digest(obj["owner"].as_str().ok_or(StatusCode::FORBIDDEN)?).map_err(|_| StatusCode::FORBIDDEN)?;
    let name = valid_name(obj["name"].as_str().ok_or(StatusCode::BAD_REQUEST)?).map_err(|_| StatusCode::BAD_REQUEST)?;
    let url = web_url(obj["url"].as_str().ok_or(StatusCode::BAD_REQUEST)?).map_err(|_| StatusCode::BAD_REQUEST)?;
    let conn = connect(&cfg.state).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    conn.execute_batch("BEGIN IMMEDIATE").map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let res = (|| -> Result<(StatusCode, Option<Value>), StatusCode> {
        let mine: i64 = conn.query_row("SELECT count(*) FROM codes WHERE owner=?1", [&owner], |r| r.get(0))
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        if mine >= PER_OWNER { return Ok((StatusCode::CONFLICT, Some(json!({"error": "full"})))); }
        let total: i64 = conn.query_row("SELECT count(*) FROM codes", [], |r| r.get(0))
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        if total >= TOTAL { return Ok((StatusCode::SERVICE_UNAVAILABLE, Some(json!({"error": "capacity"})))); }
        let code = allocate(&conn).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let letters = code.bytes().filter(|b| LETTERS.contains(b)).count() as i64;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
        conn.execute("INSERT INTO codes VALUES(?1,?2,?3,?4,?5,?6)",
            rusqlite::params![code, letters, owner, name, url, now])
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        Ok((StatusCode::CREATED, Some(json!({"code": code, "name": name, "url": url}))))
    })();
    match res {
        Ok((status @ StatusCode::CONFLICT, b)) | Ok((status @ StatusCode::SERVICE_UNAVAILABLE, b)) => {
            let _ = conn.execute_batch("ROLLBACK"); Ok((status, b))
        },
        Ok(v) => { conn.execute_batch("COMMIT").map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?; Ok(v) },
        Err(e) => { let _ = conn.execute_batch("ROLLBACK"); Err(e) },
    }
}

fn lookup(state: &Path, code: &str) -> (StatusCode, Option<Value>) {
    if !state.join("share_codes.sqlite3").exists() { return (StatusCode::NOT_FOUND, Some(json!({"error": "missing"}))); }
    let Ok(conn) = connect(state) else { return (StatusCode::SERVICE_UNAVAILABLE, Some(json!({"error": "unavailable"}))); };
    match conn.query_row("SELECT name, url FROM codes WHERE code=?1", [code], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
        Ok((name, url)) => (StatusCode::OK, Some(json!({"code": code, "name": name, "url": url}))),
        Err(_) => (StatusCode::NOT_FOUND, Some(json!({"error": "missing"}))),
    }
}

fn delete(state: &Path, code: &str, headers: &HeaderMap) -> (StatusCode, Option<Value>) {
    let Ok(owner) = headers.get("x-gentv-owner").and_then(|v| v.to_str().ok()).ok_or(()).and_then(owner_digest) else {
        return (StatusCode::FORBIDDEN, Some(json!({"error": "owner"})));
    };
    if !state.join("share_codes.sqlite3").exists() { return (StatusCode::NOT_FOUND, None); }
    let Ok(conn) = connect(state) else { return (StatusCode::SERVICE_UNAVAILABLE, None); };
    match conn.execute("DELETE FROM codes WHERE code=?1 AND owner=?2", rusqlite::params![code, owner]) {
        Ok(1) => (StatusCode::NO_CONTENT, None),
        Ok(_) => (StatusCode::NOT_FOUND, None),
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, None),
    }
}

fn reply(status: StatusCode, body: Option<Value>) -> Response {
    let payload = body.map(|v| serde_json::to_vec(&v).unwrap_or_default()).unwrap_or_default();
    let mut out = Response::new(axum::body::Body::from(payload.clone()));
    *out.status_mut() = status;
    out.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    out.headers_mut().insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    if !payload.is_empty() {
        out.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    }
    out.headers_mut().insert(header::CONTENT_LENGTH, HeaderValue::from_str(&payload.len().to_string()).unwrap());
    out
}

pub fn handle(st: &crate::state::AppState, method: &axum::http::Method, path: &str,
              headers: &HeaderMap, body: &[u8], peer: &str) -> Response {
    let (code, allowed) = if let Some(raw) = path.strip_prefix("/tv/share-codes/") {
        let code = raw.to_uppercase();
        if !CODE.is_match(&code) { return reply(StatusCode::NOT_FOUND, Some(json!({"error": "missing"}))); }
        (Some(code), "GET, DELETE")
    } else { (None, "POST") };
    let kind = if method == axum::http::Method::GET { "share-lookup" } else { "share" };
    if !matches!(method.as_str(), "POST" | "GET" | "DELETE")
        || (code.is_none() && method != axum::http::Method::POST)
        || (code.is_some() && method != axum::http::Method::GET && method != axum::http::Method::DELETE) {
        let mut out = Response::new(axum::body::Body::empty());
        *out.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
        out.headers_mut().insert(header::ALLOW, HeaderValue::from_static(allowed));
        return out;
    }
    if st.rate.limited(kind, headers, peer) {
        let mut out = Response::new(axum::body::Body::empty());
        *out.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        out.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
        return out;
    }
    let cfg = st.cfg_snapshot();
    let (status, payload) = match code {
        None => match create(&cfg, headers, body) {
            Ok(v) => v,
            Err(StatusCode::FORBIDDEN) => (StatusCode::FORBIDDEN, Some(json!({"error": "owner"}))),
            Err(_) => (StatusCode::BAD_REQUEST, Some(json!({"error": "request"}))),
        },
        Some(code) if method == axum::http::Method::GET => lookup(&cfg.state, &code),
        Some(code) => delete(&cfg.state, &code, headers),
    };
    reply(status, payload)
}
