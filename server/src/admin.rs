use crate::apk::{self, Paths};
use crate::config::Config;
use crate::settings::{self, Settings};
use crate::state::{AppState, Runtime};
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
    let _change = (*method == Method::POST && path != "/api/admin/sync/stop")
        .then(|| st.changes.lock().unwrap_or_else(|e| e.into_inner()));
    let Runtime { cfg: active_cfg, settings } = st.snapshot();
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
    let paths = Paths::from_cfg(&active_cfg);
    let job = &st.bake;
    match (method.clone(), path) {
        (Method::GET, "/api/admin/config") => {
            let payload = json!({
                "ok": true,
                "settings": admin_fields(&settings),
                "signing": signing_status(&paths, &settings),
                "apk": apk_status(st, &paths, &settings),
                "sync": st.sync.status(),
                "status": status_payload(&active_cfg, &settings),
                "progress_token": st.issue_progress_token(),
            });
            Some(json_response(StatusCode::OK, &payload))
        }
        (Method::POST, "/api/admin/config") => {
            let Ok(incoming) = serde_json::from_slice::<Value>(body) else {
                return Some(json_response(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "配置 JSON 无效"})));
            };
            let Runtime { cfg: active_cfg, settings: next } = match update_settings(st, &incoming, false) {
                Ok(next) => next,
                Err(response) => return Some(response),
            };
            let paths = Paths::from_cfg(&active_cfg);
            apk::bake_if_configured(&paths, &next, job);
            Some(json_response(StatusCode::OK, &json!({
                "ok": true, "saved": true,
                "signing": signing_status(&paths, &next), "apk": apk_status(st, &paths, &next),
                "settings": admin_fields(&next), "status": status_payload(&active_cfg, &next),
                "bake": job.status(), "sync": st.sync.status(),
                "progress_token": st.issue_progress_token(),
            })))
        }
        (Method::POST, "/api/admin/sync/start") => {
            let incoming = if body.is_empty() { json!({}) } else {
                let Ok(data) = serde_json::from_slice::<Value>(body) else {
                    return Some(json_response(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "配置 JSON 无效"})));
                };
                data
            };
            let Runtime { cfg, settings } = match update_settings(st, &incoming, true) {
                Ok(next) => next,
                Err(response) => return Some(response),
            };
            match st.sync.start(cfg.clone(), settings.clone()) {
                Ok(()) => Some(json_response(StatusCode::OK, &json!({"ok": true, "sync": st.sync.status(),
                    "status": status_payload(&cfg, &settings),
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
        // Progress polls skip directory scans and APK metadata checks.
        (Method::GET, "/api/admin/progress") => {
            Some(json_response(StatusCode::OK, &json!({
                "ok": true,
                "sync": st.sync.status(),
                "bake": job.status(),
                "progress_token": if fast_progress { None } else { Some(st.issue_progress_token()) },
            })))
        }
        (Method::POST, "/api/admin/signing/generate") => {
            if job.status().running || paths.keystore(&settings).exists() || paths.cert(&settings).exists() {
                return Some(json_response(StatusCode::CONFLICT, &json!({"ok": false, "error": "已有签名或正在生成 APK，未更改签名密钥"})));
            }
            match apk::generate_signing(&paths, &settings) {
                Ok(v) => Some(json_response(StatusCode::OK, &v)),
                Err(err) => Some(json_response(StatusCode::INTERNAL_SERVER_ERROR, &json!({"ok": false, "error": err}))),
            }
        }
        (Method::POST, "/api/admin/apk/bake") => {
            let mut candidates = settings.clone();
            if let Some(primary) = body_json(body).get("url").and_then(Value::as_str) {
                candidates.apk_bake_url = primary.trim().into();
            }
            if candidates.api_bases() != settings.api_bases() {
                return Some(json_response(StatusCode::BAD_REQUEST, &json!({"ok":false,"error":"请先保存 APK 地址再生成"})));
            }
            let url = candidates.api_bases().join("\n");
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
        (Method::GET, "/api/admin/apk/test") => {
            if settings.apk_download_roots().is_empty() {
                return Some(json_response(StatusCode::BAD_REQUEST,
                    &json!({"ok":false,"error":"请先保存 APK 下载目录"})));
            }
            let tv = crate::external::check_apk_directory(&settings, apk::ApkKind::Tv);
            let phone = crate::external::check_apk_directory(&settings, apk::ApkKind::Phone);
            Some(json_response(StatusCode::OK, &json!({"ok":tv && phone, "tv":tv, "phone":phone})))
        }
        (Method::GET, "/api/admin/apk/status") => {
            let tv = apk_entry(st, &paths, &settings, apk::ApkKind::Tv);
            let phone = apk_entry(st, &paths, &settings, apk::ApkKind::Phone);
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
            if settings.external_downloads() {
                return Some(crate::external::download(&settings, kind, headers));
            }
            let Ok(Some((_, file))) = st.baked.current(&paths, kind, &settings) else {
                return Some(empty(StatusCode::NOT_FOUND));
            };
            let mut out = crate::util::stream_open_file(file, "application/vnd.android.package-archive",
                "no-store", headers, method, crate::extensions::MAX_APK_BYTES)
                .unwrap_or_else(|| empty(StatusCode::NOT_FOUND));
            if out.status() == StatusCode::NOT_FOUND { return Some(out); }
            let disposition = format!("attachment; filename=\"{}\"", kind.output_name());
            out.headers_mut().insert(header::CONTENT_DISPOSITION,
                HeaderValue::from_str(&disposition).unwrap_or(HeaderValue::from_static("attachment")));
            Some(out)
        }
        (Method::GET, "/api/admin/external/test") | (Method::GET, "/api/admin/alist/test") => {
            if settings.external_roots().is_empty() {
                return Some(json_response(StatusCode::BAD_REQUEST, &json!({"ok": false, "message": "当前使用本地资源，请先保存外部地址"})));
            }
            st.catalogs.clear();
            let counts = resource_counts(st, &active_cfg, &settings);
            let ok = counts["wallpapers"].is_number() && counts["extensions"].is_number();
            let message = if ok {
                format!("已读取外部目录，壁纸 {} 项，扩展 {} 项", counts["wallpapers"], counts["extensions"])
            } else {
                "外部目录读取失败，请检查壁纸索引、扩展清单及访问权限".to_owned()
            };
            Some(json_response(StatusCode::OK, &json!({"ok":ok, "message":message})))
        }
        (Method::GET, "/api/admin/status") => {
            let mut status = status_payload(&active_cfg, &settings);
            status["resources"] = resource_counts(st, &active_cfg, &settings);
            Some(json_response(StatusCode::OK, &status))
        },
        _ => Some(json_response(StatusCode::NOT_FOUND, &json!({"ok": false, "error": "unknown endpoint"}))),
    }
}

fn is_loopback(peer: &str) -> bool {
    let ip = peer.trim().trim_start_matches("::ffff:");
    ip == "127.0.0.1" || ip == "::1" || ip.starts_with("127.")
}

fn signing_status(paths: &Paths, settings: &Settings) -> Value {
    json!({
        "fingerprint": apk::cert_fingerprint(&paths.cert(settings)).unwrap_or_default(),
        "has_keystore": paths.keystore(settings).is_file(),
        "has_apksigner": paths.apksigner.is_file(),
    })
}

fn apk_status(st: &AppState, paths: &Paths, settings: &Settings) -> Value {
    json!({
        "tv": apk_entry(st, paths, settings, apk::ApkKind::Tv),
        "phone": apk_entry(st, paths, settings, apk::ApkKind::Phone),
        "download": "/api/admin/apk/download",
        "bake": st.bake.status(),
    })
}

fn apk_entry(st: &AppState, paths: &Paths, settings: &Settings, kind: apk::ApkKind) -> Value {
    let (ready, size, baked_url) = if settings.external_downloads() {
        (false, 0, String::new())
    } else {
        st.baked.info(paths, kind, settings)
    };
    json!({
        "kind": kind.key(),
        "label": kind.label(),
        "ready": ready,
        "size": size,
        "baked_url": baked_url,
        "external": settings.external_downloads(),
        "updated_at": if ready { apk::baked_updated_at(paths, kind) } else { 0 },
        "template": paths.template(kind).is_file(),
        "download": format!("/api/admin/apk/download?kind={}", kind.key()),
    })
}

// Return only the form fields. Signing material and account settings stay on disk.
const FORM_FIELDS: &[&str] = &[
    "protocol", "host", "port", "public_base_url", "public_base_url_2", "data_dir",
    "official_api", "official_api_2", "proxy_url", "external_resource_url",
    "external_resource_sticky_sec", "apk_download_base_url", "apk_bake_url",
];

pub(crate) fn admin_fields(s: &Settings) -> Value {
    let mut value = json!(s);
    value.as_object_mut().unwrap().retain(|k, _| FORM_FIELDS.contains(&k.as_str()));
    value
}

pub(crate) fn changed_settings(current: &Settings, incoming: &Value, sync_only: bool) -> Result<Settings, String> {
    let fields = incoming.as_object().ok_or("配置须为 JSON 对象")?;
    let mut data = json!(current);
    for (key, value) in fields {
        if sync_only && !matches!(key.as_str(), "official_api" | "official_api_2" | "proxy_url") { continue; }
        if data.get(key).is_none() { continue; }
        data[key] = match key.as_str() {
            "port" | "external_resource_sticky_sec" => {
                let n = value.as_u64().or_else(|| value.as_str()?.trim().parse::<u64>().ok());
                match (key.as_str(), n) {
                    ("port", Some(n @ 1..=65535)) => json!(n),
                    ("port", _) => return Err("端口须为 1-65535".into()),
                    (_, Some(n @ 0..=86400)) => json!(n),
                    _ => return Err("302 粘性窗口须为 0-86400 秒".into()),
                }
            }
            _ => json!(value.as_str().ok_or("配置项须为文本")?.trim()),
        };
    }
    let next = serde_json::from_value(data).map_err(|_| "配置格式不正确")?;
    settings::validate(&next)?;
    Ok(next)
}

fn update_settings(st: &AppState, incoming: &Value, sync_only: bool) -> Result<Runtime, Response<Body>> {
    // The admin mutation lock spans preparation, publication and the job start.
    let current = st.snapshot();
    let err = |status, message: String| json_response(status, &json!({"ok": false, "error": message}));
    let next = changed_settings(&current.settings, incoming, sync_only)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    if sync_only && next.official_api == current.settings.official_api
        && next.official_api_2 == current.settings.official_api_2 && next.proxy_url == current.settings.proxy_url {
        return Ok(current);
    }

    let cfg = Config::from_settings(&next);
    let changed_root = cfg.shared_root != current.cfg.shared_root;
    if changed_root && (st.sync.status().running || st.bake.status().running) {
        return Err(err(StatusCode::CONFLICT, "请先停止同步或等待 APK 生成结束，再切换共享目录".into()));
    }
    let reload = st.reload.as_ref().ok_or_else(|| err(StatusCode::SERVICE_UNAVAILABLE, "当前服务未启用配置保存".into()))?;
    // Reserve capacity and register with Tokio first. No fallible listener work
    // remains once the settings and DSM discovery file have been committed.
    let replacement = if cfg.port != current.cfg.port {
        let permit = reload.listeners.try_reserve().map_err(|_| err(StatusCode::SERVICE_UNAVAILABLE,
            "无法切换监听器，请稍后重试".into()))?;
        let listener = crate::bind_listener(&cfg).map_err(|e| err(StatusCode::BAD_REQUEST,
            format!("新端口不可用：{e}")))?;
        Some((permit, listener))
    } else { None };
    if changed_root {
        cfg.ensure_resource_dirs().map_err(|e| err(StatusCode::BAD_REQUEST,
            format!("无法准备资源目录：{e}")))?;
        tempfile::NamedTempFile::new_in(&cfg.state).map_err(|e| err(StatusCode::BAD_REQUEST,
            format!("资源状态目录不可写：{e}")))?;
    }

    if replacement.is_some() {
        reload.publish_port(cfg.port).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR,
            format!("无法更新 DSM 端口记录：{e}")))?;
    }
    if let Err(e) = next.save(&reload.directory) {
        if replacement.is_some() && reload.publish_port(current.cfg.port).is_err() {
            return Err(err(StatusCode::INTERNAL_SERVER_ERROR, "配置保存失败，DSM 端口记录回滚失败".into()));
        }
        return Err(err(StatusCode::INTERNAL_SERVER_ERROR, format!("无法保存配置：{e}")));
    }
    st.apply(cfg.clone(), next.clone());
    if let Some((permit, listener)) = replacement { permit.send(listener); }
    Ok(Runtime { cfg, settings: next })
}

fn body_json(body: &[u8]) -> Value { serde_json::from_slice(body).unwrap_or_else(|_| json!({})) }

pub(crate) fn status_payload(cfg: &crate::config::Config, settings: &Settings) -> Value {
    let external = !settings.external_resource_url.trim().is_empty();
    let files = (!external).then(|| cached_counts(&cfg.media, &cfg.extensions));
    json!({
        "ok": true,
        "listen": format!("{}:{}", cfg.host, cfg.port),
        "restart_required": false,
        "reload_pending": settings.port != cfg.port || Config::resource_root(settings) != cfg.shared_root,
        "api_base": settings.public_base_url(),
        "api_bases": settings.api_bases(),
        "backup_api": settings.backup_api(),
        "apk_bake_url": settings.api_base(),
        "data_dir": cfg.shared_root.as_deref().unwrap_or(Path::new("")),
        "official_api": settings.official_root(),
        "official_apis": settings.official_roots(),
        "proxy_url": settings.proxy_url,
        "external_resource_url": settings.external_resource_url,
        "external_roots": settings.external_roots(),
        "apk_download_base_url": settings.apk_download_base_url,
        "apk_download_roots": settings.apk_download_roots(),
        "external_resource_sticky_sec": settings.sticky_window_sec(),
        "media_files": files.map(|v| v.0),
        "extension_files": files.map(|v| v.1),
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

pub(crate) fn resource_counts(st: &AppState, cfg: &Config, settings: &Settings) -> Value {
    let agent = concat!("GenTV/", env!("CARGO_PKG_VERSION"));
    let counts = if settings.external_resource_url.trim().is_empty() {
        crate::wallpaper::catalog_summary(cfg, crate::extensions::catalog_ids(cfg, agent))
    } else {
        st.catalogs.summary(settings, cfg, agent, crate::util::now_sec()).unwrap_or(Value::Null)
    };
    json!({"wallpapers":counts["wallpaper_count"],"extensions":counts["extension_count"]})
}

fn json_response(status: StatusCode, value: &Value) -> Response<Body> {
    response(status, serde_json::to_vec(value).unwrap_or_default(), "application/json; charset=utf-8", "no-store")
}
