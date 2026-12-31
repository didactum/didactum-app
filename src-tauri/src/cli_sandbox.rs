//! Shared Kiosk-safe CLI sandboxing, binary probing, wrapper unwrapping, and process-lifecycle
//! helpers used by on-device CLI providers (`agy` and `claude`).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::future::Future;
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio::task::JoinHandle;
use protocol::{ApiError, ErrorCode};
use tutor::{CancelToken, StreamTiming, TutorError};
use tokio::sync::Mutex;
use uuid::Uuid;

/// Which external CLI tutor engine a turn runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliProvider {
    Agy,
    Claude,
}

impl CliProvider {
    /// Binary name used in error text.
    pub fn bin(self) -> &'static str {
        match self {
            Self::Agy => "agy",
            Self::Claude => "claude",
        }
    }

    fn product(self) -> &'static str {
        match self {
            Self::Agy => "agy",
            Self::Claude => "Claude Code",
        }
    }
}

/// The one failure type for every external CLI tutor turn (Chat and Cast Sight, agy and Claude Code).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliChatError {
    OfflineBlocked(CliProvider),
    NotInstalled(CliProvider),
    InvalidInput(CliProvider, String),
    SecurityViolation { provider: CliProvider, tool_name: String },
    Cancelled,
    SpawnFailed(CliProvider, String),
    ProcessFailed(CliProvider, String),
}

impl std::fmt::Display for CliChatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OfflineBlocked(p) => write!(
                f,
                "Strict Offline Mode blocks cloud models like {}. Switch to an on-device model or turn off Strict Offline Mode.",
                p.product()
            ),
            Self::NotInstalled(CliProvider::Agy) => {
                write!(f, "The agy CLI is not installed on this Mac.")
            }
            Self::NotInstalled(CliProvider::Claude) => {
                write!(f, "Claude Code CLI is not installed on this Mac.")
            }
            Self::InvalidInput(p, msg) => write!(f, "invalid {} input: {msg}", p.bin()),
            Self::SecurityViolation { provider, tool_name } => write!(
                f,
                "Kiosk safety blocked an unexpected host tool call ('{tool_name}') from {} and terminated the turn.",
                provider.product()
            ),
            Self::Cancelled => write!(f, "tutor turn cancelled"),
            Self::SpawnFailed(p, msg) => write!(f, "failed to launch {}: {msg}", p.bin()),
            Self::ProcessFailed(p, msg) => write!(f, "{} failed: {msg}", p.bin()),
        }
    }
}

impl std::error::Error for CliChatError {}

impl CliChatError {
    pub fn to_api_error(&self) -> ApiError {
        match self {
            Self::OfflineBlocked(_) | Self::SecurityViolation { .. } => {
                ApiError::new(ErrorCode::Forbidden, self.to_string())
            }
            Self::NotInstalled(_) | Self::SpawnFailed(..) => ApiError::unavailable(self.to_string()),
            Self::InvalidInput(..) => ApiError::bad_request(self.to_string()),
            Self::Cancelled | Self::ProcessFailed(..) => ApiError::internal(self.to_string()),
        }
    }

    pub fn to_tutor_error(&self) -> TutorError {
        match self {
            Self::Cancelled => TutorError::Cancelled,
            Self::InvalidInput(_, msg) => TutorError::InvalidInput(msg.clone()),
            _ => TutorError::Host(self.to_string()),
        }
    }

    /// The spawn-failure detail, when the CLI could not be started at all.
    pub fn spawn_failure(&self) -> Option<&str> {
        match self {
            Self::SpawnFailed(_, detail) => Some(detail),
            _ => None,
        }
    }

    /// Spawn failure or missing binary: what a re-probe retry that still fails ends as.
    pub fn is_launch_failure(&self) -> bool {
        matches!(self, Self::SpawnFailed(..) | Self::NotInstalled(_))
    }

    pub fn is_security_violation(&self) -> bool {
        matches!(self, Self::SecurityViolation { .. })
    }
}

pub const VALID_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
pub const DEFAULT_EFFORT: &str = "medium";

pub const OFFLINE_FORBIDDEN_MSG: &str =
    "Strict Offline Mode blocks cloud models. Switch to an on-device model or turn off Strict Offline Mode.";

/// Unified test-only Seatbelt bypass environment flag (never honored in production builds unless
/// an explicit binary override env var is also configured).
pub const ENV_TEST_SKIP_SEATBELT: &str = protocol::brand_env!("TEST_SKIP_SEATBELT");

/// How long an `installed: false` CLI probe result is cached before automatically re-probing so
/// post-launch CLI installations are discovered without restarting Didactum.
pub const ABSENT_CACHE_TTL: Duration = Duration::from_secs(60);

#[cfg(target_os = "macos")]
pub const SANDBOX_EXEC_BIN: &str = "/usr/bin/sandbox-exec";

/// Minimal host environment allowlist forwarded into contained CLI subprocesses after `env_clear()`.
const BASE_ENV_ALLOWLIST: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "PATH",
    "SHELL",
    "TERM",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "NO_PROXY",
    "no_proxy",
    "XDG_CONFIG_HOME",
    "__CF_USER_TEXT_ENCODING",
];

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

/// Searches `path_env` (`PATH`) for an executable file named `binary_name`.
pub fn find_in_path(binary_name: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    let path_val = path_env?;
    for dir in std::env::split_paths(path_val) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(binary_name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Probes for a CLI binary using an explicit env override first (strict: a non-empty override that
/// does not exist returns `None` without falling back), then `PATH`, then ordered `fallbacks`.
pub fn probe_binary_with(
    binary_name: &str,
    env_override: Option<&str>,
    path_env: Option<&OsStr>,
    fallbacks: &[PathBuf],
) -> Option<PathBuf> {
    if let Some(raw) = env_override {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let candidate = PathBuf::from(trimmed);
            return is_executable_file(&candidate).then_some(candidate);
        }
    }

    if let Some(found) = find_in_path(binary_name, path_env) {
        return Some(found);
    }

    fallbacks.iter().find(|p| is_executable_file(p)).cloned()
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

/// Parses a simple `#!/bin/sh` / `#!/bin/bash` `exec` wrapper (such as Homebrew Cask
/// `command_wrapper` shims) into `(target_path, exported_env_pairs)`.
pub fn parse_shell_wrapper(
    script: &str,
    script_dir: &Path,
) -> Option<(PathBuf, Vec<(String, String)>)> {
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

/// What the discovery cache needs to know about a probed CLI.
pub trait DiscoveredCli: Clone {
    fn installed(&self) -> bool;
    fn binary_path(&self) -> Option<&str>;
}

/// Self-healing in-memory cache of one CLI's discovery result (shared by `agy` and `claude`).
///
/// - Cached as `installed: false`: re-probes after `absent_ttl`, so a post-launch install is
///   found without restarting Didactum.
/// - Cached as `installed: true`: validates the binary and its unwrapped exec target on every
///   read ([`is_cached_binary_alive`]) and re-probes when an upgrade removed or swapped it.
pub struct CliDiscoveryCache<T> {
    cache: Mutex<Option<(T, Instant)>>,
    /// Held while a probe runs, so overlapping callers share it instead of spawning their own.
    probe: Mutex<()>,
    absent_ttl: Duration,
    label: &'static str,
}

impl<T: DiscoveredCli> CliDiscoveryCache<T> {
    pub fn with_absent_ttl(label: &'static str, absent_ttl: Duration) -> Self {
        Self {
            cache: Mutex::new(None),
            probe: Mutex::new(()),
            absent_ttl,
            label,
        }
    }

    pub async fn invalidate(&self) {
        *self.cache.lock().await = None;
    }

    pub async fn status<F, Fut>(&self, discover: F) -> T
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        if let Some(cached) = self.fresh().await {
            return cached;
        }
        let _flight = self.probe.lock().await;
        // Whoever held the lock may have just answered.
        if let Some(cached) = self.fresh().await {
            return cached;
        }
        self.discover_and_store(discover).await
    }

    pub async fn refresh<F, Fut>(&self, discover: F) -> T
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        let _probe = self.probe.lock().await;
        self.discover_and_store(discover).await
    }

    /// The cached result, unless it has gone stale (which drops it).
    async fn fresh(&self) -> Option<T> {
        let mut guard = self.cache.lock().await;
        let (cached, discovered_at) = guard.as_ref()?;
        if !cached.installed() {
            if discovered_at.elapsed() < self.absent_ttl {
                return Some(cached.clone());
            }
        } else if is_cached_binary_alive(cached.binary_path()) {
            return Some(cached.clone());
        } else {
            tracing::info!(
                binary_path = ?cached.binary_path(),
                "cached {} binary missing or unexecutable; re-probing",
                self.label
            );
        }
        *guard = None;
        None
    }

    async fn discover_and_store<F, Fut>(&self, discover: F) -> T
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        let discovered = discover().await;
        *self.cache.lock().await = Some((discovered.clone(), Instant::now()));
        discovered
    }
}

/// Fast liveness check for a cached CLI binary path and its unwrapped execution target.
///
/// Detects deleted/moved binaries, broken symlinks, and stale shell wrappers whose `exec` target
/// disappeared (e.g. after Homebrew Cask or `claude update` swaps versions) without spawning a
/// subprocess.
pub fn is_cached_binary_alive(binary_path: Option<&str>) -> bool {
    let Some(raw) = binary_path else {
        return false;
    };
    let path = Path::new(raw);
    if !is_executable_file(path) {
        return false;
    }

    let mut current = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    for _ in 0..4 {
        let Ok(mut file) = std::fs::File::open(&current) else {
            return false;
        };
        let mut buf = [0u8; 4096];
        let Ok(n) = std::io::Read::read(&mut file, &mut buf) else {
            return false;
        };
        if !buf[..n].starts_with(b"#!") {
            break;
        }
        let Ok(script) = std::str::from_utf8(&buf[..n]) else {
            break;
        };
        let dir = current.parent().unwrap_or_else(|| Path::new("/"));
        let Some((next_target, _)) = parse_shell_wrapper(script, dir) else {
            break;
        };
        if !is_executable_file(&next_target) {
            return false;
        }
        let next_canonical = std::fs::canonicalize(&next_target).unwrap_or(next_target);
        if next_canonical == current {
            break;
        }
        current = next_canonical;
    }

    is_executable_file(&current)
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

/// RAII unique per-call empty scratch workspace directory removed automatically on drop.
pub struct TempWorkDir {
    path: PathBuf,
}

impl TempWorkDir {
    pub fn create(prefix: &str) -> std::io::Result<Self> {
        let dir = std::env::temp_dir().join(format!("didactum-{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir)?;
        // Canonicalize so macOS `/var` / `/tmp` symlinks resolve to `/private/...` for Seatbelt.
        let canonical = std::fs::canonicalize(&dir).unwrap_or(dir);
        Ok(Self { path: canonical })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempWorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Whether Seatbelt bypass is permitted (strictly restricted to test harnesses with
/// `DIDACTUM_TEST_SKIP_SEATBELT=1` or a provider-specific test flag + binary override — never
/// active in production).
pub fn seatbelt_bypass_allowed(
    legacy_flag_env: Option<&str>,
    bin_override_env: Option<&str>,
) -> bool {
    let flag = std::env::var(ENV_TEST_SKIP_SEATBELT).ok().as_deref() == Some("1")
        || legacy_flag_env.is_some_and(|k| std::env::var(k).ok().as_deref() == Some("1"));
    if !flag {
        return false;
    }
    cfg!(test)
        || bin_override_env.is_some_and(|k| {
            std::env::var(k)
                .ok()
                .is_some_and(|v| !v.trim().is_empty())
        })
}

/// Parameters describing how a provider wraps its CLI command inside macOS Seatbelt.
pub struct SeatbeltSpec<'a> {
    pub profile_filename: &'a str,
    pub profile_body: String,
    pub binary_param: &'a str,
    pub real_binary_param: &'a str,
    pub cellar_param: &'a str,
    pub legacy_no_seatbelt_env: &'a str,
    pub bin_override_env: &'a str,
    /// Optional additional `-D KEY=VALUE` Seatbelt parameters (e.g., `MCP_BIN`, `CONTROL_SOCK`).
    pub extra_params: Vec<(&'static str, PathBuf)>,
}

/// Builds a contained CLI [`Command`] wrapped in macOS Seatbelt (`sandbox-exec`) with
/// `env_clear()`, an explicit environment allowlist, wrapper-extracted env vars, isolated
/// `work_dir`, and `kill_on_drop(true)`.
pub fn build_contained_command(
    resolved: &ResolvedExec,
    work_dir: &Path,
    cli_args: &[String],
    seatbelt: &SeatbeltSpec<'_>,
    extra_env_allowlist: &[&str],
    override_env: &[(&str, &OsStr)],
) -> Result<Command, String> {
    let binary = &resolved.raw_path;
    let canonical_binary = &resolved.exec_path;

    let mut cmd = {
        #[cfg(target_os = "macos")]
        {
            if !seatbelt_bypass_allowed(
                Some(seatbelt.legacy_no_seatbelt_env),
                Some(seatbelt.bin_override_env),
            ) && Path::new(SANDBOX_EXEC_BIN).exists()
            {
                let profile_path = work_dir.join(seatbelt.profile_filename);
                std::fs::write(&profile_path, &seatbelt.profile_body)
                    .map_err(|e| format!("failed to write Seatbelt profile: {e}"))?;

                let home = dirs::home_dir()
                    .map(|h| std::fs::canonicalize(&h).unwrap_or(h))
                    .ok_or_else(|| "home directory unavailable for Seatbelt".to_string())?;

                let mut sb = Command::new(SANDBOX_EXEC_BIN);
                sb.arg("-f")
                    .arg(&profile_path)
                    .arg("-D")
                    .arg(format!("{}={}", seatbelt.binary_param, binary.display()))
                    .arg("-D")
                    .arg(format!(
                        "{}={}",
                        seatbelt.real_binary_param,
                        canonical_binary.display()
                    ))
                    .arg("-D")
                    .arg(format!("HOME={}", home.display()))
                    .arg("-D")
                    .arg(format!("WORK={}", work_dir.display()));

                if let Some(cellar) = resolve_cellar_dir(binary, canonical_binary) {
                    sb.arg("-D")
                        .arg(format!("{}={}", seatbelt.cellar_param, cellar.display()));
                }
                for (key, val) in &seatbelt.extra_params {
                    sb.arg("-D").arg(format!("{key}={}", val.display()));
                }

                // Execute the resolved Mach-O binary directly so symlinks and Homebrew
                // `command_wrapper` shell shims work cleanly under `(deny process-exec*)`
                // with zero `/bin/sh` allowance.
                sb.arg(canonical_binary).args(cli_args);
                sb
            } else {
                let mut direct = Command::new(canonical_binary);
                direct.args(cli_args);
                direct
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (binary, seatbelt);
            let mut direct = Command::new(canonical_binary);
            direct.args(cli_args);
            direct
        }
    };

    // Strip parent environment completely and forward only an explicit allowlist.
    cmd.env_clear();
    let mut saw_path = false;
    let mut saw_home = false;
    for key in BASE_ENV_ALLOWLIST
        .iter()
        .chain(extra_env_allowlist.iter())
    {
        if let Some(val) = std::env::var_os(key) {
            if *key == "PATH" {
                saw_path = true;
            } else if *key == "HOME" {
                saw_home = true;
            }
            cmd.env(key, val);
        }
    }
    if !saw_path {
        cmd.env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
    }
    if !saw_home {
        if let Some(home) = dirs::home_dir() {
            cmd.env("HOME", home);
        }
    }
    for (k, v) in &resolved.extra_env {
        cmd.env(k, v);
    }
    cmd.env("TMPDIR", work_dir);
    for (k, v) in override_env {
        cmd.env(k, v);
    }
    cmd.current_dir(work_dir).kill_on_drop(true);
    // Its own group, so ending a turn also ends whatever the CLI started.
    #[cfg(unix)]
    cmd.process_group(0);

    Ok(cmd)
}

/// Detects when a Seatbelt-wrapped child failed to exec the target binary (so the caller can
/// classify it as `SpawnFailed` and trigger transparent re-probe self-healing).
pub fn looks_like_sandbox_spawn_failure(
    exit_status: std::process::ExitStatus,
    stderr: &str,
) -> bool {
    if exit_status.success() {
        return false;
    }
    if matches!(exit_status.code(), Some(71 | 126 | 127)) {
        return true;
    }
    let lower = stderr.to_ascii_lowercase();
    lower.contains("no such file or directory")
        || lower.contains("permission denied")
        || lower.contains("exec format error")
        || lower.contains("bad interpreter")
}

/// Longest a killed child or a closing pipe is waited on.
const REAP_TIMEOUT: Duration = Duration::from_secs(2);
/// How much of the end of a CLI's stderr is kept for error reporting.
const STDERR_CAP: usize = 64 * 1024;

/// The process group a contained CLI leads. Killed when the turn ends however it ends,
/// including when the turn's future is dropped.
pub struct ProcessGroup(Option<u32>);

impl ProcessGroup {
    /// The group of a child spawned with `process_group(0)`.
    pub fn of(child: &Child) -> Self {
        Self(child.id())
    }

    /// Kills every process still in the group. Later calls do nothing.
    pub fn kill(&mut self) {
        if let Some(leader) = self.0.take() {
            kill_group(leader);
        }
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn kill_group(leader: u32) {
    // 0 and 1 would address our own group or every process.
    if let Ok(pgid) = i32::try_from(leader) {
        if pgid > 1 {
            // SAFETY: killpg takes no pointers; a group that is already gone returns ESRCH.
            let _ = unsafe { libc::killpg(pgid, libc::SIGKILL) };
        }
    }
}

#[cfg(not(unix))]
fn kill_group(_leader: u32) {}

/// Terminates a running child process and its group, and reaps its exit status, on cancel,
/// Layer 2 security violation, stream error, or timeout.
pub async fn kill_and_reap(child: &mut tokio::process::Child) {
    if let Some(leader) = child.id() {
        kill_group(leader);
    }
    let _ = child.start_kill();
    let _ = tokio::time::timeout(REAP_TIMEOUT, child.wait()).await;
}

/// Runs a system tool to completion, killing it if it outlives `limit`.
pub async fn status_within(
    mut command: Command,
    limit: Duration,
) -> std::io::Result<std::process::ExitStatus> {
    command.kill_on_drop(true);
    tokio::time::timeout(limit, command.status())
        .await
        .unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))
}

/* ---------------- Shared contained-CLI stream runner pieces ---------------- */

/// How long a turn waits on a silent or lingering CLI.
#[derive(Debug, Clone, Copy)]
pub struct StreamLimits {
    /// Longest gap between two output lines.
    pub idle: Duration,
    /// Longest wait for the exit once stdout has closed.
    pub exit: Duration,
}

impl Default for StreamLimits {
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(180),
            exit: Duration::from_secs(10),
        }
    }
}

/// Drains the child's stderr on a background task, keeping its trimmed tail.
pub fn spawn_stderr_collector(stderr: Option<ChildStderr>) -> JoinHandle<String> {
    tokio::spawn(async move {
        let mut tail = Vec::new();
        if let Some(mut pipe) = stderr {
            let mut chunk = [0u8; 4096];
            while let Ok(n @ 1..) = pipe.read(&mut chunk).await {
                tail.extend_from_slice(&chunk[..n]);
                let excess = tail.len().saturating_sub(STDERR_CAP);
                tail.drain(..excess);
            }
        }
        String::from_utf8_lossy(&tail).trim().to_string()
    })
}

/// Why a stream read ended before the CLI closed stdout.
pub enum StreamBreak {
    Cancelled,
    Idle,
    Read(String),
}

/// Next stdout line, or `Ok(None)` at EOF. On cancel, silence past `idle` or a read error the
/// child's group is killed and stderr collection is stopped, so callers just map the
/// [`StreamBreak`]. Once the CLI itself exits, leftover helpers are killed so the pipe closes.
pub async fn next_stream_line(
    lines: &mut Lines<BufReader<ChildStdout>>,
    cancel: &CancelToken,
    child: &mut Child,
    group: &mut ProcessGroup,
    stderr_task: &JoinHandle<String>,
    idle: Duration,
) -> Result<Option<String>, StreamBreak> {
    let silence = tokio::time::sleep(idle);
    tokio::pin!(silence);
    let mut leader_exited = false;
    let broke = loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break StreamBreak::Cancelled,
            line = lines.next_line() => match line {
                Ok(line) => return Ok(line),
                Err(e) => break StreamBreak::Read(e.to_string()),
            },
            _ = child.wait(), if !leader_exited => {
                leader_exited = true;
                group.kill();
            }
            () = &mut silence => break StreamBreak::Idle,
        }
    };
    group.kill();
    kill_and_reap(child).await;
    stderr_task.abort();
    Err(broke)
}

/// Text, reasoning and latency bookkeeping for one streamed turn.
pub struct StreamAccumulator {
    started: Instant,
    pub text: String,
    pub reasoning: String,
    ttft_ms: Option<u64>,
    first_visible_ms: Option<u64>,
}

impl StreamAccumulator {
    pub fn new(started: Instant) -> Self {
        Self {
            started,
            text: String::new(),
            reasoning: String::new(),
            ttft_ms: None,
            first_visible_ms: None,
        }
    }

    fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    pub fn push_thinking(&mut self, delta: &str) {
        let elapsed = self.elapsed_ms();
        self.ttft_ms.get_or_insert(elapsed);
        self.reasoning.push_str(delta);
    }

    pub fn push_text(&mut self, delta: &str) {
        let elapsed = self.elapsed_ms();
        self.ttft_ms.get_or_insert(elapsed);
        if self.first_visible_ms.is_none() && !delta.trim().is_empty() {
            self.first_visible_ms = Some(elapsed);
        }
        self.text.push_str(delta);
    }

    /// A CLI that sent no deltas still returns its final answer: adopt it as the visible text.
    pub fn adopt_final_text(&mut self, response: Option<String>) -> Option<String> {
        let resp = response.filter(|s| !s.is_empty())?;
        if !self.text.is_empty() {
            return None;
        }
        let elapsed = self.elapsed_ms();
        self.ttft_ms.get_or_insert(elapsed);
        self.first_visible_ms.get_or_insert(elapsed);
        self.text.push_str(&resp);
        Some(resp)
    }

    /// `(text, reasoning, timing)`.
    pub fn finish(self) -> (String, Option<String>, StreamTiming) {
        let timing = StreamTiming {
            ttft_ms: self.ttft_ms,
            first_visible_ms: self.first_visible_ms,
            total_ms: self.elapsed_ms(),
        };
        let reasoning = (!self.reasoning.is_empty()).then_some(self.reasoning);
        (self.text, reasoning, timing)
    }
}

/// Failure detail for a non-zero exit with no usable result, and whether it looks like the
/// sandbox refused to launch the CLI at all (a spawn failure, retried after re-probing).
pub fn exit_failure(
    exit_status: std::process::ExitStatus,
    stderr_text: &str,
    saw_any_event: bool,
    produced_text: bool,
) -> (String, bool) {
    let detail = if stderr_text.is_empty() {
        format!("exited with status {exit_status}")
    } else {
        stderr_text.to_string()
    };
    let spawn_failed =
        !saw_any_event && !produced_text && looks_like_sandbox_spawn_failure(exit_status, stderr_text);
    (detail, spawn_failed)
}


// ---------------------------------------------------------------------------------------------
// One Seatbelt profile builder and one streaming turn loop for every external CLI tutor.
// ---------------------------------------------------------------------------------------------

/// What differs between providers in the Layer 0 Seatbelt (SBPL) profile.
pub struct SeatbeltProfile<'a> {
    /// `(param ...)` name of the launched binary, e.g. `AGY`; the real target is `<param>_REAL`.
    pub binary_param: &'a str,
    /// `(param ...)` name of the optional install-prefix directory (Homebrew Cellar / package dir).
    pub cellar_param: &'a str,
    /// Also allow `/private/var/db/timezone` reads.
    pub timezone_read: bool,
    /// Extra `file-read-data` allow lines (each a full SBPL line ending in `\n`).
    pub extra_reads: &'a str,
    /// Extra `file-write*` allow lines.
    pub extra_writes: &'a str,
    /// Extra `process-exec*` allow lines (each a full SBPL line ending in `\n`).
    pub extra_execs: &'a str,
    /// Extra `network-outbound` allow clauses (each starting with `\n  `).
    pub extra_net_outbound: &'a str,
    /// Provider-specific protect/deny block, verbatim.
    pub protect_block: &'a str,
    /// Allow outbound and bind on the per-turn scratch workspace.
    pub work_socket: bool,
}

/// Generates the Layer 0 macOS Seatbelt (SBPL) profile: deny all file data reads, file writes,
/// process executions and network traffic by default, then allow only the minimal set the CLI
/// needs to authenticate via Keychain, stream HTTPS responses and use its scratch workspace.
pub fn build_seatbelt_profile(
    binary_path: &Path,
    canonical_binary: &Path,
    p: &SeatbeltProfile<'_>,
) -> String {
    let bin = p.binary_param;
    let cellar_read = if resolve_cellar_dir(binary_path, canonical_binary).is_some() {
        format!("  (subpath (param \"{}\"))\n", p.cellar_param)
    } else {
        String::new()
    };
    let timezone = if p.timezone_read {
        "  (subpath \"/private/var/db/timezone\")\n"
    } else {
        ""
    };
    let (work_net_out, work_net_in) = if p.work_socket {
        ("\n  (subpath (param \"WORK\"))", "\n  (subpath (param \"WORK\"))")
    } else {
        ("", "")
    };
    let extra_reads = p.extra_reads;
    let extra_writes = p.extra_writes;
    let extra_execs = p.extra_execs;
    let extra_net_outbound = p.extra_net_outbound;
    let protect = p.protect_block;

    format!(
        r#"(version 1)
(allow default)

;; Layer 0: deny host file reads and writes by default
(deny file-read-data file-write*)

(allow file-read-data
  (literal "/")
  (literal (param "{bin}"))
  (literal (param "{bin}_REAL"))
{cellar_read}  (literal "/usr/bin/security")
  (subpath "/System")
  (subpath "/usr/lib")
  (subpath "/usr/share")
  (subpath "/dev")
  (subpath "/private/var/db/mds")
{timezone}  (subpath "/private/etc/ssl")
  (literal "/private/etc/hosts")
  (literal "/private/etc/resolv.conf")
  (literal "/private/etc/localtime")
  (subpath (string-append (param "HOME") "/Library/Keychains"))
  (literal (string-append (param "HOME") "/Library/Preferences/com.apple.security.plist"))
{extra_reads}  (subpath (param "WORK")))

(allow file-write*
  (literal "/dev/null")
  (literal "/dev/tty")
  (literal "/dev/dtracehelper")
  (subpath (string-append (param "HOME") "/Library/Keychains"))
{extra_writes}  (subpath (param "WORK")))

{protect}
;; Zero shell execution and zero browser launch
(deny process-exec*)
(allow process-exec*
  (literal (param "{bin}"))
  (literal (param "{bin}_REAL"))
{extra_execs}  (literal "/usr/bin/security"))

;; Zero LAN or non-HTTPS outbound access; HTTPS + DNS + localhost bind only
(deny network*)
(allow network-outbound
  (remote tcp "*:443")
  (remote udp "*:443")
  (remote udp "*:53")
  (literal "/private/var/run/mDNSResponder"){work_net_out}{extra_net_outbound})
(allow network-bind network-inbound
  (local ip "localhost:*"){work_net_in})
"#
    )
}

/// One parsed stream line, provider-neutral.
pub enum CliEvent<U> {
    Thinking(String),
    Text(String),
    Draft {
        key: String,
        tool: Option<String>,
        chunk: String,
    },
    ToolViolation(String),
    Result(CliResult<U>),
    Skip,
}

/// The terminal event of a turn.
pub struct CliResult<U> {
    pub usage: U,
    /// The provider reported a clean success.
    pub ok: bool,
    /// `Some(fallback detail)` when the provider reported the turn as failed.
    pub failed: Option<String>,
    pub error: Option<String>,
    pub final_text: Option<String>,
}

/// How a provider launches: argv, Seatbelt, env and optional stdin payload.
pub struct CliLaunch {
    pub args: Vec<String>,
    pub seatbelt: SeatbeltSpec<'static>,
    pub env_allowlist: &'static [&'static str],
    pub override_env: Vec<(&'static str, PathBuf)>,
    /// `Some` pipes this to stdin and closes it; `None` gives the child a null stdin.
    pub stdin_payload: Option<String>,
}

/// The provider-specific half of a turn; everything else is [`run_cli_turn`].
pub trait CliEngine {
    type Usage: Default;
    const PROVIDER: CliProvider;

    fn probe_binary(&self) -> Option<PathBuf>;
    /// Stages inputs inside `work` and returns the launch description.
    fn prepare(
        &mut self,
        work: &Path,
        resolved: &ResolvedExec,
        model: &str,
        effort: &str,
    ) -> Result<CliLaunch, String>;
    fn parse_line(&mut self, line: &str) -> Option<CliEvent<Self::Usage>>;
    fn limits(&self) -> StreamLimits {
        StreamLimits::default()
    }
}

/// Request fields every provider shares.
pub struct CliTurnInput {
    pub offline_mode: bool,
    pub model: String,
    pub effort: String,
    pub binary_path: Option<PathBuf>,
}

pub struct CliTurnOutput<U> {
    pub text: String,
    pub reasoning: Option<String>,
    pub usage: U,
    pub timing: StreamTiming,
}

/// Runs a single contained CLI chat turn with all Kiosk safety layers enforced, streaming live
/// reasoning and visible text deltas to `on_event`.
pub async fn run_cli_turn<E, F>(
    engine: &mut E,
    input: CliTurnInput,
    cancel: &CancelToken,
    mut on_event: F,
) -> Result<CliTurnOutput<E::Usage>, CliChatError>
where
    E: CliEngine,
    F: FnMut(tutor::ExternalDelta) + Send,
{
    use tutor::ExternalDelta;
    let provider = E::PROVIDER;
    let name = provider.bin();

    // Layer 3 — Strict Offline Mode Gate (0 subprocesses spawned).
    if input.offline_mode {
        return Err(CliChatError::OfflineBlocked(provider));
    }
    if cancel.is_cancelled() {
        return Err(CliChatError::Cancelled);
    }
    if !is_valid_model_id(&input.model) {
        return Err(CliChatError::InvalidInput(
            provider,
            format!("invalid {name} model id '{}'", input.model),
        ));
    }
    if !is_valid_effort(&input.effort) {
        return Err(CliChatError::InvalidInput(
            provider,
            format!(
                "invalid {name} effort '{}' (expected one of: {})",
                input.effort,
                VALID_EFFORTS.join(", ")
            ),
        ));
    }

    let binary = match input.binary_path {
        Some(path) if is_cached_binary_alive(path.to_str()) => path,
        Some(path) => {
            return Err(CliChatError::SpawnFailed(
                provider,
                format!("{name} binary '{}' is missing or not executable", path.display()),
            ));
        }
        None => engine
            .probe_binary()
            .ok_or(CliChatError::NotInstalled(provider))?,
    };
    let resolved = resolve_exec_target(&binary);

    let work = TempWorkDir::create(name).map_err(|e| {
        CliChatError::ProcessFailed(provider, format!("failed to create isolated {name} workspace: {e}"))
    })?;
    let launch = engine
        .prepare(work.path(), &resolved, &input.model, &input.effort)
        .map_err(|e| CliChatError::ProcessFailed(provider, e))?;
    let override_env: Vec<(&str, &OsStr)> = launch
        .override_env
        .iter()
        .map(|(k, v)| (*k, v.as_os_str()))
        .collect();
    let mut cmd = build_contained_command(
        &resolved,
        work.path(),
        &launch.args,
        &launch.seatbelt,
        launch.env_allowlist,
        &override_env,
    )
    .map_err(|e| CliChatError::ProcessFailed(provider, e))?;
    cmd.stdin(if launch.stdin_payload.is_some() {
        std::process::Stdio::piped()
    } else {
        std::process::Stdio::null()
    })
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped());

    let started = Instant::now();
    let mut child = cmd.spawn().map_err(|e| {
        CliChatError::SpawnFailed(provider, format!("failed to spawn {name}: {e}"))
    })?;

    let mut group = ProcessGroup::of(&child);
    let limits = engine.limits();

    // Deliver the prompt via stdin and close EOF immediately so a leading `-` never breaks
    // argument parsing and large prompts never exceed ARG_MAX.
    if let (Some(mut stdin), Some(payload)) = (child.stdin.take(), launch.stdin_payload) {
        let bytes = payload.into_bytes();
        tokio::spawn(async move {
            let _ = stdin.write_all(&bytes).await;
            let _ = stdin.shutdown().await;
        });
    }

    let stdout = child.stdout.take().ok_or_else(|| {
        CliChatError::ProcessFailed(provider, format!("{name} stdout pipe unavailable"))
    })?;
    let mut stderr_task = spawn_stderr_collector(child.stderr.take());

    let mut lines = BufReader::new(stdout).lines();
    let mut acc = StreamAccumulator::new(started);
    let mut saw_any_event = false;
    let mut usage = E::Usage::default();
    let mut result: Option<CliResult<()>> = None;

    loop {
        let next = next_stream_line(
            &mut lines,
            cancel,
            &mut child,
            &mut group,
            &stderr_task,
            // After the terminal result only the exit is left to wait for.
            if result.is_some() { limits.exit } else { limits.idle },
        );
        let line = match next.await {
            Ok(Some(l)) => l,
            Ok(None) => break,
            Err(StreamBreak::Cancelled) => return Err(CliChatError::Cancelled),
            Err(StreamBreak::Idle) if result.is_some() => break,
            Err(StreamBreak::Idle) => {
                return Err(CliChatError::ProcessFailed(
                    provider,
                    "it stopped responding. Send the message again.".to_string(),
                ));
            }
            Err(StreamBreak::Read(e)) => {
                return Err(CliChatError::ProcessFailed(
                    provider,
                    format!("failed reading {name} output stream: {e}"),
                ));
            }
        };
        let Some(ev) = engine.parse_line(&line) else {
            continue;
        };
        saw_any_event = true;

        match ev {
            CliEvent::ToolViolation(tool_name) => {
                // Layer 2 — Kill child immediately on ANY host tool call!
                kill_and_reap(&mut child).await;
                group.kill();
                stderr_task.abort();
                return Err(CliChatError::SecurityViolation { provider, tool_name });
            }
            CliEvent::Thinking(delta) => {
                acc.push_thinking(&delta);
                on_event(ExternalDelta::Thinking(delta));
            }
            CliEvent::Text(delta) => {
                acc.push_text(&delta);
                on_event(ExternalDelta::Text(delta));
            }
            CliEvent::Draft { key, tool, chunk } => {
                on_event(ExternalDelta::Draft { key, tool, chunk });
            }
            CliEvent::Result(r) => {
                usage = r.usage;
                result = Some(CliResult {
                    usage: (),
                    ok: r.ok,
                    failed: r.failed,
                    error: r.error,
                    final_text: r.final_text,
                });
            }
            CliEvent::Skip => {}
        }
    }

    // A CLI that will not exit is killed; a reply it reported as successful is still returned.
    let waited = match tokio::time::timeout(limits.exit, child.wait()).await {
        Ok(status) => status,
        Err(_) => {
            group.kill();
            child.wait().await
        }
    };
    let exit_status = waited.map_err(|e| {
        CliChatError::ProcessFailed(provider, format!("failed waiting for {name}: {e}"))
    })?;
    group.kill();
    let stderr_text = match tokio::time::timeout(REAP_TIMEOUT, &mut stderr_task).await {
        Ok(joined) => joined.unwrap_or_default(),
        Err(_) => {
            stderr_task.abort();
            String::new()
        }
    };

    let status_is_ok = result.as_ref().is_some_and(|r| r.ok);
    let (failed, error, final_text) = match result {
        Some(r) => (r.failed, r.error, r.final_text),
        None => (None, None, None),
    };

    if let Some(fallback) = failed {
        let detail = error
            .filter(|s| !s.trim().is_empty())
            .or_else(|| (!stderr_text.is_empty()).then_some(stderr_text.clone()))
            .unwrap_or(fallback);
        return Err(CliChatError::ProcessFailed(provider, detail));
    }

    if !exit_status.success() && !status_is_ok {
        let (detail, spawn_failed) =
            exit_failure(exit_status, &stderr_text, saw_any_event, !acc.text.is_empty());
        return Err(if spawn_failed {
            CliChatError::SpawnFailed(provider, detail)
        } else {
            CliChatError::ProcessFailed(provider, detail)
        });
    }

    if let Some(resp) = acc.adopt_final_text(final_text) {
        on_event(ExternalDelta::Text(resp));
    }

    let (text, reasoning, timing) = acc.finish();
    Ok(CliTurnOutput {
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
    use std::process::Stdio;

    fn write_exec(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).expect("write exec");
        let mut perms = std::fs::metadata(&path).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).expect("chmod +x");
        path
    }

    #[derive(Clone)]
    struct Absent;

    impl DiscoveredCli for Absent {
        fn installed(&self) -> bool {
            false
        }

        fn binary_path(&self) -> Option<&str> {
            None
        }
    }

    #[tokio::test]
    async fn concurrent_status_callers_share_one_discovery() {
        let cache = CliDiscoveryCache::with_absent_ttl("stub", Duration::from_secs(60));
        let runs = std::sync::atomic::AtomicUsize::new(0);
        let discover = || async {
            runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(20)).await;
            Absent
        };
        tokio::join!(
            cache.status(discover),
            cache.status(discover),
            cache.status(discover),
            cache.status(discover),
        );
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn validates_efforts_and_model_ids() {
        for e in VALID_EFFORTS {
            assert!(is_valid_effort(e));
        }
        assert_eq!(valid_efforts_vec().len(), VALID_EFFORTS.len());
        assert!(!is_valid_effort("turbo"));
        assert!(is_valid_model_id("gemini-4-neon"));
        assert!(is_valid_model_id("claude/sonnet:4.6"));
        assert!(!is_valid_model_id("-leading-dash"));
        assert!(!is_valid_model_id("has space"));
    }

    #[test]
    fn probes_override_then_path_then_fallbacks() {
        let tmp = TempWorkDir::create("probe-test").expect("tmp");
        let path_dir = tmp.path().join("path-bin");
        let fb_dir = tmp.path().join("fallback-bin");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::create_dir_all(&fb_dir).unwrap();

        let path_bin = write_exec(&path_dir, "demo", "#!/bin/sh\nexit 0\n");
        let fb_bin = write_exec(&fb_dir, "demo", "#!/bin/sh\nexit 0\n");
        let override_bin = write_exec(tmp.path(), "override-demo", "#!/bin/sh\nexit 0\n");

        // Explicit override wins over PATH and fallbacks.
        assert_eq!(
            probe_binary_with(
                "demo",
                Some(override_bin.to_str().unwrap()),
                Some(path_dir.as_os_str()),
                std::slice::from_ref(&fb_bin),
            ),
            Some(override_bin)
        );
        // Non-existent explicit override returns None (strict).
        assert_eq!(
            probe_binary_with(
                "demo",
                Some(tmp.path().join("missing").to_str().unwrap()),
                Some(path_dir.as_os_str()),
                std::slice::from_ref(&fb_bin),
            ),
            None
        );
        // PATH wins over fallback.
        assert_eq!(
            probe_binary_with(
                "demo",
                None,
                Some(path_dir.as_os_str()),
                std::slice::from_ref(&fb_bin),
            ),
            Some(path_bin)
        );
        // Fallback used when not in PATH.
        assert_eq!(
            probe_binary_with(
                "demo",
                None,
                Some(&OsString::from("")),
                std::slice::from_ref(&fb_bin),
            ),
            Some(fb_bin)
        );
    }

    #[test]
    fn detects_dead_wrapper_target_in_is_cached_binary_alive() {
        let tmp = TempWorkDir::create("alive-test").expect("tmp");
        let real_bin = write_exec(tmp.path(), "real-bin", "\x7fELF-mock");
        let wrapper = write_exec(
            tmp.path(),
            "shim",
            &format!("#!/bin/sh\nexec '{}' \"$@\"\n", real_bin.display()),
        );

        assert!(is_cached_binary_alive(wrapper.to_str()));
        std::fs::remove_file(&real_bin).expect("delete target");
        assert!(
            !is_cached_binary_alive(wrapper.to_str()),
            "wrapper pointing to removed target must be reported dead"
        );
    }

    #[test]
    fn temp_work_dir_cleans_up_on_drop() {
        let path = {
            let dir = TempWorkDir::create("drop-test").expect("tmp");
            let p = dir.path().to_path_buf();
            assert!(p.exists());
            p
        };
        assert!(!path.exists(), "TempWorkDir must remove itself on drop");
    }

    #[tokio::test]
    async fn build_contained_command_clears_unallowlisted_parent_env() {
        let tmp = TempWorkDir::create("env-clear").expect("tmp");
        let script = write_exec(
            tmp.path(),
            "print-env",
            "#!/bin/sh\nprintf 'SECRET=%s|TMP=%s|EXTRA=%s\n' \"$DIDACTUM_TEST_SECRET_LEAK\" \"$TMPDIR\" \"$ALLOWLISTED_TEST_VAR\"\n",
        );
        std::env::set_var("DIDACTUM_TEST_SECRET_LEAK", "must-not-leak");
        std::env::set_var("ALLOWLISTED_TEST_VAR", "ok-value");
        std::env::set_var(ENV_TEST_SKIP_SEATBELT, "1");

        let resolved = resolve_exec_target(&script);
        let spec = SeatbeltSpec {
            profile_filename: ".test.sb",
            profile_body: String::new(),
            binary_param: "BIN",
            real_binary_param: "BIN_REAL",
            cellar_param: "BIN_PKG",
            legacy_no_seatbelt_env: "UNUSED_NO_SB",
            bin_override_env: "UNUSED_BIN",
            extra_params: Vec::new(),
        };
        let mut cmd = build_contained_command(
            &resolved,
            tmp.path(),
            &[],
            &spec,
            &["ALLOWLISTED_TEST_VAR"],
            &[],
        )
        .expect("build command");
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let out = cmd.output().await.expect("run print-env");
        std::env::remove_var("DIDACTUM_TEST_SECRET_LEAK");
        std::env::remove_var("ALLOWLISTED_TEST_VAR");

        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("SECRET=|"),
            "unallowlisted parent env must be stripped: {stdout}"
        );
        assert!(
            stdout.contains(&format!("TMP={}|", tmp.path().display())),
            "TMPDIR must point to isolated work_dir: {stdout}"
        );
        assert!(
            stdout.contains("EXTRA=ok-value"),
            "explicitly allowlisted env var should pass through: {stdout}"
        );
    }

    #[tokio::test]
    async fn kill_and_reap_terminates_sleeping_child_quickly() {
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().expect("spawn sleep");
        let started = std::time::Instant::now();
        kill_and_reap(&mut child).await;
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(child.try_wait().expect("try_wait").is_some());
    }

    /// Runs a fake CLI script through the real turn loop.
    struct ScriptEngine;

    const SCRIPT_SKIP_SEATBELT: &str = "DIDACTUM_TEST_SCRIPT_SKIP_SEATBELT";

    impl CliEngine for ScriptEngine {
        type Usage = ();
        const PROVIDER: CliProvider = CliProvider::Claude;

        fn probe_binary(&self) -> Option<PathBuf> {
            None
        }

        fn prepare(
            &mut self,
            _work: &Path,
            _resolved: &ResolvedExec,
            _model: &str,
            _effort: &str,
        ) -> Result<CliLaunch, String> {
            Ok(CliLaunch {
                args: Vec::new(),
                seatbelt: SeatbeltSpec {
                    profile_filename: "p.sb",
                    profile_body: String::new(),
                    binary_param: "BIN",
                    real_binary_param: "BIN_REAL",
                    cellar_param: "CELLAR",
                    legacy_no_seatbelt_env: SCRIPT_SKIP_SEATBELT,
                    bin_override_env: SCRIPT_SKIP_SEATBELT,
                    extra_params: Vec::new(),
                },
                env_allowlist: &[],
                override_env: Vec::new(),
                stdin_payload: None,
            })
        }

        fn parse_line(&mut self, line: &str) -> Option<CliEvent<()>> {
            Some(match line {
                "done" => CliEvent::Result(CliResult {
                    usage: (),
                    ok: true,
                    failed: None,
                    error: None,
                    final_text: None,
                }),
                text => CliEvent::Text(text.to_string()),
            })
        }

        fn limits(&self) -> StreamLimits {
            StreamLimits {
                idle: Duration::from_secs(2),
                exit: Duration::from_millis(500),
            }
        }
    }

    /// The script, which starts a helper and records its pid in `helper.pid`, and the turn's result.
    async fn run_script(
        dir: &Path,
        rest: &str,
    ) -> Result<CliTurnOutput<()>, CliChatError> {
        std::env::set_var(SCRIPT_SKIP_SEATBELT, "1");
        let body = format!(
            "#!/bin/sh\n/bin/sleep 30 &\necho $! > '{}'\n{rest}\n",
            dir.join("helper.pid").display()
        );
        // Not a shim: `resolve_exec_target` must run the script itself.
        let script = write_exec(dir, "fake-cli", &body);
        let input = CliTurnInput {
            offline_mode: false,
            model: "sonnet".into(),
            effort: "low".into(),
            binary_path: Some(script),
        };
        let started = Instant::now();
        let out = run_cli_turn(&mut ScriptEngine, input, &CancelToken::new(), |_| {}).await;
        assert!(started.elapsed() < Duration::from_secs(15), "turn must be bounded");
        out
    }

    async fn assert_helper_dies(dir: &Path) {
        let pid = std::fs::read_to_string(dir.join("helper.pid")).expect("helper started");
        for _ in 0..50 {
            let alive = std::process::Command::new("/bin/kill")
                .args(["-0", pid.trim()])
                .stderr(Stdio::null())
                .status()
                .expect("kill -0")
                .success();
            if !alive {
                return;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        panic!("the CLI's helper {pid} outlived the turn");
    }

    #[tokio::test]
    async fn silent_cli_is_stopped_with_its_helpers() {
        let dir = TempWorkDir::create("silent").unwrap();
        let out = run_script(dir.path(), "echo hello\nwait").await;
        assert!(matches!(out, Err(CliChatError::ProcessFailed(..))), "silence must fail the turn");
        assert_helper_dies(dir.path()).await;
    }

    #[tokio::test]
    async fn finished_cli_returns_its_reply_and_leaves_no_helper() {
        // The helper inherits stdout and stderr, so both stay open after the CLI exits.
        let dir = TempWorkDir::create("leftover").unwrap();
        let out = run_script(dir.path(), "echo hello").await.expect("reply");
        assert_eq!(out.text, "hello");
        assert_helper_dies(dir.path()).await;
    }

    #[tokio::test]
    async fn cli_that_will_not_exit_still_delivers_its_reply() {
        let dir = TempWorkDir::create("linger").unwrap();
        let out = run_script(dir.path(), "echo hello\necho done\neval 'exec >&- 2>&-'\nwait")
            .await
            .expect("reply");
        assert_eq!(out.text, "hello");
        assert_helper_dies(dir.path()).await;
    }

    #[tokio::test]
    async fn abandoned_turn_leaves_no_helper() {
        let dir = TempWorkDir::create("dropped").unwrap();
        let turn = run_script(dir.path(), "wait");
        assert!(tokio::time::timeout(Duration::from_millis(700), turn).await.is_err());
        assert_helper_dies(dir.path()).await;
    }

    #[tokio::test]
    async fn hung_system_tool_is_given_up_on() {
        let mut command = Command::new("/bin/sleep");
        command.arg("30");
        let started = Instant::now();
        let result = status_within(command, Duration::from_millis(100)).await;
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
