//! Feature-gated Streamable HTTP transport (`/mcp` + SSE) for `stage-mcp`.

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

use crate::server::StageMcpServer;

/// Binds `addr` (e.g. `127.0.0.1:8787`) and serves MCP Streamable HTTP on `/mcp` (plus `/health`).
pub async fn serve(
    addr: &str,
    server: StageMcpServer,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let listener = TcpListener::bind(addr).await?;
    serve_listener(listener, server).await
}

/// Serves MCP Streamable HTTP on an already-bound `TcpListener` (useful for tests binding port `0`).
pub async fn serve_listener(
    listener: TcpListener,
    server: StageMcpServer,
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
    mcp: Arc<StreamableHttpService<StageMcpServer, LocalSessionManager>>,
) -> Result<Response<BoxBody<Bytes, Infallible>>, Infallible> {
    let path = req.uri().path();
    if path == "/mcp" || path == "/mcp/" {
        return Ok(mcp.handle(req).await);
    }
    if req.method() == Method::GET && path == "/health" {
        let body = Bytes::from_static(br#"{"status":"ok","service":"didactum-stage-mcp"}"#);
        let resp = Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/json")
            .body(Full::new(body).boxed())
            .expect("valid health response");
        return Ok(resp);
    }

    let body = Bytes::from_static(br#"{"error":"not_found","hint":"use /mcp"}"#);
    let resp = Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header("content-type", "application/json")
        .body(Full::new(body).boxed())
        .expect("valid 404 response");
    Ok(resp)
}
