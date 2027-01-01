use crate::apk::{self, Paths};
use crate::settings::{self, Settings};
use crate::state::AppState;
use crate::util::{empty, response};
use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Method, Response, StatusCode};
use serde_json::{json, Value};
use std::path::Path;

/// JSON API for the admin frontend.
///
/// The admin UI itself is a separate static frontend packaged into the
/// Synology SPK (`ui/`) and served through DSM webman CGI (index.cgi/proxy.cgi).
/// Direct access to `/api/admin/*` is restricted to loopback (the CGI proxy) or
/// requires the configured admin token.
pub fn handle(
    st: &AppState, method: &Method, path: &str, query: &str,
    headers: &HeaderMap, body: &[u8], peer: &str,
) -> Option<Response<Body>> {
    if !path.starts_with("/api/admin/") { return None; }
    let settings = st.settings.read().map(|s| s.clone()).unwrap_or_default();
    // Fast path: progress polls carry a short-lived token issued after DSM CGI
    // authentication, so proxy.cgi skips authenticate.cgi on every 2.5s tick.
    let fast_progress = path == "/api/admin/progress"
        && crate::http::query_pairs(query).get("pt")
            .map(|t| st.valid_progress_token(t)).unwrap_or(false);
    // The DSM CGI proxy connects from loopback after verifying the DSM login
    // session. Remote callers need the configured admin token (if any).
    if !fast_progress && !is_loopback(peer) {
        let query_token = crate::http::query_pairs(query).get("token").cloned();
        let token = headers.get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "))
            .or_else(|| query_token.as_deref())
            .unwrap_or("");
        if settings.admin_token.is_empty() || token != settings.admin_token {
            return Some(json_response(StatusCode::UNAUTHORIZED, &json!({"ok": false, "error": "管理接口仅允许本机访问或需要管理令牌"})));
        }
    }
    let paths = Paths::from_cfg(&st.cfg);
    let job = &st.bake;
    match (method.clone(), path) {
        (Method::GET, "/api/admin/config") => {
            let fp = apk::cert_fingerprint(&paths.cert(&settings)).unwrap_or_default();
            let payload = json!({
                "ok": true,
                "settings": settings,
                "signing": {
                    "fingerprint": fp,
                    "has_keystore": paths.keystore(&settings).is_file(),
                    "has_apksigner": paths.apksigner.is_file(),
                },
                "apk": {
                    "tv": apk_entry(&paths, &settings, apk::ApkKind::Tv),
                    "phone": apk_entry(&paths, &settings, apk::ApkKind::Phone),
                    "download": "/api/admin/apk/download",
                    "bake": job.status(),
                },
                "sync": st.sync.status(),
                "status": status_payload(&st.cfg, &settings),
                "progress_token": st.issue_progress_token(),
            });
            Some(json_response(StatusCode::OK, &payload))
        }
        (Method::POST, "/api/admin/config") => {
            let Ok(incoming) = serde_json::from_slice::<Value>(body) else {
                return Some(json_response(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "配置 JSON 无效"})));
            };
            let mut next = settings.clone();
            for key in ["protocol", "host", "public_base_url", "public_base_url_2", "data_dir",
                "official_api", "official_api_2", "proxy_url", "external_resource_url",
                "apk_download_base_url", "apk_bake_url", "signing_cert", "signing_key",
                "report_user", "report_password_sha256", "admin_token"] {
                if let Some(v) = incoming.get(key).and_then(Value::as_str) { set_field(&mut next, key, v.trim().to_string()); }
            }
            if let Some(p) = incoming.get("port").and_then(Value::as_u64) { next.port = p as u16; }
            else if let Some(p) = incoming.get("port").and_then(Value::as_str).and_then(|s| s.parse::<u16>().ok()) { next.port = p; }
            if let Some(v) = incoming.get("external_resource_sticky_sec").and_then(Value::as_u64) {
                next.external_resource_sticky_sec = v;
            } else if let Some(v) = incoming.get("external_resource_sticky_sec").and_then(Value::as_str).and_then(|s| s.parse::<u64>().ok()) {
                next.external_resource_sticky_sec = v;
            }
            if let Err(err) = settings::validate(&next) {
                return Some(json_response(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": err})));
            }
            let restart_required = next.port != st.cfg.port || (!next.data_dir.is_empty() && next.data_dir != settings.data_dir);
            if let Err(err) = next.save_for_cfg(&st.cfg) {
                return Some(json_response(StatusCode::INTERNAL_SERVER_ERROR, &json!({"ok": false, "error": err.to_string()})));
            }
            if let Ok(mut guard) = st.settings.write() { *guard = next.clone(); }
            apk::bake_if_configured(&paths, &next, job);
            Some(json_response(StatusCode::OK, &json!({
                "ok": true, "saved": true, "restart_required": restart_required,
                "settings": next, "bake": job.status(),
                "progress_token": st.issue_progress_token(),
            })))
        }
        (Method::POST, "/api/admin/sync/start") => {
            let mut use_settings = settings.clone();
            let body = body_json(body);
            let mut changed = false;
            for key in ["official_api", "official_api_2"] {
                if let Some(api) = body.get(key).and_then(Value::as_str).map(|s| s.trim().to_string()) {
                    if (api.is_empty() || api.starts_with("http://") || api.starts_with("https://")) {
                        if key == "official_api" { use_settings.official_api = api; }
                        else { use_settings.official_api_2 = api; }
                        changed = true;
                    }
                }
            }
            if changed {
                let _ = use_settings.save_for_cfg(&st.cfg);
                if let Ok(mut guard) = st.settings.write() { *guard = use_settings.clone(); }
            }
            match st.sync.start(st.cfg.clone(), use_settings) {
                Ok(()) => Some(json_response(StatusCode::OK, &json!({"ok": true, "sync": st.sync.status(),
                    "progress_token": st.issue_progress_token()}))),
                Err(err) => Some(json_response(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": err}))),
            }
        }
        (Method::POST, "/api/admin/sync/stop") => {
            st.sync.cancel();
            Some(json_response(StatusCode::OK, &json!({"ok": true, "sync": st.sync.status()})))
        }
        (Method::GET, "/api/admin/sync/status") => {
            Some(json_response(StatusCode::OK, &json!({"ok": true, "sync": st.sync.status()})))
        }
        /// Lightweight single-poll endpoint for background job progress.
        /// Avoids directory scans, signing checks and APK stats on every poll so
        /// DSM's CGI authentication/proxy is not overloaded by the admin page.
        (Method::GET, "/api/admin/progress") => {
            Some(json_response(StatusCode::OK, &json!({
                "ok": true,
                "sync": st.sync.status(),
                "bake": job.status(),
            })))
        }
        (Method::POST, "/api/admin/signing/generate") => {
            match apk::generate_signing(&paths, &settings) {
                Ok(v) => Some(json_response(StatusCode::OK, &v)),
                Err(err) => Some(json_response(StatusCode::INTERNAL_SERVER_ERROR, &json!({"ok": false, "error": err}))),
            }
        }
        (Method::POST, "/api/admin/apk/bake") => {
            let url = body_json(body).get("url").and_then(Value::as_str)
                .map(|s| s.trim().to_string()).unwrap_or_else(|| settings.api_base());
            let mut started = Vec::new();
            let mut errors = Vec::new();
            for kind in apk::ApkKind::ALL {
                match job.start(paths.clone(), settings.clone(), url.clone(), kind) {
                    Ok(()) => started.push(kind.key()),
                    Err(err) => errors.push(format!("{}：{err}", kind.label())),
                }
            }
            if started.is_empty() {
                Some(json_response(StatusCode::BAD_REQUEST,
                    &json!({"ok": false, "error": errors.join("；")})))
            } else {
                Some(json_response(StatusCode::OK, &json!({
                    "ok": true, "started": started, "errors": errors, "bake": job.status(),
                    "progress_token": st.issue_progress_token(),
                })))
            }
        }
        (Method::GET, "/api/admin/apk/status") => {
            let tv = apk_entry(&paths, &settings, apk::ApkKind::Tv);
            let phone = apk_entry(&paths, &settings, apk::ApkKind::Phone);
            Some(json_response(StatusCode::OK, &json!({
                "ok": true,
                "ready": tv["ready"], "size": tv["size"], "baked_url": tv["baked_url"],
                "apks": { "tv": tv, "phone": phone },
                "bake": job.status(),
            })))
        }
        (Method::GET, "/api/admin/apk/download") => {
            let kind = crate::http::query_pairs(query).get("kind")
                .and_then(|s| apk::ApkKind::parse(s)).unwrap_or(apk::ApkKind::Tv);
            let file = paths.output(kind);
            let mut out = crate::util::stream_file(&file, "application/vnd.android.package-archive",
                "no-store", headers, method, crate::extensions::MAX_APK_BYTES)
                .unwrap_or_else(|| empty(StatusCode::NOT_FOUND));
            if out.status() == StatusCode::NOT_FOUND { return Some(out); }
            let disposition = format!("attachment; filename=\"{}\"", kind.output_name());
            out.headers_mut().insert(header::CONTENT_DISPOSITION,
                HeaderValue::from_str(&disposition).unwrap_or(HeaderValue::from_static("attachment")));
            Some(out)
        }
        (Method::GET, "/api/admin/external/test") | (Method::GET, "/api/admin/alist/test") => {
            let roots = settings.external_roots();
            let Some(url) = roots.first().cloned() else {
                return Some(json_response(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "未设置外部资源地址（当前使用共享目录）"})));
            };
            let ok = test_url(&url);
            Some(json_response(StatusCode::OK, &json!({"ok": ok, "sample": format!("{url}/wallpapers/loop.mp4"),
                "message": if ok {"外部资源地址可达"} else {"无法连接外部资源地址，请检查地址"}})))
        }
        (Method::GET, "/api/admin/status") => Some(json_response(StatusCode::OK, &status_payload(&st.cfg, &settings))),
        _ => Some(json_response(StatusCode::NOT_FOUND, &json!({"ok": false, "error": "unknown endpoint"}))),
    }
}

fn is_loopback(peer: &str) -> bool {
    let ip = peer.trim().trim_start_matches("::ffff:");
    ip == "127.0.0.1" || ip == "::1" || ip.starts_with("127.")
}

/// Per-kind APK summary for the admin console.
fn apk_entry(paths: &Paths, settings: &Settings, kind: apk::ApkKind) -> Value {
    let (ready, size, baked_url) = apk::baked_info(paths, kind);
    let _ = settings;
    json!({
        "kind": kind.key(),
        "label": kind.label(),
        "ready": ready,
        "size": size,
        "baked_url": baked_url,
        "updated_at": apk::baked_updated_at(paths, kind),
        "template": paths.template(kind).is_file(),
        "download": format!("/api/admin/apk/download?kind={}", kind.key()),
    })
}

fn set_field(s: &mut Settings, key: &str, value: String) {
    match key {
        "protocol" => s.protocol = value,
        "host" => s.host = value,
        "public_base_url" => s.public_base_url = value,
        "public_base_url_2" => s.public_base_url_2 = value,
        "data_dir" => s.data_dir = value,
        "official_api" => s.official_api = value,
        "official_api_2" => s.official_api_2 = value,
        "proxy_url" => s.proxy_url = value,
        "external_resource_url" => s.external_resource_url = value,
        "apk_download_base_url" => s.apk_download_base_url = value,
        "external_resource_sticky_sec" => s.external_resource_sticky_sec = value.parse().unwrap_or(300),
        "apk_bake_url" => s.apk_bake_url = value,
        "signing_cert" => s.signing_cert = value,
        "signing_key" => s.signing_key = value,
        "report_user" => s.report_user = value,
        "report_password_sha256" => s.report_password_sha256 = value,
        "admin_token" => s.admin_token = value,
        _ => {}
    }
}

fn body_json(body: &[u8]) -> Value { serde_json::from_slice(body).unwrap_or_else(|_| json!({})) }

pub(crate) fn status_payload(cfg: &crate::config::Config, settings: &Settings) -> Value {
    let media = if !settings.data_dir.trim().is_empty() {
        Path::new(settings.data_dir.trim()).join("wallpapers")
    } else { cfg.media.clone() };
    let extensions = if !settings.data_dir.trim().is_empty() {
        Path::new(settings.data_dir.trim()).join("extensions")
    } else { cfg.extensions.clone() };
    let (media_files, extension_files) = cached_counts(&media, &extensions);
    json!({
        "ok": true,
        "listen": format!("{}:{}", cfg.host, cfg.port),
        "api_base": settings.public_base_url(),
        "api_bases": settings.api_bases(),
        "apk_bake_url": settings.api_base(),
        "data_dir": settings.data_dir,
        "official_api": settings.official_root(),
        "official_apis": settings.official_roots(),
        "proxy_url": settings.proxy_url,
        "external_resource_url": settings.external_resource_url,
        "external_roots": settings.external_roots(),
        "apk_download_base_url": settings.apk_download_base_url,
        "apk_download_roots": settings.apk_download_roots(),
        "external_resource_sticky_sec": settings.sticky_window_sec(),
        "media_files": media_files,
        "extension_files": extension_files,
        "public_page": public_page_url(settings),
        "pid": std::process::id(),
    })
}

pub(crate) fn public_page_url(settings: &Settings) -> String {
    // Derive from the configured public API origin so the download page link
    // matches the exact address clients use (e.g. http://192.168.31.6:20270/).
    let base = settings.public_base_url();
    if let Some(origin) = base.split("/tv/").next() {
        if origin.starts_with("http://") || origin.starts_with("https://") {
            return format!("{}/", origin.trim_end_matches('/'));
        }
    }
    let proto = if settings.protocol == "https" { "https" } else { "http" };
    let host = settings.host.trim();
    let host = if host.is_empty() { "127.0.0.1" } else { host };
    let host = if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host.to_string() };
    let default_port = (proto == "http" && settings.port == 80) || (proto == "https" && settings.port == 443);
    if default_port { format!("{proto}://{host}/") }
    else { format!("{proto}://{host}:{}/", settings.port) }
}

/// Cache directory counts for 15s so repeated admin config/status requests do
/// not walk thousands of resource files on the NAS.
fn cached_counts(media: &Path, extensions: &Path) -> (usize, usize) {
    static CACHE: std::sync::Mutex<Option<(std::time::Instant, std::path::PathBuf, std::path::PathBuf, usize, usize)>> =
        std::sync::Mutex::new(None);
    let key = (media.to_path_buf(), extensions.to_path_buf());
    if let Ok(cache) = CACHE.lock() {
        if let Some((at, m, e, mc, ec)) = cache.as_ref() {
            if at.elapsed() < std::time::Duration::from_secs(15) && *m == key.0 && *e == key.1 {
                return (*mc, *ec);
            }
        }
    }
    let (mc, ec) = (count_files(media), count_files(extensions));
    if let Ok(mut cache) = CACHE.lock() {
        *cache = Some((std::time::Instant::now(), key.0, key.1, mc, ec));
    }
    (mc, ec)
}

pub(crate) fn count_files(dir: &Path) -> usize {
    fn walk(dir: &Path, depth: usize) -> usize {
        if depth > 3 { return 0; }
        let Ok(rd) = std::fs::read_dir(dir) else { return 0; };
        let mut n = 0;
        for entry in rd.flatten() {
            let Ok(ft) = entry.file_type() else { continue; };
            if ft.is_file() { n += 1; }
            else if ft.is_dir() { n += walk(&entry.path(), depth + 1); }
        }
        n
    }
    walk(dir, 0)
}

fn test_url(base: &str) -> bool {
    if !base.starts_with("http://") && !base.starts_with("https://") { return false; }
    let client = reqwest::blocking::Client::builder().timeout(std::time::Duration::from_secs(6))
        .redirect(reqwest::redirect::Policy::none()).build().ok();
    let Some(client) = client else { return false; };
    client.get(base).send().map(|r| r.status().as_u16() < 500).unwrap_or(false)
}

fn json_response(status: StatusCode, value: &Value) -> Response<Body> {
    response(status, serde_json::to_vec(value).unwrap_or_default(), "application/json; charset=utf-8", "no-store")
}
