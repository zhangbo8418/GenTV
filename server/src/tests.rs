#[cfg(test)]
mod unit {
    use crate::config::Config;
    use crate::util::{atomic_write, decode_path, path_safe_name, sha256_hex, url_quote};
    use serde_json::{json, Value};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("gentv-rs-test-{label}-{}-{}", std::process::id(), id));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cfg(root: &std::path::Path) -> Config {
        Config {
            media: root.join("media"),
            shared_root: None,
            base: "http://127.0.0.1:18765/tv".into(),
            state: root.join("state"),
            extensions: root.join("extensions"),
            target: root.to_path_buf(),
            host: "127.0.0.1".into(),
            port: 18765,
            amap_key: String::new(),
            analytics_key_files: Default::default(),
            report_users_json: "{}".into(),
            report_password_sha256: String::new(),
            report_user: "admin".into(),
            app_icon_source_url: String::new(),
            app_icon_image_hosts: vec![],
            github_token: String::new(),
            require_all_db: false,
            backup_dir: root.join("backups"),
            keep_snapshots: 3,
            analytics_flush_interval: 15.0,
            analytics_flush_bytes: 256 * 1024,
            analytics_max_spool_bytes: 16 * 1024 * 1024,
            analytics_max_events_per_device: 60,
        }
    }

    #[test]
    fn sha256_and_atomic_write() {
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let root = temp_dir("atomic");
        let file = root.join("a/b/file.json");
        atomic_write(&file, b"{\"ok\":true}", 0o600).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"{\"ok\":true}");
        assert_eq!(fs::metadata(&file).unwrap().len(), 11);
    }

    #[test]
    fn path_decoding_and_safety() {
        assert_eq!(decode_path("a%20b.jpg"), "a b.jpg");
        assert_eq!(url_quote("a b.jpg"), "a%20b.jpg");
        assert!(path_safe_name("catWallpaperLoop1080p.mp4"));
        assert!(!path_safe_name("../etc/passwd"));
        assert!(!path_safe_name("a/b"));
        assert!(!path_safe_name("a\\b"));
        assert!(!path_safe_name("\0"));
    }

    #[test]
    fn wallpaper_catalog_lists_only_complete_videos() {
        let root = temp_dir("wallpaper");
        let cfg = cfg(&root);
        fs::create_dir_all(&cfg.media).unwrap();
        // Video without preview is hidden
        fs::write(cfg.media.join("catWallpaperLoop1080p.mp4"), b"1234").unwrap();
        assert_eq!(crate::wallpaper::catalog(&cfg)["categories"][0]["items"].as_array().unwrap().len(), 0);
        // Adding the preview reveals the card
        fs::write(cfg.media.join("catWallpaperLoop1080p-preview.jpg"), b"5678").unwrap();
        fs::write(cfg.media.join("gentv-default.jpg"), b"9012").unwrap();
        let catalog = crate::wallpaper::catalog(&cfg);
        let cats = catalog["categories"].as_array().unwrap();
        assert_eq!(cats[0]["items"][0]["id"], "cat-loop");
        assert_eq!(cats[3]["items"][0]["id"], "default");
        assert_eq!(crate::wallpaper::catalog_summary(&cfg, vec!["gen-x".into()])["wallpaper_count"], 2);
        assert!(crate::wallpaper::serve_file(&cfg, "gentv-default.jpg").is_some());
        assert!(crate::wallpaper::serve_file(&cfg, "../INFO").is_none());
    }

    #[test]
    fn update_hold_and_sdk_floor() {
        let root = temp_dir("update");
        let cfg = cfg(&root);
        fs::create_dir_all(&cfg.state).unwrap();
        let release = json!({"versionName": "3.7.39", "minSdk": 17, "url": "https://x/a.apk"});
        fs::write(cfg.state.join("update.json"), serde_json::to_vec(&release).unwrap()).unwrap();
        let body = crate::update::load(&cfg, "tv", "GenTV/3.7.20", &Default::default()).unwrap();
        let parsed: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["minSdk"], 24);
        let body = crate::update::load(&cfg, "tv", "GenTV/3.7.39", &Default::default()).unwrap();
        let parsed: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["minSdk"], 17);
        fs::write(cfg.state.join("update-legacy.json"), br#"{"versionName":"3.6.0"}"#).unwrap();
        let body = crate::update::load(&cfg, "tv", "GenTV/3.6.0", &Default::default()).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["versionName"], "3.6.0");
        let mut hold = serde_json::Map::new();
        hold.insert("3.7.20".into(), json!({"versionName": "3.7.20"}));
        fs::write(cfg.state.join("update-hold.json"), serde_json::to_vec(&Value::Object(hold)).unwrap()).unwrap();
        let parsed: Value = serde_json::from_slice(&crate::update::load(&cfg, "tv", "GenTV/3.7.20", &Default::default()).unwrap()).unwrap();
        assert_eq!(parsed["versionName"], "3.7.20");
    }

    #[test]
    fn stats_validation_and_session_write() {
        let root = temp_dir("stats");
        let cfg = cfg(&root);
        assert_eq!(crate::stats::valid_event(&json!({"event": "session", "versionCode": 61, "foregroundSeconds": 12})), Some((61, 12)));
        assert_eq!(crate::stats::valid_event(&json!({"event": "other", "versionCode": 61, "foregroundSeconds": 12})), None);
        assert_eq!(crate::stats::valid_event(&json!({"event": "session", "versionCode": 0, "foregroundSeconds": 12})), None);
        crate::stats::record_session(&cfg.state, 61, 12).unwrap();
        crate::stats::record_session(&cfg.state, 61, 8).unwrap();
        let conn = crate::util::sqlite_conn(&cfg.state.join("stats.sqlite3")).unwrap();
        let sessions: i64 = conn.query_row("SELECT sessions FROM daily WHERE version=61", [], |r| r.get(0)).unwrap();
        let seconds: i64 = conn.query_row("SELECT seconds FROM daily WHERE version=61", [], |r| r.get(0)).unwrap();
        assert_eq!((sessions, seconds), (2, 20));
    }

    #[test]
    fn rate_limiter_tracks_distinct_sources() {
        let limiter = crate::rate_limit::RateLimiter::new();
        let mut headers = axum::http::HeaderMap::new();
        assert!(!limiter.limited("feedback", &headers, "198.51.100.1"));
        headers.insert("x-forwarded-for", "198.51.100.2".parse().unwrap());
        assert!(!limiter.limited("feedback", &headers, "198.51.100.1"));
        for _ in 0..20 {
            limiter.limited("feedback", &headers, "198.51.100.1");
        }
        assert!(limiter.limited("feedback", &headers, "198.51.100.1"));
    }

    #[test]
    fn report_basic_auth_rejects_without_credentials() {
        let root = temp_dir("report");
        let cfg = cfg(&root);
        assert!(!crate::ops::authed(None, &cfg));
        assert!(!crate::ops::authed(Some("Bearer xyz"), &cfg));
    }

    #[test]
    fn analytics_schema_creates_all_tables() {
        let root = temp_dir("analytics");
        let cfg = cfg(&root);
        fs::create_dir_all(&cfg.state).unwrap();
        let path = cfg.state.join("analytics.sqlite3");
        let conn = crate::util::sqlite_conn(&path).unwrap();
        conn.execute_batch(crate::analytics::SCHEMA).unwrap();
        let tables: Vec<String> = conn.prepare("SELECT name FROM sqlite_master WHERE type='table'")
            .unwrap().query_map([], |r| r.get(0)).unwrap().filter_map(Result::ok).collect();
        for name in ["device_secret", "device_aliases", "installs", "activity", "sessions", "events"] {
            assert!(tables.contains(&name.to_string()), "missing {name}");
        }
    }

    #[test]
    fn report_collects_daily_and_totals() {
        use chrono::Utc;
        let root = temp_dir("report-collect");
        let cfg = cfg(&root);
        fs::create_dir_all(&cfg.state).unwrap();
        let conn = crate::util::sqlite_conn(&cfg.state.join("analytics.sqlite3")).unwrap();
        conn.execute_batch(crate::analytics::SCHEMA).unwrap();
        let today = Utc::now().date_naive();
        let day = today.format("%Y-%m-%d").to_string();
        let now_ms = crate::util::now_ms();
        conn.execute("INSERT INTO device_secret VALUES(1, ?1)", [vec![1u8; 32]]).unwrap();
        conn.execute("INSERT INTO installs VALUES('gentv_tv','production','inst-1',?1,?1)", [&day]).unwrap();
        conn.execute("INSERT INTO activity VALUES(?1,'gentv_tv','production','inst-1','3.7.39',120,2,3,17)", [&day]).unwrap();
        conn.execute("INSERT INTO sessions VALUES(1,'gentv_tv','production','inst-1','sess-1',?1,?1,'3.7.39')", [now_ms]).unwrap();
        conn.execute("INSERT INTO events VALUES(1,1,?1,?2,?3,?4,'3.7.39','screen_view','home',0)",
            rusqlite::params![vec![1u8; 16], now_ms, now_ms, now_ms + 86400000]).unwrap();
        let report = crate::report::collect(&cfg.state, today, today, "gentv_tv", "production", true).unwrap();
        assert_eq!(report["totals"]["active"], 1);
        assert_eq!(report["totals"]["seconds"], 120);
        assert_eq!(report["totals"]["sessions"], 2);
        assert_eq!(report["daily"][0]["new"], 1);
        assert_eq!(report["versions"][0][0], "3.7.39");
    }

    #[test]
    fn settings_derives_api_base_and_external_redirect() {
        let mut s = crate::settings::Settings {
            protocol: "https".into(), port: 443, host: "gentv.example.com".into(),
            ..Default::default()
        };
        assert_eq!(s.public_base_url(), "https://gentv.example.com/tv/");
        assert_eq!(s.api_base(), "https://gentv.example.com/tv/");
        assert!(s.external_redirect("wallpapers", "loop.mp4").is_none());
        s.external_resource_url = "http://192.168.1.20:5246/d/GenTV".into();
        assert_eq!(s.external_redirect("wallpapers", "loop.mp4").unwrap(),
            "http://192.168.1.20:5246/d/GenTV/wallpapers/loop.mp4");
        assert!(s.external_redirect("wallpapers", "../escape.mp4").is_none());
        assert!(s.external_redirect("etc", "passwd").is_none());

        // APK download address: local by default, 302 when an external base is configured.
        assert!(s.apk_download_base().is_none());
        assert!(s.apk_download_redirect("gentv-tv.apk").is_none());
        s.apk_download_base_url = "http://192.168.1.20:5246/d/GenTV/apk/".into();
        assert_eq!(s.apk_download_base().unwrap(), "http://192.168.1.20:5246/d/GenTV/apk");
        // Public page APKs and client update packages share the same 302 source.
        assert_eq!(s.apk_download_redirect("gentv-tv.apk").unwrap(),
            "http://192.168.1.20:5246/d/GenTV/apk/gentv-tv.apk");
        assert_eq!(s.apk_download_redirect("gentv-tv-3.7.40.apk").unwrap(),
            "http://192.168.1.20:5246/d/GenTV/apk/gentv-tv-3.7.40.apk");
        assert!(s.apk_download_redirect("../escape.apk").is_none());
        assert!(crate::settings::validate(&s).is_ok());
        s.apk_download_base_url = "ftp://nope".into();
        assert!(s.apk_download_base().is_none());
        assert!(s.apk_download_redirect("gentv-tv.apk").is_none());
        assert!(crate::settings::validate(&s).is_err());
    }

    #[test]
    fn wizard_and_saved_settings_agree() {
        use crate::settings::Settings;
        let root = temp_dir("wizard");
        let mut settings = Settings::from_wizard(|key| match key {
            "wizard_port" => "020270".into(),
            "wizard_host" => "nas.example.org".into(),
            "wizard_data_dir" => "/volume2/TV \"test\"".into(),
            "wizard_official_api" => "https://mirror.example.org/tv/".into(),
            _ => String::new(),
        }).unwrap();
        assert_eq!(settings.official_roots(), vec!["https://mirror.example.org/tv/"]);
        settings.port = 20271;
        assert_eq!(settings.public_base_url(), "http://nas.example.org:20271/tv/");
        settings.save(&root).unwrap();
        let path = Settings::file(&root);
        assert_eq!(Settings::load_file(&path).unwrap().data_dir, settings.data_dir);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        fs::write(&path, b"{").unwrap();
        assert!(Settings::load_file(&path).is_err());
        assert!(Settings::from_wizard(|k| if k == "wizard_port" { "65536".into() } else { String::new() }).is_err());
    }

    #[test]
    fn settings_updates_validate_before_conversion() {
        use crate::admin::{admin_fields, changed_settings};
        let settings = crate::settings::Settings::default();
        for bad in [json!(0), json!(65537), json!("65537"), json!(-1), json!(2.5), Value::Null] {
            assert!(changed_settings(&settings, &json!({"port":bad}), false).is_err());
        }
        for bad in [json!({"external_resource_sticky_sec":"oops"}), json!({"host":"nas:99"}),
                    json!({"public_base_url":"https://"}), json!([])] {
            assert!(changed_settings(&settings, &bad, false).is_err());
        }
        let saved = changed_settings(&settings, &json!({"port":"65535","host":"::1"}), false).unwrap();
        assert_eq!(saved.public_base_url(), "http://[::1]:65535/tv/");
        let sync = changed_settings(&saved, &json!({"port":1,"official_api":"https://mirror.example.org","proxy_url":"http://proxy.example.org:3128"}), true).unwrap();
        assert_eq!(sync.port, saved.port);
        assert_eq!(sync.proxy_url, "http://proxy.example.org:3128");
        assert!(changed_settings(&sync, &json!({"proxy_url":"invalid"}), true).is_err());
        assert_eq!(sync.official_roots(), vec!["https://mirror.example.org/"]);
        let form = admin_fields(&sync);
        assert_eq!(form["port"], 65535);
        for key in ["admin_token", "report_password_sha256", "signing_key"] {
            assert!(form.get(key).is_none());
        }
    }

    #[test]
    fn runtime_configuration_switches_without_rebuilding_state() {
        let root = temp_dir("runtime-config");
        let initial = cfg(&root);
        let st = crate::state::AppState::new(initial.clone(), Default::default(), false);
        let next_root = root.join("new-shared");
        let mut next = initial.clone();
        next.shared_root = Some(next_root.clone());
        next.media = next_root.join("wallpapers");
        next.extensions = next_root.join("extensions");
        next.state = next_root.join("state");
        next.ensure_resource_dirs().unwrap();
        st.apply_cfg(next.clone());
        assert_eq!(st.cfg_snapshot().shared_root, Some(next_root));
        assert_eq!(st.cfg_snapshot().state, next.state);
        assert_eq!(st.cfg_snapshot().media, next.media);
    }

    #[tokio::test]
    async fn listener_loop_accepts_a_reload_command() {
        let old = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let replacement = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        replacement.set_nonblocking(true).unwrap();
        let replacement_port = replacement.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        let rx = std::sync::Arc::new(tokio::sync::Mutex::new(rx));
        let task = tokio::spawn(crate::serve_until_reload(old, axum::Router::new(), rx));
        tx.send(crate::state::ReloadCommand {
            listener: replacement,
            cfg: {
                let mut cfg = cfg(&temp_dir("reload-command"));
                cfg.port = replacement_port;
                cfg
            },
        }).await.unwrap();
        let command = tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await.unwrap().unwrap().unwrap();
        assert_eq!(command.listener.local_addr().unwrap().port(), replacement_port);
    }

    #[test]
    fn external_resource_redirect_returns_upstream_location() {
        use axum::http::{header, StatusCode};
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let size = stream.read(&mut request).unwrap();
            stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: /signed/pet-tea-bear.mp4\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            request[..size].to_vec()
        });
        let response = crate::http::external_redirect(format!(
            "http://{addr}/d/FilmRepos/GenTV/wallpapers/pet-tea-bear.mp4"
        ));
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers()[header::LOCATION],
            format!("http://{addr}/signed/pet-tea-bear.mp4")
        );
        let request = worker.join().unwrap();
        assert!(String::from_utf8_lossy(&request)
            .contains("GET /d/FilmRepos/GenTV/wallpapers/pet-tea-bear.mp4 HTTP/1.1"));
    }

    #[test]
    fn public_indexes_are_scoped_and_all_resource_directories_can_redirect() {
        let s = crate::settings::Settings {
            external_resource_url: "https://storage.example.org/data".into(),
            ..Default::default()
        };
        for dir in ["", "wallpapers", "extensions", "app-icons", "releases", "extension-mirror"] {
            let suffix = if dir.is_empty() { String::new() } else { format!("{dir}/") };
            assert_eq!(s.external_redirect_at(dir, "index.json", 0).unwrap(),
                format!("https://storage.example.org/data/{suffix}index.json"));
        }
        for (dir, name) in [("state", "index.json"), ("", "settings.json"), ("app-icons", ".."),
                            ("extension-mirror", "other.json"), ("releases", "../tampered.apk")] {
            assert!(s.external_redirect_at(dir, name, 0).is_none());
        }
    }

    #[test]
    fn shared_folder_icon_uses_files_directory_after_gateway_json_error() {
        use axum::http::{header, StatusCode};
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let name = format!("{}.png", "a".repeat(64));
        let worker = std::thread::spawn(move || {
            let mut paths = Vec::new();
            for response in [
                "200 OK\r\nContent-Type: application/json; charset=utf-8",
                "302 Found\r\nLocation: https://cdn.example.org/icon.png?v=a%2Bb",
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut bytes = [0; 1024];
                let n = stream.read(&mut bytes).unwrap();
                paths.push(String::from_utf8_lossy(&bytes[..n]).split_whitespace().nth(1).unwrap().to_string());
                write!(stream, "HTTP/1.1 {response}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            }
            paths
        });
        let response = crate::http::external_redirect(format!("http://{addr}/d/app-icons/{name}"));
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(response.headers()[header::LOCATION], "https://cdn.example.org/icon.png?v=a%2Bb");
        assert_eq!(worker.join().unwrap(), [format!("/d/app-icons/{name}"), format!("/d/app-icons/files/{name}")]);
    }

    #[test]
    fn failed_health_check_records_failure_and_returns_error() {
        let cfg = cfg(&temp_dir("health"));
        assert!(crate::ops::health(&cfg).is_err());
        let report: Value = serde_json::from_slice(&fs::read(cfg.state.join("health.json")).unwrap()).unwrap();
        assert_eq!(report["ok"], false);
    }

    #[test]
    fn concurrent_atomic_writes_leave_one_complete_file() {
        let dir = temp_dir("writers");
        let file = dir.join("result");
        std::thread::scope(|scope| {
            for byte in 1..=12 {
                let path = &file;
                scope.spawn(move || atomic_write(path, &[byte; 1024], 0o600).unwrap());
            }
        });
        let data = fs::read(&file).unwrap();
        assert_eq!(data.len(), 1024);
        assert!(data.iter().all(|b| *b == data[0]));
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    }

    #[test]
    fn settings_round_trip_and_validation() {
        let root = temp_dir("settings");
        let mut s = crate::settings::Settings::default();
        s.host = "192.168.1.10".into();
        s.port = 18888;
        fs::create_dir_all(root.join("state")).unwrap();
        s.save(&root.join("state")).unwrap();
        let loaded = crate::settings::Settings::load_file(&root.join("state/settings.json")).unwrap();
        assert_eq!(loaded.host, "192.168.1.10");
        assert_eq!(loaded.port, 18888);
        assert!(crate::settings::validate(&loaded).is_ok());
        let mut bad = loaded.clone();
        bad.protocol = "ftp".into();
        assert!(crate::settings::validate(&bad).is_err());
    }

    #[test]
    fn two_public_bases_and_backup_official_api_are_ordered_and_validated() {
        let mut s = crate::settings::Settings {
            protocol: "https".into(), port: 443, host: "a.example.com".into(),
            public_base_url: "https://a.example.com/tv/".into(),
            public_base_url_2: "https://b.example.com/tv/".into(),
            official_api: "https://api.gentv.app/tv".into(),
            official_api_2: "https://mirror.example.com/tv".into(),
            ..Default::default()
        };
        assert_eq!(s.api_bases(), vec!["https://a.example.com/tv/", "https://b.example.com/tv/"]);
        assert_eq!(s.api_base(), "https://a.example.com/tv/");
        assert_eq!(s.official_roots(), vec!["https://api.gentv.app/tv/", "https://mirror.example.com/tv/"]);
        // Duplicate backup collapses, and apk_bake_url takes precedence as the primary candidate.
        s.public_base_url_2 = "https://a.example.com/tv/".into();
        assert_eq!(s.api_bases(), vec!["https://a.example.com/tv/"]);
        s.apk_bake_url = "http://192.168.31.6:20270/tv/".into();
        s.public_base_url_2 = "https://b.example.com/tv".into();
        assert_eq!(s.api_bases(), vec!["http://192.168.31.6:20270/tv/", "https://b.example.com/tv/"]);
        assert_eq!(crate::apk::normalize_baked_urls(&s.api_bases().join("\n")).unwrap(),
            "http://192.168.31.6:20270/tv/\nhttps://b.example.com/tv/");
        s.public_base_url_2 = "not-a-url".into();
        assert!(crate::settings::validate(&s).is_err());
        assert_eq!(crate::settings::Settings::default().port, 20270);
        assert_eq!(crate::admin::public_page_url(&s), "https://a.example.com/");
        s.public_base_url = "http://192.168.31.6:20270/tv/".into();
        assert_eq!(crate::admin::public_page_url(&s), "http://192.168.31.6:20270/");
    }

    #[test]
    fn apk_rewrite_replaces_pinned_url_and_drops_stale_signature() {
        use std::io::{Read, Write};
        let root = temp_dir("apk-rewrite");
        let src = root.join("template.apk");
        let dst = root.join("unsigned.apk");
        let mut zip = zip::ZipWriter::new(fs::File::create(&src).unwrap());
        let opts: zip::write::FileOptions<'_, ()> = zip::write::FileOptions::default();
        zip.start_file(crate::apk::ASSET, opts).unwrap();
        zip.write_all(b"__GENTV_FIXED_API_URL__\n").unwrap();
        let sf_opts: zip::write::FileOptions<'_, ()> = zip::write::FileOptions::default();
        zip.start_file("META-INF/CERT.SF", sf_opts).unwrap();
        zip.write_all(b"stale signature").unwrap();
        zip.start_file("META-INF/services/example.Service", sf_opts).unwrap();
        zip.write_all(b"example.Implementation").unwrap();
        let so_opts: zip::write::FileOptions<'_, ()> = zip::write::FileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("lib/arm64-v8a/libgentv.so", so_opts).unwrap();
        zip.write_all(b"\x7fELF").unwrap();
        zip.finish().unwrap();
        crate::apk::rewrite_apk(&src, &dst, "http://192.168.1.10:18765/tv/\n").unwrap();
        let mut out = zip::ZipArchive::new(fs::File::open(&dst).unwrap()).unwrap();
        assert!(out.by_name("META-INF/CERT.SF").is_err());
        assert!(out.by_name("META-INF/services/example.Service").is_ok());
        let mut asset = String::new();
        out.by_name(crate::apk::ASSET).unwrap().read_to_string(&mut asset).unwrap();
        assert_eq!(asset, "http://192.168.1.10:18765/tv/\n");
        let mut root_asset = String::new();
        out.by_name(crate::apk::ASSET_ROOT).unwrap().read_to_string(&mut root_asset).unwrap();
        assert_eq!(root_asset, "http://192.168.1.10:18765/tv/\n");
        let so = out.by_name("lib/arm64-v8a/libgentv.so").unwrap();
        assert_eq!(so.compression(), zip::CompressionMethod::Stored);
    }

    #[test]
    fn tv_root_reports_a_health_probe() {
        let body = crate::http::health_value("http://192.168.1.10:18765/tv/");
        assert_eq!(body["service"], "gentv-server");
        assert_eq!(body["status"], "ok");
        assert_eq!(body["api_base"], "http://192.168.1.10:18765/tv/");
        assert!(body["version"].as_str().map(|v| !v.is_empty()).unwrap_or(false));
    }

    #[test]
    fn external_redirect_location_accepts_absolute_and_relative_http_urls() {
        assert_eq!(
            crate::http::resolve_redirect_location(
                "http://192.168.31.4:5244/d/FilmRepos/GenTV/wallpapers/loop.mp4",
                "https://cdn.example.test/signed/loop.mp4?token=abc"
            ).as_deref(),
            Some("https://cdn.example.test/signed/loop.mp4?token=abc")
        );
        assert_eq!(
            crate::http::resolve_redirect_location(
                "http://192.168.31.4:5244/d/FilmRepos/GenTV/wallpapers/loop.mp4",
                "/signed/loop.mp4"
            ).as_deref(),
            Some("http://192.168.31.4:5244/signed/loop.mp4")
        );
        assert!(crate::http::resolve_redirect_location(
            "http://192.168.31.4:5244/d/FilmRepos/GenTV/loop.mp4", "file:///tmp/loop.mp4"
        ).is_none());
        assert!(crate::http::resolve_redirect_location(
            "http://192.168.31.4:5244/d/FilmRepos/GenTV/loop.mp4", ""
        ).is_none());
    }

    #[test]
    fn external_302_is_sticky_within_window_and_rotates_after() {
        let mut s = crate::settings::Settings {
            external_resource_url: "https://cdn-a.example.com/genv, https://cdn-b.example.com/genv/\n".into(),
            apk_download_base_url: "https://apk-a.example.com/\nhttps://apk-b.example.com/".into(),
            external_resource_sticky_sec: 300,
            ..Default::default()
        };
        assert_eq!(s.external_roots(), vec!["https://cdn-a.example.com/genv", "https://cdn-b.example.com/genv"]);
        assert_eq!(s.apk_download_roots(), vec!["https://apk-a.example.com", "https://apk-b.example.com"]);
        assert_eq!(s.sticky_window_sec(), 300);
        let first = s.external_redirect_at("wallpapers", "loop.mp4", 10).unwrap();
        for t in [11, 120, 299] {
            assert_eq!(s.external_redirect_at("wallpapers", "loop.mp4", t).unwrap(), first);
        }
        let next = s.external_redirect_at("wallpapers", "loop.mp4", 300).unwrap();
        assert_ne!(next, first);
        assert!(next.ends_with("/wallpapers/loop.mp4"));
        assert!(first.ends_with("/wallpapers/loop.mp4"));
        // APK download 302 (public page + update package) shares the same sticky root.
        let apk = s.apk_download_redirect_at("gentv-tv.apk", 10).unwrap();
        assert_eq!(s.apk_download_redirect_at("gentv-tv.apk", 299).unwrap(), apk);
        assert_ne!(s.apk_download_redirect_at("gentv-tv.apk", 300).unwrap(), apk);
        // Changing the sticky window changes the configured value, not validation.
        s.external_resource_sticky_sec = 0;
        assert_eq!(s.sticky_window_sec(), 300);
        s.external_resource_sticky_sec = 90000;
        assert!(crate::settings::validate(&s).is_err());
    }

    #[test]
    fn progress_token_authorizes_fast_polling() {
        let st = crate::state::AppState::new(cfg(&temp_dir("progress")), Default::default(), false);
        let token = st.issue_progress_token();
        assert!(token.len() >= 16);
        assert!(st.valid_progress_token(&token));
        assert!(!st.valid_progress_token("short"));
        assert!(!st.valid_progress_token("00000000000000000000000000000000"));
    }

    #[test]
    fn stream_file_supports_head_range_and_etag() {
        use axum::body::to_bytes;
        use axum::http::{header, HeaderMap, Method, StatusCode};
        let root = temp_dir("stream-file");
        let file = root.join("sample.bin");
        fs::write(&file, b"0123456789").unwrap();
        let mut headers = HeaderMap::new();
        let resp = crate::util::stream_file(&file, "application/octet-stream", "no-store",
            &headers, &Method::GET, 1024).unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()[header::CONTENT_LENGTH], "10");
        assert_eq!(resp.headers()[header::ACCEPT_RANGES], "bytes");
        let etag = resp.headers()[header::ETAG].clone();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let body = rt.block_on(to_bytes(resp.into_body(), 1024)).unwrap();
        assert_eq!(&body[..], b"0123456789");

        headers.insert(header::IF_NONE_MATCH, etag);
        let resp = crate::util::stream_file(&file, "application/octet-stream", "no-store",
            &headers, &Method::GET, 1024).unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_MODIFIED);

        headers.remove(header::IF_NONE_MATCH);
        headers.insert(header::RANGE, "bytes=3-6".parse().unwrap());
        let resp = crate::util::stream_file(&file, "application/octet-stream", "no-store",
            &headers, &Method::GET, 1024).unwrap();
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(resp.headers()[header::CONTENT_RANGE], "bytes 3-6/10");
        assert_eq!(resp.headers()[header::CONTENT_LENGTH], "4");
        let body = rt.block_on(to_bytes(resp.into_body(), 1024)).unwrap();
        assert_eq!(&body[..], b"3456");

        let resp = crate::util::stream_file(&file, "application/octet-stream", "no-store",
            &headers, &Method::HEAD, 1024).unwrap();
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(resp.headers()[header::CONTENT_LENGTH], "4");

        headers.insert(header::RANGE, "bytes=999-".parse().unwrap());
        let resp = crate::util::stream_file(&file, "application/octet-stream", "no-store",
            &headers, &Method::GET, 1024).unwrap();
        assert_eq!(resp.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(resp.headers()[header::CONTENT_RANGE], "bytes */10");
        assert_eq!(crate::util::parse_byte_range("-3", 10), Some((7, 9)));
        assert_eq!(crate::util::parse_byte_range("5-", 10), Some((5, 9)));
    }
}
