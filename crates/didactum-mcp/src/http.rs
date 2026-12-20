//! Optional Streamable HTTP transport (`/mcp` + `/health`) with strict `Origin` header validation
//! to prevent cross-site DNS rebinding / CSRF against localhost MCP servers.

use std::convert::Infallible;
use std::sync::Arc;

use http::{Method, Request, Response, StatusCode};
use http_body_util::{combinators::BoxBody, BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rmcp::transport::streamable_http_server::{
    session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};
use tokio::net::TcpListener;

use crate::server::DidactumMcpServer;

/// Validates the HTTP `Origin` header per MCP Streamable HTTP security guidance:
/// - Absent `Origin` is allowed (native CLI, stdio bridges, curl, local SDK clients).
/// - Loopback origins (`http://localhost`, `http://127.0.0.1`, `http://[::1]`, with optional port),
///   `tauri://localhost`, and `didactum://` are allowed.
/// - Any external web origin (e.g. `https://evil.example`) is rejected with `403 Forbidden`.
pub fn is_allowed_origin(origin: Option<&str>) -> bool {
    let Some(raw) = origin else {
        return true;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "tauri://localhost" || lower.starts_with("didactum://") {
        return true;
    }
    let Some(rest) = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
    else {
        return false;
    };
    // Reject paths, userinfo, queries, or fragments inside Origin.
    if rest.contains('/') || rest.contains('@') || rest.contains('?') || rest.contains('#') {
        return false;
    }
    let host = if let Some(bracketed) = rest.strip_prefix('[') {
        let Some((ipv6, after)) = bracketed.split_once(']') else {
            return false;
        };
        if !after.is_empty() && !after.starts_with(':') {
            return false;
        }
        ipv6
    } else {
        rest.split(':').next().unwrap_or("")
    };
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

/// Binds `addr` (e.g. `127.0.0.1:8788`) and serves MCP Streamable HTTP on `/mcp` and `/health`.
pub async fn serve(
    addr: &str,
    server: DidactumMcpServer,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let listener = TcpListener::bind(addr).await?;
    serve_listener(listener, server).await
}

/// Serves MCP Streamable HTTP on an already-bound `TcpListener` (ideal for tests using port `0`).
pub async fn serve_listener(
    listener: TcpListener,
    server: DidactumMcpServer,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mcp_service = Arc::new(StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default(),
    ));

    loop {
        let (stream, _) = listener.accept().await?;
        let mcp = Arc::clone(&mcp_service);
        tokio::spawn(async move {
            let svc = service_fn(move |req: Request<Incoming>| {
                let mcp = Arc::clone(&mcp);
                async move { route_http(req, mcp).await }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .await;
        });
    }
}

async fn route_http(
    req: Request<Incoming>,
    mcp: Arc<StreamableHttpService<DidactumMcpServer, LocalSessionManager>>,
) -> Result<Response<BoxBody<Bytes, Infallible>>, Infallible> {
    let origin = req.headers().get("origin").and_then(|v| v.to_str().ok());
    if !is_allowed_origin(origin) {
        let body = Bytes::from_static(
            br#"{"error":"forbidden_origin","message":"Non-loopback Origin header rejected"}"#,
        );
        let resp = Response::builder()
            .status(StatusCode::FORBIDDEN)
            .header("content-type", "application/json")
            .body(Full::new(body).boxed())
            .expect("valid 403 response");
        return Ok(resp);
    }

    let path = req.uri().path();
    if path == "/mcp" || path == "/mcp/" {
        return Ok(mcp.handle(req).await);
    }
    if req.method() == Method::GET && path == "/health" {
        let body = Bytes::from_static(br#"{"status":"ok","service":"didactum-mcp"}"#);
        let resp = Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/json")
            .body(Full::new(body).boxed())
            .expect("valid health response");
        return Ok(resp);
    }

    let body = Bytes::from_static(br#"{"error":"not_found","hint":"use /mcp or /health"}"#);
    let resp = Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header("content-type", "application/json")
        .body(Full::new(body).boxed())
        .expect("valid 404 response");
    Ok(resp)
}
