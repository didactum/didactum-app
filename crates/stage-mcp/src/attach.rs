//! Strict loopback-only client for attaching `stage-mcp` to a running `Didactum.app`
//! via its existing bearer-authenticated, kiosk-guarded `/mcp/cmd/<name>` HTTP contract
//! (`src-tauri/src/mcp_control.rs`).
//!
//! Security invariants:
//! - Strictly accepts `http://127.0.0.1:<port>`, `http://localhost:<port>`, or `http://[::1]:<port>`.
//! - Rejects `https://`, non-loopback hosts, userinfo (`@`), query/fragment, and missing/zero ports
//!   to prevent SSRF or remote attach.
//! - Always connects to the literal loopback IP (`127.0.0.1` or `::1`), never DNS-resolving remote hosts.
//! - Propagates `401 Unauthorized` and `403 Forbidden` (Kiosk Mode refusal) directly.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use stage::{StageRequest, StageResponse};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

pub const ENV_CONTROL_URL: &str = "DIDACTUM_MCP_CONTROL_URL";
pub const ENV_CONTROL_URL_FALLBACK: &str = "DIDACTUM_MCP_URL";
pub const ENV_CONTROL_TOKEN: &str = "DIDACTUM_MCP_CONTROL_TOKEN";
pub const ENV_CONTROL_TOKEN_FALLBACK: &str = "DIDACTUM_MCP_TOKEN";
pub const ENV_CONTROL_FILE: &str = "DIDACTUM_MCP_CONTROL_FILE";
pub const ENV_DATA_DIR: &str = "DIDACTUM_DATA_DIR";
pub const CONTROL_FILENAME: &str = "mcp-control.json";
pub const DEFAULT_STAGE_CMD: &str = "stage_rpc";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_HEAD_BYTES: usize = 32 * 1024;

/// Matches `didactum_desktop_lib::mcp_control::ControlFileRecord` (`mcp-control.json`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ControlFileRecord {
    pub url: String,
    pub token: String,
    pub pid: u32,
    pub version: String,
    pub mode: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackEndpoint {
    pub host: String,
    pub connect_ip: &'static str,
    pub port: u16,
    pub base_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachError {
    NonLoopbackUrl(String),
    MissingToken,
    InvalidCommand(String),
    ControlFile(String),
    Connect(String),
    Io(String),
    Timeout(String),
    Unauthorized(String),
    KioskRefused(String),
    HttpStatus { status: u16, message: String },
    InvalidResponse(String),
}

impl fmt::Display for AttachError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonLoopbackUrl(msg) => write!(f, "non-loopback attach URL refused: {msg}"),
            Self::MissingToken => write!(
                f,
                "live-app attach requires a bearer token (--token or {ENV_CONTROL_TOKEN}/{ENV_CONTROL_TOKEN_FALLBACK})"
            ),
            Self::InvalidCommand(cmd) => write!(f, "invalid MCP control command name: {cmd}"),
            Self::ControlFile(msg) => write!(f, "control file error: {msg}"),
            Self::Connect(msg) => write!(f, "failed to connect to Didactum control server: {msg}"),
            Self::Io(msg) => write!(f, "loopback HTTP I/O error: {msg}"),
            Self::Timeout(msg) => write!(f, "loopback HTTP timeout: {msg}"),
            Self::Unauthorized(msg) => write!(f, "unauthorized (401): {msg}"),
            Self::KioskRefused(msg) => write!(f, "kiosk guard refused mutation (403): {msg}"),
            Self::HttpStatus { status, message } => write!(f, "HTTP {status}: {message}"),
            Self::InvalidResponse(msg) => write!(f, "invalid response from Didactum: {msg}"),
        }
    }
}

impl std::error::Error for AttachError {}

/// Validates that `raw` is strictly a loopback `http://` URL (`127.0.0.1`, `localhost`, or `[::1]`)
/// with an explicit non-zero port and no credentials, query, fragment, or remote host.
pub fn validate_loopback_url(raw: &str) -> Result<LoopbackEndpoint, AttachError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AttachError::NonLoopbackUrl("URL is empty".into()));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(AttachError::NonLoopbackUrl(
            "URL contains whitespace or control characters".into(),
        ));
    }

    // Must strictly be plain HTTP (never https://, file://, etc.)
    let Some(rest) = trimmed
        .strip_prefix("http://")
        .or_else(|| {
            if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("http://") {
                Some(&trimmed[7..])
            } else {
                None
            }
        })
    else {
        return Err(AttachError::NonLoopbackUrl(format!(
            "must use http:// loopback, got '{trimmed}'"
        )));
    };

    if rest.contains('?') || rest.contains('#') {
        return Err(AttachError::NonLoopbackUrl(format!(
            "query/fragment not allowed in control URL '{trimmed}'"
        )));
    }

    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if !path.is_empty() && path != "/" {
        return Err(AttachError::NonLoopbackUrl(format!(
            "unexpected path '{path}' in control URL '{trimmed}'"
        )));
    }
    if authority.contains('@') {
        return Err(AttachError::NonLoopbackUrl(format!(
            "userinfo not allowed in control URL '{trimmed}'"
        )));
    }

    let (host, port_str) = if let Some(bracketed) = authority.strip_prefix('[') {
        let Some((ipv6_host, after_bracket)) = bracketed.split_once(']') else {
            return Err(AttachError::NonLoopbackUrl(format!(
                "malformed IPv6 host in '{trimmed}'"
            )));
        };
        let Some(port_s) = after_bracket.strip_prefix(':') else {
            return Err(AttachError::NonLoopbackUrl(format!(
                "missing explicit port in '{trimmed}'"
            )));
        };
        (ipv6_host, port_s)
    } else {
        let Some((h, port_s)) = authority.rsplit_once(':') else {
            return Err(AttachError::NonLoopbackUrl(format!(
                "missing explicit port in '{trimmed}'"
            )));
        };
        if h.contains(':') {
            return Err(AttachError::NonLoopbackUrl(format!(
                "unbracketed IPv6 or invalid authority in '{trimmed}'"
            )));
        }
        (h, port_s)
    };

    let port: u16 = port_str.parse().map_err(|_| {
        AttachError::NonLoopbackUrl(format!("invalid port '{port_str}' in '{trimmed}'"))
    })?;
    if port == 0 {
        return Err(AttachError::NonLoopbackUrl(format!(
            "port must be non-zero in '{trimmed}'"
        )));
    }

    let (canonical_host, connect_ip, base_url) = if host == "127.0.0.1" {
        ("127.0.0.1".to_string(), "127.0.0.1", format!("http://127.0.0.1:{port}"))
    } else if host.eq_ignore_ascii_case("localhost") {
        ("localhost".to_string(), "127.0.0.1", format!("http://localhost:{port}"))
    } else if host == "::1" {
        ("[::1]".to_string(), "::1", format!("http://[::1]:{port}"))
    } else {
        return Err(AttachError::NonLoopbackUrl(format!(
            "host '{host}' is not loopback (only 127.0.0.1, localhost, or [::1] allowed)"
        )));
    };

    Ok(LoopbackEndpoint {
        host: canonical_host,
        connect_ip,
        port,
        base_url,
    })
}

/// Client for Didactum's loopback `/mcp/cmd/<name>` HTTP bridge.
#[derive(Debug, Clone)]
pub struct AttachClient {
    endpoint: LoopbackEndpoint,
    token: String,
}

impl AttachClient {
    pub fn new(url: &str, token: impl Into<String>) -> Result<Self, AttachError> {
        let endpoint = validate_loopback_url(url)?;
        let token = token.into().trim().to_string();
        if token.is_empty() {
            return Err(AttachError::MissingToken);
        }
        if token.chars().any(|c| c.is_control()) {
            return Err(AttachError::MissingToken);
        }
        Ok(Self { endpoint, token })
    }

    pub fn from_control_file(path: &Path) -> Result<Self, AttachError> {
        let raw = std::fs::read(path).map_err(|e| {
            AttachError::ControlFile(format!(
                "could not read {} ({e}); launch Didactum with DIDACTUM_MCP=1",
                path.display()
            ))
        })?;
        let record: ControlFileRecord = serde_json::from_slice(&raw).map_err(|e| {
            AttachError::ControlFile(format!("invalid JSON in {}: {e}", path.display()))
        })?;
        if !is_pid_alive(record.pid) {
            return Err(AttachError::ControlFile(format!(
                "control file {} refers to dead PID {}",
                path.display(),
                record.pid
            )));
        }
        Self::new(&record.url, record.token)
    }

    /// Attempts to discover a live local Didactum control file. Returns `Ok(None)` cleanly if
    /// no running instance is present, allowing `stage-mcp` to run standalone.
    pub fn discover_default() -> Result<Option<Self>, AttachError> {
        let path = default_control_file_path();
        if !path.is_file() {
            return Ok(None);
        }
        match Self::from_control_file(&path) {
            Ok(client) => Ok(Some(client)),
            Err(AttachError::ControlFile(_)) => Ok(None),
            Err(other) => Err(other),
        }
    }

    pub fn endpoint(&self) -> &LoopbackEndpoint {
        &self.endpoint
    }

    /// Invokes `POST /mcp/cmd/<cmd_name>` on the attached loopback `Didactum.app` instance
    /// using `Authorization: Bearer <token>`, preserving HTTP `401` and `403` (kiosk guard) errors.
    pub async fn call_cmd(&self, cmd_name: &str, args: &Value) -> Result<Value, AttachError> {
        if cmd_name.is_empty()
            || !cmd_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(AttachError::InvalidCommand(cmd_name.to_string()));
        }

        let body_bytes =
            serde_json::to_vec(args).map_err(|e| AttachError::Io(format!("encode JSON: {e}")))?;
        let path = format!("/mcp/cmd/{cmd_name}");
        let host_header = format!("{}:{}", self.endpoint.host, self.endpoint.port);
        let request_head = format!(
            "POST {path} HTTP/1.1\r\n\
             Host: {host_header}\r\n\
             Authorization: Bearer {}\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n",
            self.token,
            body_bytes.len()
        );

        let connect_addr = format!("{}:{}", self.endpoint.connect_ip, self.endpoint.port);
        let mut stream = timeout(CONNECT_TIMEOUT, TcpStream::connect(&connect_addr))
            .await
            .map_err(|_| AttachError::Timeout(format!("connecting to {connect_addr}")))?
            .map_err(|e| AttachError::Connect(format!("{connect_addr}: {e}")))?;

        let _ = stream.set_nodelay(true);

        let response = timeout(REQUEST_TIMEOUT, async {
            stream
                .write_all(request_head.as_bytes())
                .await
                .map_err(|e| AttachError::Io(format!("write headers: {e}")))?;
            if !body_bytes.is_empty() {
                stream
                    .write_all(&body_bytes)
                    .await
                    .map_err(|e| AttachError::Io(format!("write body: {e}")))?;
            }
            stream
                .flush()
                .await
                .map_err(|e| AttachError::Io(format!("flush: {e}")))?;
            read_http_response(&mut stream).await
        })
        .await
        .map_err(|_| AttachError::Timeout(format!("POST {path}")))??;

        let parsed_body = if response.body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice::<Value>(&response.body).unwrap_or_else(|_| {
                Value::String(String::from_utf8_lossy(&response.body).into_owned())
            })
        };

        if (200..300).contains(&response.status) {
            return Ok(parsed_body);
        }

        let message = parsed_body
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| parsed_body.to_string());

        match response.status {
            401 => Err(AttachError::Unauthorized(message)),
            403 => Err(AttachError::KioskRefused(message)),
            status => Err(AttachError::HttpStatus { status, message }),
        }
    }

    /// Forwards a `StageRequest` to `POST /mcp/cmd/stage_rpc`.
    pub async fn send_stage_rpc(&self, request: &StageRequest) -> Result<StageResponse, AttachError> {
        let payload = serde_json::to_value(request)
            .map_err(|e| AttachError::Io(format!("serialize StageRequest: {e}")))?;
        let raw = self.call_cmd(DEFAULT_STAGE_CMD, &payload).await?;
        serde_json::from_value::<StageResponse>(raw)
            .map_err(|e| AttachError::InvalidResponse(format!("expected StageResponse: {e}")))
    }
}

struct RawHttpResponse {
    status: u16,
    body: Vec<u8>,
}

async fn read_http_response(stream: &mut TcpStream) -> Result<RawHttpResponse, AttachError> {
    let mut buf = Vec::with_capacity(4096);
    let header_end = loop {
        if let Some(pos) = find_crlf_crlf(&buf) {
            break pos;
        }
        if buf.len() >= MAX_HEAD_BYTES {
            return Err(AttachError::InvalidResponse("response headers too large".into()));
        }
        let mut tmp = [0u8; 4096];
        let n = stream
            .read(&mut tmp)
            .await
            .map_err(|e| AttachError::Io(format!("read response headers: {e}")))?;
        if n == 0 {
            return Err(AttachError::InvalidResponse("unexpected EOF in headers".into()));
        }
        buf.extend_from_slice(&tmp[..n]);
    };

    let head_str = std::str::from_utf8(&buf[..header_end])
        .map_err(|_| AttachError::InvalidResponse("non-UTF-8 response headers".into()))?;
    let mut lines = head_str.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| AttachError::InvalidResponse("missing HTTP status line".into()))?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| AttachError::InvalidResponse(format!("malformed status line '{status_line}'")))?
        .parse()
        .map_err(|_| AttachError::InvalidResponse(format!("invalid status code in '{status_line}'")))?;

    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("content-length") {
                content_length = val.parse::<usize>().ok();
            } else if key.eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
        }
    }

    let mut rest = buf.split_off(header_end + 4);
    let body = if is_chunked {
        read_chunked(stream, &mut rest).await?
    } else if let Some(len) = content_length {
        if len > MAX_RESPONSE_BYTES {
            return Err(AttachError::InvalidResponse("response body exceeds limit".into()));
        }
        while rest.len() < len {
            let mut tmp = [0u8; 8192];
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|e| AttachError::Io(format!("read response body: {e}")))?;
            if n == 0 {
                return Err(AttachError::InvalidResponse("unexpected EOF in body".into()));
            }
            rest.extend_from_slice(&tmp[..n]);
        }
        rest.truncate(len);
        rest
    } else {
        loop {
            if rest.len() > MAX_RESPONSE_BYTES {
                return Err(AttachError::InvalidResponse("response body exceeds limit".into()));
            }
            let mut tmp = [0u8; 8192];
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|e| AttachError::Io(format!("read response body: {e}")))?;
            if n == 0 {
                break;
            }
            rest.extend_from_slice(&tmp[..n]);
        }
        rest
    };

    Ok(RawHttpResponse { status, body })
}

async fn read_chunked(stream: &mut TcpStream, buf: &mut Vec<u8>) -> Result<Vec<u8>, AttachError> {
    let mut out = Vec::new();
    loop {
        let line_end = loop {
            if let Some(pos) = buf.windows(2).position(|w| w == b"\r\n") {
                break pos;
            }
            let mut tmp = [0u8; 4096];
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|e| AttachError::Io(format!("read chunk size: {e}")))?;
            if n == 0 {
                return Err(AttachError::InvalidResponse("unexpected EOF in chunked body".into()));
            }
            buf.extend_from_slice(&tmp[..n]);
        };
        let size_str = std::str::from_utf8(&buf[..line_end])
            .map_err(|_| AttachError::InvalidResponse("non-UTF-8 chunk size".into()))?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_len = usize::from_str_radix(size_str, 16)
            .map_err(|_| AttachError::InvalidResponse(format!("invalid chunk size '{size_str}'")))?;
        buf.drain(..line_end + 2);
        if chunk_len == 0 {
            break;
        }
        if out.len().saturating_add(chunk_len) > MAX_RESPONSE_BYTES {
            return Err(AttachError::InvalidResponse("chunked body exceeds limit".into()));
        }
        while buf.len() < chunk_len + 2 {
            let mut tmp = [0u8; 8192];
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|e| AttachError::Io(format!("read chunk data: {e}")))?;
            if n == 0 {
                return Err(AttachError::InvalidResponse("unexpected EOF in chunk data".into()));
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        out.extend_from_slice(&buf[..chunk_len]);
        buf.drain(..chunk_len + 2);
    }
    Ok(out)
}

fn find_crlf_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn default_control_file_path() -> PathBuf {
    if let Some(explicit) = env_non_empty(ENV_CONTROL_FILE) {
        return PathBuf::from(explicit);
    }
    if let Some(dir) = env_non_empty(ENV_DATA_DIR) {
        return PathBuf::from(dir).join(CONTROL_FILENAME);
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        #[cfg(target_os = "macos")]
        {
            return home
                .join("Library")
                .join("Application Support")
                .join("com.didactum.app")
                .join(CONTROL_FILENAME);
        }
        #[cfg(not(target_os = "macos"))]
        {
            return home
                .join(".local")
                .join("share")
                .join("didactum")
                .join(CONTROL_FILENAME);
        }
    }
    PathBuf::from(CONTROL_FILENAME)
}

pub(crate) fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}
