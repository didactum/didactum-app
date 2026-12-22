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
pub const ENV_CONTROL_SOCK_REQUIREMENT: &str = "DIDACTUM_CONTROL_SOCK_REQUIREMENT";
pub const ENV_CONTROL_SOCK_CDHASHES: &str = "DIDACTUM_CONTROL_SOCK_CDHASHES";
pub const CONTROL_FILENAME: &str = protocol::control::CONTROL_FILENAME;
pub const CONTROL_SOCK_NAME: &str = protocol::control::CONTROL_SOCK_NAME;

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

/// Commands that strictly read state or perform live tutoring (`tutor:live`) without mutating
/// app, learner profile, settings, or kiosk administration configuration.
pub fn is_read_only_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "get_app_info"
            | "get_settings"
            | "omlx_status"
            | "omlx_models"
            | "agy_status"
            | "claude_status"
            | "engines_status"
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
            | "get_study_digest"
            | "list_conversations"
            | "list_messages"
            | "list_attachments"
            | "get_source_work"
            | "list_explainer_sources"
            | "cast_status"
            | "cast_sight_status"
            | "cast_speech_status"
            | "stage_rpc"
            | "stage_pulse"
            | "sheet_express"
            | "sheet_look"
            | "sheet_find"
            | "sheet_read"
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

/* ---------------- Zero-config Unix-domain socket (control.sock) ---------------- */

/// Configuration for the default-on local Unix-domain socket (`<data_dir>/control.sock`).
#[derive(Debug, Clone)]
pub struct ControlSockConfig {
    pub socket_path: PathBuf,
    pub policy: didactum_mcp::peer_auth::PeerAuthPolicy,
    pub scopes: didactum_mcp::scopes::ScopeSet,
    pub allow_kiosk: bool,
}

impl ControlSockConfig {
    /// Default desktop launch config: listens at `<data_dir>/control.sock` in `tutor:live` scope
    /// with macOS `LOCAL_PEERTOKEN` + `SecCodeCopyGuestWithAttributes` + `SecCodeCheckValidity`
    /// peer authentication.
    pub fn default_tutor_live(data_dir: &Path) -> Self {
        Self {
            socket_path: data_dir.join(CONTROL_SOCK_NAME),
            policy: default_control_sock_policy(),
            scopes: didactum_mcp::scopes::ScopeSet::tutor_only(),
            allow_kiosk: false,
        }
    }
}

/// Resolves the macOS peer authentication policy for `control.sock`.
///
/// Honors optional `DIDACTUM_CONTROL_SOCK_REQUIREMENT` (macOS code-signing requirement string)
/// and `DIDACTUM_CONTROL_SOCK_CDHASHES` (comma-separated lowercase hex dev cdhashes). Defaults
/// to `PeerAuthPolicy::SameUserStrictValid` (`getpeereid` + `LOCAL_PEERTOKEN` `audit_token_t` +
/// `SecCodeCopyGuestWithAttributes` + `SecCodeCheckValidity(kSecCSStrictValidate)`).
pub fn default_control_sock_policy() -> didactum_mcp::peer_auth::PeerAuthPolicy {
    let req = std::env::var(ENV_CONTROL_SOCK_REQUIREMENT)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let cdhashes: Vec<String> = std::env::var(ENV_CONTROL_SOCK_CDHASHES)
        .ok()
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    match (req, cdhashes.is_empty()) {
        (Some(requirement), true) => didactum_mcp::peer_auth::PeerAuthPolicy::Requirement(requirement),
        (Some(requirement), false) => {
            didactum_mcp::peer_auth::PeerAuthPolicy::RequirementOrDevCdHash {
                requirement,
                allowed_cdhashes: cdhashes,
            }
        }
        (None, false) => didactum_mcp::peer_auth::PeerAuthPolicy::AllowedCdHashes(cdhashes),
        (None, true) => didactum_mcp::peer_auth::PeerAuthPolicy::SameUserStrictValid,
    }
}

struct ControlSockContext {
    state: Arc<AppState>,
    scopes: didactum_mcp::scopes::ScopeSet,
    allow_kiosk: bool,
    desktop_handle: Option<tauri::AppHandle>,
    known_sheets: Mutex<Vec<String>>,
    recent_forms: Mutex<sheet_log::FormHistory>,
    conversation_id: Mutex<Option<String>>,
}

/// Ensures the active MCP session has a persistent conversation row so its artifacts have a trail
/// and a lesson arc (Ruling 13).
fn ensure_mcp_conversation(ctx: &ControlSockContext) -> Result<String, String> {
    let db = ctx.state.db();
    {
        let guard = ctx
            .conversation_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = guard.as_deref() {
            if db.get_conversation(existing).is_ok() {
                return Ok(existing.to_string());
            }
        }
    }
    let created = db
        .create_conversation("MCP Tutoring Session", None, None)
        .map_err(|e| format!("failed to create MCP conversation: {e}"))?;
    let mut guard = ctx
        .conversation_id
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    *guard = Some(created.id.clone());
    Ok(created.id)
}

/// Running zero-config Unix-domain socket control server (`control.sock`).
/// Enforces `0700` parent dir, `0600` socket mode, macOS peer code-signature auth on every
/// connection, `tutor:live` scope by default, and removes `control.sock` on shutdown/drop.
pub struct ControlSockServer {
    socket_path: PathBuf,
    stop_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl ControlSockServer {
    pub async fn spawn(
        state: Arc<AppState>,
        config: ControlSockConfig,
        desktop_handle: Option<tauri::AppHandle>,
    ) -> Result<Self, ApiError> {
        let socket_path = config.socket_path.clone();
        let listener = didactum_mcp::ipc::ControlSockListener::bind(
            socket_path.clone(),
            config.policy,
        )
        .map_err(|e| {
            ApiError::internal(format!(
                "failed to bind control.sock at {}: {e}",
                socket_path.display()
            ))
        })?;

        let (stop_tx, stop_rx) = watch::channel(false);
        let ctx = Arc::new(ControlSockContext {
            state,
            scopes: config.scopes,
            allow_kiosk: config.allow_kiosk,
            desktop_handle,
            known_sheets: Mutex::new(Vec::new()),
            recent_forms: Mutex::new(sheet_log::FormHistory::new()),
            conversation_id: Mutex::new(None),
        });

        tracing::info!(
            socket = %socket_path.display(),
            tutor = ctx.scopes.has_tutor(),
            app_control = ctx.scopes.has_app_control(),
            kiosk_admin = ctx.scopes.has_kiosk_admin(),
            "zero-config control.sock listener active"
        );

        let task = tokio::spawn(control_sock_accept_loop(listener, ctx, stop_rx));
        Ok(Self {
            socket_path,
            stop_tx,
            task: Some(task),
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub async fn shutdown(mut self) {
        let _ = self.stop_tx.send(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl Drop for ControlSockServer {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(true);
        if let Some(task) = self.task.take() {
            task.abort();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

async fn control_sock_accept_loop(
    listener: didactum_mcp::ipc::ControlSockListener,
    ctx: Arc<ControlSockContext>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let mut conns = JoinSet::new();
    loop {
        tokio::select! {
            _ = stop_rx.changed() => break,
            Some(_) = conns.join_next(), if !conns.is_empty() => {}
            accepted = listener.accept_verified() => match accepted {
                Ok((stream, peer)) => {
                    tracing::debug!(
                        pid = peer.pid,
                        euid = peer.euid,
                        identifier = peer.identifier.as_deref().unwrap_or("<none>"),
                        "accepted verified control.sock peer"
                    );
                    let conn_ctx = Arc::clone(&ctx);
                    conns.spawn(async move {
                        serve_control_sock_conn(stream, conn_ctx).await;
                    });
                }
                Err(didactum_mcp::ipc::IpcError::PeerAuth(err)) => {
                    tracing::warn!(error = %err, "rejected unauthenticated control.sock peer");
                }
                Err(err) => {
                    tracing::warn!(error = %err, "control.sock accept error");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }
    conns.shutdown().await;
    // `listener` drops here and removes `control.sock`.
}

async fn serve_control_sock_conn(
    stream: tokio::net::UnixStream,
    ctx: Arc<ControlSockContext>,
) {
    use tokio::io::{AsyncBufReadExt, BufReader};

    let (reader, mut writer) = stream.into_split();
    let mut buf_reader = BufReader::new(reader);
    let mut line = String::new();
    let read_res = timeout(BODY_READ_TIMEOUT, buf_reader.read_line(&mut line)).await;
    let n = match read_res {
        Ok(Ok(n)) => n,
        _ => return,
    };
    if n == 0 || n > MAX_BODY_BYTES {
        return;
    }

    let response = match serde_json::from_str::<didactum_mcp::ipc::ControlRpcRequest>(line.trim()) {
        Ok(req) => dispatch_control_sock_rpc(&ctx, req).await,
        Err(e) => didactum_mcp::ipc::ControlRpcResponse::err(format!(
            "invalid control.sock request JSON: {e}"
        )),
    };

    if let Ok(encoded) = serde_json::to_string(&response) {
        let _ = writer.write_all(encoded.as_bytes()).await;
        let _ = writer.write_all(b"\n").await;
        let _ = writer.flush().await;
    }
}

struct LiveSheetStageHost<'a> {
    state: &'a AppState,
    deltas: Vec<stage::StageDelta>,
    bet_gate: bool,
}

impl stage::StageHost for LiveSheetStageHost<'_> {
    fn deliver(&mut self, delta: &stage::StageDelta) {
        if delta
            .ops
            .iter()
            .any(|op| matches!(op, stage::Op::Gate { .. } | stage::Op::Mark { hidden: true, .. }))
        {
            self.bet_gate = true;
        }
        self.deltas.push(delta.clone());
        if let Ok(json_delta) = serde_json::to_value(delta) {
            self.state.emit(AppEvent::StageRpcOps {
                delta: json_delta,
                bet_gate: self.bet_gate,
            });
        }
    }

    fn film(&mut self, session: &stage::Session, beat: Option<u32>) -> Option<String> {
        didactum_mcp::eyes::render_filmstrip_png_b64(session, beat)
    }
}

/// Shared `sheet_express` implementation used by both `control.sock` (`express`) and
/// `dispatch_command("sheet_express", ...)`. Runs Class-B `crates/truth` pre-flight verification
/// before committing any ops to `state.stages`.
pub(crate) fn exec_sheet_express(
    state: &Arc<AppState>,
    args: didactum_mcp::tools::ExpressArgs,
) -> Result<didactum_mcp::backend::ExpressOutcome, ApiError> {
    args.validate().map_err(ApiError::bad_request)?;

    if args.edit != didactum_mcp::tools::ExpressEdit::Remove {
        let truth_errors = didactum_mcp::backend::verify_stage_source_truth(&args.source);
        if !truth_errors.is_empty() {
            let sheet_id = args.id.clone().unwrap_or_else(|| "uncommitted".to_string());
            let summary = truth_errors
                .iter()
                .map(|f| f.message.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            return Ok(didactum_mcp::backend::ExpressOutcome {
                ok: false,
                sheet_id,
                rev: 0,
                summary,
                audit_findings: truth_errors,
                forms_used: Vec::new(),
                waiting_gate: None,
                learner_atoms: Vec::new(),
                deltas: Vec::new(),
            });
        }
    }

    let stage_edit = match args.edit {
        didactum_mcp::tools::ExpressEdit::Create | didactum_mcp::tools::ExpressEdit::Replace => {
            Some(stage::EditMode::Replace)
        }
        didactum_mcp::tools::ExpressEdit::Append => Some(stage::EditMode::Append),
        didactum_mcp::tools::ExpressEdit::Remove => Some(stage::EditMode::Remove),
    };
    let req = stage::StageRequest::StageShow {
        aim: String::new(),
        form: args.form.clone().unwrap_or_default(),
        source: args.source.clone(),
        id: args.id.clone(),
        edit: stage_edit,
    };

    let mut host = LiveSheetStageHost {
        state,
        deltas: Vec::new(),
        bet_gate: false,
    };
    let mut stages = state
        .stages
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let resp = stages.handle(req, &mut host);
    let sheet_id = resp.stage_id.clone().unwrap_or_default();
    let rev = resp.rev.unwrap_or(0);
    let (redacted_fix, waiting_gate, forms_used) = if let Some(session) = stages.session(&sheet_id)
    {
        let fix = didactum_mcp::eyes::redact_findings(session.scene(), &resp.fix);
        let gate = session.scene().iter().rev().find_map(|(_, op)| match op {
            stage::Op::Gate { wait, .. } => Some(wait.clone()),
            _ => None,
        });
        let mut forms = Vec::new();
        for (_, op) in session.scene() {
            if let stage::Op::Frame { form, .. } = op {
                if !forms.contains(form) {
                    forms.push(form.clone());
                }
            }
        }
        if forms.is_empty() {
            forms.push(stage::registry::DEFAULT_FORM.to_string());
        }
        (fix, gate, forms)
    } else {
        (resp.fix.clone(), None, Vec::new())
    };

    Ok(didactum_mcp::backend::ExpressOutcome {
        ok: resp.ok,
        sheet_id,
        rev,
        summary: resp.text,
        audit_findings: redacted_fix,
        forms_used,
        waiting_gate: if args.should_wait_for_learner() {
            waiting_gate
        } else {
            None
        },
        learner_atoms: Vec::new(),
        deltas: host.deltas,
    })
}

/// Shared `sheet_look` implementation: leak-free visual/text/audit/filmstrip inspection.
pub(crate) fn exec_sheet_look(
    state: &Arc<AppState>,
    args: didactum_mcp::tools::LookArgs,
) -> Result<didactum_mcp::backend::LookOutcome, ApiError> {
    let stages = state
        .stages
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let Some(session) = stages.session(&args.sheet_id) else {
        return Ok(didactum_mcp::backend::LookOutcome {
            ok: false,
            sheet_id: args.sheet_id,
            rev: 0,
            mode: args.mode,
            text: "No such sheet. Create one with `express` first.".into(),
            audit_findings: Vec::new(),
            filmstrip_png_b64: None,
            contrast_hint: None,
            overlap_pairs: Vec::new(),
        });
    };

    let slice: Vec<(String, stage::Op)> = match args.beat {
        Some(target) => {
            let mut acc = Vec::new();
            for item in session.scene() {
                acc.push(item.clone());
                match &item.1 {
                    stage::Op::Beat { n } | stage::Op::Gate { n, .. } if *n >= target => break,
                    _ => {}
                }
            }
            acc
        }
        None => session.scene().to_vec(),
    };
    let mut findings = didactum_mcp::eyes::redact_findings(session.scene(), &session.findings());
    let diag = didactum_mcp::eyes::analyze_session_visuals(session, args.beat);
    let tells_text = didactum_mcp::eyes::format_visual_tells(&diag.tells);

    let (ok, text, filmstrip_png_b64) = match args.mode {
        stage::LookMode::Summary => {
            let mut text = stage::eyes::text_map(&slice);
            let occ = stage::eyes::occupancy_map(&stage::layout::LayoutState::from_scene(&slice));
            if !occ.is_empty() {
                text.push_str(&occ);
            }
            text.push_str(&format!("contrast: {}\n", diag.contrast_hint));
            (true, text, None)
        }
        stage::LookMode::Audit => {
            let mut text = stage::eyes::audit_report(&findings, session.layout());
            text.push_str(&format!("contrast: {}\n", diag.contrast_hint));
            if tells_text.is_empty() {
                text.push_str("tells: none\n");
            } else {
                text.push_str(&tells_text);
            }
            (true, text, None)
        }
        stage::LookMode::Filmstrip => {
            let mut text = stage::eyes::text_map(&slice);
            text.push_str(&format!("contrast: {}\n", diag.contrast_hint));
            if !tells_text.is_empty() {
                text.push_str(&tells_text);
            }
            match didactum_mcp::eyes::try_render_filmstrip_png_b64(session, args.beat) {
                Ok(png) => (true, text, Some(png)),
                Err(err) => {
                    let msg = format!("Failed to render filmstrip PNG: {err}");
                    text.push_str(&format!("error: {msg}\n"));
                    findings.push(stage::Finding {
                        severity: stage::Severity::Error,
                        line: 0,
                        message: msg,
                    });
                    (false, text, None)
                }
            }
        }
        stage::LookMode::Onion => {
            let mut text = didactum_mcp::eyes::onion_beat_summary(session, args.beat);
            text.push_str(&stage::eyes::text_map(&slice));
            let occ = stage::eyes::occupancy_map(&stage::layout::LayoutState::from_scene(&slice));
            if !occ.is_empty() {
                text.push_str(&occ);
            }
            text.push_str(&format!("contrast: {}\n", diag.contrast_hint));
            if !tells_text.is_empty() {
                text.push_str(&tells_text);
            }
            match didactum_mcp::eyes::try_render_onion_png_b64(session, args.beat) {
                Ok(png) => (true, text, Some(png)),
                Err(err) => {
                    let msg = format!("Failed to render onion PNG: {err}");
                    text.push_str(&format!("error: {msg}\n"));
                    findings.push(stage::Finding {
                        severity: stage::Severity::Error,
                        line: 0,
                        message: msg,
                    });
                    (false, text, None)
                }
            }
        }
        stage::LookMode::Diff => {
            let mut text = stage::eyes::diff_report(session.prev_scene(), session.scene());
            text.push_str(&didactum_mcp::backend::changed_beats_summary(
                session.prev_scene(),
                session.scene(),
            ));
            (true, text, None)
        }
    };

    Ok(didactum_mcp::backend::LookOutcome {
        ok,
        sheet_id: args.sheet_id,
        rev: session.rev(),
        mode: args.mode,
        text,
        audit_findings: findings,
        filmstrip_png_b64,
        contrast_hint: Some(diag.contrast_hint),
        overlap_pairs: diag.overlap_pairs,
    })
}

/// Shared `sheet_read` implementation: reads study memory with unconditional spoiler stripping.
pub(crate) async fn exec_sheet_read(
    state: &Arc<AppState>,
    args: didactum_mcp::tools::ReadArgs,
) -> Result<Value, ApiError> {
    use didactum_mcp::tools::ReadView;
    args.validate().map_err(ApiError::bad_request)?;
    let limit = args.limit.unwrap_or(20);
    let mut out = match args.view {
        ReadView::Search => {
            commands::dispatch_command(
                state,
                "search_library",
                json!({ "query": args.query.unwrap_or_default(), "limit": limit }),
            )
            .await?
        }
        ReadView::Explainer => {
            commands::dispatch_command(
                state,
                "get_explainer",
                json!({ "id": args.id.unwrap_or_default() }),
            )
            .await?
        }
        ReadView::DueCards => {
            commands::dispatch_command(state, "list_due_flashcards", json!({ "limit": limit }))
                .await?
        }
        ReadView::Misconceptions => {
            commands::dispatch_command(
                state,
                "list_open_misconceptions",
                json!({ "explainerId": args.id }),
            )
            .await?
        }
        ReadView::Syllabus => {
            commands::dispatch_command(state, "get_syllabus_coverage", json!({})).await?
        }
        ReadView::Stats => {
            commands::dispatch_command(state, "get_study_stats", json!({})).await?
        }
        ReadView::Conversations => {
            commands::dispatch_command(state, "list_conversations", json!({})).await?
        }
        ReadView::Profile => {
            commands::dispatch_command(state, "get_learner_profile", json!({})).await?
        }
        ReadView::Retrievability => {
            commands::dispatch_command(state, "list_retrievability", json!({})).await?
        }
        ReadView::ExamReadiness => {
            commands::dispatch_command(state, "get_exam_readiness", json!({})).await?
        }
        ReadView::Attachment => {
            if let Some(id) = args.id {
                commands::dispatch_command(state, "get_source_work", json!({ "attachmentId": id }))
                    .await?
            } else {
                commands::dispatch_command(state, "list_attachments", json!({ "limit": limit }))
                    .await?
            }
        }
    };
    db::spoilers::strip_spoilers_value(&mut out);
    Ok(out)
}

async fn dispatch_control_sock_rpc(
    ctx: &Arc<ControlSockContext>,
    req: didactum_mcp::ipc::ControlRpcRequest,
) -> didactum_mcp::ipc::ControlRpcResponse {
    use didactum_mcp::ipc::ControlRpcResponse;
    use didactum_mcp::tools::{
        ExpressArgs, LookArgs, ReadArgs, RecordArgs, RecordKind, APP_CONTROL_TOOL_NAMES,
        KIOSK_ADMIN_TOOL_NAMES,
    };

    let method = req.method.trim();

    // Enforce control.sock scope boundaries (default desktop launch is strictly `tutor:live`).
    if APP_CONTROL_TOOL_NAMES.contains(&method) {
        if !ctx.scopes.has_app_control() {
            return ControlRpcResponse::err(format!(
                "method '{method}' requires app:control scope (control.sock is running in tutor:live scope)"
            ));
        }
        let is_read_only_app_op = matches!(method, "app_state" | "app_engines");
        if !is_read_only_app_op && ctx.state.kiosk.is_active() && !ctx.allow_kiosk {
            return ControlRpcResponse::err(
                "Kiosk Mode is active; app control mutations are blocked",
            );
        }
    }

    if KIOSK_ADMIN_TOOL_NAMES.contains(&method) {
        if !ctx.scopes.has_kiosk_admin() {
            return ControlRpcResponse::err(format!(
                "method '{method}' requires kiosk:admin scope"
            ));
        }
        if !ctx.allow_kiosk {
            return ControlRpcResponse::err(
                "kiosk:admin operations require explicit DIDACTUM_MCP_ALLOW_KIOSK=1",
            );
        }
    }

    match method {
        "express" | "sheet_express" => {
            let args: ExpressArgs = match serde_json::from_value(req.params) {
                Ok(a) => a,
                Err(e) => return ControlRpcResponse::err(format!("invalid express params: {e}")),
            };
            match exec_sheet_express(&ctx.state, args) {
                Ok(outcome) => {
                    if outcome.ok && !outcome.sheet_id.is_empty() {
                        let mut sheets = ctx
                            .known_sheets
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        if !sheets.contains(&outcome.sheet_id) {
                            sheets.push(outcome.sheet_id.clone());
                        }
                        let mut forms = ctx
                            .recent_forms
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        for f in &outcome.forms_used {
                            forms.record(f);
                        }
                        drop(forms);
                        let conv_id = ctx
                            .conversation_id
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .clone();
                        if let Some(cid) = conv_id {
                            let db = ctx.state.db();
                            if let Ok(Some(raw)) = db.get_conversation_arc(&cid) {
                                if let Ok(mut arc) = serde_json::from_str::<tutor::Arc>(&raw) {
                                    if let Some(idx) = arc.next_unmade() {
                                        if arc.steps[idx].kind == "board" {
                                            arc.mark_made(idx, &outcome.sheet_id);
                                            if let Ok(updated) = serde_json::to_string(&arc) {
                                                let _ = db.set_conversation_arc(&cid, Some(&updated));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    match serde_json::to_value(outcome) {
                        Ok(v) => ControlRpcResponse::ok(v),
                        Err(e) => ControlRpcResponse::err(e.to_string()),
                    }
                }
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        "look" | "sheet_look" => {
            let args: LookArgs = match serde_json::from_value(req.params) {
                Ok(a) => a,
                Err(e) => return ControlRpcResponse::err(format!("invalid look params: {e}")),
            };
            match exec_sheet_look(&ctx.state, args) {
                Ok(outcome) => match serde_json::to_value(outcome) {
                    Ok(v) => ControlRpcResponse::ok(v),
                    Err(e) => ControlRpcResponse::err(e.to_string()),
                },
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        "find" | "sheet_find" => {
            let need = req
                .params
                .get("need")
                .and_then(Value::as_str)
                .unwrap_or("");
            let text = didactum_mcp::playbooks::find_unified(need, stage::Senses::ALL);
            ControlRpcResponse::ok(json!({ "need": need, "result": text }))
        }
        "read" | "sheet_read" => {
            let args: ReadArgs = match serde_json::from_value(req.params) {
                Ok(a) => a,
                Err(e) => return ControlRpcResponse::err(format!("invalid read params: {e}")),
            };
            match exec_sheet_read(&ctx.state, args).await {
                Ok(val) => ControlRpcResponse::ok(val),
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        "record" => {
            let args: RecordArgs = match serde_json::from_value(req.params) {
                Ok(a) => a,
                Err(e) => return ControlRpcResponse::err(format!("invalid record params: {e}")),
            };
            if let Err(msg) = args.validate() {
                return ControlRpcResponse::err(msg);
            }
            use tutor::TutorHost;
            let host = crate::tutor_host::AppTutorHost::new(Arc::clone(&ctx.state));
            let res: Result<Value, String> = match args.kind {
                RecordKind::Mastery => {
                    let misconceptions = match (
                        args.concept.clone(),
                        args.belief.clone(),
                        args.correction.clone(),
                    ) {
                        (Some(concept), Some(wrong_belief), Some(correction)) => {
                            vec![tutor::MisconceptionNote {
                                concept,
                                wrong_belief,
                                correction,
                            }]
                        }
                        _ => Vec::new(),
                    };
                    host.log_mastery(tutor::LogMasteryRequest {
                        explainer_id: args.id.unwrap_or_default(),
                        mastery_score: args.mastery.unwrap_or(0.5),
                        missed_concepts: Vec::new(),
                        misconceptions,
                        resolved_misconceptions: Vec::new(),
                        notes: args.summary.or(args.detail),
                    })
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| serde_json::to_value(r).map_err(|e| e.to_string()))
                }
                RecordKind::Profile => {
                    host.save_learner_profile(tutor::SaveLearnerProfileRequest {
                        who: args.learner_name,
                        level: args.level,
                        language: args.language,
                        exam_date: args.exam_date,
                        use_case: args.goals,
                        ..Default::default()
                    })
                    .await
                    .and_then(|r| serde_json::to_value(r).map_err(|e| e.to_string()))
                }
                RecordKind::Patch => {
                    host.patch_explainer(tutor::PatchExplainerRequest {
                        explainer_id: args.id.unwrap_or_default(),
                        html: args.content.unwrap_or_default(),
                        title: args.title,
                        summary: args.summary,
                        difficulty: None,
                        tags: None,
                        version_note: "Patched via MCP".to_string(),
                    })
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| serde_json::to_value(r).map_err(|e| e.to_string()))
                }
                RecordKind::Link => {
                    let relation = match args
                        .relation
                        .as_deref()
                        .unwrap_or("related")
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "prerequisite" => protocol::LinkRelation::Prerequisite,
                        "next_step" => protocol::LinkRelation::NextStep,
                        "deep_dive" => protocol::LinkRelation::DeepDive,
                        _ => protocol::LinkRelation::Related,
                    };
                    host.link_concepts(tutor::LinkConceptsRequest {
                        source_id: args.id.unwrap_or_default(),
                        target_id: args.target_id.unwrap_or_default(),
                        relation,
                    })
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| serde_json::to_value(r).map_err(|e| e.to_string()))
                }
                RecordKind::Organize => {
                    let mut params = serde_json::Map::new();
                    if let Some(id) = args.id {
                        params.insert("explainerId".to_string(), json!(id));
                    }
                    if let Some(subject) = args.subject {
                        params.insert("subject".to_string(), json!(subject));
                    }
                    if let Some(topic) = args.topic {
                        params.insert("topic".to_string(), json!(topic));
                    }
                    commands::dispatch_command(
                        &ctx.state,
                        "organize_explainer",
                        Value::Object(params),
                    )
                    .await
                    .map_err(|e| e.to_string())
                }
            };
            match res {
                Ok(v) => ControlRpcResponse::ok(v),
                Err(e) => ControlRpcResponse::err(e),
            }
        }
        "plan" => {
            let conv_id = match ensure_mcp_conversation(ctx) {
                Ok(id) => id,
                Err(e) => return ControlRpcResponse::err(e),
            };
            let host = crate::tutor_host::AppTutorHost::new(Arc::clone(&ctx.state))
                .for_conversation(conv_id);
            let outcome = tutor::execute_plan(&host, &req.params).await;
            match serde_json::from_str::<Value>(&outcome.compact_json) {
                Ok(v) => ControlRpcResponse::ok(v),
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        "make" => {
            use tutor::TutorHost;
            let conv_id = match ensure_mcp_conversation(ctx) {
                Ok(id) => id,
                Err(e) => return ControlRpcResponse::err(e),
            };
            let host = crate::tutor_host::AppTutorHost::new(Arc::clone(&ctx.state))
                .for_conversation(conv_id.clone());
            let mut arc = host.load_arc().await;
            let mut turn = tutor::TurnMade::new();
            let outcome = tutor::execute_make(
                &host,
                &req.params,
                ctx.state.showings.locale(),
                arc.as_mut(),
                &mut turn,
            )
            .await;
            if outcome.record.ok {
                if let Some(eid) = outcome.record.explainer_id.as_deref() {
                    let db = ctx.state.db();
                    let _ = db.record_trail(&conv_id, eid, None, protocol::types::TrailOrigin::Made);
                }
            }
            match serde_json::from_str::<Value>(&outcome.compact_json) {
                Ok(v) => ControlRpcResponse::ok(v),
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        "sheet_snapshot" => {
            let requested = req
                .params
                .get("sheet_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    ctx.known_sheets
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .last()
                        .cloned()
                });
            let Some(sheet_id) = requested else {
                return ControlRpcResponse::ok(Value::Null);
            };
            let stages = ctx
                .state
                .stages
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let Some(session) = stages.session(&sheet_id) else {
                return ControlRpcResponse::ok(Value::Null);
            };
            let title = session
                .scene()
                .iter()
                .rev()
                .find_map(|(_, op)| match op {
                    stage::Op::Scene { title } if !title.trim().is_empty() => Some(title.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| sheet_id.clone());
            let snap = didactum_mcp::backend::SheetSnapshot {
                sheet_id: sheet_id.clone(),
                rev: session.rev(),
                title,
                log: session.log().to_vec(),
                text_summary: stage::eyes::text_map(session.scene()),
                forms_used: vec![stage::registry::DEFAULT_FORM.to_string()],
            };
            match serde_json::to_value(snap) {
                Ok(v) => ControlRpcResponse::ok(v),
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        "list_sheets" => {
            let ids = ctx
                .known_sheets
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            ControlRpcResponse::ok(json!(ids))
        }
        "tier2_context" => {
            let db = ctx.state.db();
            let due_cards = db
                .list_due_flashcards(None, Some(200))
                .map(|v| v.len())
                .unwrap_or(0);
            let active_misconceptions = db
                .list_open_misconceptions(None)
                .map(|v| v.into_iter().take(3).map(|m| m.concept).collect::<Vec<_>>())
                .unwrap_or_default();
            let recent_forms = ctx
                .recent_forms
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .last_forms(8);
            let learner_state = (due_cards > 0).then(|| format!("due_cards={due_cards}"));
            let conv_id = ctx
                .conversation_id
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let lesson_arc = conv_id.and_then(|cid| {
                db.get_conversation_arc(&cid)
                    .ok()
                    .flatten()
                    .and_then(|raw| serde_json::from_str::<tutor::Arc>(&raw).ok())
                    .map(|arc| arc.render_tail())
            });
            let t2 = didactum_mcp::pedagogy::Tier2Context {
                recent_forms,
                learner_state,
                active_misconceptions,
                lesson_arc,
            };
            match serde_json::to_value(t2) {
                Ok(v) => ControlRpcResponse::ok(v),
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        "stage_rpc" | "stage_pulse" | "engines_status" => {
            match commands::dispatch_command(&ctx.state, method, req.params).await {
                Ok(v) => ControlRpcResponse::ok(v),
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        "app_state" => {
            let settings = match ctx.state.get_settings() {
                Ok(s) => s,
                Err(e) => return ControlRpcResponse::err(e.to_string()),
            };
            let kiosk = match ctx.state.kiosk.status(&ctx.state.machine_db) {
                Ok(k) => k,
                Err(e) => return ControlRpcResponse::err(e.to_string()),
            };
            let profiles = ctx.state.list_profiles();
            ControlRpcResponse::ok(json!({
                "version": env!("CARGO_PKG_VERSION"),
                "pid": std::process::id(),
                "dataDir": ctx.state.data_dir.display().to_string(),
                "activeProfileId": profiles.active_profile_id,
                "kiosk": kiosk,
                "offlineMode": settings.offline_mode,
                "window": desktop_window_geometry(ctx.desktop_handle.as_ref()),
            }))
        }
        "app_engines" => {
            match commands::dispatch_command(&ctx.state, "engines_status", json!({})).await {
                Ok(v) => ControlRpcResponse::ok(v),
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        "app_select_engine" => {
            match commands::dispatch_command(&ctx.state, "set_inference_selection", req.params)
                .await
            {
                Ok(v) => ControlRpcResponse::ok(v),
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        "app_settings" => {
            let has_updates = req
                .params
                .as_object()
                .is_some_and(|m| !m.is_empty());
            let cmd = if has_updates {
                "update_settings"
            } else {
                "get_settings"
            };
            match commands::dispatch_command(&ctx.state, cmd, req.params).await {
                Ok(v) => ControlRpcResponse::ok(v),
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        "app_profiles" => {
            let action = req
                .params
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("list");
            let cmd = match action {
                "list" => "profiles_list",
                "create" => "profiles_create",
                "switch" => "profiles_switch",
                "rename" => "profiles_rename",
                "delete" => "profiles_delete",
                other => return ControlRpcResponse::err(format!("unknown profile action '{other}'")),
            };
            match commands::dispatch_command(&ctx.state, cmd, req.params).await {
                Ok(v) => ControlRpcResponse::ok(v),
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        "app_kiosk" => {
            let action = req
                .params
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("status");
            let cmd = match action {
                "status" => "kiosk_status",
                "set_password" => "kiosk_set_password",
                "set_auto_enter" => "kiosk_set_auto_enter",
                "enable" => "kiosk_enable",
                "disable" => "kiosk_disable",
                other => return ControlRpcResponse::err(format!("unknown kiosk action '{other}'")),
            };
            match commands::dispatch_command(&ctx.state, cmd, req.params).await {
                Ok(v) => ControlRpcResponse::ok(v),
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        "didactum_command" => {
            let Some(name) = req.params.get("name").and_then(Value::as_str) else {
                return ControlRpcResponse::err("didactum_command requires 'name'");
            };
            let args = req.params.get("args").cloned().unwrap_or_else(|| json!({}));
            match commands::dispatch_command(&ctx.state, name, args).await {
                Ok(v) => ControlRpcResponse::ok(v),
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        other => ControlRpcResponse::err(format!("unknown control.sock method '{other}'")),
    }
}
