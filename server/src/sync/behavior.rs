use super::*;
use crate::state::AppState;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use tokio::io::AsyncWriteExt;

const TV: &[u8] = b"TV update bytes";
const PHONE: &[u8] = b"phone update bytes";

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    format!("http://{addr}/tv/")
}

async fn instance(dir: &Path, extra: Router) -> (Arc<AppState>, String) {
    let app = Router::new()
        .route("/tv/wallpaper", get(|| async { Json(json!({"categories":[],"wallpapers":[]})) }))
        .route("/tv/app-icons", get(|| async { Json(json!({"icons":[]})) }))
        .route("/tv/update", get(|uri: axum::http::Uri| async move {
            Json(match uri.query().unwrap() {
                "platform=tv" => json!({
                    "url":"releases/tv.apk", "versionCode":90, "versionName":"4.0.0",
                    "minSdk":17, "packageName":"com.gentv.tv", "sizeBytes":TV.len(),
                    "sha256":crate::util::sha256_hex(TV), "signingCertificateSha256":"a".repeat(64)
                }),
                "platform=mobile" => json!({
                    "apk_url":"releases/phone.apk", "version_code":34, "version":"4.0.1",
                    "min_sdk":26, "packageName":"com.gentv.mobile", "size_bytes":PHONE.len(),
                    "sha256":crate::util::sha256_hex(PHONE)
                }),
                _ => panic!("unexpected query"),
            })
        }))
        .route("/tv/releases/phone.apk", get(|| async { PHONE }))
        .merge(extra);
    let settings = Settings {
        data_dir: dir.to_str().unwrap().to_owned(),
        official_api: serve(app).await,
        ..Default::default()
    };
    let cfg = Config::from_settings(&settings);
    let st = AppState::new(cfg, settings, false);
    let local = serve(
        Router::new()
            .fallback(crate::http::dispatch)
            .with_state(st.clone()),
    )
    .await;
    st.runtime.write().unwrap().settings.public_base_url = local.clone();
    (st, local)
}

fn start(st: &AppState) {
    st.sync
        .start(st.cfg_snapshot(), st.snapshot().settings)
        .unwrap();
}

async fn wait_for(st: &AppState, condition: impl Fn(&SyncStatus) -> bool) -> SyncStatus {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let status = st.sync.status();
            if condition(&status) {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("last progress: {:?}", st.sync.status()))
}

async fn assert_releases(base: &str) {
    for (platform, key, body) in [("tv", "url", TV), ("mobile", "apk_url", PHONE)] {
        let res = reqwest::get(format!("{base}update?platform={platform}"))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{platform}");
        let value: Value = res.json().await.unwrap();
        let url = value[key].as_str().unwrap();
        assert!(url.starts_with(&format!("{base}releases/")));
        let apk = reqwest::get(url).await.unwrap();
        assert_eq!(apk.status(), StatusCode::OK);
        assert_eq!(apk.bytes().await.unwrap().as_ref(), body);
    }
}

#[tokio::test]
async fn first_sync_publishes_both_updates_even_if_extensions_fail() {
    let dir = tempfile::tempdir().unwrap();
    let app = Router::new()
        .route("/tv/releases/tv.apk", get(|| async { TV }))
        .route("/tv/extensions", get(|| async { StatusCode::BAD_GATEWAY }));
    let (st, base) = instance(dir.path(), app).await;
    assert_eq!(
        reqwest::get(format!("{base}update?platform=tv"))
            .await
            .unwrap()
            .status(),
        503
    );
    start(&st);
    let status = wait_for(&st, |s| !s.running).await;
    assert_releases(&base).await;
    assert!(status
        .logs
        .iter()
        .any(|s| s.contains("扩展") && s.contains("502")));
}

#[tokio::test]
async fn progress_and_cancel_during_stalled_extension_download() {
    let dir = tempfile::tempdir().unwrap();
    let app = Router::new()
        .route("/tv/releases/tv.apk", get(|| async { TV }))
        .route(
            "/tv/extensions",
            get(|| async { Json(json!({"extensions":[{"apk":{"url":"large.apk"}}]})) }),
        )
        .route(
            "/tv/large.apk",
            get(|| async {
                let (mut tx, rx) = tokio::io::duplex(8192);
                tokio::spawn(async move {
                    tx.write_all(&[1; 1024]).await.unwrap();
                    tokio::time::sleep(Duration::from_millis(1200)).await;
                    let _ = tx.write_all(&[2; 128 * 1024]).await;
                    tokio::time::sleep(Duration::from_secs(30)).await;
                });
                axum::body::Body::from_stream(tokio_util::io::ReaderStream::new(rx))
            }),
        );
    let (st, base) = instance(dir.path(), app).await;
    start(&st);
    let active = wait_for(&st, |s| {
        s.message.contains("large.apk") && s.message.contains("MiB")
    })
    .await;
    assert!(active.running);
    assert_releases(&base).await;
    st.sync.cancel();
    let status = wait_for(&st, |s| !s.running).await;
    assert!(status.message.contains("取消"));
    assert!(!st.cfg_snapshot().extensions.join("catalog.json").exists());
    assert_eq!(std::fs::read_dir(st.cfg_snapshot().releases_dir()).unwrap()
        .filter(|e| e.as_ref().unwrap().path().extension().is_some_and(|ext| ext == "apk")).count(), 2);
}

#[tokio::test]
async fn failed_update_retries_and_keeps_last_good_files() {
    let dir = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let app = Router::new()
        .route(
            "/tv/releases/tv.apk",
            get(move || {
                count.fetch_add(1, Ordering::Relaxed);
                async { vec![0; TV.len()] }
            }),
        )
        .route(
            "/tv/extensions",
            get(|| async { Json(json!({"extensions":[]})) }),
        );
    let (st, base) = instance(dir.path(), app).await;
    let path = st.cfg_snapshot().state.join("update.json");
    let old = br#"{"versionCode":55,"url":"releases/tv.apk"}"#;
    atomic_write(&path, old, 0o644).unwrap();
    let apk = st.cfg_snapshot().releases_dir().join("tv.apk");
    atomic_write(&apk, b"last good", 0o644).unwrap();
    start(&st);
    let status = wait_for(&st, |s| !s.running).await;
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    assert_eq!(std::fs::read(path).unwrap(), old);
    assert_eq!(std::fs::read(apk).unwrap(), b"last good");
    assert!(status.errors > 0 && status.logs.iter().any(|s| s.contains("SHA-256")));
    assert_eq!(
        reqwest::get(format!("{base}update?platform=mobile"))
            .await
            .unwrap()
            .status(),
        200
    );
}

#[tokio::test]
async fn manifest_write_failure_is_reported_without_blocking_phone() {
    let dir = tempfile::tempdir().unwrap();
    let app = Router::new()
        .route("/tv/releases/tv.apk", get(|| async { TV }))
        .route(
            "/tv/extensions",
            get(|| async { Json(json!({"extensions":[]})) }),
        );
    let (st, _) = instance(dir.path(), app).await;
    std::fs::create_dir_all(st.cfg_snapshot().state.join("update.json")).unwrap();
    start(&st);
    let status = wait_for(&st, |s| !s.running).await;
    assert!(status.errors > 0 && status.logs.iter().any(|s| s.contains("update.json")));
    assert!(st.cfg_snapshot().state.join("update-mobile.json").is_file());
}

#[tokio::test]
async fn a_stalled_tv_update_does_not_block_the_phone_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let app = Router::new().route(
        "/tv/releases/tv.apk",
        get(|| async { std::future::pending::<StatusCode>().await }),
    );
    let (st, base) = instance(dir.path(), app).await;
    start(&st);
    let active = wait_for(&st, |s| {
        s.logs.iter().any(|v| v.contains("mobile 更新清单已就绪"))
    })
    .await;
    assert!(active.running);
    assert_eq!(
        reqwest::get(format!("{base}update?platform=mobile"))
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        reqwest::get(format!("{base}update?platform=tv"))
            .await
            .unwrap()
            .status(),
        503
    );
    st.sync.cancel();
    wait_for(&st, |s| !s.running).await;
}

#[tokio::test]
async fn extension_urls_become_local_files_and_existing_apks_are_reused() {
    let dir = tempfile::tempdir().unwrap();
    let app = Router::new()
        .route("/tv/releases/tv.apk", get(|| async { TV }))
        .route("/tv/extensions", get(|| async {
            Json(json!({"extensions":[{"apk":{"url":"sample.apk","signingCertificateSha256":"b".repeat(64)}}]}))
        }))
        .route("/tv/sample.apk", get(|| async { b"extension".as_slice() }));
    let (st, base) = instance(dir.path(), app).await;
    start(&st);
    assert_eq!(wait_for(&st, |s| !s.running).await.errors, 0);
    let body = std::fs::read(st.cfg_snapshot().extensions.join("catalog.json")).unwrap();
    let catalog: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(catalog["extensions"][0]["apk"]["file"], "sample.apk");
    assert_eq!(
        catalog["extensions"][0]["signingCertificateSha256"],
        "b".repeat(64)
    );
    assert_eq!(
        std::fs::read(st.cfg_snapshot().releases_dir().join("sample.apk")).unwrap(),
        b"extension"
    );
    start(&st);
    let second = wait_for(&st, |s| !s.running).await;
    assert_eq!((second.bytes, second.errors), (0, 0));
    assert_releases(&base).await;
}

#[tokio::test]
async fn saved_addresses_apply_to_existing_mirrors_and_health_without_resync() {
    let dir = tempfile::tempdir().unwrap();
    let app = Router::new()
        .route("/tv/releases/tv.apk", get(|| async { TV }))
        .route(
            "/tv/extensions",
            get(|| async { Json(json!({"extensions":[]})) }),
        );
    let (st, base) = instance(dir.path(), app).await;
    start(&st);
    assert_eq!(wait_for(&st, |s| !s.running).await.errors, 0);
    assert_releases(&base).await;
    {
        let mut snapshot = st.runtime.write().unwrap();
        let s = &mut snapshot.settings;
        s.public_base_url = "https://public.example.org/tv/".into();
        s.apk_bake_url = "https://app.example.org/tv/".into();
    }
    for (platform, key) in [("tv", "url"), ("mobile", "apk_url")] {
        let result: Value = reqwest::get(format!("{base}update?platform={platform}"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(result[key]
            .as_str()
            .unwrap()
            .starts_with("https://app.example.org/tv/releases/"));
        assert!(result.get("_gentv_mirror_file").is_none());
    }
    let health: Value = reqwest::get(format!("{base}health"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["api_base"], "https://public.example.org/tv/");
}
