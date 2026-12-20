//! Strictly opt-in local MCP loopback control server.
//!
//! Security invariants:
//! - OFF by default unless `DIDACTUM_MCP=1` or `DIDACTUM_CONTROL_PORT=<port>` is set.
//! - Binds strictly to `127.0.0.1:<port>` (ephemeral port `0` when `DIDACTUM_MCP=1`).
//! - Requires `Authorization: Bearer <64-hex-char random token>` verified in constant time.
//! - Writes `<data_dir>/mcp-control.json` with mode `0600` (removed on shutdown).
//! - Refuses control mutations (`403 Forbidden`) when Kiosk Mode is active (and refuses kiosk
//!   mutations at all times) unless `DIDACTUM_MCP_ALLOW_KIOSK=1` is explicitly set.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use http::StatusCode;
use protocol::{ApiError, ErrorCode, SearchQuery, TutorStreamEvent};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;

use crate::commands;
use crate::kiosk::constant_time_eq;
use crate::state::{AppEvent, AppState};
use crate::telemetry::Consent;

pub const ENV_MCP_ENABLE: &str = "DIDACTUM_MCP";
pub const ENV_CONTROL_PORT: &str = "DIDACTUM_CONTROL_PORT";
pub const ENV_ALLOW_KIOSK: &str = "DIDACTUM_MCP_ALLOW_KIOSK";
pub const CONTROL_FILENAME: &str = "mcp-control.json";

const MAX_HEAD_BYTES: usize = 32 * 1024;
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
const HEAD_READ_TIMEOUT: Duration = Duration::from_secs(15);
const BODY_READ_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_CHAT_TIMEOUT_SECS: u64 = 90;
const MAX_CHAT_TIMEOUT_SECS: u64 = 300;
const DEFAULT_UI_EVAL_TIMEOUT_MS: u64 = 5_000;
const MAX_UI_EVAL_TIMEOUT_MS: u64 = 30_000;

/// Built-in viewport & DOM inspection script used by `POST /mcp/ui_eval` when no custom
/// expression/script is provided.
const DEFAULT_UI_INSPECT_SCRIPT: &str = r#"
const vw = window.innerWidth;
const vh = window.innerHeight;
const clipped = [];
const interactive = document.querySelectorAll('button, a, input, textarea, select, [role="button"], [role="tab"], [role="dialog"]');
for (const el of interactive) {
  const style = window.getComputedStyle(el);
  if (style.display === 'none' || style.visibility === 'hidden' || Number(style.opacity) === 0) continue;
  const r = el.getBoundingClientRect();
  if (r.width === 0 || r.height === 0) continue;
  if (r.left < -1 || r.top < -1 || r.right > vw + 1 || r.bottom > vh + 1) {
    clipped.push({
      tag: el.tagName.toLowerCase(),
      id: el.id || null,
      ariaLabel: el.getAttribute('aria-label'),
      text: (el.textContent || '').trim().slice(0, 60),
      rect: { x: Math.round(r.x), y: Math.round(r.y), width: Math.round(r.width), height: Math.round(r.height) }
    });
  }
}
const active = document.activeElement;
return {
  title: document.title,
  href: window.location.href,
  viewport: { width: vw, height: vh, devicePixelRatio: window.devicePixelRatio || 1 },
  scroll: {
    scrollWidth: document.documentElement.scrollWidth,
    scrollHeight: document.documentElement.scrollHeight,
    horizontalOverflow: document.documentElement.scrollWidth > vw + 1
  },
  interactiveCount: interactive.length,
  clippedCount: clipped.length,
  clipped: clipped.slice(0, 25),
  activeElement: active ? { tag: active.tagName.toLowerCase(), id: active.id || null, role: active.getAttribute('role') } : null
};
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlMode {
    Desktop,
    Headless,
}

impl ControlMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Headless => "headless",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpControlConfig {
    pub port: u16,
    pub mode: ControlMode,
    pub allow_kiosk: bool,
}

impl McpControlConfig {
    /// Parses opt-in configuration from process environment.
    ///
    /// Returns `None` unless `DIDACTUM_MCP=1` (or `"true"`) or a valid `DIDACTUM_CONTROL_PORT`
    /// is explicitly set.
    pub fn from_env(mode: ControlMode) -> Option<Self> {
        let port = if let Some(raw_port) = std::env::var_os(ENV_CONTROL_PORT) {
            let trimmed = raw_port.to_string_lossy().trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                match trimmed.parse::<u16>() {
                    Ok(p) => Some(p),
                    Err(_) => {
                        tracing::warn!(
                            value = %trimmed,
                            "ignoring invalid DIDACTUM_CONTROL_PORT; local MCP control stays disabled"
                        );
                        return None;
                    }
                }
            }
        } else {
            None
        };

        let port = match port {
            Some(p) => p,
            None => {
                let enabled = std::env::var(ENV_MCP_ENABLE)
                    .ok()
                    .map(|v| {
                        let s = v.trim();
                        s == "1" || s.eq_ignore_ascii_case("true")
                    })
                    .unwrap_or(false);
                if !enabled {
                    return None;
                }
                0
            }
        };

        let allow_kiosk = std::env::var(ENV_ALLOW_KIOSK)
            .ok()
            .map(|v| {
                let s = v.trim();
                s == "1" || s.eq_ignore_ascii_case("true")
            })
            .unwrap_or(false);

        Some(Self {
            port,
            mode,
            allow_kiosk,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ControlFileRecord {
    pub url: String,
    pub token: String,
    pub pid: u32,
    pub version: String,
    pub mode: String,
}

struct PendingUiEval {
    secret: String,
    tx: oneshot::Sender<Value>,
}

struct McpContext {
    state: Arc<AppState>,
    token: String,
    mode: ControlMode,
    allow_kiosk: bool,
    port: u16,
    desktop_handle: Option<tauri::AppHandle>,
    pending_evals: Mutex<HashMap<String, PendingUiEval>>,
}

/// Running loopback MCP control server. Removes `<data_dir>/mcp-control.json` on shutdown/drop.
pub struct McpControlServer {
    addr: SocketAddr,
    url: String,
    token: String,
    control_file: PathBuf,
    stop_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl McpControlServer {
    /// Spawns the loopback control server on `127.0.0.1:<config.port>` and writes
    /// `<state.data_dir>/mcp-control.json` with mode `0600`.
    pub async fn spawn(
        state: Arc<AppState>,
        config: McpControlConfig,
        desktop_handle: Option<tauri::AppHandle>,
    ) -> Result<Self, ApiError> {
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), config.port);
        let listener = TcpListener::bind(bind_addr).await.map_err(|e| {
            ApiError::internal(format!(
                "failed to bind local MCP control server on {bind_addr}: {e}"
            ))
        })?;
        let addr = listener.local_addr().map_err(|e| {
            ApiError::internal(format!("failed to read local MCP control address: {e}"))
        })?;
        let url = format!("http://127.0.0.1:{}", addr.port());
        let token = generate_bearer_token();

        let record = ControlFileRecord {
            url: url.clone(),
            token: token.clone(),
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            mode: config.mode.as_str().to_string(),
        };

        let control_file = state.data_dir.join(CONTROL_FILENAME);
        write_control_file(&control_file, &record)?;

        let (stop_tx, stop_rx) = watch::channel(false);
        let ctx = Arc::new(McpContext {
            state,
            token: token.clone(),
            mode: config.mode,
            allow_kiosk: config.allow_kiosk,
            port: addr.port(),
            desktop_handle,
            pending_evals: Mutex::new(HashMap::new()),
        });

        tracing::info!(
            url = %url,
            mode = config.mode.as_str(),
            control_file = %control_file.display(),
            allow_kiosk = config.allow_kiosk,
            "local MCP control server listening on loopback"
        );

        let task = tokio::spawn(accept_loop(listener, ctx, stop_rx));
        Ok(Self {
            addr,
            url,
            token,
            control_file,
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

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn control_file(&self) -> &Path {
        &self.control_file
    }

    pub async fn shutdown(mut self) {
        let _ = self.stop_tx.send(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
        remove_control_file_if_owned(&self.control_file, &self.token);
    }
}

impl Drop for McpControlServer {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(true);
        if let Some(task) = self.task.take() {
            task.abort();
        }
        remove_control_file_if_owned(&self.control_file, &self.token);
    }
}

fn generate_bearer_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn write_control_file(path: &Path, record: &ControlFileRecord) -> Result<(), ApiError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            ApiError::internal(format!(
                "failed to create directory for MCP control file {}: {e}",
                parent.display()
            ))
        })?;
    }

    let payload = serde_json::to_vec_pretty(record)
        .map_err(|e| ApiError::internal(format!("failed to serialize MCP control record: {e}")))?;

    let tmp_name = format!(
        ".{CONTROL_FILENAME}.{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let tmp_path = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(tmp_name);

    write_file_0600(&tmp_path, &payload).map_err(|e| {
        ApiError::internal(format!(
            "failed to write MCP control file {}: {e}",
            tmp_path.display()
        ))
    })?;

    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(ApiError::internal(format!(
            "failed to publish MCP control file {}: {e}",
            path.display()
        )));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }

    Ok(())
}

fn write_file_0600(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(data)?;
    file.sync_all()?;
    Ok(())
}

fn remove_control_file_if_owned(path: &Path, expected_token: &str) {
    let Ok(raw) = std::fs::read(path) else {
        return;
    };
    let owned = serde_json::from_slice::<ControlFileRecord>(&raw)
        .map(|rec| constant_time_eq(rec.token.as_bytes(), expected_token.as_bytes()))
        .unwrap_or(false);
    if owned {
        let _ = std::fs::remove_file(path);
    }
}

/// Commands that strictly read state and never mutate app/learner/kiosk configuration.
pub fn is_read_only_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "get_app_info"
            | "get_settings"
            | "omlx_status"
            | "omlx_models"
            | "agy_status"
            | "claude_status"
            | "app_update_status"
            | "kiosk_status"
            | "profiles_list"
            | "get_learner_profile"
            | "list_subjects_tree"
            | "syllabus_list"
            | "syllabus_get_active"
            | "get_syllabus_coverage"
            | "get_exam_readiness"
            | "list_explainers"
            | "list_recently_deleted"
            | "get_explainer"
            | "list_concept_graph"
            | "list_retrievability"
            | "weakest_prerequisite"
            | "search_library"
            | "list_due_flashcards"
            | "pre_exam_sprint"
            | "list_practice_candidates"
            | "list_open_misconceptions"
            | "forge_trap_exam"
            | "get_study_stats"
            | "list_conversations"
            | "list_messages"
    )
}

/// Kiosk control mutations require explicit `DIDACTUM_MCP_ALLOW_KIOSK=1` even before locking.
fn is_kiosk_mutation_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "kiosk_set_password" | "kiosk_set_auto_enter" | "kiosk_enable" | "kiosk_disable"
    )
}

/* ---------------- HTTP transport ---------------- */

async fn accept_loop(
    listener: TcpListener,
    ctx: Arc<McpContext>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let mut conns = JoinSet::new();
    loop {
        tokio::select! {
            _ = stop_rx.changed() => break,
            Some(_) = conns.join_next(), if !conns.is_empty() => {}
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let _ = stream.set_nodelay(true);
                    let conn_ctx = Arc::clone(&ctx);
                    conns.spawn(async move {
                        serve_connection(stream, conn_ctx).await;
                    });
                }
                Err(err) => {
                    tracing::warn!(error = %err, "mcp_control accept error");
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
    query: Option<String>,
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

    fn query_param(&self, key: &str) -> Option<&str> {
        let query = self.query.as_deref()?;
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == key {
                    return Some(v);
                }
            }
        }
        None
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

async fn serve_connection(mut stream: TcpStream, ctx: Arc<McpContext>) {
    let mut leftover = Vec::new();
    loop {
        let req = match read_request(&mut stream, &mut leftover).await {
            Ok(req) => req,
            Err(ReadError::Closed) => break,
            Err(ReadError::BadRequest(msg)) => {
                let resp = api_error_response(ApiError::bad_request(msg));
                let _ = write_response(&mut stream, &resp, false).await;
                break;
            }
            Err(ReadError::PayloadTooLarge) => {
                let resp = api_error_response(ApiError::new(
                    ErrorCode::PayloadTooLarge,
                    "request body exceeds size limit",
                ));
                let _ = write_response(&mut stream, &resp, false).await;
                break;
            }
        };

        let keep_alive = req.keep_alive;
        let resp = route_request(req, &ctx).await;
        if write_response(&mut stream, &resp, keep_alive).await.is_err() {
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

    let (path, query) = match raw_target.split_once('?') {
        Some((p, q)) => (p.to_string(), Some(q.to_string())),
        None => (raw_target.to_string(), None),
    };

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
        if content_length > MAX_BODY_BYTES {
            return Err(ReadError::PayloadTooLarge);
        }
        read_exact_body(stream, buf, content_length).await?
    } else {
        Vec::new()
    };

    Ok(ParsedRequest {
        method,
        path,
        query,
        headers,
        body,
        keep_alive,
    })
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
            if buf.len() >= 2 && &buf[..2] == b"\r\n" {
                buf.drain(..2);
            }
            break;
        }
        if out.len().saturating_add(chunk_len) > MAX_BODY_BYTES {
            return Err(ReadError::PayloadTooLarge);
        }
        let chunk = read_exact_body(stream, buf, chunk_len + 2).await?;
        out.extend_from_slice(&chunk[..chunk_len]);
    }
    Ok(out)
}

async fn write_response(
    stream: &mut TcpStream,
    resp: &HttpResponse,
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
    if !resp.body.is_empty() {
        stream.write_all(&resp.body).await?;
    }
    stream.flush().await
}

fn find_crlf_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn find_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(2).position(|w| w == b"\r\n")
}

/* ---------------- routing & handlers ---------------- */

fn verify_bearer(req: &ParsedRequest, expected_token: &str) -> bool {
    let Some(auth) = req.header("authorization") else {
        return false;
    };
    let mut parts = auth.trim().splitn(2, ' ');
    let Some(scheme) = parts.next() else {
        return false;
    };
    let Some(presented) = parts.next() else {
        return false;
    };
    scheme.eq_ignore_ascii_case("bearer")
        && constant_time_eq(presented.trim().as_bytes(), expected_token.as_bytes())
}

fn enforce_kiosk_guard(ctx: &McpContext, is_kiosk_mutation: bool) -> Result<(), HttpResponse> {
    if ctx.allow_kiosk {
        return Ok(());
    }
    if is_kiosk_mutation {
        return Err(json_response(
            StatusCode::FORBIDDEN,
            &json!({
                "code": "FORBIDDEN",
                "message": "Kiosk mutations require DIDACTUM_MCP_ALLOW_KIOSK=1"
            }),
        ));
    }
    if ctx.state.kiosk.is_active() {
        return Err(json_response(
            StatusCode::FORBIDDEN,
            &json!({
                "code": "FORBIDDEN",
                "message": "Kiosk Mode is active; control mutations are refused unless DIDACTUM_MCP_ALLOW_KIOSK=1"
            }),
        ));
    }
    Ok(())
}

async fn route_request(req: ParsedRequest, ctx: &Arc<McpContext>) -> HttpResponse {
    // One-shot callback from the attached desktop WebView (authenticated by per-eval secret,
    // never exposing the master Bearer token inside WebView JS).
    if let Some(eval_id) = req.path.strip_prefix("/mcp/ui_eval_callback/") {
        if req.method == "OPTIONS" {
            return HttpResponse::new(StatusCode::NO_CONTENT, Vec::new())
                .header("Access-Control-Allow-Origin", "*")
                .header("Access-Control-Allow-Methods", "POST, OPTIONS")
                .header("Access-Control-Allow-Headers", "Content-Type");
        }
        if req.method != "POST" {
            return json_response(
                StatusCode::METHOD_NOT_ALLOWED,
                &json!({ "code": "METHOD_NOT_ALLOWED", "message": "POST required" }),
            );
        }
        return handle_ui_eval_callback(ctx, eval_id.trim_matches('/'), &req.body);
    }

    // All other endpoints require the Bearer token.
    if !verify_bearer(&req, &ctx.token) {
        return json_response(
            StatusCode::UNAUTHORIZED,
            &json!({
                "code": "UNAUTHORIZED",
                "message": "missing or invalid bearer token"
            }),
        );
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/mcp/state") => handle_state(ctx).await,
        ("GET", "/mcp/telemetry") => handle_telemetry(ctx, &req),
        ("POST", "/mcp/chat_turn") => handle_chat_turn(ctx, &req.body).await,
        ("POST", "/mcp/airdrop_drop") => handle_airdrop_drop(ctx, &req.body).await,
        ("POST", "/mcp/ui_eval") => handle_ui_eval(ctx, &req.body).await,
        ("POST", path) if path.starts_with("/mcp/cmd/") => {
            let cmd_name = path.trim_start_matches("/mcp/cmd/").trim_matches('/');
            handle_cmd(ctx, cmd_name, &req.body).await
        }
        _ => json_response(
            StatusCode::NOT_FOUND,
            &json!({
                "code": "NOT_FOUND",
                "message": format!("unknown MCP route {} {}", req.method, req.path)
            }),
        ),
    }
}

async fn handle_state(ctx: &Arc<McpContext>) -> HttpResponse {
    let settings = match ctx.state.get_settings() {
        Ok(s) => s,
        Err(err) => return api_error_response(err),
    };
    let kiosk = match ctx.state.kiosk.status(&ctx.state.machine_db) {
        Ok(k) => k,
        Err(err) => return api_error_response(err),
    };
    let profiles = ctx.state.list_profiles();
    let active_profile = profiles
        .profiles
        .iter()
        .find(|p| p.id == profiles.active_profile_id)
        .cloned();
    let db = ctx.state.db();
    let conversations_count = db.list_conversations(None).map(|v| v.len()).unwrap_or(0);
    let explainers_count = db
        .list_explainers(&SearchQuery::default())
        .map(|v| v.len())
        .unwrap_or(0);
    let omlx_status = ctx.state.omlx.status();
    let update_status = ctx.state.updater.status();
    let window = desktop_window_geometry(ctx.desktop_handle.as_ref());

    json_response(
        StatusCode::OK,
        &json!({
            "version": env!("CARGO_PKG_VERSION"),
            "mode": ctx.mode.as_str(),
            "pid": std::process::id(),
            "dataDir": ctx.state.data_dir.display().to_string(),
            "activeProfile": active_profile,
            "activeProfileId": profiles.active_profile_id,
            "profilesCount": profiles.profiles.len(),
            "locale": ctx.state.showings.locale().code,
            "kiosk": kiosk,
            "offlineMode": settings.offline_mode,
            "telemetryEnabled": settings.telemetry_enabled,
            "updateStatus": update_status,
            "engine": {
                "provider": settings.engine_provider,
                "activeModel": settings.active_model,
                "agyModel": settings.agy_model,
                "agyEffort": settings.agy_effort,
                "omlxRunning": omlx_status.running,
                "omlxActiveModel": omlx_status.active_model,
            },
            "conversationsCount": conversations_count,
            "explainersCount": explainers_count,
            "window": window,
        }),
    )
}

fn desktop_window_geometry(handle: Option<&tauri::AppHandle>) -> Value {
    use tauri::Manager;
    let Some(app) = handle else {
        return Value::Null;
    };
    let Some(win) = app
        .get_webview_window("main")
        .or_else(|| app.webview_windows().into_values().next())
    else {
        return Value::Null;
    };
    let scale_factor = win.scale_factor().unwrap_or(1.0);
    let pos = win
        .outer_position()
        .ok()
        .map(|p| p.to_logical::<f64>(scale_factor));
    let size = win
        .inner_size()
        .ok()
        .map(|s| s.to_logical::<f64>(scale_factor));
    match (pos, size) {
        (Some(p), Some(s)) => json!({
            "x": p.x,
            "y": p.y,
            "width": s.width,
            "height": s.height,
            "scale_factor": scale_factor,
        }),
        _ => Value::Null,
    }
}

async fn handle_cmd(ctx: &Arc<McpContext>, cmd_name: &str, body: &[u8]) -> HttpResponse {
    if cmd_name.is_empty() {
        return api_error_response(ApiError::bad_request("missing command name"));
    }
    if !is_read_only_command(cmd_name) {
        if let Err(resp) = enforce_kiosk_guard(ctx, is_kiosk_mutation_command(cmd_name)) {
            return resp;
        }
    }
    let args = match parse_json_body_or_empty(body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match commands::dispatch_command(&ctx.state, cmd_name, args).await {
        Ok(val) => json_response(StatusCode::OK, &val),
        Err(err) => api_error_response(err),
    }
}

async fn handle_chat_turn(ctx: &Arc<McpContext>, body: &[u8]) -> HttpResponse {
    if let Err(resp) = enforce_kiosk_guard(ctx, false) {
        return resp;
    }
    let args = match parse_json_body_or_empty(body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    let content = args
        .get("message")
        .or_else(|| args.get("content"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let attachment_ids: Vec<String> = args
        .get("attachmentIds")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    if content.trim().is_empty() && attachment_ids.is_empty() {
        return api_error_response(ApiError::bad_request(
            "chat_turn requires non-empty 'message' (or 'content') or 'attachmentIds'",
        ));
    }

    let timeout_secs = args
        .get("timeoutSecs")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_CHAT_TIMEOUT_SECS)
        .clamp(1, MAX_CHAT_TIMEOUT_SECS);

    let started = Instant::now();
    let conversation_id = match args
        .get("conversationId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => id.to_string(),
        None => match commands::dispatch_command(&ctx.state, "create_conversation", json!({})).await
        {
            Ok(conv) => match conv.get("id").and_then(Value::as_str) {
                Some(id) => id.to_string(),
                None => {
                    return api_error_response(ApiError::internal(
                        "create_conversation did not return an id",
                    ));
                }
            },
            Err(err) => return api_error_response(err),
        },
    };

    // Subscribe BEFORE dispatching so fast replies/errors are never missed.
    let mut rx = ctx.state.event_tx.subscribe();
    let send_args = json!({
        "conversationId": conversation_id,
        "content": content,
        "attachmentIds": attachment_ids,
        "activeExplainerId": args.get("activeExplainerId").cloned().unwrap_or(Value::Null),
    });

    if let Err(err) = commands::dispatch_command(&ctx.state, "send_chat_message", send_args).await {
        return json_response(
            StatusCode::OK,
            &json!({
                "ok": false,
                "conversationId": conversation_id,
                "text": "",
                "error": err.message,
                "explainerIds": [],
                "elapsedMs": started.elapsed().as_millis() as u64,
            }),
        );
    }

    let mut text = String::new();
    let mut explainer_ids: Vec<String> = Vec::new();
    let mut error: Option<String> = None;
    let mut ok = false;

    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let _ = commands::dispatch_command(
                &ctx.state,
                "stop_chat_generation",
                json!({ "conversationId": conversation_id }),
            )
            .await;
            error = Some(format!("chat turn timed out after {timeout_secs}s"));
            break;
        }
        match timeout(remaining, rx.recv()).await {
            Ok(Ok(AppEvent::TutorEvent(ev))) => match ev {
                TutorStreamEvent::TextDelta {
                    conversation_id: cid,
                    delta,
                } if cid == conversation_id => {
                    text.push_str(&delta);
                }
                TutorStreamEvent::ExplainerUpdated {
                    conversation_id: cid,
                    explainer_id,
                    ..
                } if cid == conversation_id => {
                    if !explainer_ids.contains(&explainer_id) {
                        explainer_ids.push(explainer_id);
                    }
                }
                TutorStreamEvent::Done {
                    conversation_id: cid,
                    ..
                } if cid == conversation_id => {
                    if text.is_empty() {
                        if let Ok(msgs) = ctx.state.db().list_messages(&conversation_id) {
                            if let Some(last) = msgs.iter().rev().find(|m| m.role == "assistant") {
                                text = last.content.clone();
                            }
                        }
                    }
                    ok = true;
                    break;
                }
                TutorStreamEvent::Error {
                    conversation_id: cid,
                    message,
                } if cid == conversation_id => {
                    error = Some(message);
                    ok = false;
                    break;
                }
                _ => {}
            },
            Ok(Ok(_)) => {}
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                error = Some("event bus closed before tutor turn finished".to_string());
                break;
            }
            Err(_) => {
                let _ = commands::dispatch_command(
                    &ctx.state,
                    "stop_chat_generation",
                    json!({ "conversationId": conversation_id }),
                )
                .await;
                error = Some(format!("chat turn timed out after {timeout_secs}s"));
                break;
            }
        }
    }

    json_response(
        StatusCode::OK,
        &json!({
            "ok": ok,
            "conversationId": conversation_id,
            "text": text,
            "error": error,
            "explainerIds": explainer_ids,
            "elapsedMs": started.elapsed().as_millis() as u64,
        }),
    )
}

fn handle_telemetry(ctx: &Arc<McpContext>, req: &ParsedRequest) -> HttpResponse {
    let limit = req
        .query_param("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(100)
        .clamp(1, 500);

    let consent = Consent::read(&ctx.state.machine_db);
    let events_rows = match ctx.state.machine_db.peek_telemetry(limit) {
        Ok(rows) => rows,
        Err(err) => return api_error_response(ApiError::from(err)),
    };
    let diag_rows = match ctx.state.machine_db.peek_diagnostics(limit) {
        Ok(rows) => rows,
        Err(err) => return api_error_response(ApiError::from(err)),
    };
    let events_count = ctx.state.machine_db.telemetry_queue_len().unwrap_or(0);
    let diagnostics_count = ctx.state.machine_db.diagnostics_len().unwrap_or(0);

    let map_row = |row: db::TelemetryRow| {
        let payload = serde_json::from_str::<Value>(&row.payload_json)
            .unwrap_or_else(|_| Value::String(row.payload_json.clone()));
        json!({
            "id": row.id,
            "eventType": row.event_type,
            "createdAt": row.created_at,
            "payload": payload,
        })
    };

    let events: Vec<Value> = events_rows.into_iter().map(map_row).collect();
    let diagnostics: Vec<Value> = diag_rows.into_iter().map(map_row).collect();

    json_response(
        StatusCode::OK,
        &json!({
            "consent": {
                "enabled": consent.enabled,
                "offlineMode": consent.offline_mode,
                "maySend": consent.may_send(),
            },
            "eventsCount": events_count,
            "diagnosticsCount": diagnostics_count,
            "events": events,
            "diagnostics": diagnostics,
        }),
    )
}

async fn handle_airdrop_drop(ctx: &Arc<McpContext>, body: &[u8]) -> HttpResponse {
    if let Err(resp) = enforce_kiosk_guard(ctx, false) {
        return resp;
    }
    let args = match parse_json_body_or_empty(body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let Some(path_str) = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return api_error_response(ApiError::bad_request("missing required string field 'path'"));
    };

    let reg_state = Arc::clone(&ctx.state);
    let reg_path = PathBuf::from(path_str);
    let received = match tokio::task::spawn_blocking(move || reg_state.airdrop.register(&reg_path))
        .await
    {
        Ok(Ok(r)) => r,
        Ok(Err(msg)) => return api_error_response(ApiError::bad_request(msg)),
        Err(err) => {
            return api_error_response(ApiError::internal(format!(
                "airdrop register task failed: {err}"
            )))
        }
    };
    ctx.state.emit(received.event());

    let ingest = args.get("ingest").and_then(Value::as_bool).unwrap_or(true);
    let received_json = json!({
        "id": received.id,
        "path": received.path.display().to_string(),
        "filename": received.filename,
        "sizeBytes": received.size_bytes,
        "kind": received.kind,
        "viaAirdrop": received.via_airdrop,
        "title": received.title,
    });

    if !ingest {
        return json_response(
            StatusCode::OK,
            &json!({
                "received": received_json,
                "attachment": Value::Null,
            }),
        );
    }

    let ingest_args = json!({
        "path": received.path.display().to_string(),
        "conversationId": args.get("conversationId").cloned().unwrap_or(Value::Null),
    });
    match commands::dispatch_command(&ctx.state, "ingest_airdrop_file", ingest_args).await {
        Ok(attachment) => json_response(
            StatusCode::OK,
            &json!({
                "received": received_json,
                "attachment": attachment,
            }),
        ),
        Err(err) => api_error_response(err),
    }
}

async fn handle_ui_eval(ctx: &Arc<McpContext>, body: &[u8]) -> HttpResponse {
    if let Err(resp) = enforce_kiosk_guard(ctx, false) {
        return resp;
    }
    let Some(app) = ctx.desktop_handle.as_ref() else {
        return json_response(
            StatusCode::NOT_IMPLEMENTED,
            &json!({
                "code": "NOT_IMPLEMENTED",
                "message": "ui_eval is unavailable in headless mode; attach to the desktop Didactum app"
            }),
        );
    };

    let args = match parse_json_body_or_empty(body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    let timeout_ms = args
        .get("timeoutMs")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_UI_EVAL_TIMEOUT_MS)
        .clamp(250, MAX_UI_EVAL_TIMEOUT_MS);

    let eval_body = if let Some(expr) = args
        .get("expression")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        format!("return ({expr});")
    } else if let Some(script) = args
        .get("script")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        script.to_string()
    } else {
        DEFAULT_UI_INSPECT_SCRIPT.to_string()
    };

    use tauri::Manager;
    let Some(window) = app
        .get_webview_window("main")
        .or_else(|| app.webview_windows().into_values().next())
    else {
        return json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({
                "code": "UNAVAILABLE",
                "message": "main desktop WebView window is not available"
            }),
        );
    };

    let eval_id = uuid::Uuid::new_v4().simple().to_string();
    let mut secret_bytes = [0u8; 16];
    OsRng.fill_bytes(&mut secret_bytes);
    let eval_secret = hex::encode(secret_bytes);

    let (tx, rx) = oneshot::channel::<Value>();
    {
        let mut pending = ctx
            .pending_evals
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        pending.insert(
            eval_id.clone(),
            PendingUiEval {
                secret: eval_secret.clone(),
                tx,
            },
        );
    }

    let callback_url = format!(
        "http://127.0.0.1:{}/mcp/ui_eval_callback/{eval_id}",
        ctx.port
    );
    let js = format!(
        r#"(async () => {{
  let __didactumRes;
  try {{
    const __val = await (async () => {{ {eval_body} }})();
    __didactumRes = {{ ok: true, value: __val === undefined ? null : __val }};
  }} catch (err) {{
    __didactumRes = {{ ok: false, error: String(err && err.stack ? err.stack : err) }};
  }}
  try {{
    await fetch({callback_url:?}, {{
      method: "POST",
      headers: {{ "Content-Type": "text/plain" }},
      body: JSON.stringify({{ secret: {eval_secret:?}, result: __didactumRes }})
    }});
  }} catch (_) {{}}
}})();"#,
    );

    if let Err(err) = window.eval(&js) {
        ctx.pending_evals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&eval_id);
        return json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({
                "code": "INTERNAL",
                "message": format!("failed to evaluate script in WebView: {err}")
            }),
        );
    }

    match timeout(Duration::from_millis(timeout_ms), rx).await {
        Ok(Ok(result)) => json_response(StatusCode::OK, &result),
        Ok(Err(_)) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({
                "code": "INTERNAL",
                "message": "ui_eval callback channel closed"
            }),
        ),
        Err(_) => {
            ctx.pending_evals
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&eval_id);
            json_response(
                StatusCode::GATEWAY_TIMEOUT,
                &json!({
                    "code": "TIMEOUT",
                    "message": format!("ui_eval timed out after {timeout_ms}ms")
                }),
            )
        }
    }
}

fn handle_ui_eval_callback(ctx: &Arc<McpContext>, eval_id: &str, body: &[u8]) -> HttpResponse {
    let Ok(envelope) = serde_json::from_slice::<Value>(body) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({ "code": "BAD_REQUEST", "message": "invalid callback JSON" }),
        )
        .header("Access-Control-Allow-Origin", "*");
    };
    let Some(presented_secret) = envelope.get("secret").and_then(Value::as_str) else {
        return json_response(
            StatusCode::UNAUTHORIZED,
            &json!({ "code": "UNAUTHORIZED", "message": "missing eval secret" }),
        )
        .header("Access-Control-Allow-Origin", "*");
    };

    let sender = {
        let mut pending = ctx
            .pending_evals
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match pending.get(eval_id) {
            Some(entry)
                if constant_time_eq(presented_secret.as_bytes(), entry.secret.as_bytes()) =>
            {
                pending.remove(eval_id).map(|e| e.tx)
            }
            _ => None,
        }
    };

    let Some(tx) = sender else {
        return json_response(
            StatusCode::UNAUTHORIZED,
            &json!({ "code": "UNAUTHORIZED", "message": "unknown eval id or secret" }),
        )
        .header("Access-Control-Allow-Origin", "*");
    };

    let result = envelope.get("result").cloned().unwrap_or(Value::Null);
    let _ = tx.send(result);
    json_response(StatusCode::OK, &json!({ "ok": true }))
        .header("Access-Control-Allow-Origin", "*")
}

fn parse_json_body_or_empty(body: &[u8]) -> Result<Value, HttpResponse> {
    if body.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice::<Value>(body).map_err(|err| {
        api_error_response(ApiError::bad_request(format!(
            "invalid JSON request body: {err}"
        )))
    })
}

fn json_response(status: StatusCode, value: &impl Serialize) -> HttpResponse {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    HttpResponse::new(status, body).header("Content-Type", "application/json; charset=utf-8")
}

fn api_error_response(err: ApiError) -> HttpResponse {
    let status = match err.code {
        ErrorCode::BadRequest => StatusCode::BAD_REQUEST,
        ErrorCode::Forbidden => StatusCode::FORBIDDEN,
        ErrorCode::NotFound => StatusCode::NOT_FOUND,
        ErrorCode::Conflict => StatusCode::CONFLICT,
        ErrorCode::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        ErrorCode::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    json_response(status, &err)
}
