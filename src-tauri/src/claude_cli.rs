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
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tutor::{
    CancelToken, ExternalDelta, PromptTokensDetails, StreamTiming, StreamUsage, TutorError,
};

pub use crate::cli_sandbox::{
    exit_failure, next_stream_line, spawn_stderr_collector, StreamAccumulator, StreamBreak,
    CliDiscoveryCache, DiscoveredCli,
    is_executable_file, is_valid_effort, is_valid_model_id, resolve_cellar_dir,
    resolve_exec_target, valid_efforts_vec, ResolvedExec, VALID_EFFORTS,
};
use crate::cli_sandbox::{
    build_contained_command, is_cached_binary_alive, kill_and_reap,
    probe_binary_with, SeatbeltSpec, TempWorkDir,
    ABSENT_CACHE_TTL,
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

const CLAUDE_ENV_ALLOWLIST: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CONFIG_DIR",
];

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
    /// Normalized visual attachments (photos, converted HEICs, rendered scanned PDF pages) sent
    /// via `--input-format stream-json` base64 image blocks with `--tools ""` (zero host tools).
    pub images: Vec<tutor::ExternalImage>,
}

#[derive(Debug, Clone)]
pub struct ClaudeChatResponse {
    pub text: String,
    pub reasoning: Option<String>,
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
    SpawnFailed(String),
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
            Self::SpawnFailed(msg) => write!(f, "failed to launch claude: {msg}"),
            Self::ProcessFailed(msg) => write!(f, "claude failed: {msg}"),
        }
    }
}

impl std::error::Error for ClaudeChatError {}

impl ClaudeChatError {
    pub fn to_api_error(&self) -> ApiError {
        match self {
            Self::OfflineBlocked => ApiError::new(ErrorCode::Forbidden, self.to_string()),
            Self::NotInstalled | Self::SpawnFailed(_) => ApiError::unavailable(self.to_string()),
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

/// Self-healing in-memory cache of Claude Code CLI discovery results scoped to an `AppState`.
///
/// - When cached as `installed: false`, automatically re-probes after `absent_ttl` (default 60s)
///   so post-launch installations are discovered without restarting Didactum.
/// - When cached as `installed: true`, validates both `binary_path` and its unwrapped exec target
///   on every read (`is_cached_binary_alive`) and re-probes automatically if `claude update` or a
///   Homebrew upgrade swapped or removed the binary.
pub struct ClaudeCliManager {
    cache: CliDiscoveryCache<ClaudeCliStatus>,
}

impl DiscoveredCli for ClaudeCliStatus {
    fn installed(&self) -> bool {
        self.installed
    }

    fn binary_path(&self) -> Option<&str> {
        self.binary_path.as_deref()
    }
}

impl Default for ClaudeCliManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeCliManager {
    pub fn new() -> Self {
        Self::with_absent_ttl(ABSENT_CACHE_TTL)
    }

    pub fn with_absent_ttl(absent_ttl: Duration) -> Self {
        Self {
            cache: CliDiscoveryCache::with_absent_ttl("claude", absent_ttl),
        }
    }

    pub async fn invalidate(&self) {
        self.cache.invalidate().await;
    }

    pub async fn status(&self) -> ClaudeCliStatus {
        self.cache.status(discover_claude_cli).await
    }

    pub async fn refresh(&self) -> ClaudeCliStatus {
        self.cache.refresh(discover_claude_cli).await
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
    let mut fallbacks = Vec::with_capacity(3);
    if let Some(home) = home_dir {
        fallbacks.push(home.join(".local/bin/claude"));
    }
    fallbacks.push(PathBuf::from("/opt/homebrew/bin/claude"));
    fallbacks.push(PathBuf::from("/usr/local/bin/claude"));
    probe_binary_with("claude", env_override, path_env, &fallbacks)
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
    ThinkingDelta(String),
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
                    } else if delta_type == "thinking_delta" {
                        if let Some(thinking) = delta.get("thinking").and_then(Value::as_str) {
                            if !thinking.is_empty() {
                                return Some(ClaudeStreamEvent::ThinkingDelta(
                                    thinking.to_string(),
                                ));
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

/// Builds the locked-down Layer 1 arguments passed to `claude`.
/// The user prompt is delivered via stdin so leading `-` never interferes with flag parsing.
pub fn build_claude_cli_args(model: &str, effort: &str, system_prompt: &str) -> Vec<String> {
    build_claude_cli_args_for_input(model, effort, system_prompt, false)
}

/// Builds the locked-down Layer 1 arguments passed to `claude`, optionally enabling
/// `--input-format stream-json` for multimodal base64 image blocks (still with `--tools ""`).
pub fn build_claude_cli_args_for_input(
    model: &str,
    effort: &str,
    system_prompt: &str,
    stream_json_input: bool,
) -> Vec<String> {
    let clamped_effort = clamp_claude_effort(model, effort);
    let mut args = vec![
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
    ];
    if stream_json_input {
        args.push("--input-format".to_string());
        args.push("stream-json".to_string());
    }
    args
}

/// Serializes one NDJSON user turn carrying text + base64 image blocks for
/// `claude --input-format stream-json`.
pub fn build_claude_stream_json_input(prompt: &str, images: &[tutor::ExternalImage]) -> String {
    let mut blocks = Vec::with_capacity(1 + images.len());
    blocks.push(serde_json::json!({
        "type": "text",
        "text": prompt,
    }));
    for img in images {
        blocks.push(serde_json::json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": img.media_type,
                "data": img.base64_data,
            }
        }));
    }
    let payload = serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": blocks,
        }
    });
    format!("{payload}\n")
}

/// Runs a single contained `claude` chat turn with all 4 Kiosk safety layers enforced, streaming
/// visible text deltas to `on_delta`.
pub async fn stream_claude_chat<F>(
    req: ClaudeChatRequest,
    cancel: &CancelToken,
    mut on_delta: F,
) -> Result<ClaudeChatResponse, ClaudeChatError>
where
    F: FnMut(String) + Send,
{
    stream_claude_chat_events(req, cancel, move |ev| {
        if let ExternalDelta::Text(delta) = ev {
            on_delta(delta);
        }
    })
    .await
}

/// Runs a single contained `claude` chat turn with all 4 Kiosk safety layers enforced, streaming
/// BOTH live reasoning deltas (`ExternalDelta::Thinking`) and visible text deltas
/// (`ExternalDelta::Text`).
pub async fn stream_claude_chat_events<F>(
    req: ClaudeChatRequest,
    cancel: &CancelToken,
    mut on_event: F,
) -> Result<ClaudeChatResponse, ClaudeChatError>
where
    F: FnMut(ExternalDelta) + Send,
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
        Some(path) if is_cached_binary_alive(path.to_str()) => path,
        Some(path) => {
            return Err(ClaudeChatError::SpawnFailed(format!(
                "claude binary '{}' is missing or not executable",
                path.display()
            )));
        }
        None => probe_claude_binary().ok_or(ClaudeChatError::NotInstalled)?,
    };
    let resolved = resolve_exec_target(&binary);

    let work = TempWorkDir::create("claude").map_err(|e| {
        ClaudeChatError::ProcessFailed(format!("failed to create isolated claude workspace: {e}"))
    })?;
    let system_prompt = req
        .system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_TUTOR_SYSTEM_PROMPT);
    let has_images = !req.images.is_empty();
    let cli_args =
        build_claude_cli_args_for_input(&req.model, &req.effort, system_prompt, has_images);

    let state_dir = work.path().join("state");
    let cache_dir = work.path().join("cache");
    let seatbelt = SeatbeltSpec {
        profile_filename: ".didactum-claude-seatbelt.sb",
        profile_body: build_claude_seatbelt_profile(&resolved.raw_path, &resolved.exec_path),
        binary_param: "CLAUDE",
        real_binary_param: "CLAUDE_REAL",
        cellar_param: "CLAUDE_PKG",
        legacy_no_seatbelt_env: ENV_CLAUDE_NO_SEATBELT,
        bin_override_env: ENV_CLAUDE_BIN,
    };
    let mut cmd = build_contained_command(
        &resolved,
        work.path(),
        &cli_args,
        &seatbelt,
        CLAUDE_ENV_ALLOWLIST,
        &[
            ("CLAUDE_CODE_TMPDIR", work.path().as_os_str()),
            ("XDG_STATE_HOME", state_dir.as_os_str()),
            ("XDG_CACHE_HOME", cache_dir.as_os_str()),
        ],
    )
    .map_err(ClaudeChatError::ProcessFailed)?;
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let started = Instant::now();
    let mut child = cmd
        .spawn()
        .map_err(|e| ClaudeChatError::SpawnFailed(format!("failed to spawn claude: {e}")))?;

    // Deliver the user prompt (or multimodal stream-json turn) via stdin and close EOF immediately
    // so leading `-` never breaks CLI argument parsing and large prompts never exceed ARG_MAX.
    if let Some(mut stdin) = child.stdin.take() {
        let stdin_payload = if has_images {
            build_claude_stream_json_input(&req.prompt, &req.images)
        } else {
            req.prompt
        };
        let prompt_bytes = stdin_payload.into_bytes();
        tokio::spawn(async move {
            let _ = stdin.write_all(&prompt_bytes).await;
            let _ = stdin.shutdown().await;
        });
    }

    let stdout = child.stdout.take().ok_or_else(|| {
        ClaudeChatError::ProcessFailed("claude stdout pipe unavailable".to_string())
    })?;
    let stderr = child.stderr.take();

    let stderr_task = spawn_stderr_collector(stderr);

    let mut lines = BufReader::new(stdout).lines();
    let mut acc = StreamAccumulator::new(started);
    let mut saw_any_event = false;
    let mut usage = ClaudeUsage::default();
    let mut result_is_error = false;
    let mut result_subtype: Option<String> = None;
    let mut result_text: Option<String> = None;
    let mut result_error: Option<String> = None;

    loop {
        let line = match next_stream_line(&mut lines, cancel, &mut child, &stderr_task).await {
            Ok(Some(l)) => l,
            Ok(None) => break,
            Err(StreamBreak::Cancelled) => return Err(ClaudeChatError::Cancelled),
            Err(StreamBreak::Read(e)) => {
                return Err(ClaudeChatError::ProcessFailed(format!(
                    "failed reading claude output stream: {e}"
                )));
            }
        };

        let Some(ev) = parse_claude_ndjson_line(&line) else {
            continue;
        };
        saw_any_event = true;

        match ev {
            ClaudeStreamEvent::ToolViolation { tool_name } => {
                // Layer 2 — Kill child immediately on ANY host tool_use block!
                kill_and_reap(&mut child).await;
                stderr_task.abort();
                return Err(ClaudeChatError::SecurityViolation { tool_name });
            }
            ClaudeStreamEvent::ThinkingDelta(delta) => {
                acc.push_thinking(&delta);
                on_event(ExternalDelta::Thinking(delta));
            }
            ClaudeStreamEvent::TextDelta(delta) => {
                acc.push_text(&delta);
                on_event(ExternalDelta::Text(delta));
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
        let (detail, spawn_failed) =
            exit_failure(exit_status, &stderr_text, saw_any_event, !acc.text.is_empty());
        return Err(if spawn_failed {
            ClaudeChatError::SpawnFailed(detail)
        } else {
            ClaudeChatError::ProcessFailed(detail)
        });
    }

    if let Some(resp) = acc.adopt_final_text(result_text) {
        on_event(ExternalDelta::Text(resp));
    }

    let (text, reasoning, timing) = acc.finish();
    Ok(ClaudeChatResponse {
        text,
        reasoning,
        usage,
        timing,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt;

    static TEST_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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
        let tmp = TempWorkDir::create("claude-probe").expect("tmp");
        let bin_dir = tmp.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("mkdir");
        let mock_bin = write_executable_script(&bin_dir, "claude", "#!/bin/sh\necho 2.1.336\n");

        let found = probe_claude_binary_with(
            Some(mock_bin.to_str().unwrap()),
            Some(&OsString::from("")),
            Some(tmp.path()),
        );
        assert_eq!(found, Some(mock_bin.clone()));

        let missing = tmp.path().join("does-not-exist");
        let not_found = probe_claude_binary_with(
            Some(missing.to_str().unwrap()),
            Some(&OsString::from(bin_dir.as_os_str())),
            Some(tmp.path()),
        );
        assert_eq!(not_found, None);

        let via_path = probe_claude_binary_with(
            None,
            Some(&OsString::from(bin_dir.as_os_str())),
            Some(tmp.path()),
        );
        assert_eq!(via_path, Some(mock_bin));

        let home_bin = tmp.path().join(".local/bin");
        std::fs::create_dir_all(&home_bin).expect("mkdir home bin");
        let home_claude =
            write_executable_script(&home_bin, "claude", "#!/bin/sh\necho 2.1.336\n");
        let via_home =
            probe_claude_binary_with(None, Some(&OsString::from("")), Some(tmp.path()));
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
    fn parses_claude_ndjson_thinking_text_results_and_tool_use_violations() {
        let thinking = parse_claude_ndjson_line(
            r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Let me derive E = mc^2..."}}}"#,
        );
        assert_eq!(
            thinking,
            Some(ClaudeStreamEvent::ThinkingDelta(
                "Let me derive E = mc^2...".into()
            ))
        );

        let delta = parse_claude_ndjson_line(
            r#"{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Hello "}}}"#,
        );
        assert_eq!(delta, Some(ClaudeStreamEvent::TextDelta("Hello ".into())));

        let tool_start = parse_claude_ndjson_line(
            r#"{"type":"stream_event","event":{"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"toolu_1","name":"Bash","input":{}}}}"#,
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
        let tmp = TempWorkDir::create("claude-offline").expect("tmp");
        let sentinel = tmp.path().join("spawned.txt");
        let script = write_executable_script(
            tmp.path(),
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
                images: Vec::new(),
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
    async fn streams_claude_thinking_and_text_deltas_via_stdin_and_kills_on_tool_use() {
        let tmp = TempWorkDir::create("claude-stream").expect("tmp");
        let script = write_executable_script(
            tmp.path(),
            "mock-claude",
            r#"#!/bin/sh
cat >/dev/null
echo '{"type":"system","subtype":"init","tools":[]}'
echo '{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Mass-energy "}}}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"equivalence."}}}'
echo '{"type":"stream_event","event":{"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Energy = "}}}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"mc^2"}}}'
echo '{"type":"result","subtype":"success","is_error":false,"result":"Energy = mc^2","usage":{"input_tokens":10,"cache_creation_input_tokens":200,"cache_read_input_tokens":50,"output_tokens":12,"output_tokens_details":{"thinking_tokens":4}}}'
"#,
        );
        std::env::set_var(ENV_CLAUDE_NO_SEATBELT, "1");
        let cancel = CancelToken::new();
        let mut thinking_chunks = Vec::new();
        let mut text_chunks = Vec::new();
        let resp = stream_claude_chat_events(
            ClaudeChatRequest {
                prompt: "-leading-dash prompt works via stdin".to_string(),
                system_prompt: Some("You are a physics tutor.".to_string()),
                model: "sonnet".to_string(),
                effort: "medium".to_string(),
                offline_mode: false,
                binary_path: Some(script),
                images: Vec::new(),
            },
            &cancel,
            |ev| match ev {
                ExternalDelta::Thinking(t) => thinking_chunks.push(t),
                ExternalDelta::Text(t) => text_chunks.push(t),
            },
        )
        .await
        .expect("stream succeeds");

        assert_eq!(thinking_chunks, vec!["Mass-energy ", "equivalence."]);
        assert_eq!(text_chunks, vec!["Energy = ", "mc^2"]);
        assert_eq!(resp.text, "Energy = mc^2");
        assert_eq!(
            resp.reasoning.as_deref(),
            Some("Mass-energy equivalence.")
        );
        assert_eq!(resp.usage.to_stream_usage().prompt_tokens, Some(260));
        assert_eq!(resp.usage.output_tokens, Some(12));

        // Now verify Layer 2 kill switch on tool_use.
        let marker = tmp.path().join("escaped.txt");
        let evil = write_executable_script(
            tmp.path(),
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
                images: Vec::new(),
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

    #[tokio::test]
    async fn manager_auto_heals_stale_cached_binary_and_absent_ttl() {
        let _lock = TEST_ENV_LOCK.lock().await;
        let tmp = TempWorkDir::create("claude-heal").expect("tmp");
        let bin_path = tmp.path().join("mock-claude");
        let prev = std::env::var(ENV_CLAUDE_BIN).ok();
        std::env::set_var(ENV_CLAUDE_BIN, &bin_path);

        // 1. Binary starts absent -> cached as installed: false.
        let mgr = ClaudeCliManager::with_absent_ttl(Duration::from_millis(30));
        let s1 = mgr.status().await;
        assert!(!s1.installed);

        // 2. Binary appears post-launch -> detected automatically once absent TTL expires!
        write_executable_script(
            tmp.path(),
            "mock-claude",
            "#!/bin/sh\necho '2.1.336 (Claude Code)'\n",
        );
        tokio::time::sleep(Duration::from_millis(45)).await;
        let s2 = mgr.status().await;
        assert!(s2.installed, "absent TTL expiry must auto-discover new binary");
        assert_eq!(s2.version.as_deref(), Some("2.1.336 (Claude Code)"));

        // 3. Cached binary is removed -> next status() detects staleness immediately!
        std::fs::remove_file(&bin_path).expect("remove mock-claude");
        let s3 = mgr.status().await;
        assert!(
            !s3.installed,
            "deleted cached binary must be detected immediately on status()"
        );

        // 4. Explicit invalidate() picks up newly restored binary immediately.
        write_executable_script(
            tmp.path(),
            "mock-claude",
            "#!/bin/sh\necho '2.2.0 (Claude Code)'\n",
        );
        mgr.invalidate().await;
        let s4 = mgr.status().await;
        assert!(s4.installed);
        assert_eq!(s4.version.as_deref(), Some("2.2.0 (Claude Code)"));

        match prev {
            Some(v) => std::env::set_var(ENV_CLAUDE_BIN, v),
            None => std::env::remove_var(ENV_CLAUDE_BIN),
        }
    }

    #[test]
    fn multimodal_stream_json_args_and_payload_preserve_zero_tools_lockdown() {
        let args = build_claude_cli_args_for_input("sonnet", "medium", "sys", true);
        assert!(args.windows(2).any(|w| w == ["--tools", ""]));
        assert!(args.windows(2).any(|w| w == ["--input-format", "stream-json"]));

        let img = tutor::ExternalImage {
            filename: "IMG_1763.HEIC".into(),
            media_type: "image/jpeg".into(),
            base64_data: "AAAA".into(),
        };
        let line = build_claude_stream_json_input("Read this handwriting", &[img]);
        assert!(line.ends_with('\n'));
        let parsed: serde_json::Value = serde_json::from_str(line.trim()).expect("valid JSON");
        assert_eq!(parsed["type"], "user");
        assert_eq!(parsed["message"]["role"], "user");
        let blocks = parsed["message"]["content"].as_array().expect("content array");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "text");
        assert_eq!(blocks[0]["text"], "Read this handwriting");
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["source"]["media_type"], "image/jpeg");
        assert_eq!(blocks[1]["source"]["data"], "AAAA");
    }
}
