use crate::config::Config;
use crate::util::{regular_size, sha256_hex, url_quote};
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

pub const MAX_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_VIDEO_BYTES: u64 = 100 * 1024 * 1024;
const ALLOWED: &[&str] = &[".jpg", ".jpeg", ".png", ".webp"];
const PREVIEW_SUFFIX: &str = "-preview";
const CAT_VIDEO: &str = "catWallpaperLoop1080p.mp4";
const CAT_PREVIEW: &str = "catWallpaperLoop1080p-preview.jpg";
const AROWANA_VIDEO_LEGACY: &str = "arowanaWallpaperLoop1080p.mp4";
const AROWANA_PREVIEW_LEGACY: &str = "arowanaWallpaperLoop1080p-preview.jpg";
const AROWANA_VIDEO_PREVIOUS: &str = "arowanaWallpaperLoop1080p-v2.mp4";
const AROWANA_PREVIEW_PREVIOUS: &str = "arowanaWallpaperLoop1080p-v2-preview.jpg";
const AROWANA_VIDEO: &str = "arowanaWallpaperLoop1080p-v3.mp4";
const AROWANA_PREVIEW: &str = "arowanaWallpaperLoop1080p-v3-preview.jpg";
const DEFAULT_IMAGE: &str = "gentv-default.jpg";

const EXTRA_VIDEOS: &[(&str, &str, &str, &str, &str)] = &[
    ("pets", "pet-sunlit-cat", "午后橘猫", "Sunlit cat", "pet-sunlit-cat.mp4"),
    ("pets", "pet-halloween-cat", "万圣夜小猫", "Halloween kitten", "pet-halloween-cat.mp4"),
    ("pets", "pet-tea-bear", "茶会小熊", "Tea-time teddy", "pet-tea-bear.mp4"),
    ("pets", "pet-rainbow-ducks", "彩虹小鸭", "Rainbow ducklings", "pet-rainbow-ducks.mp4"),
    ("pets", "pet-bichon", "宠物比熊", "Bichon puppy", "pet-bichon.mp4"),
    ("nature", "nature-sunlit-leaves", "绿叶光影", "Sunlit leaves", "nature-sunlit-leaves.mp4"),
    ("nature", "nature-alpine-lake", "山间湖泊", "Mountain lake", "nature-alpine-lake.mp4"),
    ("nature", "nature-sea", "海岸", "Coast", "nature-coast.mp4"),
    ("nature", "nature-forest", "晴日草甸", "Sunny meadow", "nature-forest-meadow.mp4"),
    ("nature", "nature-mountain", "晴空雪岭", "Snowy mountains", "nature-snow-mountain.mp4"),
    ("nature", "nature-sunflower", "向日葵", "Sunflowers", "nature-sunflower.mp4"),
    ("nature", "nature-sky-stream", "天空溪流", "Sky and stream", "nature-sky-stream.mp4"),
    ("nature", "nature-aurora-night", "星夜极光", "Aurora night", "nature-aurora-night.mp4"),
    ("nature", "nature-clear-sky-riverside", "晴空河畔", "Clear sky riverside", "nature-clear-sky-riverside.mp4"),
    ("dreamy", "dreamy-sakura-girl", "樱花幻梦", "Sakura dream", "dreamy-sakura-girl.mp4"),
    ("dreamy", "dreamy-afternoon-girl", "午后时光", "Afternoon reverie", "dreamy-afternoon-girl.mp4"),
    ("dreamy", "dreamy-purple-girl", "紫夜少女", "Violet night", "dreamy-purple-girl.mp4"),
    ("dreamy", "dreamy-underwater-girl", "水下幻梦", "Underwater dream", "dreamy-underwater-girl.mp4"),
    ("dreamy", "dreamy-profile-art", "侧脸艺术", "Profile art", "dreamy-profile-art.mp4"),
    ("dreamy", "dreamy-ancient-light", "光点古风", "Ancient lights", "dreamy-ancient-light.mp4"),
    ("dreamy", "dreamy-cute-foxtail", "可爱狐尾", "Cute fox tail", "dreamy-cute-foxtail.mp4"),
    ("dreamy", "dreamy-blue-flower-sea", "蓝色花海", "Blue flower sea", "dreamy-blue-flower-sea.mp4"),
];

fn wallpaper_titles(stem: &str) -> (&str, &str) {
    match stem {
        "alpine-lake" => ("高山湖泊", "Alpine lake"),
        "autumn" => ("秋日", "Autumn"),
        "coast" => ("海岸", "Coast"),
        "desert" => ("沙漠", "Desert"),
        "forest" => ("森林", "Forest"),
        "milky-way" => ("银河", "Milky Way"),
        "winter" => ("冬日", "Winter"),
        _ => (stem, stem),
    }
}

fn available_file(path: &Path, limit: u64) -> bool {
    match regular_size(path) {
        Ok(size) => size > 0 && size <= limit,
        Err(_) => false,
    }
}

fn available_image(path: &Path) -> bool {
    let name = match path.file_name().and_then(|s| s.to_str()) { Some(n) => n, None => return false };
    if name.starts_with('.') { return false; }
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
    if !ALLOWED.contains(&format!(".{ext}").as_str()) { return false; }
    available_file(path, MAX_BYTES)
}

fn available_video(media: &Path, name: &str) -> bool {
    let preview = video_preview(name);
    available_file(&media.join(name), MAX_VIDEO_BYTES) && available_image(&media.join(preview))
}

fn video_preview(name: &str) -> String {
    format!("{}-preview.jpg", &name[..name.len() - 4])
}

fn images(media: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = fs::read_dir(media).into_iter().flatten().flatten()
        .map(|e| e.path()).filter(|p| available_image(p)).collect();
    out.sort();
    out
}

fn pictures(media: &Path) -> Vec<PathBuf> {
    images(media).into_iter()
        .filter(|p| !is_preview(p))
        .take(100).collect()
}

fn preview_name(media: &Path, picture: &Path, available: &HashSet<PathBuf>) -> String {
    let stem = picture.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let candidate = media.join(format!("{stem}{PREVIEW_SUFFIX}.jpg"));
    if available.contains(&candidate) { candidate.file_name().unwrap().to_string_lossy().into_owned() }
    else { picture.file_name().unwrap().to_string_lossy().into_owned() }
}

fn content_version(path: &Path) -> Result<String, std::io::Error> {
    let data = fs::read(path)?;
    if data.is_empty() || data.len() as u64 > MAX_BYTES { return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "size")); }
    Ok(sha256_hex(&data))
}

fn reserved_images() -> HashSet<String> {
    let mut set: HashSet<String> = [DEFAULT_IMAGE, CAT_PREVIEW, AROWANA_PREVIEW,
        AROWANA_PREVIEW_PREVIOUS, AROWANA_PREVIEW_LEGACY].iter().map(|s| s.to_string()).collect();
    for entry in EXTRA_VIDEOS { set.insert(video_preview(entry.4)); }
    set
}

pub fn is_video(name: &str) -> bool {
    if matches!(name, CAT_VIDEO | AROWANA_VIDEO | AROWANA_VIDEO_PREVIOUS | AROWANA_VIDEO_LEGACY) { return true; }
    EXTRA_VIDEOS.iter().any(|e| e.4 == name)
}

pub fn catalog(cfg: &Config) -> Value {
    let media = &cfg.media;
    let mut available = images(media);
    for name in [CAT_VIDEO, AROWANA_VIDEO, AROWANA_VIDEO_PREVIOUS, AROWANA_VIDEO_LEGACY]
        .into_iter().chain(EXTRA_VIDEOS.iter().map(|v| v.4)) {
        if available_video(media, name) { available.push(media.join(name)); }
    }
    catalog_from_files(media, available)
}

// Keep titles, grouping and preview selection identical for local files and
// public Alist directory listings. This function does not access the filesystem.
fn catalog_from_files(media: &Path, mut available: Vec<PathBuf>) -> Value {
    let available_set: HashSet<PathBuf> = available.iter().cloned().collect();
    let video = |name: &str| available_set.contains(&media.join(name))
        && available_set.contains(&media.join(video_preview(name)));
    available.retain(|p| p.extension().is_some_and(|ext| !ext.eq_ignore_ascii_case("mp4")));
    let reserved = reserved_images();
    let asset = |name: &str| format!("wallpapers/{}", url_quote(name));
    let item = |id: &str, title: &str, en: &str, kind: &str, extra: Vec<(&str, String)>| {
        let mut m = Map::new();
        m.insert("id".into(), json!(id));
        m.insert("title".into(), json!(title));
        m.insert("titleEn".into(), json!(en));
        m.insert("kind".into(), json!(kind));
        for (k, v) in extra { m.insert(k.into(), json!(v)); }
        Value::Object(m)
    };
    let mut extras: std::collections::HashMap<&str, Vec<Value>> = std::collections::HashMap::new();
    for (group, video_id, title, title_en, name) in EXTRA_VIDEOS.iter().copied().filter(|v| video(v.4)) {
        extras.entry(group).or_default().push(item(video_id, title, title_en, "video", vec![
            ("path", asset(name)), ("preview", asset(&video_preview(name)))]));
    }
    let mut pets = Vec::new();
    if video(CAT_VIDEO) {
        pets.push(item("cat-loop", "小猫", "Kitten", "video", vec![("path", asset(CAT_VIDEO)), ("preview", asset(CAT_PREVIEW))]));
    }
    if let Some(name) = [AROWANA_VIDEO, AROWANA_VIDEO_PREVIOUS, AROWANA_VIDEO_LEGACY].into_iter().find(|n| video(n)) {
        pets.push(item("arowana-loop", "金龙鱼", "Arowana", "video", vec![
            ("path", asset(name)), ("preview", asset(&video_preview(name)))]));
    }
    let mut stills = Vec::new();
    let default_path = media.join(DEFAULT_IMAGE);
    if available_set.contains(&default_path) {
        stills.push(item("default", "默认壁纸", "Default wallpaper", "image", vec![
            ("path", asset(DEFAULT_IMAGE)), ("preview", asset(&preview_name(media, &default_path, &available_set)))]));
    }
    for picture in available.iter().filter(|p| !reserved.contains(&p.file_name().unwrap().to_string_lossy().into_owned())).take(23) {
        let name = picture.file_name().unwrap().to_string_lossy().into_owned();
        let stem = picture.file_stem().unwrap().to_string_lossy().into_owned();
        let (zh, en) = wallpaper_titles(&stem);
        stills.push(item(&format!("image-{name}"), zh, en, "image", vec![
            ("path", asset(&name)), ("preview", asset(&preview_name(media, picture, &available_set)))]));
    }
    let shuffle = vec![
        item("shuffle-all", "全部随机", "Shuffle all", "shuffle", vec![("scope", "all".into())]),
        item("shuffle-pets", "随机播放萌宠", "Shuffle pets", "shuffle", vec![("scope", "pets".into())]),
        item("shuffle-nature", "随机播放自然", "Shuffle nature", "shuffle", vec![("scope", "nature".into())]),
        item("shuffle-dreamy", "随机播放唯美", "Shuffle dreamy", "shuffle", vec![("scope", "dreamy".into())]),
        item("shuffle-images", "随机播放图片", "Shuffle pictures", "shuffle", vec![("scope", "images".into())]),
    ];
    let group = |id: &str, title: &str, en: &str, items: Vec<Value>| json!({"id": id, "title": title, "titleEn": en, "items": items});
    json!({"categories": [
        group("pets", "萌宠", "Pets", [pets, extras.remove("pets").unwrap_or_default()].concat()),
        group("nature", "自然", "Nature", extras.remove("nature").unwrap_or_default()),
        group("dreamy", "唯美", "Dreamy", extras.remove("dreamy").unwrap_or_default()),
        group("images", "图片", "Pictures", stills),
        group("shuffle", "随机", "Shuffle", shuffle),
    ]})
}

pub fn rotation_catalog(cfg: &Config) -> Value {
    let reserved = reserved_images();
    let mut items = Vec::new();
    for picture in pictures(&cfg.media) {
        let name = picture.file_name().unwrap().to_string_lossy().into_owned();
        if reserved.contains(&name) { continue; }
        if let Ok(version) = content_version(&picture) {
            items.push(json!({"id": version, "title": wallpaper_titles(&picture.file_stem().unwrap().to_string_lossy()).0,
                "url": format!("{}/wallpapers/{}?v={}", cfg.base.trim_end_matches('/'), url_quote(&name), version)}));
        }
    }
    json!({"wallpapers": items, "intervalSeconds": 120})
}

pub fn catalog_summary(cfg: &Config, extension_ids: Vec<String>) -> Value {
    summary_from_catalog(&catalog(cfg), extension_ids)
}

pub(crate) fn summary_from_catalog(doc: &Value, extension_ids: Vec<String>) -> Value {
    let mut wallpaper_ids = HashSet::new();
    if let Some(categories) = doc.get("categories").and_then(|v| v.as_array()) {
        for group in categories {
            for item in group.get("items").and_then(|v| v.as_array()).into_iter().flatten() {
                if matches!(item.get("kind").and_then(|v| v.as_str()), Some("image") | Some("video")) {
                    if let Some(id) = item.get("id").and_then(|v| v.as_str()) { wallpaper_ids.insert(id.to_string()); }
                }
            }
        }
    }
    let mut ids: Vec<String> = wallpaper_ids.into_iter().collect();
    ids.sort();
    json!({"wallpaper_ids": ids, "wallpaper_count": ids.len(),
        "extension_ids": extension_ids, "extension_count": extension_ids.len()})
}

/// Portable index for publishing the synchronized directory through static HTTPS.
pub(crate) fn export_index(cfg: &Config) -> Value {
    let mut index = catalog(cfg);
    let mut rotation = rotation_catalog(cfg);
    if let Some(items) = rotation["wallpapers"].as_array_mut() {
        for item in items {
            if let Some(url) = item["url"].as_str() {
                if let Some((_, path)) = url.rsplit_once("/wallpapers/") {
                    item["url"] = json!(format!("wallpapers/{path}"));
                }
            }
        }
    }
    index["wallpapers"] = rotation["wallpapers"].take();
    index["intervalSeconds"] = rotation["intervalSeconds"].take();
    index
}

/// Older synchronized Alist folders have no index. Only metadata from the
/// configured public wallpapers folder is used. No local fallback or file probes.
pub(crate) fn listing_index(list: &Value) -> Option<Value> {
    let rows = list.get("data")?.get("content")?.as_array()?;
    let mut files = Vec::new();
    let mut rotation = Vec::new();
    let reserved = reserved_images();
    for row in rows.iter().take(1000) {
        if row["is_dir"].as_bool() == Some(true) { continue; }
        let Some(name) = row["name"].as_str().and_then(asset_name) else { continue };
        let size = row["size"].as_u64().unwrap_or(0);
        let video = is_video(name);
        if !video && name.to_ascii_lowercase().ends_with(".mp4") { continue; }
        if size == 0 || size > if video { MAX_VIDEO_BYTES } else { MAX_BYTES } { continue; }
        let file = PathBuf::from(name);
        if !video && !reserved.contains(name) && !is_preview(&file) {
            let id = sha256_hex(&crate::util::json_bytes(&json!([name,size,row.get("modified")])));
            let title = wallpaper_titles(file.file_stem()?.to_str()?).0;
            rotation.push(json!({"id":id, "title":title, "url":format!("wallpapers/{}?v={id}",url_quote(name))}));
        }
        files.push(file);
    }
    if !rows.is_empty() && files.is_empty() { return None; }
    files.sort();
    files.dedup();
    rotation.truncate(100);
    let mut index = catalog_from_files(Path::new(""), files);
    index["wallpapers"] = json!(rotation);
    index["intervalSeconds"] = json!(120);
    Some(index)
}

fn is_preview(path: &Path) -> bool {
    path.file_stem().is_some_and(|s| s.to_string_lossy().ends_with(PREVIEW_SUFFIX))
}

fn asset_name(value: &str) -> Option<&str> {
    let name = crate::external::file_name(value, "wallpapers")?;
    let lower = name.to_ascii_lowercase();
    (lower.ends_with(".mp4") || ALLOWED.iter().any(|ext| lower.ends_with(ext))).then_some(name)
}

pub(crate) fn remote_catalog(doc: &Value) -> Option<Value> {
    let mut groups = doc.get("categories")?.as_array()?.clone();
    for group in &mut groups {
        let items = group.get_mut("items")?.as_array_mut()?;
        for item in items {
            if matches!(item["kind"].as_str(), Some("shuffle" | "placeholder")) { continue; }
            if !matches!(item["kind"].as_str(), Some("image" | "video")) || item["id"].as_str()?.is_empty() {
                return None;
            }
            for key in ["path", "preview"] {
                if key == "preview" && item.get(key).is_none() { continue; }
                let file = asset_name(item[key].as_str()?)?;
                item[key] = json!(format!("wallpapers/{}", url_quote(file)));
            }
        }
    }
    Some(json!({"categories":groups}))
}

pub(crate) fn remote_rotation(base: &str, doc: &Value) -> Option<Value> {
    let mut rows = doc.get("wallpapers")?.as_array()?.clone();
    rows.truncate(100);
    for row in &mut rows {
        for key in ["url", "thumbnailUrl"] {
            if key == "thumbnailUrl" && row.get(key).is_none() { continue; }
            let raw = row[key].as_str()?;
            let file = asset_name(raw)?;
            let version = crate::external::version(raw).unwrap_or("");
            let query = if version.is_empty() { String::new() } else { format!("?v={version}") };
            row[key] = json!(format!("{}/wallpapers/{}{query}", base.trim_end_matches('/'), url_quote(file)));
        }
    }
    Some(json!({"wallpapers":rows,"intervalSeconds":doc["intervalSeconds"].as_u64().unwrap_or(120)}))
}

pub fn mime_type(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg", "png" => "image/png", "webp" => "image/webp",
        "mp4" => "video/mp4", "gif" => "image/gif", _ => "application/octet-stream",
    }
}

/// Resolve a validated wallpaper path plus its size limit so HTTP can stream it
/// instead of buffering the whole file in memory.
pub fn serve_file_path(cfg: &Config, name: &str) -> Option<(std::path::PathBuf, u64)> {
    if !crate::util::path_safe_name(name) { return None; }
    let limit = if is_video(name) { MAX_VIDEO_BYTES } else { MAX_BYTES };
    let path = cfg.media.join(name);
    let valid = if is_video(name) { available_file(&path, limit) } else { available_image(&path) };
    valid.then_some((path, limit))
}

pub fn serve_file(cfg: &Config, name: &str) -> Option<Vec<u8>> {
    let (path, limit) = serve_file_path(cfg, name)?;
    let data = fs::read(&path).ok()?;
    (!data.is_empty() && data.len() as u64 <= limit).then_some(data)
}
