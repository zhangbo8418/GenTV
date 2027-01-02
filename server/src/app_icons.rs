use crate::config::Config;
use crate::util::{atomic_write, join_url, regular_size, sha256_hex};
use regex::Regex;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

const MAX_LIST_BYTES: usize = 1024 * 1024;
pub const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_ICONS: usize = 1000;
const MAX_SIDE: u32 = 4096;
const TIMEOUT: Duration = Duration::from_secs(20);
const USER_AGENT: &str = "GenTV-AppIcons/1.0";
static PACKAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9_]*(?:\.[A-Za-z0-9_]+)+$").unwrap());
static FILE_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{64}\.(?:png|jpg|webp)$").unwrap());

pub(crate) fn valid_file_name(name: &str) -> bool { FILE_NAME.is_match(name) }

fn files_dir(cfg: &Config) -> PathBuf { cfg.app_icons_dir().join("files") }
fn index_path(cfg: &Config) -> PathBuf { cfg.app_icons_dir().join("index.json") }

pub fn load_index(cfg: &Config) -> Value {
    fs::read(index_path(cfg)).ok()
        .and_then(|d| serde_json::from_slice::<Value>(&d).ok())
        .filter(|v| v.get("icons").and_then(Value::as_array).is_some())
        .unwrap_or_else(|| json!({"icons": []}))
}

pub fn image_info(data: &[u8]) -> Option<(&'static str, u32, u32)> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") && data.len() >= 24 && &data[12..16] == b"IHDR" {
        let w = u32::from_be_bytes(data[16..20].try_into().ok()?);
        let h = u32::from_be_bytes(data[20..24].try_into().ok()?);
        return Some(("png", w, h));
    }
    if data.starts_with(b"\xff\xd8") {
        let mut i = 2;
        while i + 9 < data.len() {
            if data[i] != 0xFF { return None; }
            let marker = data[i + 1];
            if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) { i += 2; continue; }
            let length = u16::from_be_bytes(data[i + 2..i + 4].try_into().ok()?) as usize;
            if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
                let h = u16::from_be_bytes(data[i + 5..i + 7].try_into().ok()?) as u32;
                let w = u16::from_be_bytes(data[i + 7..i + 9].try_into().ok()?) as u32;
                return Some(("jpg", w, h));
            }
            if length < 2 { return None; }
            i += 2 + length;
        }
        return None;
    }
    if data.len() >= 30 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        match &data[12..16] {
            b"VP8 " if &data[23..26] == b"\x9d\x01\x2a" => {
                let w = u16::from_le_bytes(data[26..28].try_into().ok()?) as u32 & 0x3FFF;
                let h = u16::from_le_bytes(data[28..30].try_into().ok()?) as u32 & 0x3FFF;
                return Some(("webp", w, h));
            }
            b"VP8L" if data[20] == 0x2F => {
                let bits = u32::from_le_bytes(data[21..25].try_into().ok()?);
                return Some(("webp", (bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1));
            }
            b"VP8X" => {
                let w = u32::from_le_bytes(data[24..27].try_into().ok()?) + 1;
                let h = u32::from_le_bytes(data[27..30].try_into().ok()?) + 1;
                return Some(("webp", w, h));
            }
            _ => {}
        }
    }
    None
}

fn image_url(cfg: &Config, raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") { return None; }
    let host = parsed.host_str()?.to_lowercase();
    if !cfg.app_icon_image_hosts.contains(&host) || parsed.username() != ""
        || parsed.password().is_some() || !matches!(parsed.port(), None | Some(80) | Some(443)) { return None; }
    Some(format!("https://{host}{}{}", parsed.path(),
        parsed.query().map(|q| format!("?{q}")).unwrap_or_default()))
}

fn fetch(client: &reqwest::blocking::Client, url: &str, limit: usize) -> Result<Vec<u8>, ()> {
    let data = client.get(url).header("User-Agent", USER_AGENT).header("Accept", "*/*")
        .timeout(TIMEOUT).send().map_err(|_| ())?
        .bytes().map_err(|_| ())?;
    if data.len() > limit { return Err(()); }
    Ok(data.to_vec())
}

pub fn upstream_entries(cfg: &Config, client: &reqwest::blocking::Client, payload: &[u8]) -> Result<Vec<(String, String)>, ()> {
    let value: Value = serde_json::from_slice(payload).map_err(|_| ())?;
    let items = value.get("list").and_then(Value::as_array).ok_or(())?;
    let mut entries = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in items {
        let Some(obj) = item.as_object() else { continue; };
        let Some(package) = obj.get("packname").and_then(Value::as_str) else { continue; };
        if package.len() > 255 || !PACKAGE.is_match(package) || seen.contains(package) { continue; }
        let Some(url) = obj.get("longicon").and_then(Value::as_str).and_then(|u| image_url(cfg, u)) else { continue; };
        seen.insert(package.to_string());
        entries.push((package.to_string(), url));
        if entries.len() >= MAX_ICONS { break; }
    }
    Ok(entries)
}

pub fn sync(cfg: &Config) -> Result<Value, ()> {
    let client = reqwest::blocking::Client::builder().timeout(TIMEOUT).build().map_err(|_| ())?;
    let files = files_dir(cfg);
    fs::create_dir_all(&files).map_err(|_| ())?;
    let previous: Vec<Value> = load_index(cfg)["icons"].as_array().cloned().unwrap_or_default();
    let entries = upstream_entries(cfg, &client, &fetch(&client, &cfg.app_icon_source_url, MAX_LIST_BYTES)?)?;
    if entries.is_empty() { return Err(()); }
    let mut icons = Vec::new();
    let mut failed = 0usize;
    for (package, url) in entries {
        let item = match fetch(&client, &url, MAX_IMAGE_BYTES)
            .ok().and_then(|data| image_info(&data).map(|info| (data, info)))
            .filter(|(_, (_, w, h))| *w > 0 && *w <= MAX_SIDE && *h > 0 && *h <= MAX_SIDE)
        {
            Some((data, (ext, w, h))) => {
                let digest = sha256_hex(&data);
                let name = format!("{digest}.{ext}");
                if !files.join(&name).is_file() {
                    let _ = atomic_write(&files.join(&name), &data, 0o644);
                }
                json!({"package": package, "file": name, "sha256": digest, "width": w, "height": h, "source": url})
            }
            None => {
                failed += 1;
                previous.iter().find(|p| p.get("package").and_then(Value::as_str) == Some(&package))
                    .filter(|p| p.get("file").and_then(Value::as_str).map(|f| FILE_NAME.is_match(f) && files.join(f).is_file()).unwrap_or(false))
                    .cloned().unwrap_or_else(|| Value::Null)
            }
        };
        if !item.is_null() { icons.push(item); }
    }
    if icons.is_empty() { return Err(()); }
    let index = json!({"source": "dangbei", "syncedAt": crate::util::now_sec(), "icons": icons});
    atomic_write(&index_path(cfg), &serde_json::to_vec_pretty(&index).unwrap_or_default(), 0o644).map_err(|_| ())?;
    let referenced: std::collections::HashSet<String> = index["icons"].as_array().unwrap().iter()
        .filter_map(|i| i.get("file").and_then(Value::as_str).map(str::to_string)).collect();
    for entry in fs::read_dir(&files).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !referenced.contains(&name) && (FILE_NAME.is_match(&name) || name.starts_with(".tmp-")) {
            let _ = fs::remove_file(entry.path());
        }
    }
    eprintln!("app-icons: {} icons mirrored, {failed} failed", icons.len());
    Ok(index)
}

pub fn manifest(cfg: &Config) -> Value {
    render_manifest(cfg, &load_index(cfg), true).unwrap_or_else(|| json!({"icons":[]}))
}

pub(crate) fn render_manifest(cfg: &Config, doc: &Value, local: bool) -> Option<Value> {
    let files = files_dir(cfg);
    let mut icons = Vec::new();
    let rows = doc.get("icons")?.as_array()?;
    for icon in rows.iter().take(MAX_ICONS) {
        let name = icon.get("file").and_then(Value::as_str).or_else(|| {
            if local { return None; }
            crate::external::file_name(icon.get("url")?.as_str()?, "app-icons")
        });
        let Some(name) = name else { continue };
        let Some(package) = icon.get("package").and_then(Value::as_str) else { continue; };
        if !FILE_NAME.is_match(name) || !PACKAGE.is_match(package) { continue; }
        let path = files.join(name);
        if local && (!path.is_file() || path.is_symlink()) { continue; }
        icons.push(json!({"package": package, "url": join_url(&cfg.base, &format!("app-icons/{name}")),
            "width": icon.get("width"), "height": icon.get("height")}));
    }
    (rows.is_empty() || !icons.is_empty()).then(|| json!({"icons": icons}))
}

pub fn image_file(cfg: &Config, name: &str) -> Option<PathBuf> {
    if !FILE_NAME.is_match(name) { return None; }
    let path = files_dir(cfg).join(name);
    if !path.is_file() || path.is_symlink() { return None; }
    (regular_size(&path).ok()? > 0 && regular_size(&path).ok()? <= MAX_IMAGE_BYTES as u64).then_some(path)
}

pub fn content_type(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("") {
        "png" => "image/png", "jpg" => "image/jpeg", "webp" => "image/webp", _ => "application/octet-stream",
    }
}
