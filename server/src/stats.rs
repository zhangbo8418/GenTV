use crate::util::sqlite_conn;
use chrono::Utc;
use serde_json::Value;
use std::path::Path;

pub fn record_session(state: &Path, version: i64, seconds: i64) -> Result<(), ()> {
    if !(1..=1000000).contains(&version) || !(0..=86400).contains(&seconds) { return Err(()); }
    let conn = sqlite_conn(&state.join("stats.sqlite3")).map_err(|_| ())?;
    conn.execute_batch("CREATE TABLE IF NOT EXISTS daily(day TEXT, version INTEGER, sessions INTEGER, seconds INTEGER, PRIMARY KEY(day,version))")
        .map_err(|_| ())?;
    let day = Utc::now().format("%Y-%m-%d").to_string();
    conn.execute(
        "INSERT INTO daily VALUES(?1,?2,1,?3) ON CONFLICT(day,version) DO UPDATE SET sessions=sessions+1,seconds=seconds+excluded.seconds",
        rusqlite::params![day, version, seconds],
    ).map_err(|_| ())?;
    Ok(())
}

pub fn valid_event(value: &Value) -> Option<(i64, i64)> {
    let mut keys: Vec<&str> = value.as_object()?.keys().map(String::as_str).collect();
    keys.sort();
    if keys != ["event", "foregroundSeconds", "versionCode"] { return None; }
    if value.get("event")?.as_str()? != "session" { return None; }
    let version = value.get("versionCode")?.as_i64()?;
    let seconds = value.get("foregroundSeconds")?.as_i64()?;
    // Python checks `type(x) is int`, so reject floats stored as JSON numbers.
    if !value["versionCode"].is_i64() || !value["foregroundSeconds"].is_i64() { return None; }
    if !(1..=1000000).contains(&version) || !(0..=86400).contains(&seconds) { return None; }
    Some((version, seconds))
}
