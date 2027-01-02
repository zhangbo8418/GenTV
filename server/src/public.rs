use crate::admin::public_page_url;
use crate::apk::{self, ApkKind, Paths};
use crate::state::{AppState, Runtime};
use crate::settings::Settings;
use crate::config::Config;
use crate::util::{empty, response};
use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Method, Response, StatusCode};
use serde_json::{json, Value};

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
pub fn handle(st: &AppState, method: &Method, path: &str, headers: &HeaderMap) -> Option<Response<Body>> {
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
        "/download/gentv-tv.apk" | "/download/gentv.apk" => Some(apk_download(st, ApkKind::Tv, method, headers)),
        "/download/gentv-phone.apk" | "/download/gentv-mobile.apk" => Some(apk_download(st, ApkKind::Phone, method, headers)),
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

fn apk_download(st: &AppState, kind: ApkKind, method: &Method, headers: &HeaderMap) -> Response<Body> {
    let Runtime { cfg, settings } = st.snapshot();
    if settings.external_downloads() {
        return crate::external::download(&settings, kind, headers);
    }
    let paths = Paths::from_cfg(&cfg);
    let download = match st.baked.current(&paths, kind, &settings) {
        Ok(Some((_, file))) => crate::util::stream_open_file(file, "application/vnd.android.package-archive",
            "no-store", headers, method, crate::extensions::MAX_APK_BYTES),
        Ok(None) => {
            let shared = cfg.releases_dir().join(kind.download_name());
            crate::util::stream_file(&shared, "application/vnd.android.package-archive",
                "no-store", headers, method, crate::extensions::MAX_APK_BYTES)
        }
        Err(_) => return empty(StatusCode::SERVICE_UNAVAILABLE),
    };
    let mut out = download.unwrap_or_else(|| empty(StatusCode::NOT_FOUND));
    if out.status() == StatusCode::NOT_FOUND { return out; }
    let disposition = format!("attachment; filename=\"{}\"", kind.download_name());
    out.headers_mut().insert(header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition).unwrap_or(HeaderValue::from_static("attachment")));
    out
}

fn apk_state(st: &AppState, cfg: &Config, settings: &Settings, kind: ApkKind) -> Value {
    let paths = Paths::from_cfg(cfg);
    let (ready, size, baked_url, updated_at) = if settings.external_downloads() {
        (false, 0, String::new(), 0)
    } else {
        let (ready, size, url) = st.baked.info(&paths, kind, settings);
        let file = cfg.releases_dir().join(kind.download_name());
        let manual = !paths.output(kind).exists() && file.is_file() && !file.is_symlink();
        let meta = manual.then(|| std::fs::metadata(file).ok()).flatten();
        if let Some(m) = meta {
            let time = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64).unwrap_or(0);
            (m.len() > 0, m.len(), String::new(), time)
        } else {
            (ready, size, url, if ready { apk::baked_updated_at(&paths, kind) } else { 0 })
        }
    };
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
    let Runtime { settings, mut cfg } = st.snapshot();
    let external = settings.apk_download_base().or_else(|| settings.external_roots().into_iter().next());
    cfg.base = settings.public_base_url();
    let counts = crate::admin::resource_counts(st, &cfg, &settings);

    json!({
        "ok": true,
        "server": "GenTVServer",
        "version": env!("CARGO_PKG_VERSION"),
        "api_base": settings.public_base_url(),
        "apk": {
            "tv": apk_state(st, &cfg, &settings, ApkKind::Tv),
            "phone": apk_state(st, &cfg, &settings, ApkKind::Phone),
            "download_mode": if external.is_some() { "302" } else { "local" },
            "download_base": external.unwrap_or_default(),
        },
        "resources": counts,
        "external_resource_url": settings.external_resource_url,
        "public_page": public_page_url(&settings),
    })
}
