use crate::state::AppState;
use crate::util::{decode_path, empty, json_bytes, now_sec, response, with_etag};
use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, Response, StatusCode, Uri};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

pub async fn dispatch(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response<Body> {
    let peer = addr.ip().to_string();
    let path = decode_path(uri.path());
    let query = uri.query().unwrap_or("").to_string();
    let agent = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let body = body.to_vec();
    let delivery = crate::external::Delivery::new(&agent, &headers, &method);
    let response = tokio::task::spawn_blocking(move || handle(&st, &method, &path, &query, &headers, &body, &peer, &agent))
        .await.unwrap_or_else(|_| empty(StatusCode::INTERNAL_SERVER_ERROR));
    delivery.finish(response).await
}

fn handle(
    st: &AppState, method: &Method, path: &str, query: &str, headers: &HeaderMap,
    body: &[u8], peer: &str, agent: &str,
) -> Response<Body> {
    if let Some(resp) = crate::public::handle(st, method, path, headers) {
        return resp;
    }
    if let Some(resp) = crate::admin::handle(st, method, path, query, headers, body, peer) {
        return resp;
    }
    if path == "/tv/share-codes" || path.starts_with("/tv/share-codes/") {
        return crate::share_codes::handle(st, method, path, headers, body, peer);
    }
    if path == "/tv/analytics" { return crate::mobile::analytics(st, headers, body, peer); }
    if path == "/tv/events" || path == "/tv/feedback" {
        return crate::mobile::handle(st, method, path, headers, body, peer);
    }
    if path == "/tv/location" {
        if method != Method::GET { return method_not_allowed("GET"); }
        if st.rate.limited("location", headers, peer) { return too_many_requests(); }
        let cfg = st.cfg_snapshot();
        let key = cfg.amap_key.clone();
        if key.is_empty() {
            return json_response(StatusCode::SERVICE_UNAVAILABLE, &json!({"error": "location_not_configured"}));
        }
        let Some(address) = st.location.source_ip(headers, peer) else {
            return json_response(StatusCode::UNPROCESSABLE_ENTITY, &json!({"error": "public_ipv4_required"}));
        };
        return match st.location.lookup(&address, &key) {
            Ok(v) => json_response(StatusCode::OK, &v),
            Err(()) => json_response(StatusCode::SERVICE_UNAVAILABLE, &json!({"error": "location_unavailable"})),
        };
    }
    if path == "/tv/stats" {
        if method != Method::POST { return method_not_allowed("POST"); }
        if st.rate.limited("stats", headers, peer) { return too_many_requests(); }
        let Ok(value) = serde_json::from_slice::<Value>(body) else { return empty(StatusCode::BAD_REQUEST); };
        if body.len() > 1024 { return empty(StatusCode::BAD_REQUEST); }
        let Some((version, seconds)) = crate::stats::valid_event(&value) else { return empty(StatusCode::BAD_REQUEST); };
        let cfg = st.cfg_snapshot();
        return match crate::stats::record_session(&cfg.state, version, seconds) {
            Ok(()) => {
                let mut out = empty(StatusCode::NO_CONTENT);
                out.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                out
            }
            Err(()) => empty(StatusCode::SERVICE_UNAVAILABLE),
        };
    }
    if method != Method::GET && method != Method::HEAD { return method_not_allowed("GET, HEAD"); }

    let crate::state::Runtime { settings, mut cfg } = st.snapshot();
    cfg.base = settings.public_base_url();
    let now = now_sec();

    // Select the source before opening any resource, including a locally baked
    // release or held/legacy manifest. No external failure enters the local routes.
    if settings.external_enabled() && !matches!(path, "/tv" | "/tv/" | "/tv/health" | "/tv/ping") {
        use crate::external::{self, Kind};
        if headers.contains_key(external::HOP) { return catalog_unavailable(); }
        let client = crate::extensions::client_agent(agent);
        if path == "/tv/update" {
            let params = query_pairs(query);
            let platform = params.get("platform").map(String::as_str).unwrap_or("mobile");
            return match external::update(&settings, platform, client) {
                Some(body) => payload_response(body, "application/json; charset=utf-8", "no-cache", true, headers, method),
                None => catalog_unavailable(),
            };
        }
        if !matches!(path, "/tv/catalog-summary" | "/tv/extensions" | "/tv/wallpaper" | "/tv/app-icons") {
            let Some(rest) = path.strip_prefix("/tv/").or_else(|| path.strip_prefix("/external/"))
                .or_else(|| path.strip_prefix("/alist/")) else { return empty(StatusCode::NOT_FOUND) };
            let (dir, name) = rest.rsplit_once('/').unwrap_or(("", rest));
            return external::file(&settings, dir, name, client);
        }
        let value = match path {
            "/tv/catalog-summary" => st.catalogs.summary(&settings, &cfg, agent, now).map(Arc::new),
            "/tv/extensions" => st.catalogs.get(&settings, &cfg, Kind::Extensions, agent, now),
            "/tv/app-icons" => st.catalogs.get(&settings, &cfg, Kind::Icons, agent, now),
            _ => {
                let gallery = query_pairs(query).get("view").is_some_and(|v| v == "catalog");
                let kind = if gallery { Kind::Gallery } else { Kind::Rotation };
                st.catalogs.get(&settings, &cfg, kind, agent, now)
            }
        };
        let Some(value) = value else { return catalog_unavailable() };
        let vary = matches!(path, "/tv/extensions" | "/tv/catalog-summary");
        return payload_response(json_bytes(&value), "application/json; charset=utf-8",
            "private, no-cache", vary, headers, method);
    }

    let (payload, kind, cache, vary): (Vec<u8>, &'static str, &'static str, bool) = match path {
        // Reachability probe for self-hosted deployments: opening
        // http://<nas>:20270/tv/ in a browser (or `curl`) answers 200 JSON instead
        // of a bare 404, and clients can check the server before syncing.
        "/tv" | "/tv/" | "/tv/health" | "/tv/ping" => {
            (json_bytes(&health_value(&cfg.base)), "application/json; charset=utf-8", "no-store", false)
        }
        "/tv/update" => {
            let platform = query_pairs(query).get("platform").cloned().unwrap_or_else(|| "mobile".into());
            cfg.base = settings.api_base();
            match crate::update::load(&cfg, &platform, agent, &st.baked, &settings) {
                Some(body) => (body, "application/json; charset=utf-8", "no-cache", true),
                None => return empty(StatusCode::SERVICE_UNAVAILABLE),
            }
        }
        "/tv/catalog-summary" => {
            let ids = crate::extensions::catalog_ids(&cfg, agent);
            (json_bytes(&crate::wallpaper::catalog_summary(&cfg, ids)),
                "application/json; charset=utf-8", "private, max-age=600", true)
        }
        "/tv/extensions" => {
            (json_bytes(&crate::extensions::manifest(&cfg, agent)),
                "application/json; charset=utf-8", "private, max-age=600", true)
        }
        "/tv/wallpaper" => {
            if query_pairs(query).get("view").map(String::as_str) == Some("catalog") {
                (json_bytes(&crate::wallpaper::catalog(&cfg)), "application/json; charset=utf-8", "no-cache", false)
            } else {
                (json_bytes(&crate::wallpaper::rotation_catalog(&cfg)), "application/json; charset=utf-8", "public, max-age=60", false)
            }
        }
        "/tv/app-icons" => (json_bytes(&crate::app_icons::manifest(&cfg)),
            "application/json; charset=utf-8", "public, max-age=3600", false),
        _ if path.starts_with("/tv/extensions/") => {
            let name = &path["/tv/extensions/".len()..];
            let Some(file) = crate::extensions::image_file(name, &cfg.extensions_root(), &cfg.mirror_dir()) else {
                return empty(StatusCode::NOT_FOUND);
            };
            return crate::util::stream_file(&file, crate::extensions::content_type(name),
                "public, max-age=86400", headers, method, crate::extensions::MAX_IMAGE_BYTES)
                .unwrap_or_else(|| empty(StatusCode::NOT_FOUND));
        }
        _ if path.starts_with("/tv/releases/") => {
            let name = &path["/tv/releases/".len()..];
            // Content-addressed, NAS-signed updates must never redirect to an
            // unverified mirror or fall through to a same-named shared file.
            if let Some(suffix) = name.strip_prefix(crate::baked::PREFIX) {
                let Some((key, _)) = suffix.split_once('-') else { return empty(StatusCode::NOT_FOUND); };
                let Some(kind) = crate::apk::ApkKind::parse(key) else { return empty(StatusCode::NOT_FOUND); };
                let paths = crate::apk::Paths::from_cfg(&cfg);
                let Ok(Some((release, file))) = st.baked.current(&paths, kind, &settings) else { return empty(StatusCode::NOT_FOUND); };
                if release.filename() != name { return empty(StatusCode::NOT_FOUND); }
                return crate::util::stream_open_file(file, "application/vnd.android.package-archive",
                    "no-store", headers, method, crate::extensions::MAX_APK_BYTES)
                    .unwrap_or_else(|| empty(StatusCode::NOT_FOUND));
            }
            // A dedicated APK mirror can also be used in local resource mode.
            if let Some(target) = settings.apk_download_redirect_at(name, now) { return external_redirect(target); }
            if !crate::util::path_safe_name(name) { return empty(StatusCode::NOT_FOUND); }
            let file = cfg.releases_dir().join(name);
            return crate::util::stream_file(&file, "application/vnd.android.package-archive",
                "public, max-age=86400", headers, method, crate::extensions::MAX_APK_BYTES)
                .unwrap_or_else(|| empty(StatusCode::NOT_FOUND));
        }
        _ if path.starts_with("/tv/app-icons/") => {
            let name = &path["/tv/app-icons/".len()..];
            let Some(file) = crate::app_icons::image_file(&cfg, name) else { return empty(StatusCode::NOT_FOUND); };
            return crate::util::stream_file(&file, crate::app_icons::content_type(name),
                "public, max-age=31536000, immutable", headers, method, crate::app_icons::MAX_IMAGE_BYTES as u64)
                .unwrap_or_else(|| empty(StatusCode::NOT_FOUND));
        }
        _ if path.starts_with("/tv/wallpapers/") => {
            let name = &path["/tv/wallpapers/".len()..];
            let Some((file, limit)) = crate::wallpaper::serve_file_path(&cfg, name) else {
                return empty(StatusCode::NOT_FOUND);
            };
            return crate::util::stream_file(&file, crate::wallpaper::mime_type(name),
                "public, max-age=86400", headers, method, limit)
                .unwrap_or_else(|| empty(StatusCode::NOT_FOUND));
        }
        _ => return empty(StatusCode::NOT_FOUND),
    };
    payload_response(payload, kind, cache, vary, headers, method)
}

fn catalog_unavailable() -> Response<Body> {
    json_response(StatusCode::SERVICE_UNAVAILABLE, &json!({"error":"external_catalog_unavailable"}))
}

fn payload_response(payload: Vec<u8>, kind: &'static str, cache: &'static str, vary: bool,
                    headers: &HeaderMap, method: &Method) -> Response<Body> {
    let mut out = Response::new(Body::empty());
    *out.status_mut() = StatusCode::OK;
    out.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    out = with_etag(out, &payload, headers, cache, vary);
    if out.status() == StatusCode::NOT_MODIFIED || method == Method::HEAD {
        *out.body_mut() = Body::empty();
    } else {
        out.headers_mut().insert(header::CONTENT_LENGTH, HeaderValue::from_str(&payload.len().to_string()).unwrap());
        *out.body_mut() = Body::from(payload);
    }
    out
}

/// Body of the `/tv/` reachability probe (also `/tv/health`, `/tv/ping`).
pub(crate) fn health_value(base: &str) -> Value {
    json!({
        "service": "gentv-server",
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "api_base": base,
    })
}

fn redirect(location: String) -> Response<Body> {
    redirect_with_status(location, StatusCode::FOUND)
}

/// Resolve one upstream redirect before returning it to the client.
///
/// Alist's `/d/...` endpoint usually answers with a short-lived signed URL in
/// `Location`. Returning that URL directly matches tvbox-repo and avoids making
/// clients perform a second redirect through the GenTV server. The request is
/// deliberately made with redirect following disabled. If the upstream is
/// unavailable or does not return a redirect, keep the configured URL as a
/// fallback so external resources remain usable with ordinary HTTP clients.
pub(crate) fn external_redirect(location: String) -> Response<Body> {
    let fallback = location.clone();
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build();
    let Some(client) = client.ok() else { return redirect(fallback); };
    let Ok(mut upstream) = client.get(&location).send() else { return redirect(fallback); };
    // A GenTV API serves app-icons/<hash>.png. A synchronized shared folder stores it one
    // level deeper. Some file gateways report a missing file as 200 with a JSON error.
    let mut fallback = fallback;
    if let Some((base, name)) = location.rsplit_once("/app-icons/") {
        let content_type = upstream.headers().get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()).unwrap_or("").to_ascii_lowercase();
        if crate::app_icons::valid_file_name(name)
            && (upstream.status().as_u16() == 404 || (upstream.status().is_success()
                && (content_type.contains("json") || content_type.starts_with("text/html"))))
        {
            let nested = format!("{base}/app-icons/files/{name}");
            if let Ok(reply) = client.get(&nested).send() {
                if reply.status().is_success() || reply.status().is_redirection() {
                    upstream = reply;
                    fallback = nested;
                }
            }
        }
    }
    let status = upstream.status();
    if !matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
        return redirect(fallback);
    }
    let Some(raw) = upstream.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()) else {
        return redirect(fallback);
    };
    let target = resolve_redirect_location(&fallback, raw).unwrap_or(fallback);
    let status = StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::FOUND);
    redirect_with_status(target, status)
}

/// Turn an upstream Location into an absolute HTTP(S) URL. Alist normally
/// emits an absolute URL, but relative locations are valid HTTP and occur with
/// reverse proxies. Reject non-HTTP schemes so an external resource setting
/// cannot make the server emit `file:`, `javascript:` or another unsafe URL.
pub(crate) fn resolve_redirect_location(base: &str, raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() { return None; }
    let base = url::Url::parse(base).ok()?;
    let target = base.join(raw).ok()?;
    if !matches!(target.scheme(), "http" | "https") || target.host_str().is_none() {
        return None;
    }
    Some(target.to_string())
}

fn redirect_with_status(location: String, status: StatusCode) -> Response<Body> {
    let mut out = empty(status);
    out.headers_mut().insert(header::LOCATION, HeaderValue::from_str(&location).unwrap_or(HeaderValue::from_static("")));
    out.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    out
}

pub fn query_pairs(query: &str) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    for pair in query.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        out.insert(decode_path(k), decode_path(v));
    }
    out
}

fn json_response(status: StatusCode, value: &Value) -> Response<Body> {
    let mut out = response(status, serde_json::to_vec(value).unwrap_or_default(),
        "application/json; charset=utf-8", "no-store");
    out.headers_mut().remove(header::X_CONTENT_TYPE_OPTIONS);
    out
}
fn method_not_allowed(allow: &str) -> Response<Body> {
    let mut out = empty(StatusCode::METHOD_NOT_ALLOWED);
    out.headers_mut().insert(header::ALLOW, HeaderValue::from_str(allow).unwrap());
    out
}
fn too_many_requests() -> Response<Body> {
    let mut out = empty(StatusCode::TOO_MANY_REQUESTS);
    out.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
    out
}
