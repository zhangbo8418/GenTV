use crate::admin::{count_files, public_page_url};
use crate::apk::{self, ApkKind, Paths};
use crate::settings::Settings;
use crate::state::AppState;
use crate::util::{empty, response};
use axum::body::Body;
use axum::http::{header, HeaderValue, Method, Response, StatusCode};
use serde_json::{json, Value};
use std::path::PathBuf;

const DOWNLOAD_HTML: &str = include_str!("../web/download.html");

/// Embedded artwork for the public download page. Keeping the bytes inside the
/// binary means the page works no matter how the server was launched.
const ASSETS: &[(&str, &[u8], &str)] = &[
    ("logo.png", include_bytes!("../web/assets/logo.png"), "image/png"),
    ("hero.jpg", include_bytes!("../web/assets/hero.jpg"), "image/jpeg"),
    ("default.jpg", include_bytes!("../web/assets/default.jpg"), "image/jpeg"),
    ("tea-bear.jpg", include_bytes!("../web/assets/tea-bear.jpg"), "image/jpeg"),
    ("sakura.jpg", include_bytes!("../web/assets/sakura.jpg"), "image/jpeg"),
    ("snow.jpg", include_bytes!("../web/assets/snow.jpg"), "image/jpeg"),
    ("milky.jpg", include_bytes!("../web/assets/milky.jpg"), "image/jpeg"),
    ("cat.jpg", include_bytes!("../web/assets/cat.jpg"), "image/jpeg"),
];

/// Public, unauthenticated endpoints: the static download page and the baked
/// TV / phone APKs. Everything admin-related stays behind `/api/admin/*` and the DSM CGI.
pub fn handle(st: &AppState, method: &Method, path: &str) -> Option<Response<Body>> {
    if method != Method::GET && method != Method::HEAD { return None; }
    if let Some(name) = path.strip_prefix("/assets/") {
        if let Some((_, bytes, content_type)) = ASSETS.iter().find(|(n, _, _)| *n == name) {
            return Some(sized_response(StatusCode::OK, bytes.to_vec(), content_type,
                "public, max-age=86400", method));
        }
        return Some(empty(StatusCode::NOT_FOUND));
    }
    match path {
        "/" | "/download" | "/download/" | "/download/index.html" => Some(html_page(method)),
        "/favicon.ico" => Some(empty(StatusCode::NO_CONTENT)),
        "/api/public/info" => Some(json_response(StatusCode::OK, &info(st), method)),
        "/download/gentv-tv.apk" | "/download/gentv.apk" => Some(apk_download(st, ApkKind::Tv, method)),
        "/download/gentv-phone.apk" | "/download/gentv-mobile.apk" => Some(apk_download(st, ApkKind::Phone, method)),
        _ => None,
    }
}

fn html_page(method: &Method) -> Response<Body> {
    let bytes = DOWNLOAD_HTML.as_bytes().to_vec();
    sized_response(StatusCode::OK, bytes, "text/html; charset=utf-8", "no-cache", method)
}

fn json_response(status: StatusCode, value: &Value, method: &Method) -> Response<Body> {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    sized_response(status, bytes, "application/json; charset=utf-8", "no-store", method)
}

fn sized_response(
    status: StatusCode, bytes: Vec<u8>, content_type: &'static str,
    cache: &'static str, method: &Method,
) -> Response<Body> {
    let len = bytes.len();
    let mut out = response(status, if *method == Method::HEAD { Vec::new() } else { bytes },
        content_type, cache);
    out.headers_mut().insert(header::CONTENT_LENGTH, HeaderValue::from_str(&len.to_string()).unwrap());
    out
}

/// Local APK lookup: the server-baked APK first, then a manually placed file in
/// the shared folder's `releases/` directory (`gentv-tv.apk` / `gentv-phone.apk`).
fn local_apk_file(st: &AppState, settings: &Settings, paths: &Paths, kind: ApkKind) -> Option<(PathBuf, bool)> {
    let baked = paths.output(kind);
    if baked.is_file() { return Some((baked, true)); }
    let releases = if settings.data_dir.trim().is_empty() {
        st.cfg.releases_dir()
    } else {
        PathBuf::from(settings.data_dir.trim()).join("releases")
    };
    let shared = releases.join(kind.download_name());
    if shared.is_file() { return Some((shared, false)); }
    None
}
fn apk_download(st: &AppState, kind: ApkKind, method: &Method) -> Response<Body> {
    let settings = st.settings.read().map(|s| s.clone()).unwrap_or_default();
    // External 302 mode (same idea as the resource address): redirect to the configured host.
    if let Some(base) = settings.apk_download_base() {
        let location = format!("{base}/{}", kind.download_name());
        let mut out = empty(StatusCode::FOUND);
        out.headers_mut().insert(header::LOCATION,
            HeaderValue::from_str(&location).unwrap_or(HeaderValue::from_static("")));
        out.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return out;
    }
    let paths = Paths::from_cfg(&st.cfg);
    let Some((file, _)) = local_apk_file(st, &settings, &paths, kind) else {
        return empty(StatusCode::NOT_FOUND);
    };
    let Ok(bytes) = std::fs::read(&file) else { return empty(StatusCode::NOT_FOUND); };
    let len = bytes.len();
    let mut out = response(StatusCode::OK,
        if *method == Method::HEAD { Vec::new() } else { bytes },
        "application/vnd.android.package-archive", "no-store");
    let disposition = format!("attachment; filename=\"{}\"", kind.download_name());
    out.headers_mut().insert(header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition).unwrap_or(HeaderValue::from_static("attachment")));
    out.headers_mut().insert(header::CONTENT_LENGTH, HeaderValue::from_str(&len.to_string()).unwrap());
    out
}

fn apk_state(st: &AppState, settings: &Settings, paths: &Paths, kind: ApkKind) -> Value {
    let (baked_ready, baked_size, baked_url) = apk::baked_info(paths, kind);
    let mut ready = baked_ready;
    let mut size = baked_size;
    let mut updated_at = apk::baked_updated_at(paths, kind);
    if !ready {
        if let Some((file, false)) = local_apk_file(st, settings, paths, kind) {
            ready = true;
            size = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
            updated_at = std::fs::metadata(&file).ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
        }
    }
    json!({
        "kind": kind.key(),
        "label": kind.label(),
        "ready": ready,
        "size": size,
        "baked_url": if ready { baked_url } else { String::new() },
        "updated_at": updated_at,
        "download_url": format!("/download/{}", kind.download_name()),
    })
}

fn info(st: &AppState) -> Value {
    let settings = st.settings.read().map(|s| s.clone()).unwrap_or_default();
    let paths = Paths::from_cfg(&st.cfg);
    let external = settings.apk_download_base();

    let (media_dir, ext_dir) = if !settings.data_dir.trim().is_empty() {
        let root = PathBuf::from(settings.data_dir.trim());
        (root.join("wallpapers"), root.join("extensions"))
    } else {
        (st.cfg.media.clone(), st.cfg.extensions.clone())
    };

    json!({
        "ok": true,
        "server": "GenTVServer",
        "version": env!("CARGO_PKG_VERSION"),
        "api_base": settings.public_base_url(),
        "apk": {
            "tv": apk_state(st, &settings, &paths, ApkKind::Tv),
            "phone": apk_state(st, &settings, &paths, ApkKind::Phone),
            "download_mode": if external.is_some() { "302" } else { "local" },
            "download_base": external.unwrap_or_default(),
        },
        "resources": {
            "wallpapers": count_files(&media_dir),
            "extensions": count_files(&ext_dir),
        },
        "external_resource_url": settings.external_resource_url,
        "public_page": public_page_url(&settings),
    })
}
