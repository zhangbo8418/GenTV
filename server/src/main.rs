mod admin;
mod analytics;
mod apk;
mod app_icons;
mod baked;
mod config;
mod extensions;
mod external;
#[cfg(test)]
mod external_catalog_tests;
mod http;
mod location;
mod mobile;
mod ops;
mod public;
mod rate_limit;
#[cfg(test)]
mod reload_tests;
mod report;
mod share_codes;
mod settings;
mod state;
mod stats;
mod sync;
#[cfg(test)]
mod tests;
mod update;
mod util;
mod wallpaper;

use axum::extract::State;
use base64::Engine;
use axum::http::{HeaderMap, Method, Uri};
use axum::routing::any;
use axum::Router;
use clap::{Parser, Subcommand};
use std::net::SocketAddr;
use std::sync::Arc;

#[derive(Parser)]
#[command(name = "gentv-server", about = "Standalone Rust port of the GenTV TV API server")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Run the HTTP API service (default)
    Serve,
    /// Initialize a new DSM installation without overwriting existing settings.
    InitSettings { directory: std::path::PathBuf },
    /// Flush queued analytics events into SQLite
    Flush,
    /// Compact an older analytics database
    Compact,
    /// Create verified SQLite snapshots
    Backup,
    /// Check the live service and latest backup
    Health,
    /// Delete expired mobile events, feedback and analytics rows
    Retention,
    /// Mirror Dangbei app icon artwork
    SyncAppIcons,
    /// Refresh GitHub extension metadata and verified APKs
    SyncExtensions,
    /// Print the authenticated legacy report CSV status
    Report,
}

async fn report_route(
    State(st): State<Arc<state::AppState>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> axum::response::Response {
    if method != Method::GET && method != Method::HEAD {
        let mut out = axum::response::Response::new(axum::body::Body::empty());
        *out.status_mut() = axum::http::StatusCode::METHOD_NOT_ALLOWED;
        return out;
    }
    let auth = headers.get(axum::http::header::AUTHORIZATION).and_then(|v| v.to_str().ok());
    let cfg = st.cfg_snapshot();
    ops::report(&cfg, auth, uri.path(), uri.query().unwrap_or(""))
}

// Bind and register the replacement before any config is published. The socket
// queues incoming requests even while the DSM port file is being switched.
fn bind_listener(cfg: &config::Config) -> std::io::Result<tokio::net::TcpListener> {
    let socket = tokio::net::TcpSocket::new_v4()?;
    socket.set_reuseaddr(true)?;
    socket.bind((cfg.host.parse::<std::net::Ipv4Addr>().map_err(std::io::Error::other)?, cfg.port).into())?;
    socket.listen(1024)
}

async fn serve(
    first: tokio::net::TcpListener,
    app: Router,
    mut replacements: tokio::sync::mpsc::Receiver<tokio::net::TcpListener>,
) {
    let mut listener = first;
    loop {
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let service = app.clone().into_make_service_with_connect_info::<SocketAddr>();
        let task = tokio::spawn(async move {
            axum::serve(listener, service)
                .with_graceful_shutdown(async { let _ = stopped.await; })
                .await
        });
        let next = replacements.recv().await;
        let _ = stop.send(());
        // Old connections drain in their own task. Never wait on a slow download
        // (or on the POST which requested the change) before serving the new port.
        let Some(next) = next else {
            let _ = task.await;
            return;
        };
        listener = next;
    }
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let command = cli.command.unwrap_or(Commands::Serve);
    if let Commands::InitSettings { directory } = command {
        if !settings::Settings::file(&directory).exists() {
            let result = settings::Settings::from_wizard(|k| std::env::var(k).unwrap_or_default())
                .and_then(|s| s.save(&directory).map_err(|e| e.to_string()));
            if let Err(err) = result {
                eprintln!("Cannot initialize settings.json: {err}");
                std::process::exit(1);
            }
        }
        return;
    }
    let file = settings::Settings::canonical_file();
    let settings = settings::Settings::load_file(&file).unwrap_or_else(|e| {
        eprintln!("Cannot load {}: {e}", file.display());
        std::process::exit(1);
    });
    let cfg = config::Config::from_settings(&settings);
    match command {
        Commands::InitSettings { .. } => unreachable!(),
        Commands::Serve => {
            let listener = bind_listener(&cfg).expect("cannot bind");
            cfg.ensure_resource_dirs().expect("cannot initialize resource directories");
            let (tx, rx) = tokio::sync::mpsc::channel(2);
            let reload = state::Reload {
                listeners: tx,
                directory: file.parent().expect("settings directory").to_owned(),
                dsm: std::path::Path::new(settings::SYNO_PACKAGE_DIR).is_dir(),
            };
            reload.publish_port(cfg.port).expect("cannot publish DSM port");
            let st = state::AppState::new_with_reload(cfg.clone(), settings.clone(), true, Some(reload));
            {
                let paths = apk::Paths::from_cfg(&cfg);
                apk::bake_if_configured(&paths, &settings, &st.bake);
            }
            let app = Router::new()
                .route("/tv/report/", any(report_route))
                .route("/tv/report/export.csv", any(report_route))
                .fallback(http::dispatch)
                .with_state(st.clone());
            eprintln!("gentv-server listening on {}:{}", cfg.host, cfg.port);
            serve(listener, app, rx).await;
        }
        Commands::Flush => match ops::flush(&cfg) {
            Ok(n) => println!("Flushed {n} analytics events"),
            Err(e) => { eprintln!("flush failed: {e:?}"); std::process::exit(1); }
        },
        Commands::Compact => match ops::compact(&cfg) {
            Ok(true) => println!("Compacted analytics database"),
            Ok(false) => println!("Analytics database already compact"),
            Err(e) => { eprintln!("compact failed: {e:?}"); std::process::exit(1); }
        },
        Commands::Backup => {
            if ops::backup(&cfg).is_err() { eprintln!("backup failed"); std::process::exit(1); }
        }
        Commands::Health => {
            if ops::health(&cfg).is_err() { eprintln!("health check failed"); std::process::exit(1); }
        }
        Commands::Retention => {
            if ops::retention(&cfg).is_err() { std::process::exit(1); }
        }
        Commands::SyncAppIcons => {
            if app_icons::sync(&cfg).is_err() { std::process::exit(1); }
        }
        Commands::SyncExtensions => match ops::sync_extensions(&cfg) {
            Ok(v) => println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default()),
            Err(e) => { eprintln!("extension sync failed: {e:?}"); std::process::exit(1); }
        },
        Commands::Report => {
            let auth = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{}:", cfg.report_user)));
            let body = ops::report(&cfg, Some(&auth), "/tv/report/export.csv", "");
            println!("{:?}", body.status());
        }
    }
}
