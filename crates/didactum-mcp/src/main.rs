//! CLI entrypoint for `didactum-mcp`: serves the unified Living Sheet v1 MCP server over stdio
//! (default) or Streamable HTTP (`--http 127.0.0.1:<port>`).

use std::io::Write;
use std::process::ExitCode;
use std::sync::Arc;

use didactum_mcp::backend::{ControlSockBackend, InMemoryBackend, SheetHostBackend};
use didactum_mcp::cli::{usage, BackendMode, CliConfig, Transport};
use didactum_mcp::ipc::{canonical_control_sock_path, ControlSockClient};
use didactum_mcp::DidactumMcpServer;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            let _ = writeln!(std::io::stderr(), "didactum-mcp: {msg}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), String> {
    let config = CliConfig::parse(std::env::args().skip(1))?;
    if config.show_help {
        let _ = write!(std::io::stderr(), "{}", usage());
        return Ok(());
    }
    if config.show_version {
        println!("didactum-mcp {}", env!("CARGO_PKG_VERSION"));
        let _ = std::io::stdout().flush();
        return Ok(());
    }

    let backend: Arc<dyn SheetHostBackend> = match &config.backend {
        BackendMode::Standalone(Some(path)) => Arc::new(InMemoryBackend::with_persistence(path.clone())),
        BackendMode::Standalone(None) => Arc::new(InMemoryBackend::new()),
        BackendMode::ControlSock(path) => Arc::new(ControlSockBackend::new(
            ControlSockClient::new(path.clone()).with_reach(config.reach.clone()),
        )),
        BackendMode::Auto => {
            let sock = canonical_control_sock_path();
            if sock.exists() {
                Arc::new(ControlSockBackend::new(
                    ControlSockClient::new(sock).with_reach(config.reach.clone()),
                ))
            } else {
                Arc::new(InMemoryBackend::new())
            }
        }
    };

    let server = DidactumMcpServer::new(backend).with_in_app_tools(config.in_app);

    match config.transport {
        Transport::Stdio => serve_stdio(server).await,
        Transport::Http(addr) => serve_http(&addr, server).await,
    }
}

#[cfg(feature = "stdio")]
async fn serve_stdio(server: DidactumMcpServer) -> Result<(), String> {
    use rmcp::ServiceExt;
    let running = server
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|e| format!("failed to start stdio MCP server: {e}"))?;
    running
        .waiting()
        .await
        .map_err(|e| format!("stdio MCP server exited with error: {e}"))?;
    Ok(())
}

#[cfg(not(feature = "stdio"))]
async fn serve_stdio(_server: DidactumMcpServer) -> Result<(), String> {
    Err("stdio transport is disabled in this build (compile with --features stdio)".into())
}

#[cfg(feature = "http")]
async fn serve_http(addr: &str, server: DidactumMcpServer) -> Result<(), String> {
    didactum_mcp::http::serve(addr, server)
        .await
        .map_err(|e| format!("HTTP MCP server failed on {addr}: {e}"))
}

#[cfg(not(feature = "http"))]
async fn serve_http(_addr: &str, _server: DidactumMcpServer) -> Result<(), String> {
    Err("HTTP transport is disabled in this build (compile with --features http)".into())
}
