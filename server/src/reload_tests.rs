use crate::{
    config::Config,
    settings::Settings,
    state::{AppState, Reload},
};
use axum::Router;
use serde_json::{json, Value};
use std::{fs, sync::Arc, time::Duration};
use tokio::sync::{mpsc, Notify};

#[tokio::test]
async fn live_switch_does_not_wait_for_an_old_request_or_publish_a_partial_save() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let old = dir.join("old");
    let new = dir.join("new");
    let var = dir.join("var");
    let file = Settings::file(&var);
    let port_file = var.join("ui-port.txt");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let settings = Settings {
        port,
        data_dir: old.display().to_string(),
        ..Default::default()
    };
    let cfg = Config::from_settings(&settings);
    cfg.ensure_resource_dirs().unwrap();
    settings.save(&var).unwrap();
    let previous = fs::read(&file).unwrap();
    fs::write(old.join("releases/probe.apk"), b"previous").unwrap();
    fs::create_dir_all(new.join("releases")).unwrap();
    fs::write(new.join("releases/probe.apk"), b"current").unwrap();
    let (tx, rx) = mpsc::channel(1);
    let reload = Reload {
        directory: var.clone(),
        listeners: tx,
        dsm: true,
    };
    reload.publish_port(port).unwrap();
    let st = AppState::new_with_reload(cfg, settings, true, Some(reload));
    let entered = Arc::new(Notify::new());
    let finish = Arc::new(Notify::new());
    let app = Router::new()
        .route(
            "/pending",
            axum::routing::get({
                let entered = entered.clone();
                let finish = finish.clone();
                move || async move {
                    entered.notify_one();
                    finish.notified().await;
                    "complete"
                }
            }),
        )
        .fallback(crate::http::dispatch)
        .with_state(st.clone());
    let service = tokio::spawn(crate::serve(listener, app, rx));
    let client = reqwest::Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let save = |body: Value| {
        client
            .post(format!("{base}/api/admin/config"))
            .json(&body)
            .send()
    };
    let occupied = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let next = occupied.local_addr().unwrap().port();
    let change = json!({"port":next, "data_dir":new});
    assert_eq!(save(change.clone()).await.unwrap().status(), 400);
    drop(occupied);
    assert_eq!(
        save(json!({"port":next,"data_dir":file}))
            .await
            .unwrap()
            .status(),
        400
    );
    fs::remove_file(&port_file).unwrap();
    fs::create_dir(&port_file).unwrap();
    assert_eq!(save(change.clone()).await.unwrap().status(), 500);
    assert_eq!(fs::read(&file).unwrap(), previous);
    fs::remove_dir(&port_file).unwrap();
    st.reload.as_ref().unwrap().publish_port(port).unwrap();
    fs::rename(&file, var.join("saved")).unwrap();
    fs::create_dir(&file).unwrap();
    assert_eq!(save(change.clone()).await.unwrap().status(), 500);
    assert_eq!(
        fs::read_to_string(&port_file).unwrap().trim(),
        port.to_string()
    );
    fs::remove_dir(&file).unwrap();
    fs::rename(var.join("saved"), &file).unwrap();
    assert_eq!(st.cfg_snapshot().port, port);
    assert_eq!(
        client
            .get(format!("{base}/tv/releases/probe.apk"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "previous"
    );
    let pending = tokio::spawn(client.get(format!("{base}/pending")).send());
    tokio::time::timeout(Duration::from_secs(3), entered.notified())
        .await
        .unwrap();
    let before = std::process::id();
    let result: Value = save(change).await.unwrap().json().await.unwrap();
    assert_eq!(result["status"]["reload_pending"], false);
    assert_eq!(result["status"]["data_dir"], json!(new));
    assert_eq!(result["status"]["listen"], format!("0.0.0.0:{next}"));
    assert_eq!(Settings::load_file(&file).unwrap().port, next);
    assert_eq!(
        fs::read_to_string(&port_file).unwrap().trim(),
        next.to_string()
    );
    let base = format!("http://127.0.0.1:{next}");
    let status: Value = client
        .get(format!("{base}/api/admin/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["pid"], before);
    assert_eq!(
        client
            .get(format!("{base}/tv/releases/probe.apk"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "current"
    );
    finish.notify_one();
    assert_eq!(
        pending.await.unwrap().unwrap().text().await.unwrap(),
        "complete"
    );
    assert!(tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_err());
    service.abort();
}
