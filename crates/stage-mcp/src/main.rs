//! CLI entrypoint for `stage-mcp`: serves the 3 fixed O(1) Stage tools over stdio (default)
//! or `--http 127.0.0.1:<port>`, with optional loopback attach to a running `Didactum.app`.

use std::io::Write;
use std::process::ExitCode;

use stage_mcp::cli::{usage, CliConfig, Transport};
use stage_mcp::StageMcpServer;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            let _ = writeln!(std::io::stderr(), "stage-mcp: {msg}");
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
        println!("stage-mcp {}", env!("CARGO_PKG_VERSION"));
        let _ = std::io::stdout().flush();
        return Ok(());
    }

    let attach_client = config
        .resolve_attach_client()
        .map_err(|e| e.to_string())?;
    let server = StageMcpServer::from_attach_option(attach_client);

    match config.transport {
        Transport::Stdio => serve_stdio(server).await,
        Transport::Http(addr) => serve_http(&addr, server).await,
    }
}

#[cfg(feature = "stdio")]
async fn serve_stdio(server: StageMcpServer) -> Result<(), String> {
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
async fn serve_stdio(_server: StageMcpServer) -> Result<(), String> {
    Err("stdio transport is disabled in this build (compile with --features stdio)".into())
}

#[cfg(feature = "http")]
async fn serve_http(addr: &str, server: StageMcpServer) -> Result<(), String> {
    stage_mcp::http::serve(addr, server)
        .await
        .map_err(|e| format!("HTTP MCP server failed on {addr}: {e}"))
}

#[cfg(not(feature = "http"))]
async fn serve_http(_addr: &str, _server: StageMcpServer) -> Result<(), String> {
    Err("HTTP transport is disabled in this build (compile with --features http)".into())
}
