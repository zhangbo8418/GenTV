use crate::config::Config;
use crate::util::{join_url, regular_size, sha256_hex, url_quote};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub const MAX_CATALOG_BYTES: usize = 256 * 1024;
pub const MAX_IMAGE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_ENTRIES: usize = 100;
const MAX_SCREENSHOTS: usize = 6;
const MAX_HOME_SHOWS: usize = 3;
pub const MAX_APK_BYTES: u64 = 256 * 1024 * 1024;

static FILE_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9._-]{0,94}\.(?:jpg|jpeg|png|webp)$").unwrap());
static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,63}$").unwrap());
static PACKAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9_]*(?:\.[A-Za-z][A-Za-z0-9_]*)+$").unwrap());
static APK_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9._-]{0,94}\.apk$").unwrap());
static SHA256: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{64}$").unwrap());
static REPOSITORY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9-]{0,38}/[A-Za-z0-9._-]{1,100}$").unwrap());
static HOST_VERSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(0|[1-9][0-9]{0,5})\.(0|[1-9][0-9]{0,5})\.(0|[1-9][0-9]{0,5})$").unwrap());
static MIRROR_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^gentv-ext-[a-f0-9]{64}\.apk$").unwrap());
static MIRROR_ICON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^gentv-ext-icon-[a-f0-9]{64}\.(?:jpg|jpeg|png|webp)$").unwrap());

const SOURCES: &[&str] = &["official", "community"];
const CATEGORIES: &[&str] = &["entertainment", "home-media", "tools"];
const TEXT_LIMITS: &[(&str, usize)] = &[("name", 40), ("summary", 120), ("description", 600), ("author", 60)];
const OPTIONAL_TEXT_LIMITS: &[(&str, usize)] = &[("headline", 40), ("intro", 120), ("requirement", 80), ("notice", 80)];

fn valid_min_sdk(value: Option<&Value>) -> bool {
    matches!(value.and_then(Value::as_i64), Some(n) if (1..=10000).contains(&n))
}

pub fn content_type(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("").to_lowercase().as_str() {
        "jpg" | "jpeg" => "image/jpeg", "png" => "image/png", "webp" => "image/webp", _ => "application/octet-stream",
    }
}

fn read_snapshot(directory: &Path, name: &str) -> Value {
    fs::read(directory.join(name)).ok()
        .filter(|d| d.len() <= MAX_CATALOG_BYTES)
        .and_then(|d| serde_json::from_slice::<Value>(&d).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({}))
}

fn valid_image(path: &Path) -> Option<PathBuf> {
    match regular_size(path) {
        Ok(size) if size > 0 && size <= MAX_IMAGE_BYTES => Some(path.to_path_buf()),
        _ => None,
    }
}

pub fn image_file(name: &str, root: &Path, mirror: &Path) -> Option<PathBuf> {
    if !FILE_NAME.is_match(name) { return None; }
    if let Some(found) = valid_image(&root.join(name)) { return Some(found); }
    if MIRROR_ICON.is_match(name) { return valid_image(&mirror.join("icons").join(name)); }
    None
}

fn certificate(raw: &Value) -> Result<String, ()> {
    raw.get("signingCertificateSha256").and_then(Value::as_str)
        .filter(|s| SHA256.is_match(s)).map(|s| s.to_string()).ok_or(())
}

fn mirror_identity(raw: &Value) -> Result<Value, ()> {
    let repo = raw.get("repository").and_then(Value::as_str).filter(|s| REPOSITORY.is_match(s)).ok_or(())?;
    Ok(json!({"upstream": repo, "package": raw.get("package").and_then(Value::as_str).unwrap_or(""),
        "certificate": certificate(raw)?, "pinned": raw.get("apk").is_some()}))
}

fn hosted_apk(raw: &Value, base: &str, releases: Option<&Path>) -> Result<Option<Value>, ()> {
    if !raw.is_object() { return Err(()); }
    let name = raw.get("file").and_then(Value::as_str).filter(|s| APK_NAME.is_match(s)).ok_or(())?;
    let size = raw.get("size").and_then(Value::as_u64).filter(|s| *s > 0 && *s <= MAX_APK_BYTES).ok_or(())?;
    let sha = raw.get("sha256").and_then(Value::as_str).filter(|s| SHA256.is_match(s)).ok_or(())?;
    let version = raw.get("versionName").and_then(Value::as_str).filter(|s| s.len() <= 32).ok_or(())?;
    let code = raw.get("versionCode").and_then(Value::as_i64).filter(|c| *c > 0).ok_or(())?;
    if let Some(dir) = releases {
        if regular_size(&dir.join(name)).unwrap_or(0) != size { return Ok(None); }
    }
    let mut apk = json!({"url": join_url(base, &format!("releases/{}", url_quote(name))),
        "fileName": name, "size": size, "sha256": sha, "versionName": version, "versionCode": code});
    if valid_min_sdk(raw.get("minSdk")) { apk["minSdk"] = raw["minSdk"].clone(); }
    Ok(Some(apk))
}

fn text(entry: &Value, key: &str, limit: usize) -> Result<String, ()> {
    entry.get(key).and_then(Value::as_str)
        .map(str::trim).filter(|s| !s.is_empty() && s.chars().count() <= limit)
        .map(|s| s.to_string()).ok_or(())
}

fn string_list(entry: &Value, key: &str, max: usize, min_len: usize, max_len: usize) -> Result<Vec<String>, ()> {
    let list = entry.get(key).and_then(Value::as_array).filter(|v| v.len() <= max).ok_or(())?;
    let mut out = Vec::new();
    for item in list {
        let s = item.as_str().ok_or(())?;
        let t = s.trim();
        if t.chars().count() < min_len || t.chars().count() > max_len { return Err(()); }
        out.push(t.to_string());
    }
    Ok(out)
}

enum Assets<'a> {
    Local(&'a Value),
    External,
}

fn entry(raw: &Value, cfg: &Config, assets: &Assets<'_>, ids_only: bool) -> Result<Value, ()> {
    let base = &cfg.base;
    let mirror = cfg.mirror_dir();
    let external = matches!(assets, Assets::External);
    // A static mirror has filenames, not image digests. Use a stable revision of its
    // entry for cache busting without downloading artwork or exposing signed URLs.
    let revision = external.then(|| sha256_hex(&crate::util::json_bytes(raw)));
    let image = |file: &str| -> Option<String> {
        if !FILE_NAME.is_match(file) { return None; }
        let hash = if let Some(version) = revision.as_ref() {
            version.clone()
        } else {
            let found = image_file(file, &cfg.extensions, &mirror)?;
            if ids_only { return Some(String::new()); }
            sha256_hex(&fs::read(found).ok()?)
        };
        Some(format!("{}/extensions/{}?v={}", base.trim_end_matches('/'), url_quote(file), &hash[..16]))
    };
    let id = raw.get("id").and_then(Value::as_str).filter(|s| ID.is_match(s)).ok_or(())?;
    let package = raw.get("package").and_then(Value::as_str)
        .filter(|s| s.len() <= 120 && PACKAGE.is_match(s)).ok_or(())?;
    let source = raw.get("source").and_then(Value::as_str).filter(|s| SOURCES.contains(s)).ok_or(())?;
    let mut result = Map::new();
    result.insert("id".into(), json!(id));
    result.insert("package".into(), json!(package));
    result.insert("source".into(), json!(source));
    for (key, limit) in TEXT_LIMITS {
        let value = text(raw, key, *limit)?;
        let en = if raw.get(format!("{key}En")).is_some() {
            text(raw, &format!("{key}En"), *limit)?
        } else { value.clone() };
        result.insert((*key).into(), json!(value));
        result.insert(format!("{key}En"), json!(en));
    }
    if let Some(cat) = raw.get("category") {
        if !cat.as_str().map(|s| CATEGORIES.contains(&s)).unwrap_or(false) { return Err(()); }
        result.insert("category".into(), cat.clone());
    }
    for (key, limit) in OPTIONAL_TEXT_LIMITS {
        if raw.get(*key).is_some() || raw.get(format!("{key}En")).is_some() {
            result.insert((*key).into(), json!(text(raw, key, *limit)?));
            result.insert(format!("{key}En"), json!(text(raw, &format!("{key}En"), *limit)?));
        }
    }
    if result.contains_key("headline") != result.contains_key("intro") { return Err(()); }
    let tags = string_list(raw, "tags", 6, 1, 16)?;
    let tags_en = if raw.get("tagsEn").is_some() { string_list(raw, "tagsEn", 6, 1, 24)? }
        else { string_list(raw, "tags", 6, 1, 24)? };
    result.insert("tags".into(), json!(tags));
    result.insert("tagsEn".into(), json!(tags_en));
    let shows = string_list(raw, "homeShows", MAX_HOME_SHOWS, 1, 16)?;
    if let Some(shows_en) = raw.get("homeShowsEn") {
        let list = shows_en.as_array().ok_or(())?;
        if list.len() != shows.len() { return Err(()); }
        let mut parsed = Vec::new();
        for s in list {
            let t = s.as_str().unwrap_or("").trim();
            if t.is_empty() || t.chars().count() > 24 { return Err(()); }
            parsed.push(t.to_string());
        }
        if !shows.is_empty() {
            result.insert("homeShows".into(), json!(shows));
            if !parsed.is_empty() { result.insert("homeShowsEn".into(), json!(parsed)); }
        }
    } else if !shows.is_empty() {
        result.insert("homeShows".into(), json!(shows));
    }
    let version = raw.get("versionName").and_then(Value::as_str).filter(|s| s.len() <= 32).unwrap_or("");
    if !version.is_empty() { result.insert("versionName".into(), json!(version)); }
    let shots = raw.get("screenshots").and_then(Value::as_array)
        .filter(|v| !v.is_empty() && v.len() <= MAX_SCREENSHOTS).ok_or(())?;
    let mut shot_urls = Vec::new();
    for shot in shots {
        let file = shot.get("file").and_then(Value::as_str).ok_or(())?;
        let url = image(file).ok_or(())?;
        let caption = shot.get("caption").and_then(Value::as_str).unwrap_or("");
        let caption_en = shot.get("captionEn").and_then(Value::as_str).unwrap_or(caption);
        if caption.chars().count() > 60 || caption_en.chars().count() > 80 { return Err(()); }
        if !ids_only {
            shot_urls.push(json!({"url": url, "caption": caption, "captionEn": caption_en}));
        }
    }
    result.insert("screenshots".into(), json!(shot_urls));
    let repository = if let Some(repo) = raw.get("repository") {
        let repo = repo.as_str().filter(|s| REPOSITORY.is_match(s)).ok_or(())?;
        result.insert("repository".into(), json!({"url": format!("https://github.com/{repo}"), "fullName": repo}));
        Some(repo.to_string())
    } else { None };
    // Public directory entries without a downloadable APK may omit the certificate.
    // A download always requires the pinned SHA-256 and signing certificate.
    let certificate = if raw.get("apk").is_some() || (!external && repository.is_some()) {
        Some(certificate(raw)?)
    } else { None };
    let mut apk = if let Some(pinned) = raw.get("apk") {
        let dir = (!external).then(|| cfg.releases_dir());
        hosted_apk(pinned, base, dir.as_deref())?
    } else { None };
    if ids_only { return Ok(json!({"id": id, "package": package})); }
    if let Some(icon) = raw.get("icon").and_then(Value::as_str) {
        if let Some(url) = image(icon) { result.insert("icon".into(), json!(url)); }
    }
    if let Some(cert) = certificate {
        if let (Some(_), Assets::Local(snapshot)) = (&repository, assets) {
            let info = snapshot.get(id);
            if let Some(info) = info.and_then(Value::as_object) {
                if info.get("identity") == Some(&mirror_identity(raw)?) {
                    if let Some(repo_info) = info.get("repository").and_then(Value::as_object) {
                        if let Some(entry_repo) = result.get_mut("repository").and_then(Value::as_object_mut) {
                            for (k, v) in repo_info { entry_repo.insert(k.clone(), v.clone()); }
                        }
                    }
                    if !result.contains_key("icon") {
                        if let Some(icon) = info.get("icon").and_then(Value::as_str) {
                            if let Some(url) = image(icon) { result.insert("icon".into(), json!(url)); }
                        }
                    }
                    if raw.get("apk").is_none() {
                        if let Some(cached) = info.get("apk") {
                            if cached.get("file").and_then(Value::as_str).map(|s| MIRROR_NAME.is_match(s)).unwrap_or(false) {
                                apk = hosted_apk(cached, base, Some(&mirror.join("apks")))?;
                                if let (Some(apk), Some(at)) = (apk.as_mut(), cached.get("publishedAt")) {
                                    apk["publishedAt"] = at.clone();
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some(apk) = apk.as_mut() {
            apk["signingCertificateSha256"] = json!(cert);
            result.insert("apk".into(), apk.clone());
        }
    }
    Ok(Value::Object(result))
}

fn host_version(value: &str) -> Option<(u64, u64, u64)> {
    let caps = HOST_VERSION.captures(value)?;
    Some((caps[1].parse().ok()?, caps[2].parse().ok()?, caps[3].parse().ok()?))
}

pub fn catalog_entries(root: &Path) -> Result<Vec<Value>, ()> {
    let data = fs::read(root.join("catalog.json")).map_err(|_| ())?;
    if data.len() > MAX_CATALOG_BYTES { return Err(()); }
    let value: Value = serde_json::from_slice(&data).map_err(|_| ())?;
    value.get("extensions").and_then(Value::as_array).map(|v| v.iter().take(MAX_ENTRIES).cloned().collect()).ok_or(())
}

fn visible_entries(cfg: &Config, user_agent: &str, ids_only: bool) -> Vec<Value> {
    let root = cfg.extensions_root();
    let mirror = cfg.mirror_dir();
    let entries = match catalog_entries(&root) { Ok(e) => e, Err(_) => return Vec::new() };
    let snapshot = if ids_only { json!({}) } else { read_snapshot(&mirror, "index.json") };
    let pinned_sdks = if ids_only { json!({}) } else { read_snapshot(&mirror, "pinned-min-sdk.json") };
    filter_entries(cfg, user_agent, entries, Assets::Local(&snapshot), &pinned_sdks, ids_only)
        .unwrap_or_default()
}

pub(crate) fn client_agent(agent: &str) -> &str {
    if agent.strip_prefix("GenTV/").and_then(host_version).is_some() { agent } else { "GenTV-Catalog/1.0" }
}

/// Accept both the shared-folder schema and the public wire schema. Only validated
/// basenames are published under this server's origin. Never dereference entry URLs.
pub(crate) fn external_manifest(cfg: &Config, agent: &str, doc: &Value) -> Option<Value> {
    let rows = doc.get("extensions")?.as_array()?;
    let mut entries = Vec::new();
    for mut row in rows.iter().take(MAX_ENTRIES).cloned() {
        let Some(obj) = row.as_object_mut() else { continue };
        for key in ["homeShows", "tags"] { obj.entry(key).or_insert_with(|| json!([])); }
        if let Some(full) = row["repository"]["fullName"].as_str() {
            row["repository"] = json!(full);
        }
        if let Some(icon) = row.get("icon").and_then(Value::as_str) {
            row["icon"] = json!(crate::external::file_name(icon, "extensions").unwrap_or_default());
        }
        if let Some(shots) = row.get_mut("screenshots").and_then(Value::as_array_mut) {
            for shot in shots {
                if let Some(url) = shot.get("url").and_then(Value::as_str) {
                    shot["file"] = json!(crate::external::file_name(url, "extensions").unwrap_or_default());
                }
            }
        }
        if let Some(url) = row["apk"]["url"].as_str() {
            row["apk"]["file"] = json!(crate::external::file_name(url, "releases").unwrap_or_default());
        }
        if let Some(cert) = row["apk"].get("signingCertificateSha256").cloned() {
            if row.get("signingCertificateSha256").is_some_and(|pin| *pin != cert) { continue; }
            row["signingCertificateSha256"] = cert;
        }
        entries.push(row);
    }
    if !rows.is_empty() && entries.is_empty() { return None; }
    let items = filter_entries(cfg, agent, entries, Assets::External, &Value::Null, false)?;
    let result = json!({"extensions":items});
    (crate::util::json_bytes(&result).len() <= MAX_CATALOG_BYTES).then_some(result)
}

fn filter_entries(cfg: &Config, user_agent: &str, entries: Vec<Value>, assets: Assets<'_>,
                  pinned_sdks: &Value, ids_only: bool) -> Option<Vec<Value>> {
    let client = user_agent.strip_prefix("GenTV/").and_then(host_version);
    let mut result = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut eligible = 0;
    for raw in entries {
        if let Some(minimum) = raw.get("minHostVersion") {
            let Some(required) = minimum.as_str().and_then(host_version) else { continue; };
            if client.is_none_or(|v| v < required) { continue; }
        }
        eligible += 1;
        let Ok(mut item) = entry(&raw, cfg, &assets, ids_only) else { continue };
        if !ids_only {
            if raw.get("apk").is_some() {
                if let Some(apk) = item.get_mut("apk") {
                    if let Some(sdk) = apk.get("sha256").and_then(Value::as_str).and_then(|sha| pinned_sdks.get(sha)) {
                        if valid_min_sdk(Some(sdk)) { apk["minSdk"] = sdk.clone(); }
                    }
                }
            }
            if let Some(minimum) = raw.get("minHostVersion") { item["minHostVersion"] = minimum.clone(); }
        }
        let id = item.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        let pkg = item.get("package").and_then(Value::as_str).unwrap_or("").to_string();
        if id.is_empty() || seen.contains(&id) || seen.contains(&pkg) { continue; }
        seen.insert(id); seen.insert(pkg);
        result.push(item);
    }
    (eligible == 0 || !result.is_empty()).then_some(result)
}

pub fn manifest(cfg: &Config, user_agent: &str) -> Value {
    json!({"extensions": visible_entries(cfg, user_agent, false)})
}
pub fn catalog_ids(cfg: &Config, user_agent: &str) -> Vec<String> {
    visible_entries(cfg, user_agent, true).into_iter()
        .filter_map(|v| v.get("id").and_then(Value::as_str).map(str::to_string)).collect()
}
