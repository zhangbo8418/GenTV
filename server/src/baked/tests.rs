use super::*;
use crate::{apk::BakeJob, config::Config, settings::Settings, state::AppState};
use axum::http::{header, StatusCode};
use reqwest::redirect::Policy;
use std::net::SocketAddr;
use std::path::PathBuf;

#[tokio::test]
#[ignore = "requires both Synology templates and apksigner.jar (run by SPK CI)"]
async fn signed_updates_match_downloads_and_embedded_home() {
    let inputs =
        PathBuf::from(std::env::var_os("GENTV_TEST_INPUTS").expect("set GENTV_TEST_INPUTS"));
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut settings = Settings {
        data_dir: root.to_str().unwrap().into(),
        // Deliberately different from the primary actually written to the clients.
        public_base_url: "https://public.example.org/tv/".into(),
        apk_download_base_url: "https://download.example.org".into(),
        ..Default::default()
    };
    let mut cfg = Config::from_settings(&settings);
    cfg.target = inputs;
    let paths = Paths::from_cfg(&cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/tv/", listener.local_addr().unwrap());
    let urls = format!("{base}\nhttps://backup.example.org/tv/");
    settings.apk_bake_url = base.clone();
    settings.public_base_url_2 = "https://backup.example.org/tv/".into();
    let cert = apk::generate_signing(&paths, &settings).unwrap()["fingerprint"].clone();
    let job = BakeJob::default();
    for kind in ApkKind::ALL {
        apk::bake_sync(&paths, &settings, &urls, kind, &job).unwrap();
    }
    let cache = Cache::default();
    let mut changed = settings.clone();
    changed.public_base_url_2 = "https://different.example.org/tv/".into();
    for kind in ApkKind::ALL {
        assert!(cache.info(&paths, kind, &settings).0);
        assert!(!cache.info(&paths, kind, &changed).0);
        let platform = if kind == ApkKind::Tv { "tv" } else { "mobile" };
        assert!(crate::update::load(&cfg, platform, "", &cache, &changed).is_none());
    }
    let tv = fs::read(paths.output(ApkKind::Tv)).unwrap();
    for kind in ApkKind::ALL {
        let mut zip = zip::ZipArchive::new(File::open(paths.output(kind)).unwrap()).unwrap();
        for i in 0..zip.len() {
            let entry = zip.by_index(i).unwrap();
            if entry.name().ends_with(".so") || entry.name() == "resources.arsc" {
                let alignment = if entry.name().ends_with(".so") {
                    16384
                } else {
                    4
                };
                assert_eq!(entry.compression(), zip::CompressionMethod::Stored);
                assert_eq!(
                    entry.data_start() % alignment,
                    0,
                    "alignment of {}",
                    entry.name()
                );
            }
        }
    }
    let mut phone =
        zip::ZipArchive::new(File::open(paths.output(ApkKind::Phone)).unwrap()).unwrap();
    let home = entry(&mut phone, HOME, 128 * 1024 * 1024).unwrap();
    assert_eq!(home.len(), tv.len());
    assert!(home == tv, "embedded TV APK differs");
    let index: Value =
        serde_json::from_slice(&entry(&mut phone, HOME_MANIFEST, 4096).unwrap()).unwrap();
    assert_eq!(index["sha256"]["gentv-home.apk"], util::sha256_hex(&home));
    for file in ["update.json", "update-mobile.json"] {
        fs::write(
            cfg.state.join(file),
            br#"{"versionCode":9999,"version_code":9999,"forceUpdate":true}"#,
        )
        .unwrap();
    }
    fs::write(
        cfg.state.join("update-legacy.json"),
        br#"{"versionName":"3.6.0"}"#,
    )
    .unwrap();
    let app = axum::Router::new()
        .fallback(crate::http::dispatch)
        .with_state(AppState::new(cfg, settings, false));
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .build()
        .unwrap();
    let old: Value = client
        .get(format!("{base}update?platform=tv"))
        .header(header::USER_AGENT, "GenTV/3.6.0")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(old["versionName"], "3.6.0");
    let ordinary = client
        .get(format!("{base}releases/other.apk"))
        .send()
        .await
        .unwrap();
    assert_eq!(ordinary.status(), StatusCode::FOUND);
    assert_eq!(
        ordinary.headers()[header::LOCATION],
        "https://download.example.org/other.apk"
    );
    for kind in ApkKind::ALL {
        let tv = kind == ApkKind::Tv;
        let platform = if tv { "tv" } else { "mobile" };
        let check = format!("{base}update?platform={platform}");
        let response = client.get(&check).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value: Value = response.json().await.unwrap();
        assert_eq!(value["signingCertificateSha256"], cert);
        assert_eq!(
            value["packageName"],
            if tv {
                "com.gentv.tv"
            } else {
                "com.gentv.mobile.debug"
            }
        );
        assert!(!value[if tv { "versionName" } else { "version" }]
            .as_str()
            .unwrap()
            .contains("debug"));
        assert!((1..9999).contains(
            &value[if tv { "versionCode" } else { "version_code" }]
                .as_u64()
                .unwrap()
        ));
        assert!(!value["forceUpdate"].as_bool().unwrap_or(false));
        let url = value[if tv { "url" } else { "apk_url" }].as_str().unwrap();
        assert!(url.starts_with(&format!("{base}releases/{PREFIX}")));
        let response = client.get(url).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.bytes().await.unwrap();
        assert_eq!(
            value[if tv { "sizeBytes" } else { "size_bytes" }],
            bytes.len()
        );
        assert_eq!(value["sha256"], util::sha256_hex(&bytes));
        assert!(bytes.as_ref() == fs::read(paths.output(kind)).unwrap());
        let range = client
            .get(url)
            .header(header::RANGE, "bytes=0-3")
            .send()
            .await
            .unwrap();
        assert_eq!(range.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(range.bytes().await.unwrap().as_ref(), &bytes[..4]);
        // A same-size replacement must invalidate the cache, even with valid upstream metadata.
        util::atomic_write(&paths.output(kind), &vec![0; bytes.len()], 0o600).unwrap();
        assert_eq!(client.get(&check).send().await.unwrap().status(), 503);
        assert_eq!(client.get(url).send().await.unwrap().status(), 404);
    }
}
