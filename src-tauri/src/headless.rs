use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use http::StatusCode;
use protocol::{ApiError, ErrorCode};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Semaphore};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;

use crate::commands;
use crate::mcp_control::{ControlSockConfig, ControlSockServer};
use crate::state::{AppEvent, AppState, AppStateConfig};

/// Maximum HTTP request header size (32 KiB).
const MAX_HEAD_BYTES: usize = 32 * 1024;
/// Maximum command body size (96 MiB to cover base64-encoded 64 MiB attachments).
const MAX_CMD_BODY_BYTES: usize = 96 * 1024 * 1024;
const HEAD_READ_TIMEOUT: Duration = Duration::from_secs(15);
const BODY_READ_TIMEOUT: Duration = Duration::from_secs(60);
const SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const MAX_CONNECTIONS: usize = 128;

struct ServerContext {
    state: Arc<AppState>,
    web_dist: PathBuf,
    stop: watch::Receiver<bool>,
}

/// Running headless HTTP + SSE server for real Chromium E2E testing.
pub struct HeadlessServer {
    addr: SocketAddr,
    url: String,
    state: Arc<AppState>,
    control_sock: Option<ControlSockServer>,
    stop_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl HeadlessServer {
    /// Binds `bind_addr`, configures `ContentServer` with the server's loopback origin,
    /// and starts serving `/api/cmd/<name>`, `/api/events`, and static files from `web_dist`.
    pub async fn spawn(
        bind_addr: &str,
        web_dist: PathBuf,
        mut config: AppStateConfig,
    ) -> Result<Self, ApiError> {
        let listener = TcpListener::bind(bind_addr).await.map_err(|e| {
            ApiError::internal(format!("failed to bind headless server on {bind_addr}: {e}"))
        })?;
        let addr = listener
            .local_addr()
            .map_err(|e| ApiError::internal(format!("failed to read local address: {e}")))?;
        let port = addr.port();
        let url = format!("http://127.0.0.1:{port}");

        config.extra_app_origins.push(url.clone());
        config
            .extra_app_origins
            .push(format!("http://localhost:{port}"));

        let state = Arc::new(AppState::init(config).await?);
        state.schedule_orphan_sweep();
        if protocol::product::has_mode("study") {
            state.steward.schedule_sweep(&state);
            state.builds.start(&state);
        }
        tokio::spawn(crate::product_commands::resume_agent_gateway(Arc::clone(&state)));
        // Headless watches only an explicit folder, never a real Downloads.
        if let Some(airdrop) = crate::airdrop::AirDropConfig::from_env_override() {
            state.start_airdrop_watcher(airdrop);
        }
        let sock_cfg = ControlSockConfig::default_tutor_live(&state.data_dir);
        let control_sock = match ControlSockServer::spawn(Arc::clone(&state), sock_cfg, None).await
        {
            Ok(sock_server) => Some(sock_server),
            Err(error) => {
                tracing::warn!(%error, "could not start headless control.sock listener");
                None
            }
        };
        let _ = std::fs::remove_file(state.data_dir.join("mcp-control.json"));
        let (stop_tx, stop_rx) = watch::channel(false);

        let ctx = Arc::new(ServerContext {
            state: Arc::clone(&state),
            web_dist,
            stop: stop_rx.clone(),
        });

        let task = tokio::spawn(accept_loop(listener, ctx, stop_rx));
        Ok(Self {
            addr,
            url,
            state,
            control_sock,
            stop_tx,
            task: Some(task),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn content_origin(&self) -> &str {
        &self.state.content_origin
    }

    pub fn state(&self) -> &Arc<AppState> {
        &self.state
    }

    pub fn control_sock(&self) -> Option<&ControlSockServer> {
        self.control_sock.as_ref()
    }

    /// Gracefully stops accepting requests, closes SSE streams, stops control.sock,
    /// and shuts down `AppState`.
    pub async fn shutdown(mut self) {
        let _ = self.stop_tx.send(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
        if let Some(sock) = self.control_sock.take() {
            sock.shutdown().await;
        }
        self.state.shutdown().await;
    }
}

async fn accept_loop(
    listener: TcpListener,
    ctx: Arc<ServerContext>,
    stop_rx: watch::Receiver<bool>,
) {
    accept_loop_with_limit(listener, ctx, stop_rx, MAX_CONNECTIONS).await;
}

async fn accept_loop_with_limit(
    listener: TcpListener,
    ctx: Arc<ServerContext>,
    mut stop_rx: watch::Receiver<bool>,
    max_connections: usize,
) {
    let permits = Arc::new(Semaphore::new(max_connections));
    let mut conns = JoinSet::new();
    loop {
        tokio::select! {
            _ = stop_rx.changed() => break,
            Some(_) = conns.join_next(), if !conns.is_empty() => {}
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let Ok(permit) = permits.clone().try_acquire_owned() else {
                        tracing::warn!("headless server is at its connection limit");
                        continue;
                    };
                    let _ = stream.set_nodelay(true);
                    let conn_ctx = Arc::clone(&ctx);
                    conns.spawn(async move {
                        let _permit = permit;
                        serve_connection(stream, conn_ctx).await;
                    });
                }
                Err(err) => {
                    tracing::warn!(error = %err, "headless accept error");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }
    conns.shutdown().await;
}

struct ParsedRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    keep_alive: bool,
}

impl ParsedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

struct HttpResponse {
    status: StatusCode,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn new(status: StatusCode, body: Vec<u8>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body,
        }
    }

    fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }
}

enum ReadError {
    Closed,
    BadRequest(&'static str),
    PayloadTooLarge,
}

async fn serve_connection(mut stream: TcpStream, ctx: Arc<ServerContext>) {
    let mut leftover = Vec::new();
    loop {
        let req = match read_request(&mut stream, &mut leftover).await {
            Ok(req) => req,
            Err(ReadError::Closed) => break,
            Err(ReadError::BadRequest(msg)) => {
                let resp = api_error_response(ApiError::bad_request(msg));
                let _ = write_response(&mut stream, &resp, false, false).await;
                break;
            }
            Err(ReadError::PayloadTooLarge) => {
                let resp = api_error_response(ApiError::new(
                    ErrorCode::PayloadTooLarge,
                    "request body exceeds size limit",
                ));
                let _ = write_response(&mut stream, &resp, false, false).await;
                break;
            }
        };

        if req.path == "/api/events" {
            if req.method != "GET" {
                let resp = api_error_response(ApiError::bad_request("events endpoint requires GET"));
                let _ = write_response(&mut stream, &resp, false, req.keep_alive).await;
                if !req.keep_alive {
                    break;
                }
                continue;
            }
            serve_sse(&mut stream, &ctx).await;
            break;
        }

        let head_only = req.method == "HEAD";
        let keep_alive = req.keep_alive;
        let resp = route_request(req, &ctx).await;
        if write_response(&mut stream, &resp, head_only, keep_alive)
            .await
            .is_err()
        {
            break;
        }
        if !keep_alive {
            break;
        }
    }
    let _ = stream.shutdown().await;
}

async fn read_request(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
) -> Result<ParsedRequest, ReadError> {
    let header_end = loop {
        if let Some(pos) = find_crlf_crlf(buf) {
            break pos;
        }
        if buf.len() >= MAX_HEAD_BYTES {
            return Err(ReadError::BadRequest("request headers too large"));
        }
        let mut tmp = [0u8; 4096];
        let n = match timeout(HEAD_READ_TIMEOUT, stream.read(&mut tmp)).await {
            Ok(Ok(0)) if buf.is_empty() => return Err(ReadError::Closed),
            Ok(Ok(0)) => return Err(ReadError::BadRequest("unexpected EOF in headers")),
            Ok(Ok(n)) => n,
            Ok(Err(_)) | Err(_) => return Err(ReadError::Closed),
        };
        buf.extend_from_slice(&tmp[..n]);
    };

    let head_bytes = buf[..header_end].to_vec();
    buf.drain(..header_end + 4);

    let head_str =
        std::str::from_utf8(&head_bytes).map_err(|_| ReadError::BadRequest("non-UTF-8 headers"))?;
    let mut lines = head_str.split("\r\n");
    let request_line = lines
        .next()
        .ok_or(ReadError::BadRequest("missing request line"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or(ReadError::BadRequest("missing HTTP method"))?
        .to_string();
    let raw_target = parts
        .next()
        .ok_or(ReadError::BadRequest("missing request target"))?;
    let version = parts
        .next()
        .ok_or(ReadError::BadRequest("missing HTTP version"))?;

    let path = raw_target
        .split_once('?')
        .map(|(p, _)| p)
        .unwrap_or(raw_target)
        .to_string();

    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((k, v)) = line.split_once(':') else {
            return Err(ReadError::BadRequest("malformed header"));
        };
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }

    let is_http11 = version.eq_ignore_ascii_case("HTTP/1.1");
    let conn_hdr = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("connection"))
        .map(|(_, v)| v.to_ascii_lowercase());
    let keep_alive = match conn_hdr.as_deref() {
        Some(v) if v.contains("close") => false,
        Some(v) if v.contains("keep-alive") => true,
        _ => is_http11,
    };

    let is_chunked = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("transfer-encoding"))
        .is_some_and(|(_, v)| v.to_ascii_lowercase().contains("chunked"));

    let body = if is_chunked {
        read_chunked_body(stream, buf).await?
    } else if let Some(cl_val) = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .map(|(_, v)| v.as_str())
    {
        let content_length: usize = cl_val
            .parse()
            .map_err(|_| ReadError::BadRequest("invalid Content-Length"))?;
        if content_length > MAX_CMD_BODY_BYTES {
            return Err(ReadError::PayloadTooLarge);
        }
        read_exact_body(stream, buf, content_length).await?
    } else {
        Vec::new()
    };

    let req = ParsedRequest {
        method,
        path,
        headers,
        body,
        keep_alive,
    };
    let _ = req.header("host");
    Ok(req)
}

async fn read_exact_body(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
    len: usize,
) -> Result<Vec<u8>, ReadError> {
    while buf.len() < len {
        let mut tmp = [0u8; 8192];
        let n = match timeout(BODY_READ_TIMEOUT, stream.read(&mut tmp)).await {
            Ok(Ok(0)) => return Err(ReadError::BadRequest("unexpected EOF in request body")),
            Ok(Ok(n)) => n,
            Ok(Err(_)) | Err(_) => return Err(ReadError::Closed),
        };
        buf.extend_from_slice(&tmp[..n]);
    }
    Ok(buf.drain(..len).collect())
}

async fn read_chunked_body(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
) -> Result<Vec<u8>, ReadError> {
    let mut out = Vec::new();
    loop {
        let line_end = loop {
            if let Some(pos) = find_crlf(buf) {
                break pos;
            }
            let mut tmp = [0u8; 4096];
            let n = match timeout(BODY_READ_TIMEOUT, stream.read(&mut tmp)).await {
                Ok(Ok(0)) => return Err(ReadError::BadRequest("unexpected EOF in chunked body")),
                Ok(Ok(n)) => n,
                Ok(Err(_)) | Err(_) => return Err(ReadError::Closed),
            };
            buf.extend_from_slice(&tmp[..n]);
        };

        let size_line = std::str::from_utf8(&buf[..line_end])
            .map_err(|_| ReadError::BadRequest("invalid chunk size"))?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_len = usize::from_str_radix(size_line, 16)
            .map_err(|_| ReadError::BadRequest("invalid hex chunk size"))?;
        buf.drain(..line_end + 2);

        if chunk_len == 0 {
            // Drain trailing CRLF after terminating 0-chunk.
            if buf.len() >= 2 && &buf[..2] == b"\r\n" {
                buf.drain(..2);
            }
            break;
        }
        if out.len().saturating_add(chunk_len) > MAX_CMD_BODY_BYTES {
            return Err(ReadError::PayloadTooLarge);
        }
        let chunk = read_exact_body(stream, buf, chunk_len + 2).await?;
        out.extend_from_slice(&chunk[..chunk_len]);
    }
    Ok(out)
}

async fn route_request(req: ParsedRequest, ctx: &Arc<ServerContext>) -> HttpResponse {
    if req.method == "OPTIONS" && req.path.starts_with("/api/") {
        return HttpResponse::new(StatusCode::NO_CONTENT, Vec::new())
            .header("Access-Control-Allow-Origin", "*")
            .header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
            .header("Access-Control-Allow-Headers", "Content-Type");
    }

    if let Some(cmd_name) = req.path.strip_prefix("/api/cmd/") {
        if req.method != "POST" {
            return api_error_response(ApiError::bad_request("command endpoint requires POST"));
        }
        let cmd_name = cmd_name.trim_matches('/');
        let args: Value = if req.body.is_empty() {
            json!({})
        } else {
            match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(err) => {
                    return api_error_response(ApiError::bad_request(format!(
                        "invalid JSON request body: {err}"
                    )));
                }
            }
        };
        return match commands::dispatch_command(&ctx.state, cmd_name, args).await {
            Ok(val) => json_response(StatusCode::OK, &val),
            Err(err) => api_error_response(err),
        };
    }

    if req.path.starts_with("/api/") {
        return api_error_response(ApiError::not_found(format!(
            "unknown API route '{}'",
            req.path
        )));
    }

    if let Some(hot_subpath) = req
        .path
        .strip_prefix("/__hot")
        .filter(|p| p.starts_with('/'))
    {
        if req.method != "GET" && req.method != "HEAD" {
            return text_response(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed");
        }
        let resp = ctx.state.serve_hot_protocol(hot_subpath);
        let status =
            StatusCode::from_u16(resp.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        return HttpResponse::new(status, resp.body)
            .header("Content-Type", resp.content_type)
            .header("Cache-Control", "no-store")
            .header("X-Content-Type-Options", "nosniff");
    }

    if req.method != "GET" && req.method != "HEAD" {
        return text_response(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed");
    }

    serve_static(&ctx.web_dist, &req.path).await
}

async fn serve_sse(stream: &mut TcpStream, ctx: &Arc<ServerContext>) {
    let head = "HTTP/1.1 200 OK\r\n\
                Content-Type: text/event-stream; charset=utf-8\r\n\
                Cache-Control: no-cache\r\n\
                Connection: close\r\n\
                Transfer-Encoding: chunked\r\n\
                X-Accel-Buffering: no\r\n\
                Access-Control-Allow-Origin: *\r\n\r\n";
    if stream.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    if write_sse_chunk(stream, b": connected\n\n").await.is_err() {
        return;
    }

    let mut event_rx = ctx.state.event_tx.subscribe();
    let mut stop_rx = ctx.stop.clone();
    let mut keepalive = tokio::time::interval(SSE_KEEPALIVE_INTERVAL);
    keepalive.tick().await;

    loop {
        tokio::select! {
            _ = stop_rx.changed() => break,
            _ = keepalive.tick() => {
                if write_sse_chunk(stream, b": keepalive\n\n").await.is_err() {
                    break;
                }
            }
            received = event_rx.recv() => match received {
                Ok(ev) => {
                    let data = serde_json::to_string(&ev.payload())
                        .unwrap_or_else(|_| "{}".to_string());
                    let frame = format!("event: {}\ndata: {data}\n\n", ev.name());
                    if write_sse_chunk(stream, frame.as_bytes()).await.is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    let note = format!(": lagged {n}\n\n{}", resync_frame());
                    if write_sse_chunk(stream, note.as_bytes()).await.is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    }
    let _ = stream.write_all(b"0\r\n\r\n").await;
    let _ = stream.flush().await;
}

/// The frame that tells a reader which missed events to reload.
fn resync_frame() -> String {
    let ev = AppEvent::Resync;
    format!("event: {}\ndata: {}\n\n", ev.name(), ev.payload())
}

async fn write_sse_chunk(stream: &mut TcpStream, data: &[u8]) -> std::io::Result<()> {
    let prefix = format!("{:x}\r\n", data.len());
    stream.write_all(prefix.as_bytes()).await?;
    stream.write_all(data).await?;
    stream.write_all(b"\r\n").await?;
    stream.flush().await
}

async fn write_response(
    stream: &mut TcpStream,
    resp: &HttpResponse,
    head_only: bool,
    keep_alive: bool,
) -> std::io::Result<()> {
    let reason = resp.status.canonical_reason().unwrap_or("Error");
    let mut head = format!("HTTP/1.1 {} {reason}\r\n", resp.status.as_u16());
    for (name, value) in &resp.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: {}\r\n\r\n",
        resp.body.len(),
        if keep_alive { "keep-alive" } else { "close" }
    ));
    stream.write_all(head.as_bytes()).await?;
    if !head_only && !resp.body.is_empty() {
        stream.write_all(&resp.body).await?;
    }
    stream.flush().await
}

async fn serve_static(web_dist: &Path, req_path: &str) -> HttpResponse {
    let Ok(canonical_root) = tokio::fs::canonicalize(web_dist).await else {
        return text_response(
            StatusCode::NOT_FOUND,
            "Frontend dist directory not found. Run web build or set DIDACTUM_WEB_DIST.",
        );
    };

    let Some(decoded) = percent_decode_path(req_path) else {
        return text_response(StatusCode::BAD_REQUEST, "Invalid path encoding");
    };
    let rel = decoded.trim_start_matches('/');
    let rel_path = Path::new(rel);
    if rel_path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
        || rel.contains('\\')
        || rel.contains('\0')
    {
        return text_response(StatusCode::BAD_REQUEST, "Invalid path");
    }

    let candidate = if rel.is_empty() {
        canonical_root.join("index.html")
    } else {
        canonical_root.join(rel_path)
    };

    let resolved = match tokio::fs::canonicalize(&candidate).await {
        Ok(p) if p.starts_with(&canonical_root) && p.is_file() => p,
        _ => {
            if rel_path.extension().is_some() {
                return text_response(StatusCode::NOT_FOUND, "Not Found");
            }
            let fallback = canonical_root.join("index.html");
            match tokio::fs::canonicalize(&fallback).await {
                Ok(p) if p.starts_with(&canonical_root) && p.is_file() => p,
                _ => return text_response(StatusCode::NOT_FOUND, "Not Found"),
            }
        }
    };

    let content_type = content::content_type_for_path(
        resolved
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("index.html"),
    );

    let bytes = match tokio::fs::read(&resolved).await {
        Ok(b) => b,
        Err(_) => return text_response(StatusCode::INTERNAL_SERVER_ERROR, "Read Error"),
    };

    HttpResponse::new(StatusCode::OK, bytes)
        .header("Content-Type", content_type)
        .header("Cache-Control", "no-cache")
}

fn json_response(status: StatusCode, value: &impl serde::Serialize) -> HttpResponse {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    HttpResponse::new(status, body)
        .header("Content-Type", "application/json; charset=utf-8")
        .header("Access-Control-Allow-Origin", "*")
}

fn api_error_response(err: ApiError) -> HttpResponse {
    let status = match err.code {
        ErrorCode::BadRequest => StatusCode::BAD_REQUEST,
        ErrorCode::Forbidden => StatusCode::FORBIDDEN,
        ErrorCode::NotFound => StatusCode::NOT_FOUND,
        ErrorCode::Conflict | ErrorCode::Cancelled => StatusCode::CONFLICT,
        ErrorCode::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        ErrorCode::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    json_response(status, &err)
}

fn text_response(status: StatusCode, msg: &str) -> HttpResponse {
    HttpResponse::new(status, msg.as_bytes().to_vec())
        .header("Content-Type", "text/plain; charset=utf-8")
}

fn find_crlf_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn find_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(2).position(|w| w == b"\r\n")
}

fn percent_decode_path(input: &str) -> Option<String> {
    let mut bytes = input.bytes();
    let mut out = Vec::with_capacity(input.len());
    while let Some(b) = bytes.next() {
        if b != b'%' {
            out.push(b);
            continue;
        }
        let hi = char::from(bytes.next()?).to_digit(16)?;
        let lo = char::from(bytes.next()?).to_digit(16)?;
        let decoded = (hi * 16 + lo) as u8;
        // Reject encoded path separators or NUL bytes.
        if matches!(decoded, b'/' | b'\\' | b'\0') {
            return None;
        }
        out.push(decoded);
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod resync_tests {
    #[test]
    fn lag_frame_names_the_resync_event() {
        let frame = super::resync_frame();
        assert!(frame.starts_with("event: didactum:resync\n"), "{frame}");
    }

    #[tokio::test]
    async fn accept_loop_enforces_connection_semaphore_cap() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpStream;

        assert_eq!(super::MAX_CONNECTIONS, 128);
        let dir = std::env::temp_dir().join(format!(
            "didactum-headless-sem-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let state = std::sync::Arc::new(
            crate::state::AppState::init(crate::state::AppStateConfig {
                data_dir: dir.clone(),
                extra_app_origins: Vec::new(),
                external_server_url: None,
                external_server_api_key: None,
                local_engine_binary_override: None,
            })
            .await
            .expect("init AppState"),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let ctx = std::sync::Arc::new(super::ServerContext {
            state: std::sync::Arc::clone(&state),
            web_dist: dir.join("missing-web-dist"),
            stop: stop_rx.clone(),
        });
        let task = tokio::spawn(super::accept_loop_with_limit(listener, ctx, stop_rx, 2));

        let c1 = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let c2 = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;

        let mut c3 = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        c3.write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut rejected = Vec::new();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), c3.read_to_end(&mut rejected))
            .await
            .expect("capped headless connection must close promptly");
        assert!(
            rejected.is_empty(),
            "3rd headless connection past Semaphore limit must be dropped, got: {}",
            String::from_utf8_lossy(&rejected)
        );

        drop(c1);
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        let mut c4 = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        c4.write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut ok_buf = Vec::new();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), c4.read_to_end(&mut ok_buf))
            .await
            .expect("admitted headless response");
        assert!(
            String::from_utf8_lossy(&ok_buf).starts_with("HTTP/1.1 "),
            "expected HTTP response once permit freed, got: {}",
            String::from_utf8_lossy(&ok_buf)
        );

        drop(c2);
        let _ = stop_tx.send(true);
        let _ = task.await;
        state.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
