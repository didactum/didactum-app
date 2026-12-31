//! Zero-config Unix-domain socket (`control.sock`) IPC client and peer-authenticated listener.
//!
//! Uses the canonical macOS Application Support directory:
//! `~/Library/Application Support/didactum/control.sock`
//! (fixing the historical `com.didactum.app` path mismatch).

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::time::timeout;

use crate::peer_auth::{verify_peer_socket, PeerAuthError, PeerAuthPolicy, VerifiedPeer};

pub const ENV_CONTROL_SOCK: &str = protocol::brand_env!("CONTROL_SOCK");
pub const ENV_DATA_DIR: &str = protocol::brand_env!("DATA_DIR");
pub const CONTROL_SOCK_FILENAME: &str = protocol::control::CONTROL_SOCK_NAME;

const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

/// Returns the canonical Didactum data directory (`~/Library/Application Support/didactum` on
/// macOS, honoring `DIDACTUM_DATA_DIR` override) via `protocol::control::default_data_dir`.
pub fn canonical_data_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var(ENV_DATA_DIR) {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    protocol::control::default_data_dir()
        .unwrap_or_else(|| PathBuf::from(".").join(protocol::control::DATA_DIR_NAME))
}

/// Returns the canonical `control.sock` path (`~/Library/Application Support/didactum/control.sock`
/// on macOS, honoring `DIDACTUM_CONTROL_SOCK` / `DIDACTUM_DATA_DIR` overrides).
pub fn canonical_control_sock_path() -> PathBuf {
    if let Ok(override_sock) = std::env::var(ENV_CONTROL_SOCK) {
        let trimmed = override_sock.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if std::env::var_os(ENV_DATA_DIR).is_none() {
        if let Some(sock) = protocol::control::default_control_sock_path() {
            return sock;
        }
    }
    canonical_data_dir().join(CONTROL_SOCK_FILENAME)
}

/// NDJSON request envelope sent over `control.sock`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlRpcRequest {
    pub method: String,
    #[serde(default)]
    pub params: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reach: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
}

/// NDJSON response envelope returned over `control.sock`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlRpcResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ControlRpcResponse {
    pub fn ok(result: Value) -> Self {
        Self {
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            result: None,
            error: Some(message.into()),
        }
    }
}

#[derive(Debug)]
pub enum IpcError {
    SocketMissing(PathBuf),
    Connect(String),
    Io(String),
    Timeout(Duration),
    Protocol(String),
    PeerAuth(PeerAuthError),
    Remote(String),
}

impl fmt::Display for IpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SocketMissing(p) => {
                write!(f, "Didactum control socket not found at {}", p.display())
            }
            Self::Connect(msg) => write!(f, "failed to connect to control.sock: {msg}"),
            Self::Io(msg) => write!(f, "control.sock I/O error: {msg}"),
            Self::Timeout(d) => write!(f, "control.sock RPC timed out after {}s", d.as_secs()),
            Self::Protocol(msg) => write!(f, "control.sock protocol error: {msg}"),
            Self::PeerAuth(err) => write!(f, "control.sock peer auth rejected: {err}"),
            Self::Remote(msg) => write!(f, "Didactum app error: {msg}"),
        }
    }
}

impl std::error::Error for IpcError {}

/// Zero-config client for forwarding Living Sheet / memory / app RPCs to `control.sock`.
#[derive(Debug, Clone)]
pub struct ControlSockClient {
    socket_path: PathBuf,
    timeout: Duration,
    reach: Option<String>,
    client_name: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

impl ControlSockClient {
    pub fn canonical() -> Self {
        Self::new(canonical_control_sock_path())
    }

    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            socket_path,
            timeout: DEFAULT_RPC_TIMEOUT,
            reach: None,
            client_name: std::sync::Arc::new(std::sync::Mutex::new(None)),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn with_reach(mut self, reach: Option<String>) -> Self {
        self.reach = reach;
        self
    }

    pub fn with_client_name(self, name: Option<String>) -> Self {
        self.set_client_name(name);
        self
    }

    pub fn set_client_name(&self, name: Option<String>) {
        let cleaned = name.and_then(|s| {
            let trimmed = s.trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        });
        let mut slot = self
            .client_name
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *slot = cleaned;
    }

    pub fn client_name(&self) -> Option<String> {
        self.client_name
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn is_available(&self) -> bool {
        self.socket_path.exists()
    }

    /// Sends one NDJSON RPC request to `control.sock` with the client's default timeout.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, IpcError> {
        self.call_with_timeout(method, params, self.timeout).await
    }

    /// Sends one NDJSON RPC request to `control.sock` and awaits the matching reply within `rpc_timeout`.
    pub async fn call_with_timeout(
        &self,
        method: &str,
        params: Value,
        rpc_timeout: Duration,
    ) -> Result<Value, IpcError> {
        if !self.socket_path.exists() {
            return Err(IpcError::SocketMissing(self.socket_path.clone()));
        }
        let req = ControlRpcRequest {
            method: method.to_string(),
            params,
            reach: self.reach.clone(),
            client: self.client_name(),
        };
        let encoded = serde_json::to_string(&req)
            .map_err(|e| IpcError::Protocol(format!("serialize request: {e}")))?;

        let path = self.socket_path.clone();
        let fut = async move {
            let stream = UnixStream::connect(&path)
                .await
                .map_err(|e| IpcError::Connect(format!("{}: {e}", path.display())))?;
            let (reader, mut writer) = stream.into_split();
            writer
                .write_all(encoded.as_bytes())
                .await
                .map_err(|e| IpcError::Io(e.to_string()))?;
            writer
                .write_all(b"\n")
                .await
                .map_err(|e| IpcError::Io(e.to_string()))?;
            writer
                .flush()
                .await
                .map_err(|e| IpcError::Io(e.to_string()))?;

            let mut buf_reader = BufReader::new(reader);
            let mut line = String::new();
            let n = buf_reader
                .read_line(&mut line)
                .await
                .map_err(|e| IpcError::Io(e.to_string()))?;
            if n == 0 {
                return Err(IpcError::Protocol("peer closed connection without reply".into()));
            }
            if n > MAX_LINE_BYTES {
                return Err(IpcError::Protocol("reply exceeded maximum frame size".into()));
            }
            let resp: ControlRpcResponse = serde_json::from_str(line.trim())
                .map_err(|e| IpcError::Protocol(format!("invalid reply JSON: {e}")))?;
            if resp.ok {
                Ok(resp.result.unwrap_or(Value::Null))
            } else {
                Err(IpcError::Remote(
                    resp.error.unwrap_or_else(|| "unknown remote error".into()),
                ))
            }
        };

        timeout(rpc_timeout, fut)
            .await
            .map_err(|_| IpcError::Timeout(rpc_timeout))?
    }
}

/// Listener helper for the Didactum.app side of `control.sock`.
///
/// Enforces `0700` parent directory permissions, `0600` socket permissions, and verifies every
/// accepted connection via `peer_auth::verify_peer_socket` (`getpeereid` + `LOCAL_PEERTOKEN` +
/// `SecCodeCopyGuestWithAttributes(kSecGuestAttributeAudit)` + `SecCodeCheckValidity`).
pub struct ControlSockListener {
    listener: UnixListener,
    path: PathBuf,
    policy: PeerAuthPolicy,
}

impl ControlSockListener {
    pub fn bind(path: PathBuf, policy: PeerAuthPolicy) -> Result<Self, IpcError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| IpcError::Io(format!("create socket dir: {e}")))?;
                #[cfg(unix)]
                {
                    // Lock the parent directory to `0700` and verify zero group/other bits BEFORE
                    // binding the socket. Because no other local user can traverse a `0700` parent
                    // directory, this eliminates the bind-then-chmod exposure window without
                    // mutating process-global `umask` (which is not thread-safe).
                    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
                        .map_err(|e| {
                            IpcError::Io(format!("chmod 0700 {}: {e}", parent.display()))
                        })?;
                    let mode = std::fs::metadata(parent)
                        .map_err(|e| {
                            IpcError::Io(format!("stat socket dir {}: {e}", parent.display()))
                        })?
                        .permissions()
                        .mode();
                    if mode & 0o077 != 0 {
                        return Err(IpcError::Io(format!(
                            "socket parent dir {} has insecure permissions {:o} (expected 0700)",
                            parent.display(),
                            mode & 0o777
                        )));
                    }
                }
            }
        }
        if path.exists() {
            std::fs::remove_file(&path)
                .map_err(|e| IpcError::Io(format!("remove stale socket {}: {e}", path.display())))?;
        }
        let listener = UnixListener::bind(&path)
            .map_err(|e| IpcError::Io(format!("bind {}: {e}", path.display())))?;
        #[cfg(unix)]
        {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| IpcError::Io(format!("chmod 0600 {}: {e}", path.display())))?;
        }
        Ok(Self {
            listener,
            path,
            policy,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Accepts one incoming connection and verifies its peer code signature / audit token before
    /// returning the stream and verified identity.
    pub async fn accept_verified(&self) -> Result<(UnixStream, VerifiedPeer), IpcError> {
        let (stream, _) = self
            .listener
            .accept()
            .await
            .map_err(|e| IpcError::Io(format!("accept: {e}")))?;
        #[cfg(unix)]
        let peer = verify_peer_socket(stream.as_raw_fd(), &self.policy)
            .map_err(IpcError::PeerAuth)?;
        #[cfg(not(unix))]
        let peer = return Err(IpcError::PeerAuth(PeerAuthError::UnsupportedPlatform));
        Ok((stream, peer))
    }

    /// Reads one NDJSON request from a verified stream, invokes `handler`, and writes the reply.
    pub async fn handle_one<F>(stream: UnixStream, handler: F) -> Result<(), IpcError>
    where
        F: FnOnce(ControlRpcRequest) -> ControlRpcResponse,
    {
        let (reader, mut writer) = stream.into_split();
        let mut buf_reader = BufReader::new(reader);
        let mut line = String::new();
        let n = buf_reader
            .read_line(&mut line)
            .await
            .map_err(|e| IpcError::Io(e.to_string()))?;
        if n == 0 {
            return Ok(());
        }
        let response = match serde_json::from_str::<ControlRpcRequest>(line.trim()) {
            Ok(req) => handler(req),
            Err(e) => ControlRpcResponse::err(format!("invalid request JSON: {e}")),
        };
        let encoded = serde_json::to_string(&response)
            .map_err(|e| IpcError::Protocol(format!("serialize response: {e}")))?;
        writer
            .write_all(encoded.as_bytes())
            .await
            .map_err(|e| IpcError::Io(e.to_string()))?;
        writer
            .write_all(b"\n")
            .await
            .map_err(|e| IpcError::Io(e.to_string()))?;
        writer
            .flush()
            .await
            .map_err(|e| IpcError::Io(e.to_string()))?;
        Ok(())
    }
}

impl Drop for ControlSockListener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
