mod admin;
mod analytics;
mod apk;
mod app_icons;
mod baked;
mod config;
mod extensions;
mod http;
mod location;
mod mobile;
mod ops;
mod public;
mod rate_limit;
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
    ops::report(&st.cfg, auth, uri.path(), uri.query().unwrap_or(""))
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
            // Publish the port only after the actual listener is ready. Use the same
            // resource paths for serving, syncing and reporting throughout this run.
            let addr: SocketAddr = format!("{}:{}", cfg.host, cfg.port).parse().expect("invalid host/port");
            let listener = tokio::net::TcpListener::bind(addr).await.expect("cannot bind");
            if let Some(root) = &cfg.shared_root {
                for dir in ["wallpapers", "extensions", "releases", "app-icons", "state"] {
                    std::fs::create_dir_all(root.join(dir)).unwrap_or_else(|e| {
                        eprintln!("Cannot initialize {}/{dir}: {e}", root.display());
                        std::process::exit(1);
                    });
                }
            }
            if std::path::Path::new(settings::SYNO_PACKAGE_DIR).is_dir() {
                util::atomic_write(&file.with_file_name("ui-port.txt"),
                    format!("{}\n", cfg.port).as_bytes(), 0o644).expect("cannot publish DSM port");
            }
            let st = state::AppState::new(cfg.clone(), settings.clone(), true);
            {
                let paths = apk::Paths::from_cfg(&cfg);
                apk::bake_if_configured(&paths, &settings, &st.bake);
            }
            let app = Router::new()
                .route("/tv/report/", any(report_route))
                .route("/tv/report/export.csv", any(report_route))
                .fallback(http::dispatch)
                .with_state(st);
            eprintln!("gentv-server listening on {addr}, state={}", cfg.state.display());
            axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
                .await.expect("server failed");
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
