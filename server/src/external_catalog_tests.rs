use crate::{config::Config, settings::Settings, state::AppState};
use axum::{http::StatusCode, routing::get, Json, Router};
use serde_json::{json, Value};
use std::sync::Arc;

async fn serve(router: Router) -> String {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            socket,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    format!("http://{addr}")
}

async fn server(root: &str, dir: &tempfile::TempDir) -> (Arc<AppState>, String) {
    let settings = Settings {
        data_dir: dir.path().to_str().unwrap().to_owned(),
        external_resource_url: root.to_owned(),
        ..Default::default()
    };
    let cfg = Config::from_settings(&settings);
    cfg.ensure_resource_dirs().unwrap();
    let st = AppState::new(cfg, settings, false);
    let url = format!(
        "{}/tv",
        serve(
            Router::new()
                .fallback(crate::http::dispatch)
                .with_state(st.clone())
        )
        .await
    );
    st.runtime.write().unwrap().settings.public_base_url = url.clone();
    (st, url)
}

fn item() -> Value {
    json!({
        "id":"weather", "package":"org.example.weather", "source":"official", "name":"Weather",
        "author":"Demo", "summary":"Summary", "description":"Details", "tags":[], "homeShows":[],
        "screenshots":[{"file":"weather.jpg","caption":"Home"}], "icon":"weather.png",
        "signingCertificateSha256":"c".repeat(64),
        "apk":{"file":"weather.apk","size":44,"sha256":"a".repeat(64),"versionName":"1.0","versionCode":1}
    })
}
fn wallpapers() -> Value {
    json!({"categories":[{"id":"images","title":"Images","items":[
        {"id":"beach","title":"Beach","kind":"image","path":"wallpapers/beach.jpg","preview":"wallpapers/beach-preview.jpg"},
        {"id":"shuffle","kind":"shuffle","scope":"all"}
    ]}],"wallpapers":[{"title":"Beach","url":"https://other.invalid/tv/wallpapers/beach.jpg?v=12345678"}],"intervalSeconds":120})
}
fn upstream() -> Router {
    let mut future = item();
    future["id"] = json!("future");
    future["package"] = json!("org.example.future");
    future["minHostVersion"] = json!("4.0.0");
    Router::new()
        .route("/extensions/catalog.json",get(move || async move {Json(json!({"extensions":[item(),future]}))}))
        .route("/wallpapers/index.json", get(|| async { Json(wallpapers()) }))
        .route("/app-icons/index.json", get(|| async {
            Json(json!({"icons":[{"file":format!("{}.png","a".repeat(64)),"package":"org.example.weather","width":640,"height":360}]}))
        }))
}
async fn json_get(root: &str, path: &str) -> Value {
    let res = reqwest::get(format!("{root}/{path}")).await.unwrap();
    assert_eq!(res.status(), 200, "{path}");
    res.json().await.unwrap()
}

#[tokio::test]
async fn external_catalog_without_local_assets_during_sync_and_after_switch() {
    let dir = tempfile::tempdir().unwrap();
    let remote = serve(upstream()).await;
    let (st, base) = server(&remote, &dir).await;
    std::fs::write(
        st.cfg_snapshot().extensions.join("catalog_raw.json"),
        b"unfinished",
    )
    .unwrap();
    std::fs::write(st.cfg_snapshot().media.join("unrelated.jpg"), b"local").unwrap();
    let summary = json_get(&base, "catalog-summary").await;
    assert_eq!(summary["extension_ids"], json!(["weather"]));
    assert_eq!(summary["wallpaper_ids"], json!(["beach"]));
    let ext = json_get(&base, "extensions").await;
    let w = &ext["extensions"][0];
    assert_eq!(w["apk"]["url"], format!("{base}/releases/weather.apk"));
    assert_eq!(w["apk"]["signingCertificateSha256"], "c".repeat(64));
    assert!(w["screenshots"][0]["url"]
        .as_str()
        .unwrap()
        .starts_with(&format!("{base}/extensions/weather.jpg?v=")));
    assert!(w["icon"]
        .as_str()
        .unwrap()
        .starts_with(&format!("{base}/extensions/weather.png?v=")));
    assert_eq!(
        json_get(&base, "wallpaper?view=catalog").await["categories"],
        wallpapers()["categories"]
    );
    assert!(json_get(&base, "wallpaper").await["wallpapers"][0]["url"]
        .as_str()
        .unwrap()
        .starts_with(&format!("{base}/wallpapers/beach.jpg")));
    assert_eq!(
        json_get(&base, "app-icons").await["icons"][0]["url"],
        format!("{base}/app-icons/{}.png", "a".repeat(64))
    );
    let newer: Value = reqwest::Client::new()
        .get(format!("{base}/catalog-summary"))
        .header("User-Agent", "GenTV/4.0.0")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(newer["extension_count"], 2);
    st.runtime
        .write()
        .unwrap()
        .settings
        .external_resource_url
        .clear();
    let local = json_get(&base, "catalog-summary").await;
    assert_eq!(local["extension_count"], 0);
    assert_eq!(local["wallpaper_ids"], json!(["image-unrelated.jpg"]));
}

#[tokio::test]
async fn external_catalog_errors_never_publish_local_data() {
    let dir = tempfile::tempdir().unwrap();
    let bad =
        serve(Router::new().fallback(|| async { Json(json!({"code":404,"message":"missing"})) }))
            .await;
    let (st, base) = server(&bad, &dir).await;
    std::fs::write(st.cfg_snapshot().media.join("local.jpg"), b"local").unwrap();
    for path in [
        "extensions",
        "catalog-summary",
        "wallpaper",
        "wallpaper?view=catalog",
        "app-icons",
    ] {
        let res = reqwest::get(format!("{base}/{path}")).await.unwrap();
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert_eq!(res.headers()["cache-control"], "no-store");
    }
    let good = serve(upstream()).await;
    st.runtime.write().unwrap().settings.external_resource_url = format!("{bad},{good}");
    assert_eq!(
        json_get(&base, "catalog-summary").await["extension_count"],
        1
    );
    st.runtime.write().unwrap().settings.external_resource_url = bad;
    assert_eq!(
        reqwest::get(format!("{base}/extensions"))
            .await
            .unwrap()
            .status(),
        503
    );
}

#[tokio::test]
async fn external_catalog_public_api_normalizes_urls_and_retains_pins() {
    let mut row = item();
    row["screenshots"] =
        json!([{"url":"https://upstream.example/tv/extensions/cover.jpg?v=abcd1234"}]);
    row["repository"] = json!({"fullName":"example/demo"});
    row["apk"]["url"] = json!("https://upstream.example/tv/releases/valid.apk");
    row["apk"]["signingCertificateSha256"] = row["signingCertificateSha256"].take();
    row.as_object_mut()
        .unwrap()
        .remove("signingCertificateSha256");
    let mut invalid = row.clone();
    invalid["id"] = json!("bad");
    invalid["package"] = json!("org.example.bad");
    invalid["apk"]["signingCertificateSha256"] = json!("invalid");
    let mut metadata = row.clone();
    metadata["id"] = json!("info");
    metadata["package"] = json!("org.example.info");
    metadata.as_object_mut().unwrap().remove("apk");
    let upstream=serve(Router::new()
        .route("/tv/extensions",get(move ||async move {Json(json!({"extensions":[row,invalid,metadata]}))}))
        .route("/tv/wallpaper",get(||async{Json(wallpapers())}))
        .route("/tv/app-icons",get(||async{Json(json!({"icons":[{"package":"org.example.weather","url":format!("https://upstream.example/tv/app-icons/{}.png","b".repeat(64))}]}))}))).await;
    let dir = tempfile::tempdir().unwrap();
    let (_, base) = server(&format!("{upstream}/tv/"), &dir).await;
    let response = reqwest::get(format!("{base}/extensions")).await.unwrap();
    let etag = response.headers()["etag"].clone();
    assert_eq!(response.headers()["vary"], "User-Agent");
    let doc: Value = response.json().await.unwrap();
    assert_eq!(doc["extensions"].as_array().unwrap().len(), 2);
    assert_eq!(
        doc["extensions"][0]["apk"]["url"],
        format!("{base}/releases/valid.apk")
    );
    assert_eq!(doc["extensions"][0]["apk"]["sha256"], "a".repeat(64));
    assert!(doc["extensions"][1].get("apk").is_none());
    assert!(!doc.to_string().contains("upstream.example"));
    let client = reqwest::Client::new();
    let cached = client
        .get(format!("{base}/extensions"))
        .header("If-None-Match", etag)
        .send()
        .await
        .unwrap();
    assert_eq!(cached.status(), 304);
    assert!(client
        .head(format!("{base}/extensions"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        json_get(&base, "app-icons").await["icons"][0]["url"],
        format!("{base}/app-icons/{}.png", "b".repeat(64))
    );
    let root = base.strip_suffix("/tv").unwrap();
    assert_eq!(
        json_get(root, "api/public/info").await["resources"],
        json!({"wallpapers":1,"extensions":2})
    );
    assert_eq!(
        json_get(root, "api/admin/status").await["resources"],
        json!({"wallpapers":1,"extensions":2})
    );
}

#[tokio::test]
async fn external_catalog_legacy_alist_listing_and_signed_redirects() {
    use axum::{response::Redirect, routing::post};
    let remote=serve(Router::new()
        .route("/api/fs/list",post(|Json(body):Json<Value>|async move{
            assert_eq!(body["path"],"/TV Media/wallpapers");
            Json(json!({"code":200,"data":{"content":[
                {"name":"coast.jpg","size":10},{"name":"coast-preview.jpg","size":9},
                {"name":"pet-tea-bear.mp4","size":80},{"name":"pet-tea-bear-preview.jpg","size":6},
                {"name":"pet-bichon.mp4","size":1},{"name":"zero.jpg","size":0},
                {"name":"../outside.jpg","size":1},{"name":"preview.jpg","size":4,"is_dir":true}
            ]}}))
        }))
        .route("/d/TV%20Media/extensions/catalog.json",get(||async{Redirect::temporary("/published")}))
        .route("/published",get(||async{Json(json!({"extensions":[item()]}))}))).await;
    let dir = tempfile::tempdir().unwrap();
    let (_, base) = server(&format!("{remote}/d/TV%20Media"), &dir).await;
    let list = json_get(&base, "wallpaper?view=catalog").await;
    assert_eq!(list["categories"][0]["items"][0]["id"], "pet-tea-bear");
    assert_eq!(list["categories"][0]["items"].as_array().unwrap().len(), 1);
    let rotation = json_get(&base, "wallpaper").await;
    assert_eq!(rotation["wallpapers"].as_array().unwrap().len(), 1);
    assert!(rotation["wallpapers"][0]["url"]
        .as_str()
        .unwrap()
        .starts_with(&format!("{base}/wallpapers/coast.jpg?v=")));
    assert_eq!(
        json_get(&base, "extensions").await["extensions"][0]["id"],
        "weather"
    );
}

#[test]
fn external_catalog_exports_portable_index_and_rejects_invalid_paths() {
    use crate::wallpaper;
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config::from_settings(&Settings {
        data_dir: dir.path().to_str().unwrap().into(),
        ..Default::default()
    });
    cfg.ensure_resource_dirs().unwrap();
    std::fs::write(cfg.media.join("coast.jpg"), b"ok").unwrap();
    let index = wallpaper::export_index(&cfg);
    assert!(!index.to_string().contains(&cfg.base));
    assert_eq!(
        wallpaper::remote_catalog(&index).unwrap(),
        wallpaper::catalog(&cfg)
    );
    assert_eq!(
        wallpaper::remote_rotation(&cfg.base, &index).unwrap(),
        wallpaper::rotation_catalog(&cfg)
    );
    for path in [
        "wallpapers/../wallpapers/test.jpg",
        "wallpapers/a%2Fb.jpg",
        "other/a.jpg",
        "wallpapers/a.apk",
    ] {
        let mut doc = wallpapers();
        doc["categories"][0]["items"][0]["path"] = json!(path);
        assert!(wallpaper::remote_catalog(&doc).is_none());
    }
}

fn mirrored_update(tv: bool) -> Value {
    if tv {
        json!({"packageName":"com.gentv.tv","versionCode":145,"versionName":"4.0.2","minSdk":24,
            "signingCertificateSha256":"a".repeat(64),"sha256":crate::util::sha256_hex(b"remote"),
            "sizeBytes":6,"url":"https://origin.invalid/tv/releases/tv.apk","_gentv_mirror_file":"local.apk"})
    } else {
        json!({"packageName":"com.gentv.mobile.debug","version_code":145,"version":"4.0.2","min_sdk":26,
            "sha256":crate::util::sha256_hex(b"remote"),"size_bytes":6,"apk_url":"releases/phone.apk"})
    }
}

fn remote_files() -> Router {
    upstream()
        .route("/wallpapers/beach.jpg", get(|| async { "remote" }))
        .route("/extensions/weather.jpg", get(|| async { "remote" }))
        .route("/app-icons/icon.png", get(|| async { "remote" }))
        .route("/releases/weather.apk", get(|| async { "remote" }))
        .route("/releases/tv.apk", get(|| async { "remote" }))
        .route("/releases/phone.apk", get(|| async { "remote" }))
        .route(
            "/releases/update.json",
            get(|| async { Json(mirrored_update(true)) }),
        )
        .route(
            "/releases/update-mobile.json",
            get(|| async { Json(mirrored_update(false)) }),
        )
}

#[tokio::test]
async fn external_files_and_updates_win_even_with_same_named_local_files() {
    let dir = tempfile::tempdir().unwrap();
    let remote = serve(remote_files()).await;
    let (st, base) = server(&remote, &dir).await;
    let root = base.strip_suffix("/tv").unwrap();
    let cfg = st.cfg_snapshot();
    for name in [
        "wallpapers/beach.jpg",
        "extensions/weather.jpg",
        "app-icons/icon.png",
        "releases/weather.apk",
        "releases/gentv-tv.apk",
        "releases/gentv-phone.apk",
        "releases/tv.apk",
        "releases/phone.apk",
        "state/gentv-tv-baked.apk",
        "state/gentv-phone-baked.apk",
    ] {
        std::fs::write(dir.path().join(name), b"local").unwrap();
    }
    for name in ["update.json", "update-mobile.json", "update-legacy.json"] {
        std::fs::write(cfg.state.join(name), br#"{"versionCode":1234}"#).unwrap();
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    for path in [
        "tv/wallpapers/beach.jpg",
        "tv/extensions/weather.jpg",
        "tv/app-icons/icon.png",
        "tv/releases/weather.apk",
        "download/gentv-tv.apk",
        "download/gentv-phone.apk",
        "api/admin/apk/download?kind=phone",
        "tv/releases/tv.apk",
        "tv/releases/phone.apk",
    ] {
        let reply = client.get(format!("{root}/{path}")).send().await.unwrap();
        assert_eq!(reply.status(), 302, "{path}");
        let target = reply.headers()["location"].to_str().unwrap();
        assert!(target.starts_with(&remote));
        assert_eq!(
            reqwest::get(target).await.unwrap().text().await.unwrap(),
            "remote"
        );
    }
    for (platform, key, file) in [("tv", "url", "tv.apk"), ("mobile", "apk_url", "phone.apk")] {
        let doc = json_get(&base, &format!("update?platform={platform}")).await;
        assert_eq!(doc[key], format!("{base}/releases/{file}"));
        assert!(doc.get("_gentv_mirror_file").is_none());
        assert_eq!(doc["sha256"], crate::util::sha256_hex(b"remote"));
    }
    assert_eq!(
        json_get(root, "api/public/info").await["apk"]["download_mode"],
        "302"
    );
    let missing =
        serve(Router::new().fallback(|| async { (StatusCode::OK, Json(json!({"code":404}))) }))
            .await;
    st.runtime.write().unwrap().settings.external_resource_url = missing;
    for path in [
        "tv/wallpapers/beach.jpg",
        "tv/extensions/weather.jpg",
        "tv/app-icons/icon.png",
        "tv/releases/weather.apk",
        "tv/releases/gentv-baked-tv-invalid.apk",
        "download/gentv-tv.apk",
        "download/gentv-phone.apk",
        "api/admin/apk/download?kind=tv",
        "tv/update?platform=tv",
        "tv/update?platform=mobile",
        "tv/releases/phone.apk",
    ] {
        let reply = client.get(format!("{root}/{path}")).send().await.unwrap();
        assert_eq!(reply.status(), 503, "{path}");
        assert_eq!(reply.headers()["cache-control"], "no-store");
        assert!(reply.headers().get("location").is_none());
    }
    st.runtime
        .write()
        .unwrap()
        .settings
        .external_resource_url
        .clear();
    assert_eq!(
        reqwest::get(format!("{base}/releases/weather.apk"))
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "local"
    );
}

#[tokio::test]
async fn missing_resource_tries_verified_backup_only_after_external_sources() {
    let dir = tempfile::tempdir().unwrap();
    let primary =
        serve(Router::new().route("/wallpapers/beach.jpg", get(|| async { "primary" }))).await;
    let (st, base) = server(&primary, &dir).await;
    let root = base.strip_suffix("/tv").unwrap();
    std::fs::write(dir.path().join("releases/weather.apk"), b"local").unwrap();
    let invalid = serve(Router::new().nest(
        "/tv",
        remote_files().route("/health", get(|| async { Json(json!({"status":"ok"})) })),
    ))
    .await;
    st.runtime.write().unwrap().settings.public_base_url_2 = invalid;
    assert_eq!(
        reqwest::get(format!("{base}/releases/weather.apk"))
            .await
            .unwrap()
            .status(),
        503
    );
    assert_eq!(
        reqwest::get(format!("{base}/app-icons"))
            .await
            .unwrap()
            .status(),
        503
    );
    let backup = serve(Router::new().nest(
        "/tv",
        remote_files().route(
            "/health",
            get(|| async { Json(crate::http::health_value("http://127.0.0.1/tv/")) }),
        ),
    ))
    .await;
    st.runtime.write().unwrap().settings.public_base_url_2 = backup;
    assert_eq!(
        reqwest::get(format!("{base}/wallpapers/beach.jpg"))
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "primary"
    );
    for path in [
        "tv/releases/weather.apk",
        "tv/extensions/weather.jpg",
        "download/gentv-phone.apk",
        "download/gentv-tv.apk",
    ] {
        assert_eq!(
            reqwest::get(format!("{root}/{path}"))
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "remote",
            "{path}"
        );
    }
    assert_eq!(
        json_get(&base, "catalog-summary").await["wallpaper_ids"],
        json!(["beach"])
    );
    assert_eq!(
        json_get(&base, "update?platform=tv").await["versionCode"],
        145
    );
    assert_eq!(
        json_get(&base, "update?platform=mobile").await["version_code"],
        145
    );
    assert_eq!(
        reqwest::get(format!("{base}/releases/absent.apk"))
            .await
            .unwrap()
            .status(),
        503
    );
    st.runtime
        .write()
        .unwrap()
        .settings
        .public_base_url_2
        .clear();
    assert_eq!(
        reqwest::get(format!("{base}/catalog-summary"))
            .await
            .unwrap()
            .status(),
        503
    );
    assert_eq!(
        reqwest::get(format!("{base}/releases/weather.apk"))
            .await
            .unwrap()
            .status(),
        503
    );
}

#[tokio::test]
async fn tv_streams_external_http_ranges_without_reading_local_bytes() {
    use axum::http::{header, HeaderMap};
    let remote = serve(Router::new().route(
        "/wallpapers/beach.jpg",
        get(|headers: HeaderMap| async move {
            assert!(!headers.contains_key(header::AUTHORIZATION));
            let (slice, range) = match headers[header::RANGE].to_str().unwrap() {
                "bytes=0-0" => ("r", "bytes 0-0/6"),
                "bytes=2-4" => ("mot", "bytes 2-4/6"),
                other => panic!("bad range: {other}"),
            };
            (
                StatusCode::PARTIAL_CONTENT,
                [(header::CONTENT_RANGE, range)],
                slice,
            )
        }),
    ))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let (_, base) = server(&remote, &dir).await;
    std::fs::write(dir.path().join("wallpapers/beach.jpg"), b"local").unwrap();
    let res = reqwest::Client::new()
        .get(format!("{base}/wallpapers/beach.jpg"))
        .header(header::USER_AGENT, "GenTV/3.7.39")
        .header(header::RANGE, "bytes=2-4")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 206);
    assert_eq!(res.headers()["content-range"], "bytes 2-4/6");
    assert_eq!(res.text().await.unwrap(), "mot");
}

#[tokio::test]
async fn saving_external_settings_switches_downloads_and_catalogs_without_restart() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let settings = Settings {
        data_dir: dir.display().to_string(),
        ..Default::default()
    };
    let cfg = Config::from_settings(&settings);
    cfg.ensure_resource_dirs().unwrap();
    std::fs::write(cfg.media.join("beach.jpg"), b"local").unwrap();
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    let reload = crate::state::Reload {
        directory: dir.join("var"),
        listeners: tx,
        dsm: true,
    };
    let st = AppState::new_with_reload(cfg, settings, false, Some(reload));
    let base = serve(Router::new().fallback(crate::http::dispatch).with_state(st)).await;
    let remote = serve(remote_files()).await;
    let empty = serve(Router::new()).await;
    let backup = serve(Router::new().nest(
        "/tv",
        remote_files().route(
            "/health",
            get(|| async { Json(crate::http::health_value("http://127.0.0.1/tv/")) }),
        ),
    ))
    .await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let save = |url: &str, backup: &str| {
        client
            .post(format!("{base}/api/admin/config"))
            .json(&json!({"external_resource_url":url,"public_base_url_2":backup}))
            .send()
    };
    let item = format!("{base}/tv/wallpapers/beach.jpg");
    for (url, spare, expected) in [
        (&remote[..], "", "remote"),
        (&empty[..], "", ""),
        (&empty[..], &backup[..], "remote"),
        ("", "", "local"),
    ] {
        let result: Value = save(url, spare).await.unwrap().json().await.unwrap();
        assert_eq!(result["status"]["external_resource_url"], url);
        assert_eq!(result["status"]["pid"], std::process::id());
        assert_eq!(result["status"]["restart_required"], false);
        assert_eq!(
            Settings::load_file(&dir.join("var/settings.json"))
                .unwrap()
                .external_resource_url,
            url
        );
        let reply = client.get(&item).send().await.unwrap();
        let summary = client
            .get(format!("{base}/tv/catalog-summary"))
            .send()
            .await
            .unwrap();
        if expected.is_empty() {
            assert_eq!(reply.status(), 503);
            assert_eq!(summary.status(), 503);
        } else {
            assert_eq!(reply.text().await.unwrap(), expected);
            let catalog: Value = summary.json().await.unwrap();
            let id = if url.is_empty() {
                "image-beach.jpg"
            } else {
                "beach"
            };
            assert_eq!(catalog["wallpaper_ids"], json!([id]));
        }
    }
}

#[tokio::test]
async fn explicit_apk_directory_works_in_both_modes_and_diagnostics_never_use_fallback() {
    let temp = tempfile::tempdir().unwrap();
    let files = serve(
        Router::new()
            .route("/apk/gentv-tv.apk", get(|| async { "dedicated" }))
            .route("/apk/tv.apk", get(|| async { "dedicated-versioned" })),
    )
    .await;
    let (st, api) = server("", &temp).await;
    let root = api.strip_suffix("/tv").unwrap();
    let directory = format!("{files}/apk");
    st.runtime.write().unwrap().settings.apk_download_base_url = directory.clone();
    std::fs::write(temp.path().join("releases/gentv-phone.apk"), b"local").unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let get = |path: &str| client.get(format!("{root}/{path}")).send();
    for path in ["download/gentv-tv.apk", "api/admin/apk/download?kind=tv"] {
        let res = get(path).await.unwrap();
        assert_eq!(res.status(), 302);
        assert_eq!(
            res.headers()["location"],
            format!("{directory}/gentv-tv.apk")
        );
    }
    assert_eq!(get("download/gentv-phone.apk").await.unwrap().status(), 503);
    let external = serve(remote_files()).await;
    st.runtime.write().unwrap().settings.external_resource_url = external.clone();
    let report = json_get(root, "api/admin/apk/test").await;
    assert_eq!(report, json!({"ok":false,"tv":true,"phone":false}));
    for (path, expected) in [
        ("download/gentv-tv.apk", format!("{directory}/gentv-tv.apk")),
        ("tv/releases/tv.apk", format!("{directory}/tv.apk")),
        (
            "download/gentv-phone.apk",
            format!("{external}/releases/phone.apk"),
        ),
    ] {
        let res = get(path).await.unwrap();
        assert_eq!(res.status(), 302);
        assert_eq!(res.headers()["location"], expected);
    }
}
