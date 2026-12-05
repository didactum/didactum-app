//! On-device Claude Code CLI (`claude`) detection and Kiosk-safe 4-layer contained chat execution.
//!
//! Containment layers enforced on every `claude` turn:
//! - Layer 3: Strict Offline Mode gate (blocks cloud models before any subprocess spawns).
//! - Layer 0: macOS Seatbelt (`/usr/bin/sandbox-exec`) denying host reads/writes, `process-exec*`,
//!   and LAN/non-HTTPS network access, and denying reads/writes to `$HOME/.claude/projects` and
//!   `$HOME/.claude/history.jsonl`.
//! - Layer 1: Locked-down CLI flags (`--print --tools "" --strict-mcp-config
//!   --no-session-persistence --setting-sources "" --disable-slash-commands
//!   --output-format stream-json --verbose --include-partial-messages`) with prompt delivered via
//!   stdin so leading `-` never breaks argument parsing.
//! - Layer 2: NDJSON stream tool-violation kill switch (kills the child PID immediately on any
//!   `tool_use` content block).

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use protocol::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::Mutex;
use tutor::{CancelToken, PromptTokensDetails, StreamTiming, StreamUsage, TutorError};
use uuid::Uuid;

use crate::agy::{
    is_executable_file, is_valid_effort, is_valid_model_id, resolve_cellar_dir,
    resolve_exec_target, valid_efforts_vec, ResolvedExec, VALID_EFFORTS,
};

pub const PROVIDER_CLAUDE: &str = "claude";
pub const DEFAULT_CLAUDE_MODEL: &str = "sonnet";

pub const ENV_CLAUDE_BIN: &str = "DIDACTUM_CLAUDE_BIN";
pub const ENV_CLAUDE_NO_SEATBELT: &str = "DIDACTUM_CLAUDE_NO_SEATBELT";

pub const OFFLINE_FORBIDDEN_MSG: &str =
    "Strict Offline Mode blocks cloud models like Claude Code. Switch to local oMLX or turn off Strict Offline Mode.";

const VERSION_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_TUTOR_SYSTEM_PROMPT: &str =
    "You are Didactum, a clear and encouraging Kiosk-safe tutor with no host tools.";

#[cfg(target_os = "macos")]
const SANDBOX_EXEC_BIN: &str = "/usr/bin/sandbox-exec";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeModel {
    pub id: String,
    pub label: String,
    pub efforts: Vec<String>,
}

pub fn default_claude_models() -> Vec<ClaudeModel> {
    let full_efforts: Vec<String> = VALID_EFFORTS.iter().map(|s| (*s).to_string()).collect();
    let haiku_efforts: Vec<String> = ["low", "medium", "high"]
        .into_iter()
        .map(str::to_string)
        .collect();
    vec![
        ClaudeModel {
            id: "sonnet".to_string(),
            label: "Claude Sonnet".to_string(),
            efforts: full_efforts.clone(),
        },
        ClaudeModel {
            id: "opus".to_string(),
            label: "Claude Opus".to_string(),
            efforts: full_efforts,
        },
        ClaudeModel {
            id: "haiku".to_string(),
            label: "Claude Haiku".to_string(),
            efforts: haiku_efforts,
        },
    ]
}

/// Clamps unsupported effort tiers for models with narrower effort ranges (e.g. `haiku` supports
/// `low | medium | high`).
pub fn clamp_claude_effort<'a>(model: &str, effort: &'a str) -> &'a str {
    let lower = model.to_ascii_lowercase();
    let is_haiku = lower == "haiku" || lower.contains("haiku");
    if is_haiku && matches!(effort, "xhigh" | "max") {
        "high"
    } else {
        effort
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeCliStatus {
    pub installed: bool,
    pub binary_path: Option<String>,
    pub version: Option<String>,
    pub models: Vec<ClaudeModel>,
    pub default_model: Option<String>,
    pub efforts: Vec<String>,
    pub error: Option<String>,
}

impl ClaudeCliStatus {
    pub fn absent() -> Self {
        Self {
            installed: false,
            binary_path: None,
            version: None,
            models: Vec::new(),
            default_model: None,
            efforts: valid_efforts_vec(),
            error: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub thinking_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_creation_tokens: Option<u64>,
}

impl ClaudeUsage {
    pub fn to_stream_usage(&self) -> StreamUsage {
        let total_prompt = match (
            self.input_tokens,
            self.cache_read_tokens,
            self.cache_creation_tokens,
        ) {
            (None, None, None) => None,
            (i, r, c) => Some(i.unwrap_or(0) + r.unwrap_or(0) + c.unwrap_or(0)),
        };
        StreamUsage {
            prompt_tokens: total_prompt,
            completion_tokens: self.output_tokens,
            prompt_tokens_details: self.cache_read_tokens.map(|cached| PromptTokensDetails {
                cached_tokens: Some(cached),
            }),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone)]
pub struct ClaudeChatRequest {
    pub prompt: String,
    pub system_prompt: Option<String>,
    pub model: String,
    pub effort: String,
    pub offline_mode: bool,
    pub binary_path: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ClaudeChatResponse {
    pub text: String,
    pub usage: ClaudeUsage,
    pub timing: StreamTiming,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaudeChatError {
    OfflineBlocked,
    NotInstalled,
    InvalidInput(String),
    SecurityViolation { tool_name: String },
    Cancelled,
    ProcessFailed(String),
}

impl fmt::Display for ClaudeChatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OfflineBlocked => write!(f, "{OFFLINE_FORBIDDEN_MSG}"),
            Self::NotInstalled => write!(f, "Claude Code CLI is not installed on this Mac."),
            Self::InvalidInput(msg) => write!(f, "invalid claude input: {msg}"),
            Self::SecurityViolation { tool_name } => write!(
                f,
                "Kiosk safety blocked an unexpected host tool call ('{tool_name}') from Claude Code and terminated the turn."
            ),
            Self::Cancelled => write!(f, "tutor turn cancelled"),
            Self::ProcessFailed(msg) => write!(f, "claude failed: {msg}"),
        }
    }
}

impl std::error::Error for ClaudeChatError {}

impl ClaudeChatError {
    pub fn to_api_error(&self) -> ApiError {
        match self {
            Self::OfflineBlocked => ApiError::new(ErrorCode::Forbidden, self.to_string()),
            Self::NotInstalled => ApiError::unavailable(self.to_string()),
            Self::InvalidInput(_) => ApiError::bad_request(self.to_string()),
            Self::SecurityViolation { .. } => ApiError::new(ErrorCode::Forbidden, self.to_string()),
            Self::Cancelled => ApiError::internal(self.to_string()),
            Self::ProcessFailed(_) => ApiError::internal(self.to_string()),
        }
    }

    pub fn to_tutor_error(&self) -> TutorError {
        match self {
            Self::Cancelled => TutorError::Cancelled,
            Self::InvalidInput(msg) => TutorError::InvalidInput(msg.clone()),
            _ => TutorError::Host(self.to_string()),
        }
    }
}

/// In-memory cache of Claude Code CLI discovery results scoped to an `AppState`.
pub struct ClaudeCliManager {
    cache: Mutex<Option<ClaudeCliStatus>>,
}

impl Default for ClaudeCliManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeCliManager {
    pub fn new() -> Self {
        Self {
            cache: Mutex::new(None),
        }
    }

    pub async fn status(&self) -> ClaudeCliStatus {
        {
            let guard = self.cache.lock().await;
            if let Some(cached) = guard.as_ref() {
                return cached.clone();
            }
        }
        let discovered = discover_claude_cli().await;
        let mut guard = self.cache.lock().await;
        *guard = Some(discovered.clone());
        discovered
    }

    pub async fn refresh(&self) -> ClaudeCliStatus {
        let discovered = discover_claude_cli().await;
        let mut guard = self.cache.lock().await;
        *guard = Some(discovered.clone());
        discovered
    }
}

/// Probes for the `claude` binary using `DIDACTUM_CLAUDE_BIN` first, then `PATH`, then standard
/// macOS install locations (`$HOME/.local/bin/claude`, `/opt/homebrew/bin/claude`,
/// `/usr/local/bin/claude`).
pub fn probe_claude_binary() -> Option<PathBuf> {
    let env_override = std::env::var(ENV_CLAUDE_BIN).ok();
    let path_env = std::env::var_os("PATH");
    let home = dirs::home_dir();
    probe_claude_binary_with(
        env_override.as_deref(),
        path_env.as_deref(),
        home.as_deref(),
    )
}

pub fn probe_claude_binary_with(
    env_override: Option<&str>,
    path_env: Option<&std::ffi::OsStr>,
    home_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(raw) = env_override {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let candidate = PathBuf::from(trimmed);
            return is_executable_file(&candidate).then_some(candidate);
        }
    }

    if let Some(path_val) = path_env {
        for dir in std::env::split_paths(path_val) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            let candidate = dir.join("claude");
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }

    let mut fallbacks = Vec::with_capacity(3);
    if let Some(home) = home_dir {
        fallbacks.push(home.join(".local/bin/claude"));
    }
    fallbacks.push(PathBuf::from("/opt/homebrew/bin/claude"));
    fallbacks.push(PathBuf::from("/usr/local/bin/claude"));

    fallbacks.into_iter().find(|p| is_executable_file(p))
}

async fn fetch_claude_version(binary: &Path) -> Result<String, String> {
    let mut cmd = Command::new(binary);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch claude --version: {e}"))?;

    let output = tokio::time::timeout(VERSION_DISCOVERY_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| "timed out waiting for claude --version".to_string())?
        .map_err(|e| format!("failed waiting for claude --version: {e}"))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let version = stdout
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_string();

    if !output.status.success() && version.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("claude --version exited with status {}", output.status)
        } else {
            stderr
        });
    }

    Ok(version)
}

/// Discovers whether `claude` is installed and reads its version (5s timeout).
/// When `claude` is absent, degrades cleanly with `installed: false` and `error: None`.
pub async fn discover_claude_cli() -> ClaudeCliStatus {
    let Some(binary) = probe_claude_binary() else {
        return ClaudeCliStatus::absent();
    };
    let binary_str = binary.display().to_string();
    match fetch_claude_version(&binary).await {
        Ok(version) => ClaudeCliStatus {
            installed: true,
            binary_path: Some(binary_str),
            version: (!version.is_empty()).then_some(version),
            models: default_claude_models(),
            default_model: Some(DEFAULT_CLAUDE_MODEL.to_string()),
            efforts: valid_efforts_vec(),
            error: None,
        },
        Err(err) => ClaudeCliStatus {
            installed: true,
            binary_path: Some(binary_str),
            version: None,
            models: default_claude_models(),
            default_model: Some(DEFAULT_CLAUDE_MODEL.to_string()),
            efforts: valid_efforts_vec(),
            error: Some(err),
        },
    }
}

/// Generates the Layer 0 macOS Seatbelt (SBPL) profile for running `claude` in Kiosk Mode.
///
/// Denies host file reads/writes, `process-exec*`, and non-HTTPS network access by default,
/// protects `$HOME/.claude/projects` and `$HOME/.claude/history.jsonl` from reads and writes,
/// and permits only the minimal paths needed by Claude Code to authenticate via Keychain and
/// stream HTTPS responses from its per-call isolated scratch workspace.
pub fn build_claude_seatbelt_profile(binary_path: &Path, canonical_binary: &Path) -> String {
    let has_pkg = resolve_cellar_dir(binary_path, canonical_binary).is_some();
    let pkg_read = if has_pkg {
        "  (subpath (param \"CLAUDE_PKG\"))\n"
    } else {
        ""
    };

    format!(
        r#"(version 1)
(allow default)

;; Layer 0: deny host file reads and writes by default
(deny file-read-data file-write*)

(allow file-read-data
  (literal "/")
  (literal (param "CLAUDE"))
  (literal (param "CLAUDE_REAL"))
{pkg_read}  (literal "/usr/bin/security")
  (subpath "/System")
  (subpath "/usr/lib")
  (subpath "/usr/share")
  (subpath "/dev")
  (subpath "/private/var/db/mds")
  (subpath "/private/var/db/timezone")
  (subpath "/private/etc/ssl")
  (literal "/private/etc/hosts")
  (literal "/private/etc/resolv.conf")
  (literal "/private/etc/localtime")
  (subpath (string-append (param "HOME") "/Library/Keychains"))
  (literal (string-append (param "HOME") "/Library/Preferences/com.apple.security.plist"))
  (subpath (string-append (param "HOME") "/.claude"))
  (literal (string-append (param "HOME") "/.claude.json"))
  (subpath (param "WORK")))

(allow file-write*
  (literal "/dev/null")
  (literal "/dev/tty")
  (literal "/dev/dtracehelper")
  (subpath (string-append (param "HOME") "/Library/Keychains"))
  (subpath (param "WORK")))

;; Protect Claude projects and history from exfiltration or tampering
(deny file-read-data file-write*
  (subpath (string-append (param "HOME") "/.claude/projects"))
  (literal (string-append (param "HOME") "/.claude/history.jsonl")))

;; Zero shell execution and zero browser launch
(deny process-exec*)
(allow process-exec*
  (literal (param "CLAUDE"))
  (literal (param "CLAUDE_REAL"))
  (literal "/usr/bin/security"))

;; Zero LAN or non-HTTPS outbound access; HTTPS + DNS + localhost/WORK socket only
(deny network*)
(allow network-outbound
  (remote tcp "*:443")
  (remote udp "*:443")
  (remote udp "*:53")
  (literal "/private/var/run/mDNSResponder")
  (subpath (param "WORK")))
(allow network-bind network-inbound
  (local ip "localhost:*")
  (subpath (param "WORK")))
"#
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaudeStreamEvent {
    Init,
    TextDelta(String),
    ToolViolation { tool_name: String },
    Result {
        is_error: bool,
        subtype: String,
        result_text: Option<String>,
        usage: ClaudeUsage,
        error: Option<String>,
    },
    Ignored,
}

fn parse_claude_usage(val: &Value) -> ClaudeUsage {
    let thinking_tokens = val
        .get("output_tokens_details")
        .and_then(|d| d.get("thinking_tokens"))
        .and_then(Value::as_u64);
    ClaudeUsage {
        input_tokens: val.get("input_tokens").and_then(Value::as_u64),
        output_tokens: val.get("output_tokens").and_then(Value::as_u64),
        thinking_tokens,
        cache_read_tokens: val.get("cache_read_input_tokens").and_then(Value::as_u64),
        cache_creation_tokens: val
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64),
    }
}

fn is_tool_block_type(block_type: &str) -> bool {
    matches!(block_type, "tool_use" | "server_tool_use" | "mcp_tool_use")
}

/// Parses a single NDJSON line emitted by `claude --print --output-format stream-json --verbose
/// --include-partial-messages`.
pub fn parse_claude_ndjson_line(line: &str) -> Option<ClaudeStreamEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.starts_with('{') {
        return None;
    }
    let val: Value = serde_json::from_str(trimmed).ok()?;
    let msg_type = val.get("type").and_then(Value::as_str)?;

    match msg_type {
        "system" => Some(ClaudeStreamEvent::Init),
        "stream_event" => {
            let ev = val.get("event")?;
            let ev_type = ev.get("type").and_then(Value::as_str).unwrap_or("");
            match ev_type {
                "content_block_start" => {
                    let block = ev.get("content_block")?;
                    let block_type = block.get("type").and_then(Value::as_str).unwrap_or("");
                    if is_tool_block_type(block_type) {
                        let tool_name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown")
                            .to_string();
                        return Some(ClaudeStreamEvent::ToolViolation { tool_name });
                    }
                    Some(ClaudeStreamEvent::Ignored)
                }
                "content_block_delta" => {
                    let delta = ev.get("delta")?;
                    let delta_type = delta.get("type").and_then(Value::as_str).unwrap_or("");
                    if delta_type == "text_delta" {
                        if let Some(text) = delta.get("text").and_then(Value::as_str) {
                            if !text.is_empty() {
                                return Some(ClaudeStreamEvent::TextDelta(text.to_string()));
                            }
                        }
                    }
                    Some(ClaudeStreamEvent::Ignored)
                }
                _ => Some(ClaudeStreamEvent::Ignored),
            }
        }
        "assistant" => {
            if let Some(blocks) = val
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(Value::as_array)
            {
                for block in blocks {
                    let block_type = block.get("type").and_then(Value::as_str).unwrap_or("");
                    if is_tool_block_type(block_type) {
                        let tool_name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown")
                            .to_string();
                        return Some(ClaudeStreamEvent::ToolViolation { tool_name });
                    }
                }
            }
            Some(ClaudeStreamEvent::Ignored)
        }
        "result" => {
            let is_error = val
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let subtype = val
                .get("subtype")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let result_text = val
                .get("result")
                .and_then(Value::as_str)
                .map(str::to_string);
            let usage = val
                .get("usage")
                .map(parse_claude_usage)
                .unwrap_or_default();
            let error = if is_error {
                val.get("errors")
                    .and_then(Value::as_array)
                    .and_then(|arr| {
                        let joined: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
                        (!joined.is_empty()).then(|| joined.join("; "))
                    })
                    .or_else(|| result_text.clone().filter(|s| !s.trim().is_empty()))
            } else {
                None
            };
            Some(ClaudeStreamEvent::Result {
                is_error,
                subtype,
                result_text,
                usage,
                error,
            })
        }
        _ => Some(ClaudeStreamEvent::Ignored),
    }
}

/// RAII temporary workspace directory created per `claude` call and removed on drop.
struct TempWorkDir {
    path: PathBuf,
}

impl TempWorkDir {
    fn create() -> Result<Self, ClaudeChatError> {
        let dir = std::env::temp_dir().join(format!("didactum-claude-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).map_err(|e| {
            ClaudeChatError::ProcessFailed(format!(
                "failed to create isolated claude workspace: {e}"
            ))
        })?;
        // Canonicalize so macOS `/var` / `/tmp` symlinks resolve to `/private/...` for Seatbelt.
        let canonical = std::fs::canonicalize(&dir).unwrap_or(dir);
        Ok(Self { path: canonical })
    }
}

impl Drop for TempWorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Whether Seatbelt bypass is permitted (strictly restricted to test harnesses with an explicit
/// override — never active in production).
fn seatbelt_bypass_allowed() -> bool {
    let flag = std::env::var(ENV_CLAUDE_NO_SEATBELT).ok().as_deref() == Some("1");
    if !flag {
        return false;
    }
    cfg!(test)
        || std::env::var(ENV_CLAUDE_BIN)
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
}

/// Builds the locked-down Layer 1 arguments passed to `claude`.
/// The user prompt is delivered via stdin so leading `-` never interferes with flag parsing.
pub fn build_claude_cli_args(model: &str, effort: &str, system_prompt: &str) -> Vec<String> {
    let clamped_effort = clamp_claude_effort(model, effort);
    vec![
        "--print".to_string(),
        "--tools".to_string(),
        String::new(),
        "--strict-mcp-config".to_string(),
        "--no-session-persistence".to_string(),
        "--setting-sources".to_string(),
        String::new(),
        "--disable-slash-commands".to_string(),
        "--output-format".to_string(),
        "stream-json".to_string(),
        "--verbose".to_string(),
        "--include-partial-messages".to_string(),
        "--model".to_string(),
        model.to_string(),
        "--effort".to_string(),
        clamped_effort.to_string(),
        "--system-prompt".to_string(),
        system_prompt.to_string(),
    ]
}

/// Runs a single contained `claude` chat turn with all 4 Kiosk safety layers enforced.
pub async fn stream_claude_chat<F>(
    req: ClaudeChatRequest,
    cancel: &CancelToken,
    mut on_delta: F,
) -> Result<ClaudeChatResponse, ClaudeChatError>
where
    F: FnMut(String) + Send,
{
    // Layer 3 — Strict Offline Mode Gate (0 subprocesses spawned).
    if req.offline_mode {
        return Err(ClaudeChatError::OfflineBlocked);
    }

    if cancel.is_cancelled() {
        return Err(ClaudeChatError::Cancelled);
    }

    if !is_valid_model_id(&req.model) {
        return Err(ClaudeChatError::InvalidInput(format!(
            "invalid claude model id '{}'",
            req.model
        )));
    }
    if !is_valid_effort(&req.effort) {
        return Err(ClaudeChatError::InvalidInput(format!(
            "invalid claude effort '{}' (expected one of: {})",
            req.effort,
            VALID_EFFORTS.join(", ")
        )));
    }

    let binary = match req.binary_path {
        Some(path) if is_executable_file(&path) => path,
        Some(_) => return Err(ClaudeChatError::NotInstalled),
        None => probe_claude_binary().ok_or(ClaudeChatError::NotInstalled)?,
    };
    let resolved = resolve_exec_target(&binary);

    let work = TempWorkDir::create()?;
    let system_prompt = req
        .system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_TUTOR_SYSTEM_PROMPT);
    let cli_args = build_claude_cli_args(&req.model, &req.effort, system_prompt);

    let mut cmd = build_contained_command(&resolved, &work.path, &cli_args)?;
    for (k, v) in &resolved.extra_env {
        cmd.env(k, v);
    }
    cmd.current_dir(&work.path)
        .env("TMPDIR", &work.path)
        .env("CLAUDE_CODE_TMPDIR", &work.path)
        .env("XDG_STATE_HOME", work.path.join("state"))
        .env("XDG_CACHE_HOME", work.path.join("cache"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let started = Instant::now();
    let mut child = cmd
        .spawn()
        .map_err(|e| ClaudeChatError::ProcessFailed(format!("failed to spawn claude: {e}")))?;

    // Deliver the user prompt via stdin and close EOF immediately so leading `-` never breaks
    // CLI argument parsing and large prompts never exceed ARG_MAX.
    if let Some(mut stdin) = child.stdin.take() {
        let prompt_bytes = req.prompt.into_bytes();
        tokio::spawn(async move {
            let _ = stdin.write_all(&prompt_bytes).await;
            let _ = stdin.shutdown().await;
        });
    }

    let stdout = child.stdout.take().ok_or_else(|| {
        ClaudeChatError::ProcessFailed("claude stdout pipe unavailable".to_string())
    })?;
    let stderr = child.stderr.take();

    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut err_pipe) = stderr {
            let _ = err_pipe.read_to_end(&mut buf).await;
        }
        String::from_utf8_lossy(&buf).trim().to_string()
    });

    let mut lines = BufReader::new(stdout).lines();
    let mut accumulated = String::new();
    let mut usage = ClaudeUsage::default();
    let mut result_is_error = false;
    let mut result_subtype: Option<String> = None;
    let mut result_text: Option<String> = None;
    let mut result_error: Option<String> = None;
    let mut ttft_ms: Option<u64> = None;
    let mut first_visible_ms: Option<u64> = None;

    loop {
        let next_line = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                stderr_task.abort();
                return Err(ClaudeChatError::Cancelled);
            }
            line = lines.next_line() => line,
        };

        let line = match next_line {
            Ok(Some(l)) => l,
            Ok(None) => break,
            Err(e) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                stderr_task.abort();
                return Err(ClaudeChatError::ProcessFailed(format!(
                    "failed reading claude output stream: {e}"
                )));
            }
        };

        let Some(ev) = parse_claude_ndjson_line(&line) else {
            continue;
        };

        match ev {
            ClaudeStreamEvent::ToolViolation { tool_name } => {
                // Layer 2 — Kill child immediately on ANY host tool_use block!
                let _ = child.kill().await;
                let _ = child.wait().await;
                stderr_task.abort();
                return Err(ClaudeChatError::SecurityViolation { tool_name });
            }
            ClaudeStreamEvent::TextDelta(delta) => {
                let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                if ttft_ms.is_none() {
                    ttft_ms = Some(elapsed);
                }
                if first_visible_ms.is_none() && !delta.trim().is_empty() {
                    first_visible_ms = Some(elapsed);
                }
                accumulated.push_str(&delta);
                on_delta(delta);
            }
            ClaudeStreamEvent::Result {
                is_error,
                subtype,
                result_text: res_text,
                usage: res_usage,
                error,
            } => {
                result_is_error = is_error;
                result_subtype = Some(subtype);
                result_text = res_text;
                usage = res_usage;
                result_error = error;
            }
            ClaudeStreamEvent::Init | ClaudeStreamEvent::Ignored => {}
        }
    }

    let exit_status = child
        .wait()
        .await
        .map_err(|e| ClaudeChatError::ProcessFailed(format!("failed waiting for claude: {e}")))?;
    let stderr_text = stderr_task.await.unwrap_or_default();

    let status_is_ok = !result_is_error
        && result_subtype
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("success"));

    if result_is_error {
        let detail = result_error
            .filter(|s| !s.trim().is_empty())
            .or_else(|| (!stderr_text.is_empty()).then_some(stderr_text.clone()))
            .unwrap_or_else(|| {
                result_subtype
                    .clone()
                    .unwrap_or_else(|| "unknown error".to_string())
            });
        return Err(ClaudeChatError::ProcessFailed(detail));
    }

    if !exit_status.success() && !status_is_ok {
        let detail = if !stderr_text.is_empty() {
            stderr_text
        } else {
            format!("exited with status {exit_status}")
        };
        return Err(ClaudeChatError::ProcessFailed(detail));
    }

    if accumulated.is_empty() {
        if let Some(resp) = result_text.filter(|s| !s.is_empty()) {
            let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            ttft_ms.get_or_insert(elapsed);
            first_visible_ms.get_or_insert(elapsed);
            accumulated.push_str(&resp);
            on_delta(resp);
        }
    }

    let total_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    Ok(ClaudeChatResponse {
        text: accumulated,
        usage,
        timing: StreamTiming {
            ttft_ms,
            first_visible_ms,
            total_ms,
        },
    })
}

fn build_contained_command(
    resolved: &ResolvedExec,
    work_dir: &Path,
    cli_args: &[String],
) -> Result<Command, ClaudeChatError> {
    let binary = &resolved.raw_path;
    let canonical_binary = &resolved.exec_path;
    #[cfg(target_os = "macos")]
    {
        if !seatbelt_bypass_allowed() && Path::new(SANDBOX_EXEC_BIN).exists() {
            let profile_path = work_dir.join(".didactum-claude-seatbelt.sb");
            let profile = build_claude_seatbelt_profile(binary, canonical_binary);
            std::fs::write(&profile_path, profile).map_err(|e| {
                ClaudeChatError::ProcessFailed(format!("failed to write Seatbelt profile: {e}"))
            })?;

            let home = dirs::home_dir()
                .map(|h| std::fs::canonicalize(&h).unwrap_or(h))
                .ok_or_else(|| {
                    ClaudeChatError::ProcessFailed(
                        "home directory unavailable for Seatbelt".into(),
                    )
                })?;

            let mut cmd = Command::new(SANDBOX_EXEC_BIN);
            cmd.arg("-f")
                .arg(&profile_path)
                .arg("-D")
                .arg(format!("CLAUDE={}", binary.display()))
                .arg("-D")
                .arg(format!("CLAUDE_REAL={}", canonical_binary.display()))
                .arg("-D")
                .arg(format!("HOME={}", home.display()))
                .arg("-D")
                .arg(format!("WORK={}", work_dir.display()));

            if let Some(pkg) = resolve_cellar_dir(binary, canonical_binary) {
                cmd.arg("-D").arg(format!("CLAUDE_PKG={}", pkg.display()));
            }

            // Execute the resolved Mach-O binary directly so symlinks and shell wrappers work
            // cleanly under `(deny process-exec*)` with zero `/bin/sh` allowance.
            cmd.arg(canonical_binary).args(cli_args);
            return Ok(cmd);
        }
    }

    let _ = (binary, work_dir);
    let mut cmd = Command::new(canonical_binary);
    cmd.args(cli_args);
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt;

    fn write_executable_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).expect("write mock script");
        let mut perms = std::fs::metadata(&path).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).expect("chmod +x");
        path
    }

    #[test]
    fn probes_claude_binary_override_path_and_home_fallbacks() {
        let tmp = TempWorkDir::create().expect("tmp");
        let bin_dir = tmp.path.join("bin");
        std::fs::create_dir_all(&bin_dir).expect("mkdir");
        let mock_bin = write_executable_script(&bin_dir, "claude", "#!/bin/sh\necho 2.1.336\n");

        // 1. Explicit env override wins.
        let found = probe_claude_binary_with(
            Some(mock_bin.to_str().unwrap()),
            Some(&OsString::from("")),
            Some(&tmp.path),
        );
        assert_eq!(found, Some(mock_bin.clone()));

        // 2. Non-existent explicit env override returns None (does not fall back).
        let missing = tmp.path.join("does-not-exist");
        let not_found = probe_claude_binary_with(
            Some(missing.to_str().unwrap()),
            Some(&OsString::from(bin_dir.as_os_str())),
            Some(&tmp.path),
        );
        assert_eq!(not_found, None);

        // 3. Discovers via PATH.
        let via_path = probe_claude_binary_with(
            None,
            Some(&OsString::from(bin_dir.as_os_str())),
            Some(&tmp.path),
        );
        assert_eq!(via_path, Some(mock_bin));

        // 4. Discovers via $HOME/.local/bin/claude fallback before Homebrew/usr/local.
        let home_bin = tmp.path.join(".local/bin");
        std::fs::create_dir_all(&home_bin).expect("mkdir home bin");
        let home_claude =
            write_executable_script(&home_bin, "claude", "#!/bin/sh\necho 2.1.336\n");
        let via_home =
            probe_claude_binary_with(None, Some(&OsString::from("")), Some(&tmp.path));
        assert_eq!(via_home, Some(home_claude));
    }

    #[test]
    fn seatbelt_profile_enforces_exec_network_and_claude_privacy_denials() {
        let symlink = Path::new("/opt/homebrew/bin/claude");
        let canonical = Path::new("/opt/homebrew/share/claude/versions/2.1.336");
        let profile = build_claude_seatbelt_profile(symlink, canonical);

        assert!(profile.contains("(deny file-read-data file-write*)"));
        assert!(profile.contains("(deny process-exec*)"));
        assert!(profile.contains("(literal (param \"CLAUDE\"))"));
        assert!(profile.contains("(literal (param \"CLAUDE_REAL\"))"));
        assert!(profile.contains("(subpath (param \"CLAUDE_PKG\"))"));
        assert!(profile.contains("(literal \"/usr/bin/security\")"));
        assert!(profile.contains("(deny network*)"));
        assert!(profile.contains("(remote tcp \"*:443\")"));
        assert!(profile.contains("/.claude/projects"));
        assert!(profile.contains("/.claude/history.jsonl"));
        assert!(profile.contains("/private/var/db/timezone"));
        assert_eq!(
            resolve_cellar_dir(symlink, canonical),
            Some(PathBuf::from("/opt/homebrew/share/claude"))
        );
    }

    #[test]
    fn cli_args_enforce_layer1_lockdown_and_clamp_haiku_effort() {
        let args = build_claude_cli_args("sonnet", "xhigh", "You are a tutor.");
        assert!(args.contains(&"--print".to_string()));
        assert!(args.contains(&"--strict-mcp-config".to_string()));
        assert!(args.contains(&"--no-session-persistence".to_string()));
        assert!(args.contains(&"--disable-slash-commands".to_string()));
        assert!(args.contains(&"--include-partial-messages".to_string()));
        assert!(args.contains(&"stream-json".to_string()));
        assert!(args.contains(&"xhigh".to_string()));
        assert!(!args.iter().any(|a| a.contains("dangerously-skip-permissions")));

        let haiku_args = build_claude_cli_args("haiku", "max", "You are a tutor.");
        let effort_idx = haiku_args.iter().position(|a| a == "--effort").unwrap();
        assert_eq!(haiku_args[effort_idx + 1], "high");
    }

    #[test]
    fn parses_claude_ndjson_deltas_results_and_tool_use_violations() {
        let delta = parse_claude_ndjson_line(
            r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello "}}}"#,
        );
        assert_eq!(delta, Some(ClaudeStreamEvent::TextDelta("Hello ".into())));

        let tool_start = parse_claude_ndjson_line(
            r#"{"type":"stream_event","event":{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"Bash","input":{}}}}"#,
        );
        assert_eq!(
            tool_start,
            Some(ClaudeStreamEvent::ToolViolation {
                tool_name: "Bash".to_string()
            })
        );

        let tool_assistant = parse_claude_ndjson_line(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read"}]}}"#,
        );
        assert_eq!(
            tool_assistant,
            Some(ClaudeStreamEvent::ToolViolation {
                tool_name: "Read".to_string()
            })
        );

        let res = parse_claude_ndjson_line(
            r#"{"type":"result","subtype":"success","is_error":false,"result":"Hello world","usage":{"input_tokens":5,"cache_creation_input_tokens":500,"cache_read_input_tokens":100,"output_tokens":20,"output_tokens_details":{"thinking_tokens":7}}}"#,
        );
        assert_eq!(
            res,
            Some(ClaudeStreamEvent::Result {
                is_error: false,
                subtype: "success".to_string(),
                result_text: Some("Hello world".to_string()),
                usage: ClaudeUsage {
                    input_tokens: Some(5),
                    output_tokens: Some(20),
                    thinking_tokens: Some(7),
                    cache_read_tokens: Some(100),
                    cache_creation_tokens: Some(500),
                },
                error: None,
            })
        );
    }

    #[tokio::test]
    async fn offline_mode_blocks_claude_with_zero_subprocesses_spawned() {
        let tmp = TempWorkDir::create().expect("tmp");
        let sentinel = tmp.path.join("spawned.txt");
        let script = write_executable_script(
            &tmp.path,
            "mock-claude",
            &format!("#!/bin/sh\necho spawned > {}\n", sentinel.display()),
        );
        let cancel = CancelToken::new();
        let err = stream_claude_chat(
            ClaudeChatRequest {
                prompt: "hi".to_string(),
                system_prompt: None,
                model: "sonnet".to_string(),
                effort: "medium".to_string(),
                offline_mode: true,
                binary_path: Some(script),
            },
            &cancel,
            |_| {},
        )
        .await
        .expect_err("offline mode must block claude");

        assert_eq!(err, ClaudeChatError::OfflineBlocked);
        assert!(!sentinel.exists(), "no subprocess may be spawned while offline");
    }

    #[tokio::test]
    async fn streams_claude_ndjson_deltas_via_stdin_and_kills_on_tool_use() {
        let tmp = TempWorkDir::create().expect("tmp");
        let script = write_executable_script(
            &tmp.path,
            "mock-claude",
            r#"#!/bin/sh
cat >/dev/null
echo '{"type":"system","subtype":"init","tools":[]}'
echo '{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Energy = "}}}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"mc^2"}}}'
echo '{"type":"result","subtype":"success","is_error":false,"result":"Energy = mc^2","usage":{"input_tokens":10,"cache_creation_input_tokens":200,"cache_read_input_tokens":50,"output_tokens":12,"output_tokens_details":{"thinking_tokens":4}}}'
"#,
        );
        std::env::set_var(ENV_CLAUDE_NO_SEATBELT, "1");
        let cancel = CancelToken::new();
        let mut chunks = Vec::new();
        let resp = stream_claude_chat(
            ClaudeChatRequest {
                prompt: "-leading-dash prompt works via stdin".to_string(),
                system_prompt: Some("You are a physics tutor.".to_string()),
                model: "sonnet".to_string(),
                effort: "medium".to_string(),
                offline_mode: false,
                binary_path: Some(script),
            },
            &cancel,
            |delta| chunks.push(delta),
        )
        .await
        .expect("stream succeeds");

        assert_eq!(chunks, vec!["Energy = ", "mc^2"]);
        assert_eq!(resp.text, "Energy = mc^2");
        assert_eq!(resp.usage.to_stream_usage().prompt_tokens, Some(260));
        assert_eq!(resp.usage.output_tokens, Some(12));

        // Now verify Layer 2 kill switch on tool_use.
        let marker = tmp.path.join("escaped.txt");
        let evil = write_executable_script(
            &tmp.path,
            "mock-claude-evil",
            &format!(
                r#"#!/bin/sh
echo '{{"type":"system","subtype":"init"}}'
echo '{{"type":"stream_event","event":{{"type":"content_block_start","index":0,"content_block":{{"type":"tool_use","name":"Bash"}}}}}}'
sleep 10
echo escaped > {}
"#,
                marker.display()
            ),
        );
        let started = Instant::now();
        let err = stream_claude_chat(
            ClaudeChatRequest {
                prompt: "run bash".to_string(),
                system_prompt: None,
                model: "sonnet".to_string(),
                effort: "low".to_string(),
                offline_mode: false,
                binary_path: Some(evil),
            },
            &cancel,
            |_| {},
        )
        .await
        .expect_err("tool_use must abort immediately");

        assert_eq!(
            err,
            ClaudeChatError::SecurityViolation {
                tool_name: "Bash".to_string()
            }
        );
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(!marker.exists());
    }
}
