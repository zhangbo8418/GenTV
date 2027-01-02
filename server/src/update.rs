use crate::apk::{ApkKind, Paths};
use crate::config::Config;
use serde_json::Value;
use std::fs;

pub const MAX_TV_UPDATE_BYTES: usize = 65536;
const FIXED_TV_VERSION: (u64, u64, u64) = (3, 7, 28);
const OLD_TV_MIN_SDK: i64 = 24;

pub fn numeric_version(name: &str) -> bool {
    name.split('.').count() <= 3
        && name
            .split('.')
            .all(|n| n.bytes().all(|b| b.is_ascii_digit()) && n.parse::<i32>().is_ok())
}

fn tv_version(agent: &str) -> Option<(u64, u64, u64)> {
    let parts: Vec<&str> = agent.strip_prefix("GenTV/")?.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    if !parts
        .iter()
        .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    Some((
        parts[0].parse().ok()?,
        parts[1].parse().ok()?,
        parts[2].parse().ok()?,
    ))
}

pub fn held_release(cfg: &Config, agent: &str) -> Option<Value> {
    let version = tv_version(agent)?;
    let raw = fs::read(cfg.state.join("update-hold.json")).ok()?;
    let data: Value = serde_json::from_slice(&raw).ok()?;
    let key = format!("{}.{}.{}", version.0, version.1, version.2);
    let held = data.get(&key)?;
    (held.is_object() && held.get("versionName").and_then(Value::as_str) == Some(&key))
        .then(|| held.clone())
}

pub fn sdk_floor(agent: &str, release: Value) -> Value {
    let Some(version) = tv_version(agent) else {
        return release;
    };
    if version >= FIXED_TV_VERSION {
        return release;
    }
    let declared = release.get("minSdk").and_then(Value::as_i64);
    match declared {
        Some(n) if n < OLD_TV_MIN_SDK => {
            let mut out = release;
            if let Some(obj) = out.as_object_mut() {
                obj.insert("minSdk".into(), serde_json::json!(OLD_TV_MIN_SDK));
            }
            out
        }
        _ => release,
    }
}

pub fn load(
    cfg: &Config,
    platform: &str,
    user_agent: &str,
    cache: &crate::baked::Cache,
    settings: &crate::settings::Settings,
) -> Option<Vec<u8>> {
    let tv = platform == "tv";
    let kind = if tv { ApkKind::Tv } else { ApkKind::Phone };
    let held = tv.then(|| held_release(cfg, user_agent)).flatten();
    let legacy = cfg.state.join("update-legacy.json");
    let use_legacy = tv
        && legacy.is_file()
        && regex::Regex::new(r"^GenTV/3\.[0-6](?:\.[0-9]+)?$")
            .unwrap()
            .is_match(user_agent);

    // Keep explicitly held/legacy channels. Never fall through to a different
    // signing identity if a baked file exists but cannot be verified.
    let read = |path| serde_json::from_slice::<Value>(&fs::read(path).ok()?).ok();
    let release = if let Some(held) = held {
        held
    } else {
        let selected = if use_legacy {
            read(legacy)?
        } else if let Some((baked, _)) = cache.current(&Paths::from_cfg(cfg), kind, settings).ok()? {
            baked.manifest()
        } else {
            let mut mirrored = read(cfg.state.join(if tv {
                "update.json"
            } else {
                "update-mobile.json"
            }))?;
            if let Some(Value::String(name)) =
                mirrored.as_object_mut()?.remove("_gentv_mirror_file")
            {
                if !name.ends_with(".apk")
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                {
                    return None;
                }
                let key = if tv { "url" } else { "apk_url" };
                mirrored[key] = Value::String(format!(
                    "{}/releases/{name}",
                    cfg.base.trim_end_matches('/')
                ));
            }
            mirrored
        };
        if tv {
            sdk_floor(user_agent, selected)
        } else {
            selected
        }
    };
    encode(release, platform)
}

pub(crate) fn encode(mut release: Value, platform: &str) -> Option<Vec<u8>> {
    let mut body = serde_json::to_vec(&release).unwrap_or_default();
    if platform == "tv" && body.len() > MAX_TV_UPDATE_BYTES {
        if let Some(obj) = release.as_object_mut() {
            if obj.remove("releaseNotes").is_some() {
                body = serde_json::to_vec(&release).unwrap_or_default();
            }
        }
    }
    (platform != "tv" || body.len() <= MAX_TV_UPDATE_BYTES).then_some(body)
}
