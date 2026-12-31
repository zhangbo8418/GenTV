use crate::config::Config;
use serde_json::Value;
use std::fs;

pub const MAX_TV_UPDATE_BYTES: usize = 65536;
const FIXED_TV_VERSION: (u64, u64, u64) = (3, 7, 28);
const OLD_TV_MIN_SDK: i64 = 24;

fn tv_version(agent: &str) -> Option<(u64, u64, u64)> {
    let parts: Vec<&str> = agent.strip_prefix("GenTV/")?.split('.').collect();
    if parts.len() != 3 { return None; }
    if !parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) { return None; }
    Some((parts[0].parse().ok()?, parts[1].parse().ok()?, parts[2].parse().ok()?))
}

pub fn held_release(cfg: &Config, agent: &str) -> Option<Value> {
    let version = tv_version(agent)?;
    let raw = fs::read(cfg.state.join("update-hold.json")).ok()?;
    let data: Value = serde_json::from_slice(&raw).ok()?;
    let key = format!("{}.{}.{}", version.0, version.1, version.2);
    let held = data.get(&key)?;
    (held.is_object() && held.get("versionName").and_then(Value::as_str) == Some(&key)).then(|| held.clone())
}

pub fn sdk_floor(agent: &str, release: Value) -> Value {
    let Some(version) = tv_version(agent) else { return release; };
    if version >= FIXED_TV_VERSION { return release; }
    let declared = release.get("minSdk").and_then(Value::as_i64);
    match declared {
        Some(n) if n < OLD_TV_MIN_SDK => {
            let mut out = release;
            if let Some(obj) = out.as_object_mut() { obj.insert("minSdk".into(), serde_json::json!(OLD_TV_MIN_SDK)); }
            out
        }
        _ => release,
    }
}

pub fn load(cfg: &Config, platform: &str, user_agent: &str) -> Option<Vec<u8>> {
    let mut manifest = cfg.state.join(if platform == "tv" { "update.json" } else { "update-mobile.json" });
    // Previously distributed TV builds used a debug certificate; keep their compatible channel immutable.
    if platform == "tv" {
        let legacy_caps = regex::Regex::new(r"^GenTV/3\.(?:[0-6])(?:\.[0-9]+)?$").unwrap();
        if legacy_caps.is_match(user_agent) {
            let legacy = cfg.state.join("update-legacy.json");
            if legacy.is_file() { manifest = legacy; }
        }
    }
    let raw = fs::read(&manifest).ok()?;
    let mut release: Value = serde_json::from_slice(&raw).ok()?;
    if platform == "tv" {
        release = held_release(cfg, user_agent).unwrap_or_else(|| sdk_floor(user_agent, release));
    }
    let mut body = serde_json::to_vec(&release).unwrap_or_default();
    if platform == "tv" && body.len() > MAX_TV_UPDATE_BYTES {
        if let Some(obj) = release.as_object_mut() {
            if obj.remove("releaseNotes").is_some() {
                body = serde_json::to_vec(&release).unwrap_or_default();
            }
        }
    }
    Some(body)
}
