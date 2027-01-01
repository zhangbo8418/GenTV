use crate::admin::{count_files, public_page_url};
use crate::apk::{self, Paths};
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
/// TV APK. Everything admin-related stays behind `/api/admin/*` and the DSM CGI.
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
        "/download/gentv-tv.apk" => Some(apk_download(st, method)),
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

fn apk_download(st: &AppState, method: &Method) -> Response<Body> {
    let paths = Paths::from_cfg(&st.cfg);
    let Ok(bytes) = std::fs::read(paths.output()) else { return empty(StatusCode::NOT_FOUND); };
    let len = bytes.len();
    let mut out = response(StatusCode::OK,
        if *method == Method::HEAD { Vec::new() } else { bytes },
        "application/vnd.android.package-archive", "no-store");
    out.headers_mut().insert(header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"GenTV-tv.apk\""));
    out.headers_mut().insert(header::CONTENT_LENGTH, HeaderValue::from_str(&len.to_string()).unwrap());
    out
}

fn info(st: &AppState) -> Value {
    let settings = st.settings.read().map(|s| s.clone()).unwrap_or_default();
    let paths = Paths::from_cfg(&st.cfg);
    let (ready, size, baked_url) = apk::baked_info(&paths);
    let updated_at = std::fs::metadata(paths.output()).ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);

    let shared = if !settings.data_dir.trim().is_empty() {
        Some(PathBuf::from(settings.data_dir.trim()))
    } else {
        st.cfg.shared_root.clone()
    };
    let media_dir = shared.as_ref().map(|d| d.join("wallpapers")).unwrap_or_else(|| st.cfg.media.clone());
    let ext_dir = shared.as_ref().map(|d| d.join("extensions")).unwrap_or_else(|| st.cfg.extensions.clone());

    json!({
        "ok": true,
        "server": "GenTVServer",
        "version": env!("CARGO_PKG_VERSION"),
        "api_base": settings.public_base_url(),
        "apk": {
            "ready": ready,
            "size": size,
            "baked_url": baked_url,
            "updated_at": updated_at,
            "download_url": "/download/gentv-tv.apk",
        },
        "resources": {
            "wallpapers": count_files(&media_dir),
            "extensions": count_files(&ext_dir),
        },
        "external_resource_url": settings.external_resource_url,
        "public_page": public_page_url(&settings),
    })
}
