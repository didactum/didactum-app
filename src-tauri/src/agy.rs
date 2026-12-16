//! On-device `agy` CLI detection and Kiosk-safe 4-layer contained chat execution.
//!
//! Containment layers enforced on every `agy` turn:
//! - Layer 3: Strict Offline Mode gate (blocks cloud models before any subprocess spawns).
//! - Layer 0: macOS Seatbelt (`/usr/bin/sandbox-exec`) denying host reads/writes, `process-exec*`,
//!   and LAN/non-HTTPS network access.
//! - Layer 1: Locked-down CLI flags (`--mode accept-edits --sandbox --disable-slash-commands`
//!   + inline `--settings` denying shell/write/url/mcp/host-file tools; never touches global config).
//! - Layer 2: NDJSON stream tool-violation kill switch (kills the child PID immediately on any
//!   `step_type == "tool"` event).

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use protocol::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tutor::{
    CancelToken, ExternalDelta, PromptTokensDetails, StreamTiming, StreamUsage, TutorError,
};

pub use crate::cli_sandbox::{
    exit_failure, next_stream_line, spawn_stderr_collector, StreamAccumulator, StreamBreak,
    CliDiscoveryCache, DiscoveredCli,
    is_executable_file, is_valid_effort, is_valid_model_id, resolve_cellar_dir,
    resolve_exec_target, valid_efforts_vec, ResolvedExec, DEFAULT_EFFORT, VALID_EFFORTS,
};
use crate::cli_sandbox::{
    build_contained_command, is_cached_binary_alive, kill_and_reap,
    probe_binary_with, SeatbeltSpec, TempWorkDir,
    ABSENT_CACHE_TTL,
};

pub const PROVIDER_OMLX: &str = "omlx";
pub const PROVIDER_AGY: &str = "agy";
pub const PROVIDER_CUSTOM: &str = "custom";

pub const ENV_AGY_BIN: &str = "DIDACTUM_AGY_BIN";
pub const ENV_NO_SEATBELT: &str = "DIDACTUM_AGY_NO_SEATBELT";

pub const OFFLINE_FORBIDDEN_MSG: &str =
    "Strict Offline Mode blocks cloud models like agy. Switch to local oMLX or turn off Strict Offline Mode.";

const MODELS_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);

const AGY_ENV_ALLOWLIST: &[&str] = &[
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_CLOUD_PROJECT",
    "AGY_CLI_DISABLE_AUTO_UPDATE",
];

/// Layer 1 inline session settings passed via `--settings` (never persisted to disk).
pub const KIOSK_LOCKDOWN_SETTINGS: &str = r#"{"allowNonWorkspaceAccess":false,"toolPermission":"request-review","permissions":{"allow":[],"deny":["command(*)","write_file(*)","read_url(*)","execute_url(*)","mcp(*)","read_file(/Users)","read_file(/private/etc)","read_file(/Volumes)"]}}"#;

pub type ResolvedAgyExec = ResolvedExec;

/// Alias of [`resolve_exec_target`] kept for backwards compatibility.
pub fn resolve_agy_exec(binary: &Path) -> ResolvedAgyExec {
    resolve_exec_target(binary)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgyModel {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub efforts: Vec<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub variant_ids: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgyStatus {
    pub installed: bool,
    pub binary_path: Option<String>,
    pub models: Vec<AgyModel>,
    pub default_model: Option<String>,
    pub efforts: Vec<String>,
    pub error: Option<String>,
}

impl AgyStatus {
    pub fn absent() -> Self {
        Self {
            installed: false,
            binary_path: None,
            models: Vec::new(),
            default_model: None,
            efforts: valid_efforts_vec(),
            error: None,
        }
    }

    /// Returns every raw CLI model ID represented by the discovered grouped models.
    pub fn available_raw_model_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        for model in &self.models {
            if model.variant_ids.is_empty() {
                ids.push(model.id.clone());
            } else {
                for &effort in VALID_EFFORTS {
                    if let Some(raw) = model.variant_ids.get(effort) {
                        ids.push(raw.clone());
                    }
                }
            }
        }
        ids
    }
}

/// Splits a trailing `-<effort>` suffix (where `<effort>` is in [`VALID_EFFORTS`]) from a raw
/// `agy` model ID, returning `Some((base_id, effort))`.
pub fn split_effort_suffix(id: &str) -> Option<(&str, &str)> {
    let (base, suffix) = id.rsplit_once('-')?;
    if !base.is_empty() && is_valid_effort(suffix) {
        Some((base, suffix))
    } else {
        None
    }
}

fn effort_rank(effort: &str) -> Option<usize> {
    VALID_EFFORTS.iter().position(|&e| e == effort)
}

fn strip_effort_label_suffix(label: &str) -> String {
    let trimmed = label.trim();
    if let Some(open) = trimmed.rfind('(') {
        if trimmed.ends_with(')') {
            let inner = trimmed[open + 1..trimmed.len() - 1]
                .trim()
                .to_ascii_lowercase();
            if is_valid_effort(&inner) {
                return trimmed[..open].trim_end().to_string();
            }
        }
    }
    trimmed.to_string()
}

/// Picks the closest available effort in `available` for `requested`, using the canonical order
/// `low < medium < high < xhigh < max` (ties prefer the lower effort).
fn pick_closest_effort<'a>(requested: &str, available: &[&'a str]) -> Option<&'a str> {
    if available.is_empty() {
        return None;
    }
    if let Some(&exact) = available.iter().find(|&&e| e == requested) {
        return Some(exact);
    }
    let req_rank = effort_rank(requested).unwrap_or(1);
    available
        .iter()
        .copied()
        .min_by_key(|&cand| {
            let rank = effort_rank(cand).unwrap_or(usize::MAX);
            (rank.abs_diff(req_rank), rank)
        })
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgyUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub thinking_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
}

impl AgyUsage {
    pub fn to_stream_usage(&self) -> StreamUsage {
        StreamUsage {
            prompt_tokens: self.input_tokens,
            completion_tokens: self.output_tokens,
            prompt_tokens_details: self.cache_read_tokens.map(|cached| PromptTokensDetails {
                cached_tokens: Some(cached),
            }),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone)]
pub struct AgyChatRequest {
    pub prompt: String,
    pub model: String,
    pub effort: String,
    pub offline_mode: bool,
    pub binary_path: Option<PathBuf>,
    /// Raw model IDs discovered from `agy models` so `(model, effort)` resolves cleanly without
    /// ever passing a conflicting `--model <base>-<effort>` + `--effort <other>` pair.
    pub available_raw_ids: Vec<String>,
    /// Normalized visual attachments staged inside the isolated per-turn Seatbelt workspace so
    /// `agy` can inspect photos, handwriting, diagrams, and scanned PDFs via scoped `read_file`.
    pub images: Vec<tutor::ExternalImage>,
}

#[derive(Debug, Clone)]
pub struct AgyChatResponse {
    pub text: String,
    pub reasoning: Option<String>,
    pub usage: AgyUsage,
    pub timing: StreamTiming,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgyChatError {
    OfflineBlocked,
    NotInstalled,
    InvalidInput(String),
    SecurityViolation { tool_name: String },
    Cancelled,
    SpawnFailed(String),
    ProcessFailed(String),
}

impl fmt::Display for AgyChatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OfflineBlocked => write!(f, "{OFFLINE_FORBIDDEN_MSG}"),
            Self::NotInstalled => write!(f, "The agy CLI is not installed on this Mac."),
            Self::InvalidInput(msg) => write!(f, "invalid agy input: {msg}"),
            Self::SecurityViolation { tool_name } => write!(
                f,
                "Kiosk safety blocked an unexpected host tool call ('{tool_name}') from agy and terminated the turn."
            ),
            Self::Cancelled => write!(f, "tutor turn cancelled"),
            Self::SpawnFailed(msg) => write!(f, "failed to launch agy: {msg}"),
            Self::ProcessFailed(msg) => write!(f, "agy failed: {msg}"),
        }
    }
}

impl std::error::Error for AgyChatError {}

impl AgyChatError {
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

/// Self-healing in-memory cache of `agy` discovery results scoped to an `AppState`.
///
/// - When cached as `installed: false`, automatically re-probes after `absent_ttl` (default 60s)
///   so post-launch installations are picked up without restarting Didactum.
/// - When cached as `installed: true`, validates both `binary_path` and its unwrapped exec target
///   on every read (`is_cached_binary_alive`) and re-probes automatically if the binary or shim
///   disappeared or was swapped by an upgrade.
pub struct AgyManager {
    cache: CliDiscoveryCache<AgyStatus>,
}

impl DiscoveredCli for AgyStatus {
    fn installed(&self) -> bool {
        self.installed
    }

    fn binary_path(&self) -> Option<&str> {
        self.binary_path.as_deref()
    }
}

impl Default for AgyManager {
    fn default() -> Self {
        Self::new()
    }
}

impl AgyManager {
    pub fn new() -> Self {
        Self::with_absent_ttl(ABSENT_CACHE_TTL)
    }

    pub fn with_absent_ttl(absent_ttl: Duration) -> Self {
        Self {
            cache: CliDiscoveryCache::with_absent_ttl("agy", absent_ttl),
        }
    }

    pub async fn invalidate(&self) {
        self.cache.invalidate().await;
    }

    pub async fn status(&self) -> AgyStatus {
        self.cache.status(discover_agy).await
    }

    pub async fn refresh(&self) -> AgyStatus {
        self.cache.refresh(discover_agy).await
    }
}

/// Probes for the `agy` binary using `DIDACTUM_AGY_BIN` first, then `PATH`, then standard
/// macOS install locations (Finder-launched `.app` bundles often have a minimal `PATH`).
pub fn probe_agy_binary() -> Option<PathBuf> {
    let env_override = std::env::var(ENV_AGY_BIN).ok();
    let path_env = std::env::var_os("PATH");
    let home = dirs::home_dir();
    probe_agy_binary_with(
        env_override.as_deref(),
        path_env.as_deref(),
        home.as_deref(),
    )
}

pub fn probe_agy_binary_with(
    env_override: Option<&str>,
    path_env: Option<&std::ffi::OsStr>,
    home_dir: Option<&Path>,
) -> Option<PathBuf> {
    let mut fallbacks = vec![
        PathBuf::from("/opt/homebrew/bin/agy"),
        PathBuf::from("/usr/local/bin/agy"),
    ];
    if let Some(home) = home_dir {
        fallbacks.push(home.join(".local/bin/agy"));
        fallbacks.push(home.join(".antigravity/bin/agy"));
        fallbacks.push(home.join(".gemini/antigravity-cli/bin/agy"));
    }
    probe_binary_with("agy", env_override, path_env, &fallbacks)
}

/// Parses tab-separated `<model_id>\t<Display Name>` lines from `agy models` output into
/// deduplicated base models with their supported efforts list and raw variant IDs.
pub fn parse_agy_models_output(stdout: &str) -> Vec<AgyModel> {
    let mut models: Vec<AgyModel> = Vec::new();
    let mut base_index: HashMap<String, usize> = HashMap::new();
    let mut seen_raw = std::collections::HashSet::new();

    for raw_line in stdout.lines() {
        // Strip carriage returns in case a spinner prefix appeared on the same line.
        let line = raw_line.rsplit('\r').next().unwrap_or(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        let Some((left, right)) = line.split_once('\t') else {
            continue;
        };
        let id = left.trim();
        let label = right.trim();
        if !is_valid_model_id(id) || label.is_empty() {
            continue;
        }
        if !seen_raw.insert(id.to_string()) {
            continue;
        }

        if let Some((base_id, effort)) = split_effort_suffix(id) {
            let base_label = strip_effort_label_suffix(label);
            let idx = *base_index.entry(base_id.to_string()).or_insert_with(|| {
                let next = models.len();
                models.push(AgyModel {
                    id: base_id.to_string(),
                    label: base_label,
                    efforts: Vec::new(),
                    variant_ids: HashMap::new(),
                });
                next
            });
            let entry = &mut models[idx];
            entry
                .variant_ids
                .insert(effort.to_string(), id.to_string());
            if !entry.efforts.iter().any(|e| e == effort) {
                entry.efforts.push(effort.to_string());
            }
        } else if let Some(&idx) = base_index.get(id) {
            let _ = idx;
        } else {
            let next = models.len();
            base_index.insert(id.to_string(), next);
            models.push(AgyModel {
                id: id.to_string(),
                label: label.to_string(),
                efforts: Vec::new(),
                variant_ids: HashMap::new(),
            });
        }
    }

    for model in &mut models {
        model
            .efforts
            .sort_by_key(|e| effort_rank(e).unwrap_or(usize::MAX));
    }

    models
}

async fn fetch_agy_models(binary: &Path) -> Result<Vec<AgyModel>, String> {
    let mut cmd = Command::new(binary);
    cmd.arg("models")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch agy models: {e}"))?;

    let output = tokio::time::timeout(MODELS_DISCOVERY_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| "timed out waiting for agy models".to_string())?
        .map_err(|e| format!("failed waiting for agy models: {e}"))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let models = parse_agy_models_output(&stdout);

    if !output.status.success() && models.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("agy models exited with status {}", output.status)
        } else {
            stderr
        });
    }

    Ok(models)
}

/// Discovers whether `agy` is installed and fetches its available models.
/// When `agy` is absent, degrades cleanly with `installed: false` and `error: None`.
pub async fn discover_agy() -> AgyStatus {
    let Some(binary) = probe_agy_binary() else {
        return AgyStatus::absent();
    };
    let binary_str = binary.display().to_string();
    match fetch_agy_models(&binary).await {
        Ok(models) => {
            let default_model = models.first().map(|m| m.id.clone());
            AgyStatus {
                installed: true,
                binary_path: Some(binary_str),
                models,
                default_model,
                efforts: valid_efforts_vec(),
                error: None,
            }
        }
        Err(err) => AgyStatus {
            installed: true,
            binary_path: Some(binary_str),
            models: Vec::new(),
            default_model: None,
            efforts: valid_efforts_vec(),
            error: Some(err),
        },
    }
}

/// Generates the Layer 0 macOS Seatbelt (SBPL) profile for running `agy` in Kiosk Mode.
///
/// The profile denies all file data reads, file writes, process executions, and network traffic
/// by default, then allows only the minimal set needed by `agy` to authenticate via Keychain,
/// stream HTTPS responses, and use its per-call empty scratch workspace.
pub fn build_seatbelt_profile(binary_path: &Path, canonical_binary: &Path) -> String {
    let has_cellar = resolve_cellar_dir(binary_path, canonical_binary).is_some();
    let cellar_read = if has_cellar {
        "  (subpath (param \"AGY_CELLAR\"))\n"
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
  (literal (param "AGY"))
  (literal (param "AGY_REAL"))
{cellar_read}  (literal "/usr/bin/security")
  (subpath "/System")
  (subpath "/usr/lib")
  (subpath "/usr/share")
  (subpath "/dev")
  (subpath "/private/var/db/mds")
  (subpath "/private/etc/ssl")
  (literal "/private/etc/hosts")
  (literal "/private/etc/resolv.conf")
  (literal "/private/etc/localtime")
  (subpath (string-append (param "HOME") "/Library/Keychains"))
  (literal (string-append (param "HOME") "/Library/Preferences/com.apple.security.plist"))
  (subpath (string-append (param "HOME") "/.gemini/antigravity-cli"))
  (subpath (string-append (param "HOME") "/.gemini/config/projects"))
  (subpath (param "WORK")))

(allow file-write*
  (literal "/dev/null")
  (literal "/dev/tty")
  (literal "/dev/dtracehelper")
  (subpath (string-append (param "HOME") "/Library/Keychains"))
  (subpath (string-append (param "HOME") "/.gemini/antigravity-cli"))
  (subpath (string-append (param "HOME") "/.gemini/config/projects"))
  (subpath (param "WORK")))

;; Protect agy history, settings, binaries, and builtins from tampering or exfiltration
(deny file-read-data file-write*
  (literal (string-append (param "HOME") "/.gemini/antigravity-cli/history.jsonl")))
(deny file-write*
  (literal (string-append (param "HOME") "/.gemini/antigravity-cli/settings.json"))
  (subpath (string-append (param "HOME") "/.gemini/antigravity-cli/bin"))
  (subpath (string-append (param "HOME") "/.gemini/antigravity-cli/builtin")))

;; Zero shell execution and zero browser launch
(deny process-exec*)
(allow process-exec*
  (literal (param "AGY"))
  (literal (param "AGY_REAL"))
  (literal "/usr/bin/security"))

;; Zero LAN or non-HTTPS outbound access; HTTPS + DNS + localhost bind only
(deny network*)
(allow network-outbound
  (remote tcp "*:443")
  (remote udp "*:443")
  (remote udp "*:53")
  (literal "/private/var/run/mDNSResponder"))
(allow network-bind network-inbound
  (local ip "localhost:*"))
"#
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgyStreamEvent {
    Init,
    ThinkingDelta(String),
    TextDelta(String),
    ToolViolation { tool_name: String },
    Result {
        status: String,
        response: Option<String>,
        usage: AgyUsage,
        error: Option<String>,
    },
    Ignored,
}

fn parse_usage_obj(val: &Value) -> AgyUsage {
    AgyUsage {
        input_tokens: val.get("input_tokens").and_then(Value::as_u64),
        output_tokens: val.get("output_tokens").and_then(Value::as_u64),
        thinking_tokens: val.get("thinking_tokens").and_then(Value::as_u64),
        cache_read_tokens: val.get("cache_read_tokens").and_then(Value::as_u64),
    }
}

/// Parses a single NDJSON line emitted by `agy --output-format stream-json`.
pub fn parse_ndjson_line(line: &str) -> Option<AgyStreamEvent> {
    parse_ndjson_line_with_allowed_reads(line, &std::collections::HashSet::new())
}

/// Parses a single NDJSON line emitted by `agy --output-format stream-json`, permitting ONLY
/// `read_file` calls targeting exact staged attachment paths inside the isolated workspace when
/// `allowed_read_paths` is non-empty. Every other tool call or path yields `ToolViolation`.
pub fn parse_ndjson_line_with_allowed_reads(
    line: &str,
    allowed_read_paths: &std::collections::HashSet<PathBuf>,
) -> Option<AgyStreamEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.starts_with('{') {
        return None;
    }
    let val: Value = serde_json::from_str(trimmed).ok()?;
    let event = val.get("event").and_then(Value::as_str)?;

    match event {
        "init" => Some(AgyStreamEvent::Init),
        "step_update" => {
            let update = val.get("step_update")?;
            let step_type = update.get("step_type").and_then(Value::as_str).unwrap_or("");
            if step_type == "tool" {
                let tool_name = update
                    .get("tool_name")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        update
                            .get("tool_info")
                            .and_then(|ti| ti.get("name"))
                            .and_then(Value::as_str)
                    })
                    .unwrap_or("unknown")
                    .to_string();
                if tool_name == "read_file" && !allowed_read_paths.is_empty() {
                    let req_path = update
                        .get("tool_info")
                        .and_then(|ti| ti.get("parameters"))
                        .and_then(|p| p.get("Path").or_else(|| p.get("path")))
                        .and_then(Value::as_str)
                        .map(PathBuf::from);
                    if let Some(p) = req_path {
                        let canonical = std::fs::canonicalize(&p).ok();
                        let allowed = allowed_read_paths.contains(&p)
                            || canonical
                                .as_ref()
                                .is_some_and(|c| allowed_read_paths.contains(c));
                        if allowed {
                            return Some(AgyStreamEvent::Ignored);
                        }
                    }
                }
                return Some(AgyStreamEvent::ToolViolation { tool_name });
            }
            if let Some(thinking) = update.get("thinking_delta").and_then(Value::as_str) {
                if !thinking.is_empty() {
                    return Some(AgyStreamEvent::ThinkingDelta(thinking.to_string()));
                }
            }
            if step_type == "thought" {
                if let Some(delta) = update
                    .get("text_delta")
                    .or_else(|| update.get("thought_delta"))
                    .or_else(|| update.get("delta"))
                    .and_then(Value::as_str)
                {
                    if !delta.is_empty() {
                        return Some(AgyStreamEvent::ThinkingDelta(delta.to_string()));
                    }
                }
            }
            if step_type == "agent_response" {
                if let Some(delta) = update.get("text_delta").and_then(Value::as_str) {
                    if !delta.is_empty() {
                        return Some(AgyStreamEvent::TextDelta(delta.to_string()));
                    }
                }
            }
            Some(AgyStreamEvent::Ignored)
        }
        "result" => {
            let res = val.get("result")?;
            let status = res
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let response = res
                .get("response")
                .and_then(Value::as_str)
                .map(str::to_string);
            let usage = res
                .get("usage")
                .map(parse_usage_obj)
                .unwrap_or_default();
            let error = res
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_string);
            Some(AgyStreamEvent::Result {
                status,
                response,
                usage,
                error,
            })
        }
        _ => Some(AgyStreamEvent::Ignored),
    }
}

/// Resolves `(requested_model, requested_effort)` against the discovered raw `agy` model IDs
/// into the exact `(cli_model, optional_cli_effort)` pair that avoids `agy`'s
/// `--model <id>-<effort> conflicts with --effort=<other>` rejection.
pub fn resolve_agy_cli_invocation(
    requested_model: &str,
    requested_effort: &str,
    available_raw_ids: &[String],
) -> (String, Option<String>) {
    let base = split_effort_suffix(requested_model)
        .map(|(b, _)| b)
        .unwrap_or(requested_model);

    let mut variants: HashMap<&str, &str> = HashMap::new();
    for raw in available_raw_ids {
        if let Some((raw_base, raw_effort)) = split_effort_suffix(raw) {
            if raw_base == base {
                variants.insert(raw_effort, raw.as_str());
            }
        }
    }

    if !variants.is_empty() {
        let available_efforts: Vec<&str> = variants.keys().copied().collect();
        if let Some(chosen_effort) = pick_closest_effort(requested_effort, &available_efforts) {
            if let Some(&variant_id) = variants.get(chosen_effort) {
                return (variant_id.to_string(), None);
            }
        }
    }

    if split_effort_suffix(requested_model).is_some() {
        return (requested_model.to_string(), None);
    }

    (
        requested_model.to_string(),
        Some(requested_effort.to_string()),
    )
}

/// Resolves the model/effort pair into the `--model` (and optional `--effort`) CLI flags.
pub fn resolve_agy_cli_args(
    requested_model: &str,
    requested_effort: &str,
    available_raw_ids: &[String],
) -> Vec<String> {
    let (model, effort_opt) =
        resolve_agy_cli_invocation(requested_model, requested_effort, available_raw_ids);
    let mut args = vec!["--model".to_string(), model];
    if let Some(effort) = effort_opt {
        args.push("--effort".to_string());
        args.push(effort);
    }
    args
}

/// Builds the Layer 1 `--settings` JSON. When `attachments_dir` is `None`, returns the static
/// [`KIOSK_LOCKDOWN_SETTINGS`] denying all tools; when `Some(dir)`, permits ONLY `read_file`
/// inside that per-turn isolated attachment directory while keeping all other host tools denied.
pub fn build_kiosk_lockdown_settings(attachments_dir: Option<&Path>) -> String {
    let Some(dir) = attachments_dir else {
        return KIOSK_LOCKDOWN_SETTINGS.to_string();
    };
    let mut allow = vec![format!("read_file({}/*)", dir.display())];
    if let Ok(canon) = std::fs::canonicalize(dir) {
        if canon != dir {
            allow.push(format!("read_file({}/*)", canon.display()));
        }
    }
    serde_json::json!({
        "allowNonWorkspaceAccess": false,
        "toolPermission": "request-review",
        "permissions": {
            "allow": allow,
            "deny": [
                "command(*)",
                "write_file(*)",
                "edit_file(*)",
                "read_url(*)",
                "execute_url(*)",
                "mcp(*)",
                "web(*)",
                "browser(*)",
                "read_file(/Users)",
                "read_file(/private/etc)",
                "read_file(/Volumes)"
            ]
        }
    })
    .to_string()
}

fn extension_for_media_type(media_type: &str) -> &'static str {
    match media_type.trim().to_ascii_lowercase().as_str() {
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "jpg",
    }
}

struct StagedAttachments {
    dir: Option<PathBuf>,
    files: Vec<(String, PathBuf)>,
    allowed_reads: std::collections::HashSet<PathBuf>,
}

fn stage_agy_attachment_images(
    work_dir: &Path,
    images: &[tutor::ExternalImage],
) -> Result<StagedAttachments, String> {
    if images.is_empty() {
        return Ok(StagedAttachments {
            dir: None,
            files: Vec::new(),
            allowed_reads: std::collections::HashSet::new(),
        });
    }
    use base64::Engine as _;
    let att_dir = work_dir.join("attachments");
    std::fs::create_dir_all(&att_dir)
        .map_err(|e| format!("failed to create agy attachments dir: {e}"))?;
    let mut files = Vec::with_capacity(images.len());
    let mut allowed_reads = std::collections::HashSet::new();
    for (idx, img) in images.iter().enumerate() {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(img.base64_data.trim())
            .map_err(|e| format!("failed to decode attachment image '{}': {e}", img.filename))?;
        let ext = extension_for_media_type(&img.media_type);
        let file_path = att_dir.join(format!("attachment_{:02}.{ext}", idx + 1));
        std::fs::write(&file_path, bytes)
            .map_err(|e| format!("failed to stage attachment image '{}': {e}", img.filename))?;
        let canonical = std::fs::canonicalize(&file_path).unwrap_or_else(|_| file_path.clone());
        allowed_reads.insert(file_path.clone());
        allowed_reads.insert(canonical.clone());
        files.push((img.filename.clone(), canonical));
    }
    Ok(StagedAttachments {
        dir: Some(att_dir),
        files,
        allowed_reads,
    })
}

/// Builds the locked-down Layer 1 arguments passed to `agy`, resolving effort-suffixed models
/// cleanly so `--model` and `--effort` never conflict.
pub fn build_agy_cli_args_with_models(
    model: &str,
    effort: &str,
    prompt: &str,
    available_raw_ids: &[String],
) -> Vec<String> {
    build_agy_cli_args_with_settings(model, effort, prompt, available_raw_ids, KIOSK_LOCKDOWN_SETTINGS)
}

fn build_agy_cli_args_with_settings(
    model: &str,
    effort: &str,
    prompt: &str,
    available_raw_ids: &[String],
    settings_json: &str,
) -> Vec<String> {
    let mut args = vec!["--output-format".to_string(), "stream-json".to_string()];
    args.extend(resolve_agy_cli_args(model, effort, available_raw_ids));
    args.extend([
        "--mode".to_string(),
        "accept-edits".to_string(),
        "--sandbox".to_string(),
        "--disable-slash-commands".to_string(),
        "--settings".to_string(),
        settings_json.to_string(),
        format!("-p={prompt}"),
    ]);
    args
}

/// Builds the locked-down Layer 1 arguments passed to `agy` when no discovered raw model list
/// is available.
pub fn build_agy_cli_args(model: &str, effort: &str, prompt: &str) -> Vec<String> {
    build_agy_cli_args_with_models(model, effort, prompt, &[])
}

/// Runs a single contained `agy` chat turn with all 4 Kiosk safety layers enforced, streaming
/// visible text deltas to `on_delta`.
pub async fn stream_agy_chat<F>(
    req: AgyChatRequest,
    cancel: &CancelToken,
    mut on_delta: F,
) -> Result<AgyChatResponse, AgyChatError>
where
    F: FnMut(String) + Send,
{
    stream_agy_chat_events(req, cancel, move |ev| {
        if let ExternalDelta::Text(delta) = ev {
            on_delta(delta);
        }
    })
    .await
}

/// Runs a single contained `agy` chat turn with all 4 Kiosk safety layers enforced, streaming BOTH
/// live reasoning deltas (`ExternalDelta::Thinking`) and visible text deltas (`ExternalDelta::Text`).
pub async fn stream_agy_chat_events<F>(
    req: AgyChatRequest,
    cancel: &CancelToken,
    mut on_event: F,
) -> Result<AgyChatResponse, AgyChatError>
where
    F: FnMut(ExternalDelta) + Send,
{
    // Layer 3 — Strict Offline Mode Gate (0 subprocesses spawned).
    if req.offline_mode {
        return Err(AgyChatError::OfflineBlocked);
    }

    if cancel.is_cancelled() {
        return Err(AgyChatError::Cancelled);
    }

    if !is_valid_model_id(&req.model) {
        return Err(AgyChatError::InvalidInput(format!(
            "invalid agy model id '{}'",
            req.model
        )));
    }
    if !is_valid_effort(&req.effort) {
        return Err(AgyChatError::InvalidInput(format!(
            "invalid agy effort '{}' (expected one of: {})",
            req.effort,
            VALID_EFFORTS.join(", ")
        )));
    }

    let binary = match req.binary_path {
        Some(path) if is_cached_binary_alive(path.to_str()) => path,
        Some(path) => {
            return Err(AgyChatError::SpawnFailed(format!(
                "agy binary '{}' is missing or not executable",
                path.display()
            )));
        }
        None => probe_agy_binary().ok_or(AgyChatError::NotInstalled)?,
    };
    let resolved = resolve_agy_exec(&binary);

    let work = TempWorkDir::create("agy").map_err(|e| {
        AgyChatError::ProcessFailed(format!("failed to create isolated agy workspace: {e}"))
    })?;
    let staged = stage_agy_attachment_images(work.path(), &req.images)
        .map_err(AgyChatError::ProcessFailed)?;
    let allowed_read_paths = staged.allowed_reads;
    let effective_prompt = if staged.files.is_empty() {
        req.prompt
    } else {
        let mut p = req.prompt;
        p.push_str("\n\n## Staged Visual Attachments (inspect with read_file)\n");
        p.push_str(
            "Before answering, call `read_file` on each staged image below to visually read handwriting, diagrams, and equations directly (do NOT rely solely on OCR text):\n",
        );
        for (label, path) in &staged.files {
            p.push_str(&format!("- {label}: {}\n", path.display()));
        }
        p
    };
    let settings_json = build_kiosk_lockdown_settings(staged.dir.as_deref());
    let agy_args = build_agy_cli_args_with_settings(
        &req.model,
        &req.effort,
        &effective_prompt,
        &req.available_raw_ids,
        &settings_json,
    );

    let seatbelt = SeatbeltSpec {
        profile_filename: ".didactum-seatbelt.sb",
        profile_body: build_seatbelt_profile(&resolved.raw_path, &resolved.exec_path),
        binary_param: "AGY",
        real_binary_param: "AGY_REAL",
        cellar_param: "AGY_CELLAR",
        legacy_no_seatbelt_env: ENV_NO_SEATBELT,
        bin_override_env: ENV_AGY_BIN,
    };
    let mut cmd = build_contained_command(
        &resolved,
        work.path(),
        &agy_args,
        &seatbelt,
        AGY_ENV_ALLOWLIST,
        &[],
    )
    .map_err(AgyChatError::ProcessFailed)?;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let started = Instant::now();
    let mut child = cmd
        .spawn()
        .map_err(|e| AgyChatError::SpawnFailed(format!("failed to spawn agy: {e}")))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AgyChatError::ProcessFailed("agy stdout pipe unavailable".to_string()))?;
    let stderr = child.stderr.take();

    let stderr_task = spawn_stderr_collector(stderr);

    let mut lines = BufReader::new(stdout).lines();
    let mut acc = StreamAccumulator::new(started);
    let mut saw_any_event = false;
    let mut usage = AgyUsage::default();
    let mut result_status: Option<String> = None;
    let mut result_response: Option<String> = None;
    let mut result_error: Option<String> = None;

    loop {
        let line = match next_stream_line(&mut lines, cancel, &mut child, &stderr_task).await {
            Ok(Some(l)) => l,
            Ok(None) => break,
            Err(StreamBreak::Cancelled) => return Err(AgyChatError::Cancelled),
            Err(StreamBreak::Read(e)) => {
                return Err(AgyChatError::ProcessFailed(format!(
                    "failed reading agy output stream: {e}"
                )));
            }
        };

        let Some(ev) = parse_ndjson_line_with_allowed_reads(&line, &allowed_read_paths) else {
            continue;
        };
        saw_any_event = true;

        match ev {
            AgyStreamEvent::ToolViolation { tool_name } => {
                // Layer 2 — Kill child immediately on ANY host tool call!
                kill_and_reap(&mut child).await;
                stderr_task.abort();
                return Err(AgyChatError::SecurityViolation { tool_name });
            }
            AgyStreamEvent::ThinkingDelta(delta) => {
                acc.push_thinking(&delta);
                on_event(ExternalDelta::Thinking(delta));
            }
            AgyStreamEvent::TextDelta(delta) => {
                acc.push_text(&delta);
                on_event(ExternalDelta::Text(delta));
            }
            AgyStreamEvent::Result {
                status,
                response,
                usage: res_usage,
                error,
            } => {
                result_status = Some(status);
                result_response = response;
                usage = res_usage;
                result_error = error;
            }
            AgyStreamEvent::Init | AgyStreamEvent::Ignored => {}
        }
    }

    let exit_status = child
        .wait()
        .await
        .map_err(|e| AgyChatError::ProcessFailed(format!("failed waiting for agy: {e}")))?;
    let stderr_text = stderr_task.await.unwrap_or_default();

    let status_is_ok = result_status
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("SUCCESS"));

    if let Some(ref st) = result_status {
        if !status_is_ok {
            let detail = result_error
                .filter(|s| !s.trim().is_empty())
                .or_else(|| (!stderr_text.is_empty()).then_some(stderr_text.clone()))
                .unwrap_or_else(|| format!("status {st}"));
            return Err(AgyChatError::ProcessFailed(detail));
        }
    }

    if !exit_status.success() && !status_is_ok {
        let (detail, spawn_failed) =
            exit_failure(exit_status, &stderr_text, saw_any_event, !acc.text.is_empty());
        return Err(if spawn_failed {
            AgyChatError::SpawnFailed(detail)
        } else {
            AgyChatError::ProcessFailed(detail)
        });
    }

    if let Some(resp) = acc.adopt_final_text(result_response) {
        on_event(ExternalDelta::Text(resp));
    }

    let (text, reasoning, timing) = acc.finish();
    Ok(AgyChatResponse {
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
    fn parses_agy_models_output_into_grouped_base_models_and_skips_status_lines() {
        let raw = "\
Fetching available models...\n\
\n\
gemini-4-neon-high\tGemini 4 Neon (High)\n\
gemini-4-neon-xhigh\tGemini 4 Neon (XHigh)\n\
gemini-4-neon-medium\tGemini 4 Neon (Medium)\n\
gemini-4-neon-low\tGemini 4 Neon (Low)\n\
gemini-4-carbon-medium\tGemini 4 Carbon (Medium)\n\
gemini-4-carbon-high\tGemini 4 Carbon (High)\n\
gemini-4-carbon-low\tGemini 4 Carbon (Low)\n\
gemini-4-hydrogen-high\tGemini 4 Hydrogen (High)\n\
gemini-4-hydrogen-xhigh\tGemini 4 Hydrogen (XHigh)\n\
gemini-4-hydrogen-medium\tGemini 4 Hydrogen (Medium)\n\
gemini-4-hydrogen-low\tGemini 4 Hydrogen (Low)\n\
gemini-pro-orchestrator-neon\tOrchestrator (Neon)\n\
gemini-pro-orchestrator\tOrchestrator (Carbon)\n\
gemini-pro-orchestrator-argon\tOrchestrator (Argon)\n\
claude-opus-5-5-low\tClaude Opus 5.5 (Low)\n\
claude-opus-5-5-medium\tClaude Opus 5.5 (Medium)\n\
claude-opus-5-5-high\tClaude Opus 5.5 (High)\n\
claude-sonnet-5-5-low\tClaude Sonnet 5.5 (Low)\n\
claude-sonnet-5-5-medium\tClaude Sonnet 5.5 (Medium)\n\
claude-sonnet-5-5-medium\tDuplicate Ignored\n\
bad id with spaces\tShould Skip\n\
-leading-dash\tShould Skip\n\
\r⠋ Spinner...\rclaude-sonnet-5-5-high\tClaude Sonnet 5.5 (High)\n\
";
        let models = parse_agy_models_output(raw);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "gemini-4-neon",
                "gemini-4-carbon",
                "gemini-4-hydrogen",
                "gemini-pro-orchestrator-neon",
                "gemini-pro-orchestrator",
                "gemini-pro-orchestrator-argon",
                "claude-opus-5-5",
                "claude-sonnet-5-5",
            ]
        );
        assert_eq!(models[0].label, "Gemini 4 Neon");
        assert_eq!(models[0].efforts, vec!["low", "medium", "high", "xhigh"]);
        assert_eq!(
            models[0].variant_ids.get("xhigh").map(String::as_str),
            Some("gemini-4-neon-xhigh")
        );

        assert_eq!(models[1].label, "Gemini 4 Carbon");
        assert_eq!(models[1].efforts, vec!["low", "medium", "high"]);

        assert_eq!(models[3].label, "Orchestrator (Neon)");
        assert!(models[3].efforts.is_empty());
        assert!(models[3].variant_ids.is_empty());

        assert_eq!(models[7].label, "Claude Sonnet 5.5");
        assert_eq!(models[7].efforts, vec!["low", "medium", "high"]);
    }

    #[test]
    fn resolves_agy_cli_args_without_effort_suffix_conflicts() {
        let raw_ids: Vec<String> = [
            "gemini-4-neon-low",
            "gemini-4-neon-medium",
            "gemini-4-neon-high",
            "gemini-4-neon-xhigh",
            "gemini-4-carbon-low",
            "gemini-4-carbon-medium",
            "gemini-4-carbon-high",
            "gemini-4-hydrogen-low",
            "gemini-4-hydrogen-medium",
            "gemini-4-hydrogen-high",
            "gemini-4-hydrogen-xhigh",
            "gemini-pro-orchestrator",
            "gemini-pro-orchestrator-neon",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();

        let args = resolve_agy_cli_args("gemini-4-hydrogen-high", "medium", &raw_ids);
        assert_eq!(args, vec!["--model", "gemini-4-hydrogen-medium"]);

        let args = resolve_agy_cli_args("gemini-4-hydrogen", "low", &raw_ids);
        assert_eq!(args, vec!["--model", "gemini-4-hydrogen-low"]);

        let args = resolve_agy_cli_args("gemini-4-carbon", "xhigh", &raw_ids);
        assert_eq!(args, vec!["--model", "gemini-4-carbon-high"]);

        let args = resolve_agy_cli_args("gemini-pro-orchestrator", "medium", &raw_ids);
        assert_eq!(
            args,
            vec!["--model", "gemini-pro-orchestrator", "--effort", "medium"]
        );

        let args = resolve_agy_cli_args("gemini-4-hydrogen-high", "medium", &[]);
        assert_eq!(args, vec!["--model", "gemini-4-hydrogen-high"]);
    }

    #[test]
    fn parses_empty_models_output_cleanly() {
        assert!(parse_agy_models_output("").is_empty());
        assert!(parse_agy_models_output("Fetching available models...\n").is_empty());
    }

    #[test]
    fn probes_binary_override_path_and_home_fallbacks() {
        let tmp = TempWorkDir::create("agy-probe").expect("tmp");
        let bin_dir = tmp.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("mkdir");
        let mock_bin = write_executable_script(&bin_dir, "agy", "#!/bin/sh\nexit 0\n");

        let found = probe_agy_binary_with(
            Some(mock_bin.to_str().unwrap()),
            Some(&OsString::from("")),
            Some(tmp.path()),
        );
        assert_eq!(found, Some(mock_bin.clone()));

        let missing = tmp.path().join("does-not-exist");
        let not_found = probe_agy_binary_with(
            Some(missing.to_str().unwrap()),
            Some(&OsString::from(bin_dir.as_os_str())),
            Some(tmp.path()),
        );
        assert_eq!(not_found, None);

        let via_path = probe_agy_binary_with(
            None,
            Some(&OsString::from(bin_dir.as_os_str())),
            Some(tmp.path()),
        );
        assert_eq!(via_path, Some(mock_bin));

        let home_bin = tmp.path().join(".local/bin");
        std::fs::create_dir_all(&home_bin).expect("mkdir home bin");
        let home_agy = write_executable_script(&home_bin, "agy", "#!/bin/sh\nexit 0\n");
        let via_home =
            probe_agy_binary_with(None, Some(&OsString::from("")), Some(tmp.path()));
        assert!(
            via_home == Some(PathBuf::from("/opt/homebrew/bin/agy"))
                || via_home == Some(home_agy)
        );
    }

    #[test]
    fn validates_effort_and_model_id_strictly() {
        for e in VALID_EFFORTS {
            assert!(is_valid_effort(e));
        }
        assert!(!is_valid_effort(""));
        assert!(!is_valid_effort("extreme"));
        assert!(!is_valid_effort("HIGH"));

        assert!(is_valid_model_id("gemini-4-neon-high"));
        assert!(is_valid_model_id("claude-sonnet-5-5-medium"));
        assert!(!is_valid_model_id(""));
        assert!(!is_valid_model_id("--dangerously-skip-permissions"));
        assert!(!is_valid_model_id("model; rm -rf /"));
        assert!(!is_valid_model_id("model with spaces"));
    }

    #[test]
    fn seatbelt_profile_enforces_exec_network_and_fs_denials() {
        let symlink = Path::new("/opt/homebrew/bin/agy");
        let canonical = Path::new("/opt/homebrew/Cellar/antigravity-cli/1.5.25/bin/agy");
        let profile = build_seatbelt_profile(symlink, canonical);

        assert!(profile.contains("(deny file-read-data file-write*)"));
        assert!(profile.contains("(deny process-exec*)"));
        assert!(profile.contains("(literal (param \"AGY\"))"));
        assert!(profile.contains("(literal (param \"AGY_REAL\"))"));
        assert!(profile.contains("(subpath (param \"AGY_CELLAR\"))"));
        assert!(profile.contains("(literal \"/usr/bin/security\")"));
        assert!(profile.contains("(deny network*)"));
        assert!(profile.contains("(remote tcp \"*:443\")"));
        assert!(profile.contains("history.jsonl"));
        assert!(profile.contains("settings.json"));
        let legacy_brand = ["tee", "tra"].concat();
        assert!(!profile.to_ascii_lowercase().contains(&legacy_brand));

        assert_eq!(
            resolve_cellar_dir(symlink, canonical),
            Some(PathBuf::from("/opt/homebrew/Cellar/antigravity-cli/1.5.25"))
        );
        assert_eq!(resolve_cellar_dir(symlink, symlink), None);
    }

    #[test]
    fn cli_args_enforce_layer1_flags_and_attached_prompt() {
        let args = build_agy_cli_args("gemini-4-neon-high", "high", "Explain gravity");
        assert!(args.contains(&"--sandbox".to_string()));
        assert!(args.contains(&"--disable-slash-commands".to_string()));
        assert!(args.contains(&"--mode".to_string()));
        assert!(args.contains(&"accept-edits".to_string()));
        assert!(args.contains(&"--settings".to_string()));
        assert!(args.contains(&"-p=Explain gravity".to_string()));
        assert!(!args.contains(&"--effort".to_string()));
        assert!(!args.iter().any(|a| a.contains("dangerously-skip-permissions")));
    }

    #[test]
    fn parses_ndjson_deltas_thinking_results_and_tool_violations() {
        let thought_step = parse_ndjson_line(
            r#"{"event":"step_update","step_update":{"step_type":"thought","state":"ACTIVE","text_delta":"Considering gravity..."}}"#,
        );
        assert_eq!(
            thought_step,
            Some(AgyStreamEvent::ThinkingDelta(
                "Considering gravity...".to_string()
            ))
        );

        let thinking_field = parse_ndjson_line(
            r#"{"event":"step_update","step_update":{"step_type":"agent_response","state":"ACTIVE","thinking_delta":"Step 1: recall F=ma"}}"#,
        );
        assert_eq!(
            thinking_field,
            Some(AgyStreamEvent::ThinkingDelta(
                "Step 1: recall F=ma".to_string()
            ))
        );

        let delta = parse_ndjson_line(
            r#"{"event":"step_update","step_update":{"step_type":"agent_response","state":"ACTIVE","text_delta":"Hello "}}"#,
        );
        assert_eq!(delta, Some(AgyStreamEvent::TextDelta("Hello ".to_string())));

        let tool = parse_ndjson_line(
            r#"{"event":"step_update","step_update":{"step_type":"tool","tool_name":"run_command"}}"#,
        );
        assert_eq!(
            tool,
            Some(AgyStreamEvent::ToolViolation {
                tool_name: "run_command".to_string()
            })
        );

        let res = parse_ndjson_line(
            r#"{"event":"result","result":{"status":"SUCCESS","response":"Hello world","usage":{"input_tokens":100,"output_tokens":20,"thinking_tokens":5,"cache_read_tokens":40}}}"#,
        );
        assert_eq!(
            res,
            Some(AgyStreamEvent::Result {
                status: "SUCCESS".to_string(),
                response: Some("Hello world".to_string()),
                usage: AgyUsage {
                    input_tokens: Some(100),
                    output_tokens: Some(20),
                    thinking_tokens: Some(5),
                    cache_read_tokens: Some(40),
                },
                error: None,
            })
        );
    }

    #[tokio::test]
    async fn offline_mode_blocks_agy_with_zero_subprocesses_spawned() {
        let tmp = TempWorkDir::create("agy-offline").expect("tmp");
        let sentinel = tmp.path().join("spawned.txt");
        let script = write_executable_script(
            tmp.path(),
            "mock-agy",
            &format!("#!/bin/sh\necho spawned > {}\n", sentinel.display()),
        );
        let cancel = CancelToken::new();
        let err = stream_agy_chat(
            AgyChatRequest {
                prompt: "hi".to_string(),
                model: "gemini-4-neon-medium".to_string(),
                effort: "medium".to_string(),
                offline_mode: true,
                binary_path: Some(script),
                available_raw_ids: Vec::new(),
                images: Vec::new(),
            },
            &cancel,
            |_| {},
        )
        .await
        .expect_err("offline mode must block agy");

        assert_eq!(err, AgyChatError::OfflineBlocked);
        assert!(!sentinel.exists(), "no subprocess may be spawned while offline");
    }

    #[tokio::test]
    async fn streams_ndjson_thinking_and_text_deltas_and_returns_usage() {
        let tmp = TempWorkDir::create("agy-stream").expect("tmp");
        let script = write_executable_script(
            tmp.path(),
            "mock-agy",
            r#"#!/bin/sh
echo '{"event":"init","init":{"model":"claude-sonnet-5-5-medium"}}'
echo '{"event":"step_update","step_update":{"step_type":"thought","state":"ACTIVE","text_delta":"Recall Newton second law. "}}'
echo '{"event":"step_update","step_update":{"step_type":"agent_response","state":"ACTIVE","thinking_delta":"Write equation."}}'
echo '{"event":"step_update","step_update":{"step_type":"agent_response","state":"ACTIVE","text_delta":"Force = "}}'
echo '{"event":"step_update","step_update":{"step_type":"agent_response","state":"DONE","text_delta":"mass * acceleration"}}'
echo '{"event":"result","result":{"status":"SUCCESS","response":"Force = mass * acceleration","usage":{"input_tokens":120,"output_tokens":14,"thinking_tokens":3,"cache_read_tokens":80}}}'
"#,
        );
        std::env::set_var(ENV_NO_SEATBELT, "1");
        let cancel = CancelToken::new();
        let mut thinking_chunks = Vec::new();
        let mut text_chunks = Vec::new();
        let resp = stream_agy_chat_events(
            AgyChatRequest {
                prompt: "What is F=ma?".to_string(),
                model: "claude-sonnet-5-5-medium".to_string(),
                effort: "high".to_string(),
                offline_mode: false,
                binary_path: Some(script),
                available_raw_ids: Vec::new(),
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

        assert_eq!(
            thinking_chunks,
            vec!["Recall Newton second law. ", "Write equation."]
        );
        assert_eq!(text_chunks, vec!["Force = ", "mass * acceleration"]);
        assert_eq!(resp.text, "Force = mass * acceleration");
        assert_eq!(
            resp.reasoning.as_deref(),
            Some("Recall Newton second law. Write equation.")
        );
        assert_eq!(resp.usage.input_tokens, Some(120));
        assert_eq!(resp.usage.output_tokens, Some(14));
        assert_eq!(resp.usage.thinking_tokens, Some(3));
        assert_eq!(resp.usage.cache_read_tokens, Some(80));
        assert!(resp.timing.ttft_ms.is_some());
    }

    #[tokio::test]
    async fn tool_violation_kills_child_immediately_and_returns_security_error() {
        let tmp = TempWorkDir::create("agy-tool").expect("tmp");
        let marker = tmp.path().join("after-tool.txt");
        let script = write_executable_script(
            tmp.path(),
            "mock-agy-tool",
            &format!(
                r#"#!/bin/sh
echo '{{"event":"init"}}'
echo '{{"event":"step_update","step_update":{{"step_type":"tool","tool_name":"run_command"}}}}'
sleep 10
echo escaped > {}
"#,
                marker.display()
            ),
        );
        std::env::set_var(ENV_NO_SEATBELT, "1");
        let cancel = CancelToken::new();
        let started = Instant::now();
        let err = stream_agy_chat(
            AgyChatRequest {
                prompt: "run shell".to_string(),
                model: "gemini-4-neon-medium".to_string(),
                effort: "medium".to_string(),
                offline_mode: false,
                binary_path: Some(script),
                available_raw_ids: Vec::new(),
                images: Vec::new(),
            },
            &cancel,
            |_| {},
        )
        .await
        .expect_err("tool violation must abort");

        assert_eq!(
            err,
            AgyChatError::SecurityViolation {
                tool_name: "run_command".to_string()
            }
        );
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "child should be killed immediately rather than waiting 10s"
        );
        assert!(!marker.exists(), "killed child must not execute further");
    }

    #[tokio::test]
    async fn cancellation_kills_running_agy_child() {
        let tmp = TempWorkDir::create("agy-cancel").expect("tmp");
        let script = write_executable_script(
            tmp.path(),
            "mock-agy-slow",
            r#"#!/bin/sh
echo '{"event":"init"}'
sleep 15
"#,
        );
        std::env::set_var(ENV_NO_SEATBELT, "1");
        let cancel = CancelToken::new();
        let cancel_clone = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            cancel_clone.cancel();
        });
        let started = Instant::now();
        let err = stream_agy_chat(
            AgyChatRequest {
                prompt: "slow".to_string(),
                model: "gemini-4-neon-medium".to_string(),
                effort: "low".to_string(),
                offline_mode: false,
                binary_path: Some(script),
                available_raw_ids: Vec::new(),
                images: Vec::new(),
            },
            &cancel,
            |_| {},
        )
        .await
        .expect_err("cancel must abort");

        assert_eq!(err, AgyChatError::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn resolve_agy_exec_unwraps_homebrew_cask_command_wrapper() {
        let tmp = TempWorkDir::create("agy-wrap").expect("tmp");
        let real_bin = write_executable_script(tmp.path(), "antigravity", "\x7fELF-mock-binary");
        let wrapper = write_executable_script(
            tmp.path(),
            "agy",
            &format!(
                "#!/bin/sh\nexport AGY_CLI_DISABLE_AUTO_UPDATE=\"true\"\nexec '{}' \"$@\"\n",
                real_bin.display()
            ),
        );

        let resolved = resolve_agy_exec(&wrapper);
        assert_eq!(resolved.raw_path, wrapper);
        assert_eq!(
            resolved.exec_path,
            std::fs::canonicalize(&real_bin).expect("canonical real_bin")
        );
        assert_eq!(
            resolved.extra_env,
            vec![(
                "AGY_CLI_DISABLE_AUTO_UPDATE".to_string(),
                "true".to_string()
            )]
        );
    }

    #[test]
    fn resolve_agy_exec_unwraps_inline_env_and_exec_env_wrapper() {
        let tmp = TempWorkDir::create("agy-wrap-env").expect("tmp");
        let real_bin = write_executable_script(tmp.path(), "antigravity", "\x7fELF-mock-binary");
        let wrapper = write_executable_script(
            tmp.path(),
            "agy-env",
            &format!(
                "#!/bin/bash\nFOO='bar' exec /usr/bin/env AGY_CLI_DISABLE_AUTO_UPDATE=true \"{}\" \"$@\"\n",
                real_bin.display()
            ),
        );

        let resolved = resolve_agy_exec(&wrapper);
        assert_eq!(
            resolved.exec_path,
            std::fs::canonicalize(&real_bin).expect("canonical real_bin")
        );
        assert_eq!(
            resolved.extra_env,
            vec![
                ("FOO".to_string(), "bar".to_string()),
                (
                    "AGY_CLI_DISABLE_AUTO_UPDATE".to_string(),
                    "true".to_string()
                ),
            ]
        );
    }

    #[tokio::test]
    async fn manager_auto_heals_stale_cached_binary_and_absent_ttl() {
        let _lock = TEST_ENV_LOCK.lock().await;
        let tmp = TempWorkDir::create("agy-heal").expect("tmp");
        let bin_path = tmp.path().join("mock-agy");
        let prev = std::env::var(ENV_AGY_BIN).ok();
        std::env::set_var(ENV_AGY_BIN, &bin_path);

        // 1. Binary starts absent -> cached as installed: false.
        let mgr = AgyManager::with_absent_ttl(Duration::from_millis(30));
        let s1 = mgr.status().await;
        assert!(!s1.installed);

        // 2. Binary appears after launch; once absent TTL expires, status() discovers it automatically!
        write_executable_script(
            tmp.path(),
            "mock-agy",
            "#!/bin/sh\nprintf 'gemini-4-neon-low\\tGemini 4 Neon (Low)\\n'\n",
        );
        tokio::time::sleep(Duration::from_millis(45)).await;
        let s2 = mgr.status().await;
        assert!(s2.installed, "absent TTL expiry must auto-discover new binary");
        assert_eq!(s2.models.len(), 1);

        // 3. Cached binary is deleted -> next status() immediately detects staleness and re-probes!
        std::fs::remove_file(&bin_path).expect("remove mock-agy");
        let s3 = mgr.status().await;
        assert!(
            !s3.installed,
            "deleted cached binary must be detected immediately on status()"
        );

        // 4. Explicit invalidate() + new binary works immediately without waiting for TTL.
        write_executable_script(
            tmp.path(),
            "mock-agy",
            "#!/bin/sh\nprintf 'gemini-4-neon-high\\tGemini 4 Neon (High)\\n'\n",
        );
        mgr.invalidate().await;
        let s4 = mgr.status().await;
        assert!(s4.installed);
        assert_eq!(s4.models.len(), 1);

        match prev {
            Some(v) => std::env::set_var(ENV_AGY_BIN, v),
            None => std::env::remove_var(ENV_AGY_BIN),
        }
    }

    #[test]
    fn staged_attachment_images_allow_only_exact_read_file_and_block_everything_else() {
        use base64::Engine as _;
        let tmp = TempWorkDir::create("agy-img-scope").expect("tmp");
        let img = tutor::ExternalImage {
            filename: "IMG_1763.HEIC".into(),
            media_type: "image/jpeg".into(),
            base64_data: base64::engine::general_purpose::STANDARD.encode(b"\xff\xd8\xff\xe0test"),
        };
        let staged = stage_agy_attachment_images(tmp.path(), &[img]).expect("stage succeeds");
        let att_dir = staged.dir.expect("att dir created");
        assert_eq!(staged.files.len(), 1);
        let staged_path = &staged.files[0].1;
        let allowed = staged.allowed_reads;
        assert!(staged_path.exists());

        let settings = build_kiosk_lockdown_settings(Some(&att_dir));
        assert!(settings.contains("read_file("));
        assert!(settings.contains("command(*)"));

        // Exact staged image read_file is allowed.
        let ok_line = serde_json::json!({
            "event": "step_update",
            "step_update": {
                "step_type": "tool",
                "tool_name": "read_file",
                "tool_info": { "name": "read_file", "parameters": { "Path": staged_path.display().to_string() } }
            }
        })
        .to_string();
        assert_eq!(
            parse_ndjson_line_with_allowed_reads(&ok_line, &allowed),
            Some(AgyStreamEvent::Ignored)
        );

        // Reading any host file outside work/attachments/ still triggers immediate ToolViolation!
        let bad_read = serde_json::json!({
            "event": "step_update",
            "step_update": {
                "step_type": "tool",
                "tool_name": "read_file",
                "tool_info": { "name": "read_file", "parameters": { "Path": "/etc/passwd" } }
            }
        })
        .to_string();
        assert_eq!(
            parse_ndjson_line_with_allowed_reads(&bad_read, &allowed),
            Some(AgyStreamEvent::ToolViolation {
                tool_name: "read_file".into()
            })
        );

        // Any other tool (e.g., run_command) still triggers ToolViolation!
        let bad_cmd = serde_json::json!({
            "event": "step_update",
            "step_update": {
                "step_type": "tool",
                "tool_name": "run_command",
                "tool_info": { "name": "run_command", "parameters": { "CommandLine": "whoami" } }
            }
        })
        .to_string();
        assert_eq!(
            parse_ndjson_line_with_allowed_reads(&bad_cmd, &allowed),
            Some(AgyStreamEvent::ToolViolation {
                tool_name: "run_command".into()
            })
        );
    }
}
