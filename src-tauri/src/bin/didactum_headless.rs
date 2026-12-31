use std::io::Write;
use std::path::PathBuf;

use didactum_desktop_lib::headless::HeadlessServer;
use didactum_desktop_lib::state::AppStateConfig;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    // Log to stderr so stdout stays machine-parseable for the DIDACTUM_READY line.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let bind = std::env::var(protocol::brand_env!("BIND"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "127.0.0.1:0".to_string());

    let web_dist = std::env::var_os(protocol::brand_env!("WEB_DIST"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let parent_default = PathBuf::from("../web/dist");
            if parent_default.is_dir() {
                parent_default
            } else {
                PathBuf::from("web/dist")
            }
        });

    let config = AppStateConfig::from_env();
    let server = match HeadlessServer::spawn(&bind, web_dist, config).await {
        Ok(s) => s,
        Err(err) => {
            eprintln!("failed to start didactum_headless: {err}");
            std::process::exit(1);
        }
    };

    let ready = serde_json::json!({
        "url": server.url(),
        "contentOrigin": server.content_origin(),
    });
    println!("DIDACTUM_READY {ready}");
    let _ = std::io::stdout().flush();

    wait_for_shutdown_signal().await;
    tracing::info!("shutting down didactum_headless");
    server.shutdown().await;
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate()).expect("install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
