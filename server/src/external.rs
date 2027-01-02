//! External mode reads only configured origins. Normalize their metadata into the
//! TV wire format; the existing resource routes handle file redirects separately.
use crate::apk::ApkKind;
use crate::{app_icons, config::Config, extensions, settings::Settings, wallpaper};
use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Response, StatusCode};
use reqwest::blocking::{Client, RequestBuilder};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::Read;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

const MAX_INDEX: u64 = 1024 * 1024;
const TTL: Duration = Duration::from_secs(60);
const MAX_SLOTS: usize = 16;
pub const HOP: &str = "x-gentv-catalog-request";

// Constructed on the HTTP blocking pool, never on an async executor thread.
static CLIENT: LazyLock<Option<Client>> = LazyLock::new(|| {
    Client::builder()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(6))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if !matches!(attempt.url().scheme(), "http" | "https")
                || !attempt.url().username().is_empty()
                || attempt.url().password().is_some()
                || attempt.previous().len() >= 5
                || (attempt.url().scheme() == "http"
                    && attempt.previous().iter().any(|u| u.scheme() == "https"))
            {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }))
        .build()
        .ok()
});

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Extensions,
    Icons,
    Gallery,
    Rotation,
}

#[derive(PartialEq, Eq)]
struct Key {
    kind: Kind,
    roots: Vec<String>,
    backup: Option<String>,
    base: String,
    agent: String,
}

type Slot = Arc<Mutex<Option<(Instant, Arc<Value>)>>>;

#[derive(Default)]
pub struct Catalogs {
    // Per-service cache only. Concurrent TVs share a fetch for the same source,
    // resource, public base and (for extensions) compatible client version.
    slots: Mutex<VecDeque<(Key, Slot)>>,
}

impl Catalogs {
    pub fn clear(&self) {
        if let Ok(mut slots) = self.slots.lock() {
            slots.clear();
        }
    }

    pub fn get(
        &self,
        settings: &Settings,
        cfg: &Config,
        kind: Kind,
        agent: &str,
        now: i64,
    ) -> Option<Arc<Value>> {
        let agent = if kind == Kind::Extensions {
            extensions::client_agent(agent)
        } else {
            extensions::client_agent("")
        };
        let mut roots = settings.external_roots();
        let resource = match kind {
            Kind::Extensions => "extensions/catalog.json",
            Kind::Icons => "app-icons/index.json",
            Kind::Gallery | Kind::Rotation => "wallpapers/index.json",
        };
        let first = Settings::sticky_root(&roots, resource, now, settings.sticky_window_sec())?;
        let start = roots.iter().position(|r| r == first)?;
        roots.rotate_left(start);
        let key = Key {
            kind,
            roots: roots.clone(),
            backup: settings.backup_api(),
            base: cfg.base.clone(),
            agent: agent.into(),
        };
        let slot = {
            let mut slots = self.slots.lock().ok()?;
            if let Some((_, slot)) = slots.iter().find(|(k, _)| *k == key) {
                slot.clone()
            } else {
                if slots.len() >= MAX_SLOTS {
                    slots.pop_front();
                }
                let slot = Slot::default();
                slots.push_back((key, slot.clone()));
                slot
            }
        };
        let mut cached = slot.lock().ok()?;
        if let Some((at, value)) = cached.as_ref() {
            if at.elapsed() < TTL {
                return Some(value.clone());
            }
        }
        let value = try_sources(settings, &roots, agent, |source| source.fetch(kind, cfg))?;
        let result = Arc::new(value);
        *cached = Some((Instant::now(), result.clone()));
        Some(result)
    }

    pub fn summary(
        &self,
        settings: &Settings,
        cfg: &Config,
        agent: &str,
        now: i64,
    ) -> Option<Value> {
        let ext = self.get(settings, cfg, Kind::Extensions, agent, now)?;
        let gallery = self.get(settings, cfg, Kind::Gallery, agent, now)?;
        let ids = ext
            .get("extensions")?
            .as_array()?
            .iter()
            .filter_map(|v| v["id"].as_str().map(str::to_owned))
            .collect();
        Some(wallpaper::summary_from_catalog(&gallery, ids))
    }
}

// Never append a local directory or a sync server to this list. Reserve a
// separate time budget for the public backup even if the primary stalls.
fn try_sources<T>(
    settings: &Settings,
    roots: &[String],
    agent: &str,
    mut fetch: impl FnMut(&Source<'_>) -> Option<T>,
) -> Option<T> {
    let client = CLIENT.as_ref()?;
    let backup = settings.backup_api();
    let budget = if backup.is_some() { 4 } else { 8 };
    let deadline = Instant::now() + Duration::from_secs(budget);
    for root in roots {
        if Instant::now() >= deadline {
            break;
        }
        let source = Source {
            root,
            client,
            agent,
            deadline,
        };
        if let Some(value) = fetch(&source) {
            return Some(value);
        }
    }
    let url = backup?;
    let source = Source {
        root: url.trim_end_matches('/'),
        client,
        agent,
        deadline: Instant::now() + Duration::from_secs(5),
    };
    let health = source.read(client.get(format!("{url}health")))?;
    let version = health.get("version")?.as_str()?;
    let reported = health.get("api_base")?.as_str()?;
    let reported = url::Url::parse(reported).ok()?;
    if health.get("service")? != "gentv-server"
        || health.get("status")? != "ok"
        || version.split('.').count() != 3
        || !crate::update::numeric_version(version)
        || !reported.path().ends_with("/tv/")
        || !reported.username().is_empty()
        || reported.password().is_some()
        || !matches!(reported.scheme(), "http" | "https")
        || (reported.scheme() == "http"
            && !settings
                .api_bases()
                .iter()
                .any(|u| u.starts_with("http://")))
        || !settings
            .api_bases()
            .iter()
            .chain([&settings.public_base_url()])
            .any(|s| url::Url::parse(s).is_ok_and(|u| u.host_str() == reported.host_str()))
    {
        return None;
    }
    fetch(&source)
}

fn ordered(mut roots: Vec<String>, key: &str, settings: &Settings) -> Vec<String> {
    if let Some(first) = Settings::sticky_root(
        &roots,
        key,
        crate::util::now_sec(),
        settings.sticky_window_sec(),
    ) {
        if let Some(start) = roots.iter().position(|r| r == first) {
            roots.rotate_left(start);
        }
    }
    roots
}

struct Source<'a> {
    root: &'a str,
    client: &'a Client,
    agent: &'a str,
    deadline: Instant,
}

impl Source<'_> {
    fn read(&self, request: RequestBuilder) -> Option<Value> {
        let remaining = self.deadline.checked_duration_since(Instant::now())?;
        let reply = request
            .header(HOP, "1")
            .header("Accept", "application/json")
            .header("Accept-Encoding", "identity")
            .header("User-Agent", self.agent)
            .timeout(remaining.min(Duration::from_secs(6)))
            .send()
            .ok()?;
        if !reply.status().is_success() || reply.content_length().is_some_and(|len| len > MAX_INDEX)
        {
            return None;
        }
        let mut body = Vec::new();
        reply.take(MAX_INDEX + 1).read_to_end(&mut body).ok()?;
        if body.len() as u64 > MAX_INDEX {
            return None;
        }
        let data: Value = serde_json::from_slice(&body).ok()?;
        if data
            .get("code")
            .and_then(Value::as_i64)
            .is_some_and(|code| code != 200 && code != 0)
        {
            return None;
        }
        Some(data)
    }

    fn fetch(&self, kind: Kind, cfg: &Config) -> Option<Value> {
        let (api, files): (&str, &[&str]) = match kind {
            Kind::Extensions => (
                "extensions",
                &["extensions/catalog.json", "extensions/catalog_raw.json"],
            ),
            Kind::Icons => ("app-icons", &["app-icons/index.json"]),
            Kind::Gallery => (
                "wallpaper?view=catalog",
                &["wallpapers/index.json", "wallpapers/catalog.json"],
            ),
            Kind::Rotation => (
                "wallpaper",
                &["wallpapers/index.json", "wallpapers/rotation.json"],
            ),
        };
        let normalize = |doc: &Value| match kind {
            Kind::Extensions => extensions::external_manifest(cfg, self.agent, doc),
            Kind::Icons => app_icons::render_manifest(cfg, doc, false),
            Kind::Gallery => wallpaper::remote_catalog(doc),
            Kind::Rotation => wallpaper::remote_rotation(&cfg.base, doc),
        };
        let mut paths = files.to_vec();
        if self.root.ends_with("/tv") {
            paths.insert(0, api);
        } else if !self.root.contains("/d/") {
            paths.push(api);
        }
        for path in paths {
            let url = format!("{}/{path}", self.root);
            if let Some(data) = self
                .read(self.client.get(url))
                .and_then(|doc| normalize(&doc))
            {
                return Some(data);
            }
        }
        if matches!(kind, Kind::Gallery | Kind::Rotation) {
            return normalize(&self.alist_index()?);
        }
        None
    }

    fn update(&self, platform: &str) -> Option<(Value, String)> {
        let (file, field, _) = crate::sync::update_manifest_contract(platform);
        let api = format!("update?platform={platform}");
        let release = format!("releases/{file}");
        let paths = if self.root.ends_with("/tv") {
            vec![api.as_str(), release.as_str(), file]
        } else {
            vec![release.as_str(), file, api.as_str()]
        };
        for path in paths {
            let Some(mut doc) = self.read(self.client.get(format!("{}/{path}", self.root))) else {
                continue;
            };
            if crate::sync::update_metadata(platform, &doc, true).is_none() {
                continue;
            }
            let Some(name) = doc
                .get(field)
                .and_then(Value::as_str)
                .and_then(|v| file_name(v, "releases"))
                .filter(|n| n.ends_with(".apk"))
            else {
                continue;
            };
            let name = name.to_owned();
            if let Some(suffix) = name.strip_prefix(crate::baked::PREFIX) {
                let kind = if platform == "tv" { "tv" } else { "phone" };
                if suffix != format!("{kind}-{}.apk", doc["sha256"].as_str()?) {
                    continue;
                }
            }
            doc.as_object_mut()?.remove("_gentv_mirror_file");
            return Some((doc, name));
        }
        None
    }

    // Probe a bounded range, following storage redirects with the same restrictions
    // as catalogs. Drop the body instead of downloading a second copy on the NAS.
    fn probe(&self, path: &str) -> Option<String> {
        if path.ends_with(".json") {
            let endpoint = format!("{}/{path}", self.root);
            let doc = self.read(self.client.get(&endpoint))?;
            return (doc.is_object() || doc.is_array()).then_some(endpoint);
        }
        let remaining = self.deadline.checked_duration_since(Instant::now())?;
        let response = self
            .client
            .get(format!("{}/{path}", self.root))
            .header(HOP, "1")
            .header(header::RANGE, "bytes=0-0")
            .header(header::ACCEPT_ENCODING, "identity")
            .header(header::USER_AGENT, self.agent)
            .timeout(remaining.min(Duration::from_secs(4)))
            .send()
            .ok()?;
        let mime = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(response.status().as_u16(), 200 | 206)
            || response.content_length() == Some(0)
            || mime.starts_with("text/html")
            || (!path.ends_with(".json") && mime.contains("json"))
        {
            return None;
        }
        Some(response.url().to_string())
    }

    // Alist's public direct link /d/<share> corresponds to its public folder
    // listing. Request only the configured wallpapers directory, without login.
    fn alist_index(&self) -> Option<Value> {
        let mut url = url::Url::parse(self.root).ok()?;
        let (prefix, share) = url.path().split_once("/d/")?;
        let directory = crate::util::decode_path(share);
        let endpoint = format!("{prefix}/api/fs/list");
        url.set_path(&endpoint);
        url.set_query(None);
        url.set_fragment(None);
        let list = self.read(self.client.post(url).json(&json!({
            "path":format!("/{directory}/wallpapers"), "page":1, "per_page":1000, "refresh":false
        })))?;
        wallpaper::listing_index(&list)
    }
}

/// Strip upstream origin and cache query. Never use manifest fields as request
/// targets; only one filename in the declared resource namespace is allowed.
pub fn file_name<'a>(value: &'a str, dir: &str) -> Option<&'a str> {
    let path = value.split('?').next()?;
    let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
    if !parent.is_empty() && parent.rsplit('/').next()? != dir {
        return None;
    }
    if path.split('/').any(|p| matches!(p, "." | ".."))
        || name.starts_with('.')
        || name.len() > 200
        || name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return None;
    }
    Some(name)
}

pub fn version(value: &str) -> Option<&str> {
    let (_, hash) = value.split_once("?v=")?;
    ((8..=64).contains(&hash.len()) && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hash)
}

pub fn update(settings: &Settings, platform: &str, agent: &str) -> Option<Vec<u8>> {
    let platform = match platform {
        "tv" => "tv",
        "mobile" | "phone" => "mobile",
        _ => return None,
    };
    let (file, field, _) = crate::sync::update_manifest_contract(platform);
    let roots = ordered(settings.external_roots(), file, settings);
    let (mut doc, name) = try_sources(settings, &roots, agent, |s| s.update(platform))?;
    doc[field] = json!(format!("{}releases/{name}", settings.api_base()));
    if platform == "tv" {
        doc = crate::update::sdk_floor(agent, doc);
    }
    crate::update::encode(doc, platform)
}

#[derive(Clone)]
struct ExternalTarget(url::Url);

/// Android TV accepts cross-origin storage redirects only on standard HTTPS.
/// Stream other configured targets without changing client trust rules or
/// touching the local share. Forward only the requested range, never credentials.
pub struct Delivery {
    tv: bool,
    head: bool,
    range: Option<HeaderValue>,
}

impl Delivery {
    pub fn new(agent: &str, headers: &HeaderMap, method: &axum::http::Method) -> Self {
        Self {
            tv: agent.starts_with("GenTV/"),
            head: *method == axum::http::Method::HEAD,
            range: headers.get(header::RANGE).cloned(),
        }
    }

    pub async fn finish(self, mut response: Response<Body>) -> Response<Body> {
        let Some(ExternalTarget(target)) = response.extensions_mut().remove::<ExternalTarget>()
        else {
            return response;
        };
        if !self.tv || (target.scheme() == "https" && target.port_or_known_default() == Some(443)) {
            return response;
        }
        static STREAM: LazyLock<Option<reqwest::Client>> = LazyLock::new(|| {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(4))
                .read_timeout(Duration::from_secs(25))
                .build()
                .ok()
        });
        let Some(client) = STREAM.as_ref() else {
            return redirect(None);
        };
        let mut request = client
            .get(target)
            .header(HOP, "1")
            .header(header::ACCEPT_ENCODING, "identity");
        if let Some(range) = self.range {
            request = request.header(header::RANGE, range);
        }
        let Ok(remote) = request.send().await else {
            return redirect(None);
        };
        let status = remote.status();
        if !matches!(status.as_u16(), 200 | 206 | 416) {
            return redirect(None);
        }
        let mut out = crate::util::empty(status);
        for field in [
            header::ACCEPT_RANGES,
            header::CONTENT_LENGTH,
            header::CONTENT_RANGE,
            header::CONTENT_TYPE,
            header::LAST_MODIFIED,
            header::ETAG,
        ] {
            if let Some(value) = remote.headers().get(&field) {
                out.headers_mut().insert(field, value.clone());
            }
        }
        out.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        out.headers_mut().insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        if !self.head {
            *out.body_mut() = Body::new(reqwest::Body::from(remote));
        }
        out
    }
}

fn redirect(target: Option<String>) -> Response<Body> {
    let mut out = crate::util::empty(StatusCode::SERVICE_UNAVAILABLE);
    out.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Some(location) = target.and_then(|url| HeaderValue::from_str(&url).ok()) {
        *out.status_mut() = StatusCode::FOUND;
        if let Some(url) = location.to_str().ok().and_then(|s| url::Url::parse(s).ok()) {
            out.extensions_mut().insert(ExternalTarget(url));
        }
        out.headers_mut().insert(header::LOCATION, location);
    }
    out
}

pub fn file(settings: &Settings, dir: &str, name: &str, agent: &str) -> Response<Body> {
    if settings.external_redirect(dir, name).is_none() {
        return crate::util::empty(StatusCode::NOT_FOUND);
    }
    let file = crate::util::url_quote(name);
    let path = if dir.is_empty() {
        file.clone()
    } else {
        format!("{dir}/{file}")
    };
    let explicit = if dir == "releases" && name.ends_with(".apk") {
        ordered(
            settings.apk_download_roots(),
            &format!("apk/{name}"),
            settings,
        )
    } else {
        Vec::new()
    };
    let mut roots = explicit.clone();
    roots.extend(ordered(settings.external_roots(), &path, settings));
    redirect(try_sources(settings, &roots, agent, |source| {
        if explicit.iter().any(|r| r == source.root) {
            if let Some(found) = source.probe(&file) {
                return Some(found);
            }
            if !settings.external_roots().iter().any(|r| r == source.root) {
                return None;
            }
        }
        source.probe(&path).or_else(|| {
            if dir == "app-icons" && app_icons::valid_file_name(name) {
                return source.probe(&format!("app-icons/files/{file}"));
            }
            None
        })
    }))
}

// The diagnostics must not turn green just because another source has a copy.
pub fn check_apk_directory(settings: &Settings, kind: ApkKind) -> bool {
    let Some(client) = CLIENT.as_ref() else {
        return false;
    };
    let roots = settings.apk_download_roots();
    let name = kind.download_name();
    let Some(root) = Settings::sticky_root(
        &roots,
        &format!("apk/{name}"),
        crate::util::now_sec(),
        settings.sticky_window_sec(),
    ) else {
        return false;
    };
    let source = Source {
        root,
        client,
        agent: concat!("GenTV/", env!("CARGO_PKG_VERSION")),
        deadline: Instant::now() + Duration::from_secs(5),
    };
    source.probe(name).is_some()
}

pub fn download(settings: &Settings, kind: ApkKind, headers: &HeaderMap) -> Response<Body> {
    if headers.contains_key(HOP) {
        return redirect(None);
    }
    let agent = concat!("GenTV/", env!("CARGO_PKG_VERSION"));
    let name = kind.download_name();
    let explicit = ordered(
        settings.apk_download_roots(),
        &format!("apk/{name}"),
        settings,
    );
    let mut roots = explicit.clone();
    roots.extend(ordered(
        settings.external_roots(),
        &format!("releases/{name}"),
        settings,
    ));
    redirect(try_sources(settings, &roots, agent, |source| {
        if explicit.iter().any(|r| r == source.root) {
            if let Some(found) = source.probe(name) {
                return Some(found);
            }
            if !settings.external_roots().iter().any(|r| r == source.root) {
                return None;
            }
        }
        source.probe(&format!("releases/{name}")).or_else(|| {
            let platform = if kind == ApkKind::Tv { "tv" } else { "mobile" };
            let (_, versioned) = source.update(platform)?;
            source.probe(&format!("releases/{versioned}"))
        })
    }))
}
