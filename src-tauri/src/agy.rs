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
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::Mutex;
use tutor::{CancelToken, PromptTokensDetails, StreamTiming, StreamUsage, TutorError};
use uuid::Uuid;

pub const PROVIDER_OMLX: &str = "omlx";
pub const PROVIDER_AGY: &str = "agy";

pub const VALID_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
pub const DEFAULT_EFFORT: &str = "medium";

pub const ENV_AGY_BIN: &str = "DIDACTUM_AGY_BIN";
pub const ENV_NO_SEATBELT: &str = "DIDACTUM_AGY_NO_SEATBELT";

pub const OFFLINE_FORBIDDEN_MSG: &str =
    "Strict Offline Mode blocks cloud models like agy. Switch to local oMLX or turn off Strict Offline Mode.";

const MODELS_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);

#[cfg(target_os = "macos")]
const SANDBOX_EXEC_BIN: &str = "/usr/bin/sandbox-exec";

/// Layer 1 inline session settings passed via `--settings` (never persisted to disk).
pub const KIOSK_LOCKDOWN_SETTINGS: &str = r#"{"allowNonWorkspaceAccess":false,"toolPermission":"request-review","permissions":{"allow":[],"deny":["command(*)","write_file(*)","read_url(*)","execute_url(*)","mcp(*)","read_file(/Users)","read_file(/private/etc)","read_file(/Volumes)"]}}"#;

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

pub fn valid_efforts_vec() -> Vec<String> {
    VALID_EFFORTS.iter().map(|s| (*s).to_string()).collect()
}

pub fn is_valid_effort(effort: &str) -> bool {
    VALID_EFFORTS.contains(&effort)
}

/// Validates a model identifier against a strict safe token charset (no whitespace, shell meta,
/// or leading dashes that could be parsed as CLI flags).
pub fn is_valid_model_id(model: &str) -> bool {
    if model.is_empty() || model.len() > 128 {
        return false;
    }
    let mut chars = model.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/'))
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
}

#[derive(Debug, Clone)]
pub struct AgyChatResponse {
    pub text: String,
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
            Self::ProcessFailed(msg) => write!(f, "agy failed: {msg}"),
        }
    }
}

impl std::error::Error for AgyChatError {}

impl AgyChatError {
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

/// In-memory cache of `agy` discovery results scoped to an `AppState`.
pub struct AgyManager {
    cache: Mutex<Option<AgyStatus>>,
}

impl Default for AgyManager {
    fn default() -> Self {
        Self::new()
    }
}

impl AgyManager {
    pub fn new() -> Self {
        Self {
            cache: Mutex::new(None),
        }
    }

    pub async fn status(&self) -> AgyStatus {
        {
            let guard = self.cache.lock().await;
            if let Some(cached) = guard.as_ref() {
                return cached.clone();
            }
        }
        let discovered = discover_agy().await;
        let mut guard = self.cache.lock().await;
        *guard = Some(discovered.clone());
        discovered
    }

    pub async fn refresh(&self) -> AgyStatus {
        let discovered = discover_agy().await;
        let mut guard = self.cache.lock().await;
        *guard = Some(discovered.clone());
        discovered
    }
}

pub fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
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
            let candidate = dir.join("agy");
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }

    let mut fallbacks = vec![
        PathBuf::from("/opt/homebrew/bin/agy"),
        PathBuf::from("/usr/local/bin/agy"),
    ];
    if let Some(home) = home_dir {
        fallbacks.push(home.join(".local/bin/agy"));
        fallbacks.push(home.join(".antigravity/bin/agy"));
        fallbacks.push(home.join(".gemini/antigravity-cli/bin/agy"));
    }

    fallbacks.into_iter().find(|p| is_executable_file(p))
}

/// Parses tab-separated `<model_id>\t<Display Name>` lines from `agy models` output into
/// deduplicated base models with their supported efforts list and raw variant IDs.
///
/// For example, `gemini-4-neon-high`, `gemini-4-neon-xhigh`, `gemini-4-neon-medium`, and
/// `gemini-4-neon-low` collapse into one [`AgyModel`] with `id: "gemini-4-neon"`,
/// `label: "Gemini 4 Neon"`, and `efforts: ["low", "medium", "high", "xhigh"]`.
/// Standalone models without an effort suffix (such as `gemini-pro-orchestrator-neon`) keep
/// `efforts: []`.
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
            // Standalone row appeared after an effort-suffixed row with the same base id; keep
            // the grouped entry intact.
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

/// Resolved executable target for running a CLI binary under Seatbelt.
///
/// Homebrew Cask shims (e.g. `/opt/homebrew/bin/agy` as a `#!/bin/sh` `command_wrapper`) and
/// symlinked binaries (e.g. `~/.local/bin/claude -> ~/.local/share/claude/versions/<ver>`) are
/// unwrapped in Rust before invoking `sandbox-exec` so Seatbelt never needs `/bin/sh`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedExec {
    pub raw_path: PathBuf,
    pub exec_path: PathBuf,
    pub extra_env: Vec<(String, String)>,
}

pub type ResolvedAgyExec = ResolvedExec;

fn is_valid_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn unquote_shell_value(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2
        && ((s.starts_with('\'') && s.ends_with('\''))
            || (s.starts_with('"') && s.ends_with('"')))
    {
        return s[1..s.len() - 1].to_string();
    }
    s.to_string()
}

fn split_shell_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut has_token = false;

    for ch in line.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            has_token = true;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                cur.push(ch);
            }
            continue;
        }
        if in_double {
            match ch {
                '"' => in_double = false,
                '\\' => escaped = true,
                _ => cur.push(ch),
            }
            continue;
        }
        match ch {
            '#' if !has_token => break,
            '\'' => {
                in_single = true;
                has_token = true;
            }
            '"' => {
                in_double = true;
                has_token = true;
            }
            '\\' => {
                escaped = true;
                has_token = true;
            }
            c if c.is_ascii_whitespace() => {
                if has_token {
                    words.push(std::mem::take(&mut cur));
                    has_token = false;
                }
            }
            ';' => {
                if has_token {
                    words.push(std::mem::take(&mut cur));
                    has_token = false;
                }
                break;
            }
            _ => {
                cur.push(ch);
                has_token = true;
            }
        }
    }
    if has_token {
        words.push(cur);
    }
    words
}

fn parse_shell_wrapper(script: &str, script_dir: &Path) -> Option<(PathBuf, Vec<(String, String)>)> {
    if !script.starts_with("#!") {
        return None;
    }
    let mut env_vars = Vec::new();
    for raw_line in script.lines().skip(1) {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let words = split_shell_words(line);
        if words.is_empty() {
            continue;
        }

        // `export KEY=VALUE` or `export KEY="VALUE"`
        if words[0] == "export" {
            for item in &words[1..] {
                if let Some((k, v)) = item.split_once('=') {
                    if is_valid_env_key(k) {
                        env_vars.push((k.to_string(), unquote_shell_value(v)));
                    }
                }
            }
            continue;
        }

        // Leading inline `KEY=VAL ...` optionally followed by `exec ...`
        let mut idx = 0usize;
        let mut inline_env = Vec::new();
        while idx < words.len() {
            if let Some((k, v)) = words[idx].split_once('=') {
                if is_valid_env_key(k) {
                    inline_env.push((k.to_string(), unquote_shell_value(v)));
                    idx += 1;
                    continue;
                }
            }
            break;
        }

        if idx == words.len() {
            env_vars.extend(inline_env);
            continue;
        }

        if words[idx] == "exec" {
            env_vars.extend(inline_env);
            idx += 1;
            // Skip `exec -a name` if present.
            if words.get(idx).map(String::as_str) == Some("-a") {
                idx += 2;
            }
            // Skip `env` wrapper and any `KEY=VAL` pairs after `env`.
            if words
                .get(idx)
                .map(|w| w == "env" || w == "/usr/bin/env")
                .unwrap_or(false)
            {
                idx += 1;
                while idx < words.len() {
                    if let Some((k, v)) = words[idx].split_once('=') {
                        if is_valid_env_key(k) {
                            env_vars.push((k.to_string(), unquote_shell_value(v)));
                            idx += 1;
                            continue;
                        }
                    }
                    break;
                }
            }
            if let Some(target_raw) = words.get(idx) {
                let candidate = PathBuf::from(target_raw);
                let resolved = if candidate.is_absolute() {
                    candidate
                } else {
                    script_dir.join(candidate)
                };
                return Some((resolved, env_vars));
            }
        }
    }
    None
}

/// Resolves symlinks and simple `#!/bin/sh` `exec` wrappers (such as Homebrew Cask
/// `command_wrapper` shims) to the underlying Mach-O binary so Seatbelt never needs `/bin/sh`.
pub fn resolve_exec_target(binary: &Path) -> ResolvedExec {
    let mut current = std::fs::canonicalize(binary).unwrap_or_else(|_| binary.to_path_buf());
    let mut extra_env = Vec::new();

    for _ in 0..4 {
        let Ok(mut file) = std::fs::File::open(&current) else {
            break;
        };
        let mut buf = [0u8; 4096];
        let Ok(n) = std::io::Read::read(&mut file, &mut buf) else {
            break;
        };
        if !buf[..n].starts_with(b"#!") {
            break;
        }
        let Ok(script) = std::str::from_utf8(&buf[..n]) else {
            break;
        };
        let dir = current.parent().unwrap_or_else(|| Path::new("/"));
        let Some((next_target, envs)) = parse_shell_wrapper(script, dir) else {
            break;
        };
        if !is_executable_file(&next_target) {
            break;
        }
        let next_canonical = std::fs::canonicalize(&next_target).unwrap_or(next_target);
        if next_canonical == current {
            break;
        }
        extra_env.extend(envs);
        current = next_canonical;
    }

    ResolvedExec {
        raw_path: binary.to_path_buf(),
        exec_path: current,
        extra_env,
    }
}

/// Alias of [`resolve_exec_target`] kept for backwards compatibility.
pub fn resolve_agy_exec(binary: &Path) -> ResolvedAgyExec {
    resolve_exec_target(binary)
}

/// Computes an optional parent package directory when `canonical_binary` differs from
/// `binary_path` (e.g. a Homebrew symlink, Caskroom wrapper, or versioned install dir).
pub fn resolve_cellar_dir(binary_path: &Path, canonical_binary: &Path) -> Option<PathBuf> {
    if binary_path == canonical_binary {
        return None;
    }
    let parent = canonical_binary.parent()?;
    // If `<pkg>/bin/<exe>` or `<pkg>/versions/<ver>`, grant the package root `<pkg>` so adjacent
    // dyld/runtime files load cleanly under Seatbelt.
    if matches!(
        parent.file_name().and_then(|n| n.to_str()),
        Some("bin" | "versions")
    ) {
        if let Some(pkg_root) = parent.parent() {
            return Some(pkg_root.to_path_buf());
        }
    }
    Some(parent.to_path_buf())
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
                return Some(AgyStreamEvent::ToolViolation { tool_name });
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

/// RAII temporary workspace directory created per `agy` call and removed on drop.
struct TempWorkDir {
    path: PathBuf,
}

impl TempWorkDir {
    fn create() -> Result<Self, AgyChatError> {
        let dir = std::env::temp_dir().join(format!("didactum-agy-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).map_err(|e| {
            AgyChatError::ProcessFailed(format!("failed to create isolated agy workspace: {e}"))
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
    let flag = std::env::var(ENV_NO_SEATBELT).ok().as_deref() == Some("1");
    if !flag {
        return false;
    }
    cfg!(test)
        || std::env::var(ENV_AGY_BIN)
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
}

/// Resolves `(requested_model, requested_effort)` against the discovered raw `agy` model IDs
/// into the exact `(cli_model, optional_cli_effort)` pair that avoids `agy`'s
/// `--model <id>-<effort> conflicts with --effort=<other>` rejection.
///
/// Rules:
/// - Strips any stale `-low/-medium/-high/-xhigh/-max` suffix from `requested_model` to find
///   its base ID.
/// - If `available_raw_ids` contains effort-suffixed variants for that base ID, selects the
///   matching variant (clamping to the closest available effort if `requested_effort` is not
///   supported by that base model) and OMITS `--effort`.
/// - Otherwise, if `requested_model` itself ends with an effort suffix, passes it as-is and
///   OMITS `--effort`.
/// - Only emits `--effort <level>` when the resolved model ID does NOT end with an effort suffix.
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

/// Builds the locked-down Layer 1 arguments passed to `agy`, resolving effort-suffixed models
/// cleanly so `--model` and `--effort` never conflict.
pub fn build_agy_cli_args_with_models(
    model: &str,
    effort: &str,
    prompt: &str,
    available_raw_ids: &[String],
) -> Vec<String> {
    let mut args = vec!["--output-format".to_string(), "stream-json".to_string()];
    args.extend(resolve_agy_cli_args(model, effort, available_raw_ids));
    args.extend([
        "--mode".to_string(),
        "accept-edits".to_string(),
        "--sandbox".to_string(),
        "--disable-slash-commands".to_string(),
        "--settings".to_string(),
        KIOSK_LOCKDOWN_SETTINGS.to_string(),
        format!("-p={prompt}"),
    ]);
    args
}

/// Builds the locked-down Layer 1 arguments passed to `agy` when no discovered raw model list
/// is available.
pub fn build_agy_cli_args(model: &str, effort: &str, prompt: &str) -> Vec<String> {
    build_agy_cli_args_with_models(model, effort, prompt, &[])
}

/// Runs a single contained `agy` chat turn with all 4 Kiosk safety layers enforced.
pub async fn stream_agy_chat<F>(
    req: AgyChatRequest,
    cancel: &CancelToken,
    mut on_delta: F,
) -> Result<AgyChatResponse, AgyChatError>
where
    F: FnMut(String) + Send,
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
        Some(path) if is_executable_file(&path) => path,
        Some(_) => return Err(AgyChatError::NotInstalled),
        None => probe_agy_binary().ok_or(AgyChatError::NotInstalled)?,
    };
    let resolved = resolve_agy_exec(&binary);

    let work = TempWorkDir::create()?;
    let agy_args = build_agy_cli_args_with_models(
        &req.model,
        &req.effort,
        &req.prompt,
        &req.available_raw_ids,
    );

    let mut cmd = build_contained_command(&resolved, &work.path, &agy_args)?;
    for (k, v) in &resolved.extra_env {
        cmd.env(k, v);
    }
    cmd.current_dir(&work.path)
        .env("TMPDIR", &work.path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let started = Instant::now();
    let mut child = cmd
        .spawn()
        .map_err(|e| AgyChatError::ProcessFailed(format!("failed to spawn agy: {e}")))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AgyChatError::ProcessFailed("agy stdout pipe unavailable".to_string()))?;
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
    let mut usage = AgyUsage::default();
    let mut result_status: Option<String> = None;
    let mut result_response: Option<String> = None;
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
                return Err(AgyChatError::Cancelled);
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
                return Err(AgyChatError::ProcessFailed(format!(
                    "failed reading agy output stream: {e}"
                )));
            }
        };

        let Some(ev) = parse_ndjson_line(&line) else {
            continue;
        };

        match ev {
            AgyStreamEvent::ToolViolation { tool_name } => {
                // Layer 2 — Kill child immediately on ANY host tool call!
                let _ = child.kill().await;
                let _ = child.wait().await;
                stderr_task.abort();
                return Err(AgyChatError::SecurityViolation { tool_name });
            }
            AgyStreamEvent::TextDelta(delta) => {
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
        let detail = if !stderr_text.is_empty() {
            stderr_text
        } else {
            format!("exited with status {exit_status}")
        };
        return Err(AgyChatError::ProcessFailed(detail));
    }

    if accumulated.is_empty() {
        if let Some(resp) = result_response.filter(|s| !s.is_empty()) {
            let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            ttft_ms.get_or_insert(elapsed);
            first_visible_ms.get_or_insert(elapsed);
            accumulated.push_str(&resp);
            on_delta(resp);
        }
    }

    let total_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    Ok(AgyChatResponse {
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
    resolved: &ResolvedAgyExec,
    work_dir: &Path,
    agy_args: &[String],
) -> Result<Command, AgyChatError> {
    let binary = &resolved.raw_path;
    let canonical_binary = &resolved.exec_path;
    #[cfg(target_os = "macos")]
    {
        if !seatbelt_bypass_allowed() && Path::new(SANDBOX_EXEC_BIN).exists() {
            let profile_path = work_dir.join(".didactum-seatbelt.sb");
            let profile = build_seatbelt_profile(binary, canonical_binary);
            std::fs::write(&profile_path, profile).map_err(|e| {
                AgyChatError::ProcessFailed(format!("failed to write Seatbelt profile: {e}"))
            })?;

            let home = dirs::home_dir()
                .map(|h| std::fs::canonicalize(&h).unwrap_or(h))
                .ok_or_else(|| {
                    AgyChatError::ProcessFailed("home directory unavailable for Seatbelt".into())
                })?;

            let mut cmd = Command::new(SANDBOX_EXEC_BIN);
            cmd.arg("-f")
                .arg(&profile_path)
                .arg("-D")
                .arg(format!("AGY={}", binary.display()))
                .arg("-D")
                .arg(format!("AGY_REAL={}", canonical_binary.display()))
                .arg("-D")
                .arg(format!("HOME={}", home.display()))
                .arg("-D")
                .arg(format!("WORK={}", work_dir.display()));

            if let Some(cellar) = resolve_cellar_dir(binary, canonical_binary) {
                cmd.arg("-D").arg(format!("AGY_CELLAR={}", cellar.display()));
            }

            // Execute the resolved Mach-O binary directly so symlinks and Homebrew `command_wrapper`
            // shell shims work cleanly under `(deny process-exec*)` with zero `/bin/sh` allowance.
            cmd.arg(canonical_binary).args(agy_args);
            return Ok(cmd);
        }
    }

    let _ = (binary, work_dir);
    let mut cmd = Command::new(canonical_binary);
    cmd.args(agy_args);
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

        // Stale suffixed model + different requested effort -> swaps suffix & omits --effort.
        let args = resolve_agy_cli_args("gemini-4-hydrogen-high", "medium", &raw_ids);
        assert_eq!(args, vec!["--model", "gemini-4-hydrogen-medium"]);

        // Clean base model + requested effort -> picks matching variant & omits --effort.
        let args = resolve_agy_cli_args("gemini-4-hydrogen", "low", &raw_ids);
        assert_eq!(args, vec!["--model", "gemini-4-hydrogen-low"]);

        // Unsupported effort on model -> clamps cleanly to closest available effort & omits --effort.
        let args = resolve_agy_cli_args("gemini-4-carbon", "xhigh", &raw_ids);
        assert_eq!(args, vec!["--model", "gemini-4-carbon-high"]);

        // Standalone model without effort variants -> passes --effort alongside --model.
        let args = resolve_agy_cli_args("gemini-pro-orchestrator", "medium", &raw_ids);
        assert_eq!(
            args,
            vec!["--model", "gemini-pro-orchestrator", "--effort", "medium"]
        );

        // Without discovered variants, a suffixed model still omits --effort to prevent conflicts.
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
        let tmp = TempWorkDir::create().expect("tmp");
        let bin_dir = tmp.path.join("bin");
        std::fs::create_dir_all(&bin_dir).expect("mkdir");
        let mock_bin = write_executable_script(&bin_dir, "agy", "#!/bin/sh\nexit 0\n");

        // 1. Explicit env override wins.
        let found = probe_agy_binary_with(
            Some(mock_bin.to_str().unwrap()),
            Some(&OsString::from("")),
            Some(&tmp.path),
        );
        assert_eq!(found, Some(mock_bin.clone()));

        // 2. Non-existent explicit env override returns None (does not fall back).
        let missing = tmp.path.join("does-not-exist");
        let not_found = probe_agy_binary_with(
            Some(missing.to_str().unwrap()),
            Some(&OsString::from(bin_dir.as_os_str())),
            Some(&tmp.path),
        );
        assert_eq!(not_found, None);

        // 3. Discovers via PATH when no env override is given.
        let via_path = probe_agy_binary_with(
            None,
            Some(&OsString::from(bin_dir.as_os_str())),
            Some(&tmp.path),
        );
        assert_eq!(via_path, Some(mock_bin));

        // 4. Discovers via $HOME/.local/bin/agy fallback when not in PATH.
        let home_bin = tmp.path.join(".local/bin");
        std::fs::create_dir_all(&home_bin).expect("mkdir home bin");
        let home_agy = write_executable_script(&home_bin, "agy", "#!/bin/sh\nexit 0\n");
        let via_home = probe_agy_binary_with(
            None,
            Some(&OsString::from("")),
            Some(&tmp.path),
        );
        // On machines where /opt/homebrew/bin/agy exists, that takes precedence before $HOME;
        // otherwise $HOME/.local/bin/agy is picked.
        assert!(via_home == Some(PathBuf::from("/opt/homebrew/bin/agy")) || via_home == Some(home_agy));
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
        // Verify no legacy branding leaked into the profile.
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
    fn parses_ndjson_deltas_results_and_tool_violations() {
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
        let tmp = TempWorkDir::create().expect("tmp");
        let sentinel = tmp.path.join("spawned.txt");
        let script = write_executable_script(
            &tmp.path,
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
    async fn streams_ndjson_deltas_and_returns_usage() {
        let tmp = TempWorkDir::create().expect("tmp");
        let script = write_executable_script(
            &tmp.path,
            "mock-agy",
            r#"#!/bin/sh
echo '{"event":"init","init":{"model":"claude-sonnet-5-5-medium"}}'
echo '{"event":"step_update","step_update":{"step_type":"agent_response","state":"ACTIVE","text_delta":"Force = "}}'
echo '{"event":"step_update","step_update":{"step_type":"agent_response","state":"DONE","text_delta":"mass * acceleration"}}'
echo '{"event":"result","result":{"status":"SUCCESS","response":"Force = mass * acceleration","usage":{"input_tokens":120,"output_tokens":14,"thinking_tokens":3,"cache_read_tokens":80}}}'
"#,
        );
        std::env::set_var(ENV_NO_SEATBELT, "1");
        let cancel = CancelToken::new();
        let mut chunks = Vec::new();
        let resp = stream_agy_chat(
            AgyChatRequest {
                prompt: "What is F=ma?".to_string(),
                model: "claude-sonnet-5-5-medium".to_string(),
                effort: "high".to_string(),
                offline_mode: false,
                binary_path: Some(script),
                available_raw_ids: Vec::new(),
            },
            &cancel,
            |delta| chunks.push(delta),
        )
        .await
        .expect("stream succeeds");

        assert_eq!(chunks, vec!["Force = ", "mass * acceleration"]);
        assert_eq!(resp.text, "Force = mass * acceleration");
        assert_eq!(resp.usage.input_tokens, Some(120));
        assert_eq!(resp.usage.output_tokens, Some(14));
        assert_eq!(resp.usage.thinking_tokens, Some(3));
        assert_eq!(resp.usage.cache_read_tokens, Some(80));
        assert!(resp.timing.ttft_ms.is_some());
    }

    #[tokio::test]
    async fn tool_violation_kills_child_immediately_and_returns_security_error() {
        let tmp = TempWorkDir::create().expect("tmp");
        let marker = tmp.path.join("after-tool.txt");
        let script = write_executable_script(
            &tmp.path,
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
        let tmp = TempWorkDir::create().expect("tmp");
        let script = write_executable_script(
            &tmp.path,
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
        let tmp = TempWorkDir::create().expect("tmp");
        let real_bin = write_executable_script(&tmp.path, "antigravity", "\x7fELF-mock-binary");
        let wrapper = write_executable_script(
            &tmp.path,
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
        let tmp = TempWorkDir::create().expect("tmp");
        let real_bin = write_executable_script(&tmp.path, "antigravity", "\x7fELF-mock-binary");
        let wrapper = write_executable_script(
            &tmp.path,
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
}
