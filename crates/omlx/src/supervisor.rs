//! Runs `omlx serve` (or connects to one already running) and reports its state.

use std::cmp::Ordering;
use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::os::unix::process::ExitStatusExt;
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::time::timeout_at;

use ::http::Method;
use protocol::constants::omlx_defaults;
use protocol::{HardwareProfile, OmlxStatus};
use rand::RngCore;

use crate::catalog::{model_family, model_short_name, scan_models_dir, validate_model_dir, GEMMA4_FAMILY, INKLING_FAMILY, QWEN4_FAMILY, QWEN_FAMILY, is_omlx_only_entry};
use crate::discover::{
    self, discover_running_omlx, probe_candidates, DiscoveredServer, DiscoveryCandidate,
};
use crate::download::{self, download_in_progress, AdminOutcome};
use crate::engine::{
    engine_for_kind, parse_preference, EngineKind, HealthProbe, LaunchConfig, LocalEngine,
    ENGINE_ENV,
};
use crate::engine_routing::{check_dade_contract, Rejected, Routing};
use crate::error::{OmlxError, Result};
use crate::hardware::{free_disk_bytes, probe_hardware};
use crate::http::{self, Server};
pub use crate::http::RetryPolicy;
use crate::bundle::swap_bundle;
use crate::installer::{
    cleanup_temp_app, compare_versions, detect_omlx_binary, detect_omlx_version,
    detect_omlx_version_cached, emit, emit_error, DetectedBinary, OmlxInstaller,
    ProgressSink,
};
use crate::panel::{self, PANEL_MODEL};
use crate::process::ManagedProcess;

mod on_device;

use on_device::{engine_name, Detached};
pub use on_device::PickerModel;

/// A server fault, reported to the observer set with [`OmlxSupervisor::set_fault_observer`].
/// Numbers and kinds only: never log text, paths or prompts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OmlxFault {
    /// The managed server exited by itself.
    CrashExit {
        exit_code: Option<i32>,
        signal: Option<i32>,
        uptime_s: Option<u64>,
    },
    StartupTimeout,
    /// HTTP 507 loading a model: not enough memory.
    Oom507,
    /// The server refused the API key.
    Auth401,
    /// Any other error status from the server.
    Http(u16),
    /// The self-heal loop restarted a managed server that had crashed; `attempt` counts
    /// restarts within the current [`HealPolicy::window`].
    SelfHealed { attempt: u32 },
    /// The server crashed again after `restarts` automatic restarts within the window, so
    /// self-healing stopped until the window frees up or the user starts it.
    HealCircuitOpen { restarts: u32 },
}

pub type FaultObserver = Arc<dyn Fn(OmlxFault) + Send + Sync>;

/// When the self-heal loop may restart a crashed managed server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealPolicy {
    /// Automatic restarts allowed within `window`; one more crash opens the circuit.
    pub max_restarts: usize,
    pub window: Duration,
    /// Wait before restart 1, 2, 3, ...; the last entry repeats.
    pub backoff: Vec<Duration>,
}

impl Default for HealPolicy {
    /// 3 restarts per 10 minutes, waiting 2 s, 5 s, then 15 s.
    fn default() -> Self {
        Self {
            max_restarts: 3,
            window: Duration::from_secs(10 * 60),
            backoff: [2, 5, 15].map(Duration::from_secs).to_vec(),
        }
    }
}

/// What [`OmlxSupervisor::heal_if_crashed`] found and did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealOutcome {
    /// The server is running (or was started meanwhile by someone else).
    Healthy,
    /// Nothing to heal: no managed server was ever started here, or a discovered one is in use.
    NotManaged,
    /// The user stopped the server; it stays stopped.
    UserStopped,
    /// Strict Offline Mode keeps the loop off a non-loopback external server.
    Offline,
    /// The configured external server answered again and is attached.
    Reattached,
    /// The crashed managed server was restarted and answers.
    Healed { attempt: u32 },
    /// Too many restarts within the window: not restarting for now.
    CircuitOpen,
    Failed(String),
}

/// Cancel signal for an in-flight crash-backoff sleep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackoffCancel {
    /// External server attached, model switched, or explicit start/stop: abort pending sleep.
    Abort,
    /// Turn recovery (`recover()`) needs the server right now: wake pending sleep and launch.
    Expedite,
}

struct BackoffControl {
    cancel_tx: tokio::sync::watch::Sender<Option<BackoffCancel>>,
    done_tx: tokio::sync::watch::Sender<bool>,
}

impl std::fmt::Debug for BackoffControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackoffControl")
            .field("cancel", &*self.cancel_tx.borrow())
            .field("done", &*self.done_tx.borrow())
            .finish()
    }
}

impl BackoffControl {
    fn new() -> Self {
        let (cancel_tx, _) = tokio::sync::watch::channel(None);
        let (done_tx, _) = tokio::sync::watch::channel(false);
        Self { cancel_tx, done_tx }
    }

    fn signal(&self, kind: BackoffCancel) {
        self.cancel_tx.send_modify(|current| {
            // Abort takes precedence over Expedite if both race.
            if *current != Some(BackoffCancel::Abort) {
                *current = Some(kind);
            }
        });
    }

    fn cancel_reason(&self) -> Option<BackoffCancel> {
        *self.cancel_tx.borrow()
    }

    async fn wait_wake(&self) -> BackoffCancel {
        let mut rx = self.cancel_tx.subscribe();
        let reason = match rx.wait_for(|v| v.is_some()).await {
            Ok(v) => v.unwrap_or(BackoffCancel::Abort),
            Err(_) => BackoffCancel::Abort,
        };
        reason
    }

    fn mark_done(&self) {
        // `done_tx` drops its initial receiver in `new()`, so use `send_replace` so
        // callers invoking `wait_done()` after completion never wedge.
        self.done_tx.send_replace(true);
    }

    async fn wait_done(&self) {
        let mut rx = self.done_tx.subscribe();
        let _ = rx.wait_for(|&done| done).await;
    }
}

#[derive(Debug, Clone)]
struct PendingBackoff {
    id: u64,
    generation: u64,
    control: Arc<BackoffControl>,
}

struct BackoffGuard<'a> {
    heal: &'a Mutex<HealTracker>,
    id: u64,
    control: Arc<BackoffControl>,
}

impl Drop for BackoffGuard<'_> {
    fn drop(&mut self) {
        let mut tracker = self.heal.lock().unwrap_or_else(PoisonError::into_inner);
        if tracker.backoff.as_ref().is_some_and(|b| b.id == self.id) {
            tracker.backoff = None;
        }
        drop(tracker);
        self.control.mark_done();
    }
}

/// Recent automatic restarts, for the circuit breaker.
#[derive(Debug, Default)]
struct HealTracker {
    recent: VecDeque<Instant>,
    /// The open circuit was already reported, so it is reported once per opening.
    open_reported: bool,
    next_backoff_id: u64,
    backoff: Option<PendingBackoff>,
}

#[derive(Debug, PartialEq, Eq)]
enum Admission {
    Restart { attempt: u32, delay: Duration },
    Open { newly: bool, restarts: u32 },
}

impl HealTracker {
    /// Admit and record a restart at `now`, or refuse it while the window is full.
    fn admit(&mut self, now: Instant, policy: &HealPolicy) -> Admission {
        while self
            .recent
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= policy.window)
        {
            self.recent.pop_front();
        }
        let count = self.recent.len();
        let restarts = u32::try_from(count).unwrap_or(u32::MAX);
        if count >= policy.max_restarts {
            let newly = !self.open_reported;
            self.open_reported = true;
            return Admission::Open { newly, restarts };
        }
        self.open_reported = false;
        self.recent.push_back(now);
        let delay = policy
            .backoff
            .get(count)
            .or(policy.backoff.last())
            .copied()
            .unwrap_or_default();
        Admission::Restart {
            attempt: restarts.saturating_add(1),
            delay,
        }
    }
}

/// How long [`OmlxSupervisor::await_ready`] waits on a server it does not run that refuses
/// connections.
const EXTERNAL_GRACE: Duration = Duration::from_secs(5);
/// Lines kept in [`LogRing`].
pub const LOG_RING_LINES: usize = 30;
/// A raw line is cut here before it is kept; the diagnostics scrubber cuts further.
const LOG_LINE_MAX_CHARS: usize = 1000;
/// How much of the oMLX log tail is read when a fault is noticed.
const LOG_TAIL_BYTES: usize = 16 * 1024;

/// The newest [`LOG_RING_LINES`] lines of oMLX output and supervisor lifecycle notes, for a
/// crash report. Raw: the keys this supervisor minted are masked, but everything else must go
/// through the diagnostics scrubber before it leaves the process.
#[derive(Debug, Default)]
pub struct LogRing {
    lines: Mutex<VecDeque<String>>,
}

impl LogRing {
    pub fn new() -> Self {
        Self::default()
    }

    /// Keep each non-blank line of `text`, evicting the oldest beyond the cap.
    pub fn push(&self, text: &str) {
        let mut lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        for line in text.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()) {
            if lines.len() == LOG_RING_LINES {
                lines.pop_front();
            }
            lines.push_back(mask_minted_keys(&line.chars().take(LOG_LINE_MAX_CHARS).collect::<String>()));
        }
    }

    /// Oldest first.
    pub fn snapshot(&self) -> Vec<String> {
        self.lines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .cloned()
            .collect()
    }

    /// Like [`Self::snapshot`], but never blocks: for a panic hook, which may run on a thread
    /// that already holds the lock. Empty when the lock is taken.
    pub fn try_snapshot(&self) -> Vec<String> {
        match self.lines.try_lock() {
            Ok(lines) => lines.iter().cloned().collect(),
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner().iter().cloned().collect(),
            Err(std::sync::TryLockError::WouldBlock) => Vec::new(),
        }
    }
}

/// Replace every key this supervisor could have minted (`didactum-` + 32 hex) with a marker.
fn mask_minted_keys(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find(KEY_PREFIX) {
        let after = &rest[at + KEY_PREFIX.len()..];
        let hex = after.bytes().take_while(u8::is_ascii_hexdigit).count();
        out.push_str(&rest[..at]);
        if hex >= 16 {
            out.push_str("<api-key>");
            rest = &after[hex..];
        } else {
            out.push_str(KEY_PREFIX);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// The last `max_lines` lines of `path`, reading at most [`LOG_TAIL_BYTES`] from its end.
fn read_log_tail(path: &Path, max_lines: usize) -> Vec<String> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(LOG_TAIL_BYTES as u64);
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(start)).is_err() || file.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.lines().collect();
    // A tail that starts mid-line starts with a fragment.
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    let lines: Vec<String> = lines
        .into_iter()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect();
    lines[lines.len().saturating_sub(max_lines)..].to_vec()
}

/// Marks keys this supervisor minted, so only those are ever scrubbed from disk.
const KEY_PREFIX: &str = "didactum-";
const KEY_REJECTED: &str = "The on-device engine rejected the API key";
/// What to do about it when the server is someone else's oMLX.
pub const EXTERNAL_KEY_REJECTED: &str = "oMLX rejected the API key. Enter the key your oMLX expects in Settings \u{2192} On-Device AI \u{2192} oMLX API key; oMLX keeps it in ~/.omlx/settings.json (auth.api_key).";
/// The same, for a connected server that is not oMLX.
pub const SERVER_KEY_REJECTED: &str = "The connected server rejected the API key. Enter the key it expects in Settings \u{2192} On-Device AI \u{2192} oMLX API key.";
/// The longest one health refresh may take, every step included.
const PROBE_DEADLINE: Duration = Duration::from_secs(8);
/// Longest a startup probe stands in for new ones when no warm-up ends the window first.
const STARTUP_WINDOW: Duration = Duration::from_secs(15);
const SERVE_HELP_CACHE: &str = "serve-help.json";
const MODEL_LOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const QWEN4_MIN_OMLX_VERSION: &str = "0.8.0";
const QWEN4_MIN_VERSION_HINT: &str =
    "Qwen4 requires oMLX v0.8.0 or newer — click Update oMLX";

#[derive(Clone)]
pub struct OmlxConfig {
    /// oMLX `--base-path`; also where Didactum installs its own copy of oMLX.
    pub base_dir: PathBuf,
    pub models_dir: PathBuf,
    pub host: String,
    /// Preferred port. If it is taken (or 0) a free one is chosen.
    pub port: u16,
    pub offline_mode: bool,
    pub binary_override: Option<PathBuf>,
    /// Use this already-running oMLX instead of launching one.
    pub external_base_url: Option<String>,
    pub external_api_key: Option<String>,
    /// Human-readable description of where `external_base_url` came from
    /// (e.g. `"local oMLX router (127.0.0.1:8094)"`).
    pub external_source: Option<String>,
    /// Allow `refresh_health` to dynamically discover a running local oMLX server
    /// started after Didactum launched. Defaults to `false` so hermetic tests stay isolated.
    pub auto_discover: bool,
}

impl OmlxConfig {
    pub fn new(base_dir: impl Into<PathBuf>, models_dir: impl Into<PathBuf>) -> Self {
        Self {
            base_dir: base_dir.into(),
            models_dir: models_dir.into(),
            host: omlx_defaults::DEFAULT_HOST.to_string(),
            port: omlx_defaults::DEFAULT_PORT,
            offline_mode: true,
            binary_override: None,
            external_base_url: None,
            external_api_key: None,
            external_source: None,
            auto_discover: false,
        }
    }
}

impl std::fmt::Debug for OmlxConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OmlxConfig")
            .field("base_dir", &self.base_dir)
            .field("models_dir", &self.models_dir)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("offline_mode", &self.offline_mode)
            .field("binary_override", &self.binary_override)
            .field("external_base_url", &self.external_base_url)
            .field(
                "external_api_key",
                &self.external_api_key.as_ref().map(|_| "<redacted>"),
            )
            .field("auto_discover", &self.auto_discover)
            .finish()
    }
}

#[derive(Default)]
struct State {
    process: Option<ManagedProcess>,
    /// The engine of `process`.
    engine: Option<EngineKind>,
    /// `process` serves the panel, which answers for no single model.
    serves_panel: bool,
    /// A `dade-server` that would not serve, so routing passes it over.
    rejected: Option<Rejected>,
    port: u16,
    api_key: Option<String>,
    /// External endpoint found via `try_rediscover`.
    discovered: Option<DiscoveredServer>,
    external_version: Option<String>,
    /// Which engine an external server is, when its health answer tells.
    external_kind: Option<EngineKind>,
    /// A server set aside for the built-in engine.
    detached: Option<Detached>,
    /// An external server answered the last probe.
    connected: bool,
    ready: bool,
    loading: bool,
    offline_mode: bool,
    active_model: Option<String>,
    loaded_models: Vec<String>,
    /// All non-helper model IDs advertised by the running server (loaded + unloaded on disk).
    server_models: Vec<String>,
    last_error: Option<String>,
    /// Bumped by `stop`, so work started earlier knows to give up.
    generation: u64,
    /// A single model was picked, so later launches serve the models folder, not the panel.
    single_model: bool,
    /// Bumped when `set_active_model` explicitly switches models, so an in-flight
    /// `reload_model` does not clobber a newer user choice.
    model_epoch: u64,
    /// The managed server was launched with `OMLX_TRUST_REMOTE_CODE=1`.
    trusts_remote_code: bool,
    /// When the managed server was spawned, for the uptime of a crash.
    launched_at: Option<Instant>,
    /// `start` brought a managed server up at least once, so a crash may be healed.
    ever_started: bool,
    /// The user stopped the server: the self-heal loop leaves it alone until `start`.
    stopped_by_user: bool,
    /// Detached from an auto-discovered external oMLX in favor of Didactum's own managed engine
    /// (e.g. to load weights that live only in Didactum's models folder); skip rediscovery.
    prefer_managed: bool,
    /// A key the user entered for an external oMLX. Wins over every discovered key.
    user_api_key: Option<String>,
}

impl State {
    fn clear_server(&mut self) {
        self.connected = false;
        self.ready = false;
        self.loading = false;
        self.api_key = None;
        self.loaded_models.clear();
        self.server_models.clear();
    }
}

struct Inner {
    config: OmlxConfig,
    hardware: HardwareProfile,
    state: Mutex<State>,
    /// The configured external server is set aside.
    config_detached: AtomicBool,
    /// Set when startup has just looked for a running server; see [`STARTUP_WINDOW`].
    startup_probed: Mutex<Option<Instant>>,
    /// Serialises start and restart. `stop` never waits for it.
    lifecycle: tokio::sync::Mutex<()>,
    /// Held while [`OmlxSupervisor::refresh_health`] probes; the value is the last probe's result.
    health_flight: tokio::sync::Mutex<Option<HealthFlight>>,
    /// Probes finished so far.
    health_epoch: AtomicU64,
    downloads: Mutex<HashSet<String>>,
    fault_observer: Mutex<Option<FaultObserver>>,
    log_ring: Arc<LogRing>,
    heal: Mutex<HealTracker>,
    /// Held while a server is brought up and its model reloaded, so a turn can wait for both
    /// and one crash is restarted once. Taken before `lifecycle`, never after.
    recovery: tokio::sync::Mutex<()>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Dropping the process closes its stdin, which stops oMLX.
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        if state.process.take().is_some() {
            scrub_persisted_key(&self.config.base_dir);
        }
    }
}

/// Cheap to clone; all clones control the same server, which stops when the last
/// clone is dropped.
#[derive(Clone)]
pub struct OmlxSupervisor {
    inner: Arc<Inner>,
    startup_timeout: Duration,
    stop_grace: Duration,
    hf_endpoint: String,
    discovery_candidates: Option<Vec<DiscoveryCandidate>>,
    download_retry: RetryPolicy,
    metadata_retry: RetryPolicy,
    heal_policy: HealPolicy,
    probe_deadline: Duration,
    download_stall: Duration,
    pub(crate) routing: Routing,
}

/// What a health probe was asked about; callers asking the same thing share one probe.
#[derive(Clone, PartialEq, Eq)]
struct HealthKey {
    generation: u64,
    server: Option<(String, Option<String>)>,
}

struct HealthFlight {
    key: HealthKey,
    status: OmlxStatus,
}

impl OmlxSupervisor {
    pub fn new(config: OmlxConfig) -> Self {
        let hardware = probe_hardware(&config.models_dir);
        Self::with_hardware(config, hardware)
    }

    /// [`Self::new`] for a caller that has already probed this Mac, off the async runtime.
    pub fn with_hardware(config: OmlxConfig, hardware: HardwareProfile) -> Self {
        let state = State {
            offline_mode: config.offline_mode,
            ..State::default()
        };
        Self {
            inner: Arc::new(Inner {
                config,
                hardware,
                state: Mutex::new(state),
                config_detached: AtomicBool::new(false),
                startup_probed: Mutex::new(None),
                lifecycle: tokio::sync::Mutex::new(()),
                health_flight: tokio::sync::Mutex::new(None),
                health_epoch: AtomicU64::new(0),
                downloads: Mutex::new(HashSet::new()),
                fault_observer: Mutex::new(None),
                log_ring: Arc::new(LogRing::new()),
                heal: Mutex::new(HealTracker::default()),
                recovery: tokio::sync::Mutex::new(()),
            }),
            startup_timeout: Duration::from_secs(180),
            probe_deadline: PROBE_DEADLINE,
            download_stall: download::STALL_TIMEOUT,
            stop_grace: Duration::from_secs(3),
            hf_endpoint: download::HF_ENDPOINT.to_string(),
            discovery_candidates: None,
            download_retry: RetryPolicy::DOWNLOAD,
            metadata_retry: RetryPolicy::METADATA,
            heal_policy: HealPolicy::default(),
            routing: Routing {
                preference: parse_preference(std::env::var(ENGINE_ENV).ok().as_deref()),
                dade_override: None,
                panel: std::env::var_os("DIDACTUM_PANEL").is_some_and(|v| v == "1"),
            },
        }
    }

    /// How long to wait for the port to answer, and for a clean exit.
    pub fn with_timeouts(mut self, startup: Duration, stop_grace: Duration) -> Self {
        self.startup_timeout = startup;
        self.stop_grace = stop_grace;
        self
    }

    /// Use a Hugging Face mirror for direct downloads.
    /// The longest one health refresh may take, and how long oMLX's download may sit still.
    pub fn with_deadlines(mut self, probe: Duration, download_stall: Duration) -> Self {
        self.probe_deadline = probe;
        self.download_stall = download_stall;
        self
    }

    pub fn with_hf_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.hf_endpoint = endpoint.into();
        self
    }

    /// How direct downloads retry each file and each metadata request.
    pub fn with_retry_policies(mut self, files: RetryPolicy, metadata: RetryPolicy) -> Self {
        self.download_retry = files;
        self.metadata_retry = metadata;
        self
    }

    /// When [`Self::heal_if_crashed`] may restart a crashed server.
    pub fn with_heal_policy(mut self, policy: HealPolicy) -> Self {
        self.heal_policy = policy;
        self
    }

    /// Startup has just probed for a running server, so health checks neither repeat that
    /// probe nor wait on `omlx --version` until the launch warm-up ends.
    pub fn note_startup_probe(&self) {
        *self.startup_probed() = Some(Instant::now());
    }

    fn startup_probed(&self) -> std::sync::MutexGuard<'_, Option<Instant>> {
        self.inner
            .startup_probed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn starting_up(&self) -> bool {
        self.startup_probed()
            .is_some_and(|at| at.elapsed() < STARTUP_WINDOW)
    }

    /// Override the loopback candidate list probed by `try_rediscover` (for tests).
    #[doc(hidden)]
    pub fn with_discovery_candidates(mut self, candidates: Vec<DiscoveryCandidate>) -> Self {
        self.discovery_candidates = Some(candidates);
        self
    }

    /// Seed an auto-discovered local oMLX server found at startup.
    ///
    /// Unlike `OmlxConfig::external_base_url`, a discovered server can be detached
    /// automatically if it goes down, if the user switches to a model stored only
    /// in Didactum's own models folder, or if Didactum has a newer managed oMLX
    /// installed locally.
    pub fn with_discovered_server(self, server: DiscoveredServer) -> Self {
        // `dade` numbers its own releases.
        let comparable = server.engine != Some(EngineKind::Dade);
        if let Some(managed_ver) = self.managed_binary_version().filter(|_| comparable) {
            if is_stale_discovered_version(server.version.as_deref(), Some(&managed_ver)) {
                tracing::info!(
                    base_url = %server.base_url,
                    external_version = ?server.version,
                    managed_version = %managed_ver,
                    "ignoring stale auto-discovered external oMLX in favor of newer Didactum-managed engine"
                );
                self.state().prefer_managed = true;
                return self;
            }
        }
        {
            let mut state = self.state();
            if state.external_version.is_none() {
                state.external_version = server.version.clone();
            }
            state.external_kind = server.engine;
            state.discovered = Some(server);
        }
        self.signal_pending_heal_backoff(BackoffCancel::Abort);
        self
    }

    /// Called (off any lock) for each server fault; replaces a previous observer.
    pub fn set_fault_observer(&self, observer: FaultObserver) {
        *self
            .inner
            .fault_observer
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(observer);
    }

    /// The newest oMLX log lines and lifecycle notes (at most [`LOG_RING_LINES`]), oldest
    /// first. Raw text: scrub it before it leaves the process.
    pub fn recent_logs(&self) -> Vec<String> {
        self.inner.log_ring.snapshot()
    }

    /// The ring behind [`Self::recent_logs`], for readers that outlive a borrow (a panic hook).
    pub fn log_ring(&self) -> Arc<LogRing> {
        Arc::clone(&self.inner.log_ring)
    }

    /// Note a fault in the ring; for a crash, a timeout or an OOM, pull in the log tail first so
    /// the observer sees what oMLX said last.
    fn note_fault(&self, fault: OmlxFault) {
        let ring = &self.inner.log_ring;
        let name = self.fault_name();
        let note = match fault {
            OmlxFault::CrashExit { exit_code, signal, uptime_s } => {
                ring.push(&read_log_tail(&self.log_path(), LOG_RING_LINES).join("\n"));
                let fmt = |v: Option<String>| v.unwrap_or_else(|| "-".into());
                format!(
                    "[didactum] {name} exited: code={} signal={} uptime_s={}",
                    fmt(exit_code.map(|v| v.to_string())),
                    fmt(signal.map(|v| v.to_string())),
                    fmt(uptime_s.map(|v| v.to_string())),
                )
            }
            OmlxFault::StartupTimeout => {
                ring.push(&read_log_tail(&self.log_path(), LOG_RING_LINES).join("\n"));
                format!("[didactum] {name} did not answer within {} s", self.startup_timeout.as_secs())
            }
            OmlxFault::Oom507 => {
                ring.push(&read_log_tail(&self.log_path(), LOG_RING_LINES).join("\n"));
                format!("[didactum] {name}: HTTP 507, not enough memory to load the model")
            }
            OmlxFault::Auth401 => format!("[didactum] {name} rejected the API key (HTTP 401)"),
            OmlxFault::Http(status) => format!("[didactum] {name} answered HTTP {status}"),
            OmlxFault::SelfHealed { attempt } => {
                format!("[didactum] {name} restarted after a crash (automatic restart {attempt})")
            }
            OmlxFault::HealCircuitOpen { restarts } => format!(
                "[didactum] {name} crashed again after {restarts} automatic restarts; not restarting it for now"
            ),
        };
        ring.push(&note);
    }

    /// The engine a fault is about: the connected server, else the one last launched.
    fn fault_name(&self) -> &'static str {
        let external = self.is_external();
        let state = self.state();
        engine_name(match external {
            true => state.external_kind,
            false => Some(state.engine.unwrap_or(EngineKind::Omlx)),
        })
    }

    fn report(&self, fault: OmlxFault) {
        self.note_fault(fault);
        let observer = self
            .inner
            .fault_observer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(observer) = observer {
            observer(fault);
        }
    }

    fn crash(status: &ExitStatus, launched_at: Option<Instant>) -> OmlxFault {
        OmlxFault::CrashExit {
            exit_code: status.code(),
            signal: status.signal(),
            uptime_s: launched_at.map(|t| t.elapsed().as_secs()),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn configured_external_url(&self) -> Option<String> {
        if self.inner.config_detached.load(AtomicOrdering::SeqCst) {
            return None;
        }
        let url = self.inner.config.external_base_url.as_deref()?;
        let url = url.trim().trim_end_matches('/');
        let url = url.strip_suffix("/v1").unwrap_or(url);
        (!url.is_empty()).then(|| url.to_string())
    }

    fn external_url(&self) -> Option<String> {
        if let Some(url) = self.configured_external_url() {
            return Some(url);
        }
        self.state()
            .discovered
            .as_ref()
            .map(|d| d.base_url.clone())
    }

    /// Server root, without `/v1`. `None` while nothing is running, including a managed
    /// server that has just exited.
    pub fn base_url(&self) -> Option<String> {
        self.reap();
        self.current_url()
    }

    /// [`Self::base_url`] without noticing an exit, for callers that do that themselves.
    fn current_url(&self) -> Option<String> {
        if let Some(url) = self.external_url() {
            return Some(url);
        }
        let state = self.state();
        state.process.as_ref()?;
        let host = match self.inner.config.host.as_str() {
            "0.0.0.0" => "127.0.0.1".to_string(),
            "::" => "[::1]".to_string(),
            host if host.contains(':') => format!("[{host}]"),
            host => host.to_string(),
        };
        Some(format!("http://{host}:{}", state.port))
    }

    /// Bearer key for `base_url`. For a managed server it lives only in memory
    /// and changes at every launch.
    pub fn api_key(&self) -> Option<String> {
        let state = self.state();
        if self.configured_external_url().is_some() {
            return state
                .user_api_key
                .clone()
                .or_else(|| self.inner.config.external_api_key.clone());
        }
        if let Some(discovered) = &state.discovered {
            return state
                .user_api_key
                .clone()
                .or_else(|| discovered.api_key.clone());
        }
        state.api_key.clone()
    }

    /// Use `key` for an external oMLX (configured or discovered), in place of any key found
    /// on this Mac. `None` or blank goes back to discovery. A managed server keeps its own.
    /// Takes effect at the next `refresh_health`.
    pub fn set_external_api_key(&self, key: Option<String>) {
        let mut state = self.state();
        state.user_api_key = key
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty());
        if matches!(
            state.last_error.as_deref(),
            Some(KEY_REJECTED | EXTERNAL_KEY_REJECTED | SERVER_KEY_REJECTED)
        ) {
            state.last_error = None;
        }
    }

    /// Whether the user entered a key for an external oMLX.
    pub fn has_user_api_key(&self) -> bool {
        self.state().user_api_key.is_some()
    }

    fn server(&self) -> Option<Server> {
        Some(Server {
            base_url: self.current_url()?,
            api_key: self.api_key(),
        })
    }

    fn managed_binary_version(&self) -> Option<String> {
        let binary = self.binary()?;
        if !matches!(binary.source, "didactum-app" | "didactum-venv" | "override") {
            return None;
        }
        detect_omlx_version_cached(&binary.path).or_else(|| detect_omlx_version(&binary.path))
    }

    pub(crate) fn config(&self) -> &OmlxConfig {
        &self.inner.config
    }

    pub(crate) fn is_rejected(&self, binary: &Rejected) -> bool {
        self.state().rejected.as_ref() == Some(binary)
    }

    pub(crate) fn running_kind(&self) -> Option<EngineKind> {
        let state = self.state();
        state.process.as_ref().and(state.engine)
    }

    /// The parser for whatever is serving: an unidentified external server is read as oMLX.
    fn serving_engine(&self) -> &'static dyn LocalEngine {
        let kind = match self.external_url() {
            Some(_) => self.state().external_kind,
            None => self.running_kind(),
        };
        engine_for_kind(kind.unwrap_or(EngineKind::Omlx))
    }

    pub(crate) fn binary(&self) -> Option<DetectedBinary> {
        match &self.inner.config.binary_override {
            Some(path) => path.is_file().then(|| DetectedBinary {
                path: path.clone(),
                source: "override",
            }),
            None => detect_omlx_binary(&self.inner.config.base_dir),
        }
    }

    /// Current state without touching the network.
    pub fn status(&self) -> OmlxStatus {
        self.reap();
        let configured_external = self.configured_external_url().is_some();
        let external = self.external_url().is_some();
        let running_kind = self.running_kind();
        let model = self.state().active_model.clone();
        let (engine, binary) = match (external, running_kind) {
            (true, _) => (None, None),
            (false, Some(EngineKind::Omlx)) => (Some(EngineKind::Omlx), self.binary()),
            (false, Some(EngineKind::Dade)) => (Some(EngineKind::Dade), self.dade_binary()),
            _ => match self.select_engine(model.as_deref()) {
                Some((engine, binary)) => (Some(engine.kind()), Some(binary)),
                // `dade` is here even while the chosen model needs oMLX.
                None => match self.fallback_dade() {
                    Some(binary) => (Some(EngineKind::Dade), Some(binary)),
                    None => (None, None),
                },
            },
        };
        let base_url = self.current_url();
        let mut hardware = self.inner.hardware.clone();
        let free = free_disk_bytes(&self.inner.config.models_dir);
        hardware.free_disk_gb = (free as f64 / 1e8).round() / 10.0;

        let state = self.state();
        let running = state.process.is_some() || state.connected;
        let omlx_version = if external {
            state.external_version.clone()
        } else {
            binary.as_ref().and_then(|b| match engine? {
                EngineKind::Omlx => detect_omlx_version_cached(&b.path),
                // Shipped with the app; its version is the app's.
                EngineKind::Dade => None,
            })
        };
        let install_source = if configured_external {
            Some(
                self.inner
                    .config
                    .external_source
                    .clone()
                    .unwrap_or_else(|| "external".to_string()),
            )
        } else if let Some(discovered) = &state.discovered {
            Some(discovered.source.clone())
        } else {
            binary.as_ref().map(|b| b.source.to_string())
        };
        let last_error = state.last_error.clone().or_else(|| {
            qwen4_version_hint(
                external,
                // The minimum is oMLX's; `dade` numbers its own releases.
                omlx_version
                    .as_deref()
                    .filter(|_| engine != Some(EngineKind::Dade)),
                state.active_model.as_deref(),
                &state.loaded_models,
                &self.inner.config.models_dir,
            )
        });
        let served_model_name = state
            .active_model
            .as_ref()
            .filter(|m| !m.is_empty())
            .or_else(|| state.loaded_models.iter().find(|m| !m.is_empty()))
            .map(|m| model_short_name(m));
        OmlxStatus {
            served_model_name,
            installed: external || binary.is_some(),
            install_source,
            binary_path: binary.map(|b| b.path.display().to_string()),
            omlx_version,
            running,
            loading: running && state.loading,
            offline_mode: state.offline_mode,
            base_url: base_url.filter(|_| running),
            active_model: state.active_model.clone(),
            loaded_models: state.loaded_models.clone(),
            hardware,
            last_error,
        }
    }

    /// Notice a server that exited by itself.
    fn reap(&self) {
        let mut state = self.state();
        let Some(status) = state.process.as_mut().and_then(ManagedProcess::exited) else {
            return;
        };
        let key = state.api_key.clone();
        let fault = Self::crash(&status, state.launched_at.take());
        let engine = state.engine;
        state.process = None;
        state.clear_server();
        state.last_error = Some(self.exit_report(engine, &status.to_string(), key.as_deref()));
        drop(state);
        scrub_persisted_key(&self.inner.config.base_dir);
        self.report(fault);
    }

    fn log_path(&self) -> PathBuf {
        self.inner.config.base_dir.join("logs/didactum-omlx.log")
    }

    fn exit_report(&self, engine: Option<EngineKind>, status: &str, key: Option<&str>) -> String {
        let log = std::fs::read(self.log_path()).unwrap_or_default();
        let log = String::from_utf8_lossy(&log[log.len().saturating_sub(2000)..]).into_owned();
        let log = match key {
            Some(key) => log.replace(key, "<api-key>"),
            None => log,
        };
        let name = engine_name(Some(engine.unwrap_or(EngineKind::Omlx)));
        format!("{name} exited ({status}). {}", log.trim())
    }

    /// Start the server and return once its port answers. It may still be
    /// preloading (`loading: true`). Does nothing if already running.
    pub async fn start(&self) -> Result<OmlxStatus> {
        let generation = self.state().generation;
        self.signal_pending_heal_backoff(BackoffCancel::Abort);
        let _lifecycle = self.inner.lifecycle.lock().await;
        if self.external_url().is_some() {
            let status = self.refresh_health().await;
            return match status.running {
                true => {
                    let mut state = self.state();
                    if state.generation == generation {
                        state.stopped_by_user = false;
                    }
                    Ok(status)
                }
                false => {
                    Err(OmlxError::Unavailable(status.last_error.unwrap_or_else(
                        || "the connected server is not reachable".into(),
                    )))
                }
            };
        }
        self.reap();
        let launched = self.state().process.is_none();
        if launched {
            if let Err(error) = self.launch(generation).await {
                let mut state = self.state();
                // A start the user cancelled is not a fault to display.
                if state.generation == generation {
                    state.last_error = Some(error.to_string());
                }
                return Err(error);
            }
        }
        {
            let mut state = self.state();
            if state.generation == generation && state.process.is_some() {
                state.ever_started = true;
                state.stopped_by_user = false;
                drop(state);
                // A start the user asked for gets a fresh restart budget.
                if launched {
                    *self.inner.heal.lock().unwrap_or_else(PoisonError::into_inner) =
                        HealTracker::default();
                }
            }
        }
        Ok(self.status())
    }

    /// Spawn and wait for the port, falling back to oMLX when `dade` will not serve. The
    /// caller holds the lifecycle lock.
    async fn launch(&self, generation: u64) -> Result<()> {
        let mut dade_failure = None;
        loop {
            let model = self.state().active_model.clone();
            let Some((engine, binary)) = self.select_engine(model.as_deref()) else {
                return Err(dade_failure.unwrap_or_else(|| match self.fallback_dade() {
                    Some(_) => needs_omlx(model.as_deref().unwrap_or_default()),
                    None if self.routing.preference == Some(EngineKind::Omlx) => {
                        OmlxError::NotFound("oMLX is not installed".into())
                    }
                    None => OmlxError::NotFound("the on-device engine is not installed".into()),
                }));
            };
            let path = binary.path.clone();
            let error = match self.launch_engine(generation, engine, binary).await {
                Ok(()) => return Ok(()),
                Err(error) => error,
            };
            if engine.kind() != EngineKind::Dade || self.state().generation != generation {
                return Err(error);
            }
            let process = {
                let mut state = self.state();
                state.clear_server();
                state.process.take()
            };
            if let Some(process) = process {
                self.shut_down(process).await?;
            }
            // With nothing to fall back to, the next start tries `dade` again.
            if self.binary().is_none() {
                return Err(error);
            }
            tracing::warn!(%error, "the engine would not serve; falling back to oMLX");
            self.state().rejected = Some(Rejected::new(&path));
            dade_failure = Some(error);
        }
    }

    async fn launch_engine(
        &self,
        generation: u64,
        engine: &'static dyn LocalEngine,
        binary: DetectedBinary,
    ) -> Result<()> {
        let config = &self.inner.config;
        let name = engine_name(Some(engine.kind()));
        let cancelled = || OmlxError::Conflict(format!("{name} start was cancelled"));
        if self.state().generation != generation {
            return Err(cancelled());
        }
        for dir in [&config.base_dir, &config.models_dir] {
            std::fs::create_dir_all(dir).map_err(OmlxError::io("create oMLX folders"))?;
        }
        // A previous run that was killed may have left its key behind.
        scrub_persisted_key(&config.base_dir);

        let port = choose_port(&config.host, config.port)?;
        let key = new_api_key();
        let omlx = engine.kind() == EngineKind::Omlx;
        let trusts_remote_code = omlx && models_dir_has_qwen4(&config.models_dir);
        let serve_help = if omlx {
            // Up to 20 GB of dead shards: swept behind the launch, never in its way.
            let cache_dir = config.base_dir.join("cache");
            tokio::task::spawn_blocking(move || reclaim_legacy_safetensors_cache(&cache_dir));
            serve_help(&binary.path, &config.base_dir.join(SERVE_HELP_CACHE)).await
        } else {
            String::new()
        };
        // A learner who picked a single model gets it, not the panel.
        let picked = self.state().single_model;
        let panel_dir = if omlx || picked {
            None
        } else {
            self.ready_panel().await
        };
        let serves_panel = panel_dir.is_some();
        let command = engine
            .launch_spec(&LaunchConfig {
                binary: binary.path,
                host: config.host.clone(),
                port,
                base_dir: config.base_dir.clone(),
                models_dir: config.models_dir.clone(),
                api_key: Some(key.clone()),
                offline: self.state().offline_mode,
                trust_remote_code: trusts_remote_code,
                total_ram_gb: self.inner.hardware.total_ram_gb,
                serve_help,
                panel_dir,
            })
            .command();

        let process = ManagedProcess::spawn(&command, &self.log_path(), self.stop_grace)?;
        let unwanted = {
            let mut state = self.state();
            if state.generation != generation {
                Some(process)
            } else {
                state.clear_server();
                state.process = Some(process);
                state.engine = Some(engine.kind());
                state.serves_panel = serves_panel;
                state.launched_at = Some(Instant::now());
                state.port = port;
                state.api_key = Some(key.clone());
                state.loading = true;
                state.last_error = None;
                state.trusts_remote_code = trusts_remote_code;
                self.inner
                    .log_ring
                    .push(&format!("[didactum] {name} launched on port {port}"));
                None
            }
        };
        if let Some(process) = unwanted {
            self.shut_down(process).await?;
            return Err(cancelled());
        }

        let deadline = Instant::now() + self.startup_timeout;
        loop {
            let server = self.server();
            let exit = {
                let mut state = self.state();
                if state.generation != generation {
                    return Err(cancelled());
                }
                if state.process.is_none() {
                    let why = state.last_error.clone();
                    return Err(OmlxError::Unavailable(
                        why.unwrap_or_else(|| format!("{name} exited while starting")),
                    ));
                }
                let exit = state.process.as_mut().and_then(ManagedProcess::exited);
                if let Some(status) = &exit {
                    let launched_at = state.launched_at.take();
                    state.process = None;
                    state.clear_server();
                    drop(state);
                    self.report(Self::crash(status, launched_at));
                }
                exit
            };
            if let Some(status) = exit {
                scrub_persisted_key(&config.base_dir);
                return Err(OmlxError::Unavailable(
                    self.exit_report(Some(engine.kind()), &status.to_string(), Some(&key)),
                ));
            }
            if let Some(server) = server {
                let limit = tokio::time::Instant::now() + self.probe_deadline;
                let (health, _) = probe(&server, engine, limit).await;
                if !matches!(health, HealthProbe::Down(_)) {
                    if engine.kind() == EngineKind::Dade {
                        check_dade_contract(&server).await?;
                    }
                    self.apply(generation, &server, health, limit).await;
                    return Ok(());
                }
            }
            if Instant::now() >= deadline {
                self.report(OmlxFault::StartupTimeout);
                self.terminate().await?;
                return Err(OmlxError::Unavailable(format!(
                    "{name} did not answer within {} s",
                    self.startup_timeout.as_secs()
                )));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Record a health result, and the loaded models when it is up.
    async fn apply(
        &self,
        generation: u64,
        server: &Server,
        health: HealthProbe,
        deadline: tokio::time::Instant,
    ) {
        let listing = match health {
            HealthProbe::Down(_) => None,
            _ => Some(get_by(server, "/v1/models/status", deadline).await),
        };
        let status_models = listing.as_ref().and_then(|res| match res {
            Ok((200, value)) => Some(extract_status_models(value)),
            _ => None,
        });
        let all_status_models = listing.as_ref().and_then(|res| match res {
            Ok((200, value)) => Some(extract_all_status_models(value)),
            _ => None,
        });
        let need_v1_models = match (&health, &listing, &status_models) {
            (HealthProbe::Down(_), _, _) => false,
            (_, Some(Ok((401 | 403, _))), _) => false,
            (_, _, Some(models)) if !models.is_empty() => false,
            _ => true,
        };
        let fallback_models = if need_v1_models {
            Some(get_by(server, "/v1/models", deadline).await)
        } else {
            None
        };
        // The server may have saved its settings, key included, while starting.
        if self.external_url().is_none() {
            scrub_persisted_key(&self.inner.config.base_dir);
        }

        let configured_external = self.configured_external_url().is_some();
        let external = self.external_url().is_some();
        let local_version = if external || self.running_kind() == Some(EngineKind::Dade) {
            None
        } else {
            self.binary()
                .and_then(|b| detect_omlx_version_cached(&b.path))
        };
        let managed_version = if external && !configured_external {
            self.managed_binary_version()
        } else {
            None
        };
        let mut state = self.state();
        if state.generation != generation {
            return;
        }
        let mut health_default_model: Option<String> = None;
        // Health clears `last_error` below; a rejection already reported stays reported.
        let previous_error = state.last_error.clone();
        match health {
            HealthProbe::Ready {
                default_model,
                version,
            } => {
                if external
                    && !configured_external
                    && state.discovered.is_some()
                    && state.external_kind != Some(EngineKind::Dade)
                    && is_stale_discovered_version(version.as_deref(), managed_version.as_deref())
                {
                    tracing::info!(
                        external_version = ?version,
                        managed_version = ?managed_version,
                        "detaching stale auto-discovered external oMLX in favor of newer Didactum-managed engine"
                    );
                    state.discovered = None;
                    state.external_version = None;
                    state.prefer_managed = true;
                    state.clear_server();
                    state.last_error = None;
                    return;
                }
                health_default_model = default_model;
                if external && version.is_some() {
                    state.external_version = version;
                }
                state.ready = true;
                state.loading = false;
                state.connected = external;
                state.last_error = None;
            }
            HealthProbe::Loading => {
                state.loading = true;
                state.connected = external;
                state.last_error = None;
            }
            HealthProbe::Down(why) => {
                state.connected = false;
                // If a dynamically discovered server disappeared, clear it so a
                // future refresh can rediscover or fall back to local launch.
                if !configured_external && state.discovered.is_some() {
                    state.discovered = None;
                    state.external_version = None;
                }
                // A managed server that has never answered is still starting;
                // one that answered before and went quiet is in trouble.
                state.loading = !external && !state.ready;
                if external || state.ready {
                    state.last_error = Some(why);
                }
            }
        }
        let mut key_newly_rejected = false;
        if let Some(Ok((401 | 403, _))) = listing {
            let rejected = match (external, state.external_kind) {
                (false, _) => KEY_REJECTED,
                (true, Some(EngineKind::Omlx)) => EXTERNAL_KEY_REJECTED,
                (true, _) => SERVER_KEY_REJECTED,
            };
            key_newly_rejected = previous_error.as_deref() != Some(rejected);
            state.last_error = Some(rejected.into());
        } else if let Some(models) = status_models.filter(|m| !m.is_empty()) {
            state.loaded_models = models;
            if let Some(all) = all_status_models.filter(|m| !m.is_empty()) {
                state.server_models = all;
            }
        } else if let Some(Ok((200, value))) = fallback_models {
            let ids: Vec<String> = value["data"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m["id"].as_str().map(str::to_string))
                .collect();
            state.loaded_models = ids.clone();
            state.server_models = ids;
        }
        if state.server_models.is_empty() && !state.loaded_models.is_empty() {
            state.server_models = state.loaded_models.clone();
        }
        if state.loaded_models.is_empty() {
            if let Some(default_model) = health_default_model.clone() {
                state.loaded_models.push(default_model);
            }
        }
        if !state.loaded_models.is_empty() {
            let need_pick = match state.active_model.as_deref() {
                None => true,
                Some(cur) if cur.trim().is_empty() => true,
                Some(cur) if !state.loaded_models.iter().any(|m| m == cur) => true,
                _ => false,
            };
            if need_pick {
                let picked = health_default_model
                    .filter(|m| state.loaded_models.iter().any(|x| x == m))
                    .or_else(|| {
                        state
                            .loaded_models
                            .iter()
                            .find(|m| {
                                matches!(
                                    model_family(m),
                                    GEMMA4_FAMILY | QWEN4_FAMILY | QWEN_FAMILY | INKLING_FAMILY
                                )
                            })
                            .cloned()
                    })
                    .or_else(|| state.loaded_models.first().cloned());
                state.active_model = picked;
            }
        }
        if state.last_error.is_none() {
            state.last_error = qwen4_version_hint(
                external,
                local_version.as_deref(),
                state.active_model.as_deref(),
                &state.loaded_models,
                &self.inner.config.models_dir,
            );
        }
        drop(state);
        if key_newly_rejected {
            self.report(OmlxFault::Auth401);
        }
    }

    /// Dynamically probe for an already-running local oMLX server started after
    /// Didactum launched. Returns `true` if one was found and bound.
    pub async fn try_rediscover(&self) -> bool {
        if self.external_url().is_some()
            || self.state().process.is_some()
            || self.state().prefer_managed
            || self.inner.config.binary_override.is_some()
            || discover::autodiscover_disabled()
        {
            return false;
        }
        // A key the user entered wins in `api_key`, whatever discovery settles on.
        let found = match &self.discovery_candidates {
            Some(candidates) => probe_candidates(candidates).await,
            None => discover_running_omlx().await,
        };
        let Some(server) = found else {
            return false;
        };
        let comparable = server.engine != Some(EngineKind::Dade);
        let this = self.clone();
        let managed = tokio::task::spawn_blocking(move || this.managed_binary_version()).await;
        if let Some(managed_ver) = managed.ok().flatten().filter(|_| comparable) {
            if is_stale_discovered_version(server.version.as_deref(), Some(&managed_ver)) {
                tracing::info!(
                    base_url = %server.base_url,
                    external_version = ?server.version,
                    managed_version = %managed_ver,
                    "skipping stale auto-discovered external oMLX in favor of newer Didactum-managed engine"
                );
                self.state().prefer_managed = true;
                return false;
            }
        }
        let mut state = self.state();
        if self.configured_external_url().is_some()
            || state.discovered.is_some()
            || state.process.is_some()
            || state.prefer_managed
        {
            return false;
        }
        if state.external_version.is_none() {
            state.external_version = server.version.clone();
        }
        state.external_kind = server.engine;
        state.discovered = Some(server);
        state.last_error = None;
        drop(state);
        self.signal_pending_heal_backoff(BackoffCancel::Abort);
        if self.chose_on_device() {
            self.detach_server();
            return false;
        }
        true
    }

    /// Probe `/health` and update the state. Callers that overlap share one probe.
    pub async fn refresh_health(&self) -> OmlxStatus {
        // Read on its own line: the state lock must be free again for `server()`.
        let generation = self.state().generation;
        let key = HealthKey {
            generation,
            server: self.server().map(|s| (s.base_url, s.api_key)),
        };
        let seen = self.inner.health_epoch.load(AtomicOrdering::SeqCst);
        let mut flight = self.inner.health_flight.lock().await;
        if self.inner.health_epoch.load(AtomicOrdering::SeqCst) != seen {
            if let Some(last) = flight.as_ref().filter(|last| last.key == key) {
                return last.status.clone();
            }
        }
        let status = self.probe_health().await;
        *flight = Some(HealthFlight {
            key,
            status: status.clone(),
        });
        self.inner.health_epoch.fetch_add(1, AtomicOrdering::SeqCst);
        status
    }

    /// An unshared probe, for callers that just changed what the server holds.
    async fn probe_health(&self) -> OmlxStatus {
        // One budget for every step, so a wedged port never stalls a caller for their sum.
        let deadline = tokio::time::Instant::now() + self.probe_deadline;
        self.reap();
        let starting_up = self.starting_up();
        if self.inner.config.auto_discover
            && !starting_up
            && self.external_url().is_none()
            && self.state().process.is_none()
            && !self.state().prefer_managed
            && self.inner.config.binary_override.is_none()
        {
            let _ = timeout_at(deadline, self.try_rediscover()).await;
        }
        if self.external_url().is_none() {
            if let Some(binary) = self.binary() {
                if detect_omlx_version_cached(&binary.path).is_none() {
                    let path = binary.path;
                    let task = tokio::task::spawn_blocking(move || detect_omlx_version(&path));
                    // During launch the version fills in behind the caller.
                    if !starting_up {
                        let _ = timeout_at(deadline, task).await;
                    }
                }
            }
        }
        let generation = self.state().generation;
        if let Some(server) = self.server() {
            let (health, kind) = probe(&server, self.serving_engine(), deadline).await;
            if kind.is_some() && self.external_url().is_some() {
                let mut state = self.state();
                if state.generation == generation {
                    state.external_kind = kind;
                }
            }
            self.apply(generation, &server, health, deadline).await;
        }
        self.status()
    }

    /// Stop the managed server (or disconnect from an external one) and wait
    /// until none of its processes remain. Also cancels a start in progress.
    pub async fn stop(&self) -> Result<()> {
        {
            let mut state = self.state();
            state.generation += 1;
            state.last_error = None;
            state.stopped_by_user = true;
        }
        self.signal_pending_heal_backoff(BackoffCancel::Abort);
        let result = self.terminate().await;
        // A start in flight sees the new generation; wait until it has cleaned
        // up anything it spawned.
        drop(self.inner.lifecycle.lock().await);
        result
    }

    async fn terminate(&self) -> Result<()> {
        let process = {
            let mut state = self.state();
            state.clear_server();
            state.discovered = None;
            state.external_version = None;
            state.external_kind = None;
            state.process.take()
        };
        match process {
            Some(process) => self.shut_down(process).await,
            None => Ok(()),
        }
    }

    /// Safely self-update a Didactum-managed `oMLX.app` using atomic download-before-stop.
    ///
    /// Refuses to overwrite `/Applications/oMLX.app`, PATH installs, or external servers.
    /// Stages `<base_dir>/.oMLX.app.new` completely before stopping any running server,
    /// swaps atomically with rollback via `.oMLX.app.old`, and restarts + re-selects the
    /// previous active model if the server was running.
    pub async fn update_omlx(
        &self,
        installer: &OmlxInstaller,
        progress: ProgressSink,
    ) -> Result<OmlxStatus> {
        let result = self.perform_update_omlx(installer, &progress).await;
        match &result {
            Ok(_) => emit(&progress, "done", "oMLX is updated", None),
            Err(error) => emit_error(&progress, error),
        }
        result
    }

    async fn perform_update_omlx(
        &self,
        installer: &OmlxInstaller,
        progress: &ProgressSink,
    ) -> Result<OmlxStatus> {
        if self.external_url().is_some() {
            return Err(OmlxError::Conflict(
                "cannot update an external oMLX server; update it on its host".into(),
            ));
        }
        let managed_app = self.inner.config.base_dir.join("oMLX.app");
        let binary = self.binary().ok_or_else(|| {
            OmlxError::Conflict("oMLX is not installed inside Didactum's data directory".into())
        })?;
        if binary.source != "didactum-app"
            && !(binary.path.starts_with(&self.inner.config.base_dir) && managed_app.is_dir())
        {
            return Err(OmlxError::Conflict(format!(
                "refusing to overwrite non-managed oMLX ({}); update it from its own installer",
                binary.source
            )));
        }

        // 1. Stage .oMLX.app.new BEFORE stopping any running server.
        let staged = self.inner.config.base_dir.join(".oMLX.app.new");
        installer.stage_app_dmg(&staged, true, progress).await?;

        // 2. Record running state and active model.
        let before = self.status();
        let was_running = before.running;
        let prev_model = before.active_model.clone();

        // 3. Stop the running server so the old binary can be swapped cleanly.
        if let Err(err) = self.stop().await {
            cleanup_temp_app(&staged);
            return Err(err);
        }

        // 4. Atomic swap with rollback, keeping models_dir and base_dir data untouched.
        let backup = self.inner.config.base_dir.join(".oMLX.app.old");
        emit(progress, "swapping", "Activating the new oMLX", None);
        let swap = swap_bundle(&staged, &managed_app, &backup)
            .map_err(OmlxError::io("install oMLX.app"));
        cleanup_temp_app(&staged);
        cleanup_temp_app(&backup);
        swap?;

        // 5. Restart if it had been running and re-select the previous model if present.
        if was_running {
            self.resume(prev_model).await?;
        }

        Ok(self.probe_health().await)
    }

    /// Start the server again after an update and re-select `model` if it is still there.
    async fn resume(&self, model: Option<String>) -> Result<()> {
        self.start().await?;
        let Some(model) = model else {
            return Ok(());
        };
        let current = self.probe_health().await;
        let present = current.loaded_models.iter().any(|m| m == &model)
            || scan_models_dir(&self.inner.config.models_dir)
                .iter()
                .any(|m| m.id == model || m.relative == model);
        if present {
            if let Err(err) = self.set_active_model(&model).await {
                tracing::warn!(%err, %model, "could not re-select previous model after an engine update");
            }
        }
        Ok(())
    }

    /// Keeps `panel.json` in step with the installed models; its folder, when it is to be served.
    async fn ready_panel(&self) -> Option<PathBuf> {
        let hardware = self.inner.hardware.clone();
        let models_dir = self.inner.config.models_dir.clone();
        let dir = self.inner.config.base_dir.join(PANEL_MODEL);
        let opted_in = self.routing.panel;
        let ram_gb = hardware.total_ram_gb;
        let task = tokio::task::spawn_blocking(move || {
            match panel::sync_dual_panel(&hardware, &models_dir, &dir) {
                Ok(written) => written
                    .filter(|_| opted_in && panel::servable(&dir, ram_gb))
                    .map(|_| dir),
                Err(error) => {
                    tracing::warn!(%error, "could not prepare the model panel");
                    None
                }
            }
        });
        task.await.ok().flatten()
    }

    async fn shut_down(&self, process: ManagedProcess) -> Result<()> {
        let grace = self.stop_grace;
        let result = tokio::task::spawn_blocking(move || process.shutdown(grace))
            .await
            .map_err(|e| OmlxError::Internal(format!("stop task failed: {e}")))?;
        scrub_persisted_key(&self.inner.config.base_dir);
        result
    }

    /// The offline switch is read at launch, so a running server is restarted.
    pub async fn set_offline_mode(&self, offline: bool) -> Result<OmlxStatus> {
        let generation = self.state().generation;
        self.signal_pending_heal_backoff(BackoffCancel::Abort);
        let _lifecycle = self.inner.lifecycle.lock().await;
        let restart = {
            let mut state = self.state();
            let changed = state.offline_mode != offline;
            state.offline_mode = offline;
            changed && state.process.is_some()
        };
        if restart {
            self.terminate().await?;
            if let Err(error) = self.launch(generation).await {
                let mut state = self.state();
                if state.generation == generation {
                    state.last_error = Some(error.to_string());
                }
                return Err(error);
            }
        }
        Ok(self.status())
    }

    async fn best_effort_unload(server: &Server, model_id: &str) {
        let path = format!("/v1/models/{}/unload", encode_segment(model_id));
        match server
            .call_within(Method::POST, &path, None, Duration::from_secs(30))
            .await
        {
            Ok((200 | 404, _)) => {}
            Ok((status, body)) => {
                tracing::warn!(
                    model = model_id,
                    status,
                    body = %body,
                    "oMLX unload before model swap returned non-success status"
                );
            }
            Err(error) => {
                tracing::warn!(
                    model = model_id,
                    %error,
                    "oMLX unload before model swap failed"
                );
            }
        }
    }

    /// Unload every model but `keep`, so a reply refused with HTTP 507 has room to run.
    pub async fn reclaim_memory(&self, keep: &str) {
        self.refresh_health().await;
        let Some(server) = self.server() else {
            return;
        };
        let keep_id = Self::resolve_server_model_id(&server, keep)
            .await
            .unwrap_or_else(|| keep.to_string());
        let others: Vec<String> = self
            .state()
            .loaded_models
            .iter()
            .filter(|m| !m.is_empty() && **m != keep_id && m.as_str() != keep)
            .cloned()
            .collect();
        for other in &others {
            Self::best_effort_unload(&server, other).await;
        }
    }

    async fn best_effort_restore_previous(server: &Option<Server>, previously_loaded: &[String]) {
        let Some(server) = server else {
            return;
        };
        let Some(previous) = previously_loaded.first() else {
            return;
        };
        let path = format!("/v1/models/{}/load", encode_segment(previous));
        if let Err(error) = server
            .call_within(Method::POST, &path, None, MODEL_LOAD_TIMEOUT)
            .await
        {
            tracing::warn!(
                model = previous,
                %error,
                "could not restore previous model after failed swap"
            );
        }
    }

    /// Choose the model to serve. A model the connected server does not have moves to the
    /// built-in engine, and one only a set-aside server has moves back. A move that fails
    /// is undone, so the tutor that was answering still does.
    pub async fn set_active_model(&self, model_id: &str) -> Result<OmlxStatus> {
        if model_id.is_empty() || model_id.chars().any(char::is_control) {
            return Err(OmlxError::InvalidInput("invalid model id".into()));
        }
        let (previous, model_epoch) = {
            let mut state = self.state();
            state.model_epoch += 1;
            (state.active_model.clone(), state.model_epoch)
        };
        self.signal_pending_heal_backoff(BackoffCancel::Abort);
        let returned = self.only_set_aside_serves(model_id).await;
        if returned {
            self.reattach_server().await;
            self.probe_health().await;
        }
        let mut left = false;
        let result = self.switch_model(model_id, &mut left).await;
        match &result {
            Ok(_) => self.remember_choice(model_id),
            Err(_) if left => {
                self.reattach_server().await;
                self.state().active_model = previous;
                self.probe_health().await;
            }
            Err(_) if returned => {
                self.detach_server();
                let generation = {
                    let mut state = self.state();
                    // A discovered server that dropped during the move left nothing to detach.
                    state.prefer_managed = true;
                    state.active_model = previous.clone();
                    state.generation
                };
                match self.start().await {
                    Ok(_) => self.reload_model(generation, model_epoch, previous).await,
                    Err(error) => tracing::warn!(%error, "could not restart the built-in engine"),
                }
            }
            Err(_) => {}
        }
        result
    }

    /// Load `model_id`, auto-starting a stopped managed server when installed and unloading
    /// previously loaded models to avoid HTTP 507 OOM on constrained Macs. When no binary is
    /// installed, the choice is simply recorded. `left` is set on leaving a connected server.
    async fn switch_model(&self, model_id: &str, left: &mut bool) -> Result<OmlxStatus> {
        for attempt in 0..2 {
            // An external server is always asked: it may not have been probed yet.
            let external = self.external_url().is_some();
            let target = match external {
                true => None,
                false => self.select_engine(Some(model_id)).map(|(e, _)| e.kind()),
            };
            let on_omlx = !external && target != Some(EngineKind::Dade);
            if on_omlx && is_qwen4_model(model_id, &self.inner.config.models_dir) {
                if let Some(binary) = self.binary() {
                    let path = binary.path;
                    let ver = tokio::task::spawn_blocking(move || detect_omlx_version(&path))
                        .await
                        .ok()
                        .flatten();
                    if ver
                        .as_deref()
                        .is_some_and(|v| compare_versions(v, QWEN4_MIN_OMLX_VERSION) == Ordering::Less)
                    {
                        let hint = QWEN4_MIN_VERSION_HINT.to_string();
                        self.state().last_error = Some(hint.clone());
                        return Err(OmlxError::Unavailable(hint));
                    }
                }
            }
            // Refused before anything is unloaded from the server that is working.
            if !external
                && target.is_none()
                && self.routing.preference != Some(EngineKind::Omlx)
                && (self.dade_binary().is_some()
                    || (models_dir_has_model(&self.inner.config.models_dir, model_id)
                        && !self.builtin_can_run(model_id)))
            {
                return Err(needs_omlx(model_id));
            }
            // A panel serves only itself: relaunch on the models folder for a single model.
            if !external && model_id != PANEL_MODEL {
                let leave_panel = {
                    let mut state = self.state();
                    state.single_model = true;
                    state.process.is_some() && state.serves_panel
                };
                if leave_panel {
                    {
                        let mut state = self.state();
                        state.active_model = Some(model_id.to_string());
                        state.loaded_models.clear();
                    }
                    self.restart_managed().await?;
                }
            }
            // A model the running engine was not chosen for needs the other one.
            if let Some(target) = target {
                if self.running_kind().is_some_and(|running| running != target) {
                    self.state().active_model = Some(model_id.to_string());
                    self.restart_managed().await?;
                }
            }
            if on_omlx && is_qwen4_model(model_id, &self.inner.config.models_dir) {
                self.restart_to_trust_remote_code().await?;
            }
            if external && self.state().loaded_models.iter().any(|m| m == model_id) {
                let mut state = self.state();
                state.active_model = Some(model_id.to_string());
                state.last_error = None;
                drop(state);
                return Ok(self.status());
            }
            // Auto-start managed oMLX if installed and currently stopped.
            if !external && !self.status().running && target.is_some() {
                self.state().active_model = Some(model_id.to_string());
                self.start().await?;
            }
            let reachable = external || self.status().running;
            if let Some(server) = self.server().filter(|_| reachable) {
                let to_unload = {
                    let state = self.state();
                    let mut others: Vec<String> = state
                        .loaded_models
                        .iter()
                        .filter(|m| !m.is_empty() && m.as_str() != model_id)
                        .cloned()
                        .collect();
                    if let Some(active) = state
                        .active_model
                        .as_ref()
                        .filter(|m| !m.is_empty() && m.as_str() != model_id)
                    {
                        if !others.iter().any(|m| m == active) {
                            others.push(active.clone());
                        }
                    }
                    others
                };

                // Swap out previously loaded models on managed oMLX before loading the new one.
                if !external {
                    for other in &to_unload {
                        Self::best_effort_unload(&server, other).await;
                    }
                }

                let resolved = Self::resolve_server_model_id(&server, model_id).await;
                let mut listed = resolved.is_some();
                let mut target_id = resolved.unwrap_or_else(|| model_id.to_string());
                let first = {
                    let path = format!("/v1/models/{}/load", encode_segment(&target_id));
                    server
                        .call_within(Method::POST, &path, None, MODEL_LOAD_TIMEOUT)
                        .await
                };
                let mut answer = match first {
                    Ok(answer) => answer,
                    Err(_)
                        if external
                            && attempt == 0
                            && !listed
                            && self.can_leave_server_for(model_id) =>
                    {
                        self.detach_server();
                        *left = true;
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                if answer.0 == 404 {
                    // Added after the server started: ask oMLX to rescan, re-resolve the canonical
                    // server ID (which may include an owner prefix), and retry once.
                    let _ = server.call(Method::POST, "/admin/api/reload", None).await;
                    if let Some(resolved) = Self::resolve_server_model_id(&server, model_id).await {
                        listed = true;
                        target_id = resolved;
                    }
                    let path = format!("/v1/models/{}/load", encode_segment(&target_id));
                    answer = server
                        .call_within(Method::POST, &path, None, MODEL_LOAD_TIMEOUT)
                        .await?;
                }
                // If managed oMLX still returns 404 (e.g. /admin/api/reload required admin auth or was
                // unsupported) while valid weights exist in Didactum's models_dir, restart managed oMLX
                // so it rescans models_dir on startup, then retry loading.
                if answer.0 == 404
                    && !external
                    && models_dir_has_model(&self.inner.config.models_dir, model_id)
                    && self.restart_to_rescan_models().await?
                {
                    if let Some(restarted) = self.server() {
                        if let Some(resolved) =
                            Self::resolve_server_model_id(&restarted, model_id).await
                        {
                            target_id = resolved;
                        }
                        let path = format!("/v1/models/{}/load", encode_segment(&target_id));
                        answer = restarted
                            .call_within(Method::POST, &path, None, MODEL_LOAD_TIMEOUT)
                            .await?;
                    }
                }
                // HTTP 507 OOM auto-swap retry (even on external servers): unload all differing models.
                if answer.0 == 507 && !to_unload.is_empty() {
                    let active_server = self.server().unwrap_or(server);
                    for other in &to_unload {
                        Self::best_effort_unload(&active_server, other).await;
                    }
                    let path = format!("/v1/models/{}/load", encode_segment(&target_id));
                    answer = active_server
                        .call_within(Method::POST, &path, None, MODEL_LOAD_TIMEOUT)
                        .await?;
                }
                let (status, body) = answer;
                if external
                    && attempt == 0
                    && !listed
                    && !matches!(status, 200 | 507)
                    && self.can_leave_server_for(model_id)
                {
                    tracing::info!(
                        model_id,
                        "the connected server lacks this model; running it on the built-in engine"
                    );
                    self.detach_server();
                    *left = true;
                    continue;
                }
                let detail = body["detail"]
                    .as_str()
                    .or(body["error"]["message"].as_str())
                    .unwrap_or("no detail");
                match status {
                    200 => {}
                    // A `dade`, or a router in front of one, has no load route but serves what
                    // it lists.
                    404 if external
                        && listed
                        && self.state().external_kind != Some(EngineKind::Omlx) => {}
                    404 => {
                        if external {
                            return Err(self.missing_on_server(model_id));
                        }
                        Self::best_effort_restore_previous(&self.server(), &to_unload).await;
                        return Err(OmlxError::NotFound(format!(
                            "{} has no model named {model_id}",
                            self.serving_name()
                        )))
                    }
                    507 => {
                        tracing::warn!(
                            model_id,
                            detail,
                            "HTTP 507: the memory guard rejected the model load"
                        );
                        self.report(OmlxFault::Oom507);
                        if !external {
                            Self::best_effort_restore_previous(&self.server(), &to_unload).await;
                        }
                        return Err(OmlxError::Unavailable(friendly_oom_message(
                            model_id, detail,
                        )))
                    }
                    _ => {
                        self.report(OmlxFault::Http(status));
                        if !external {
                            Self::best_effort_restore_previous(&self.server(), &to_unload).await;
                        }
                        return Err(OmlxError::Unavailable(format!(
                            "could not load {model_id} (HTTP {status}): {detail}"
                        )))
                    }
                }
                self.state().active_model = Some(target_id);
            } else {
                self.state().active_model = Some(model_id.to_string());
            }
            return Ok(self.probe_health().await);
        }
        unreachable!("switch_model always returns within two attempts")
    }

    /// Download a repository into the models folder, reporting progress.
    ///
    /// A running online server (or an external one) does the download itself.
    /// Otherwise, including in offline mode, Didactum fetches it directly:
    /// offline mode keeps the inference server off the network, while a download
    /// the user asks for is their consent to this one transfer.
    pub async fn download_model(&self, repo_id: &str, progress: ProgressSink) -> Result<()> {
        let result = self.fetch_model(repo_id, &progress).await;
        match &result {
            Ok(()) => emit(&progress, "done", format!("{repo_id} is ready"), None),
            Err(error) => emit_error(&progress, error),
        }
        result
    }

    async fn fetch_model(&self, repo_id: &str, progress: &ProgressSink) -> Result<()> {
        let (owner, name) = download::split_repo_id(repo_id)?;
        let _claim = Claim::new(&self.inner.downloads, repo_id)?;
        let external = self.external_url().is_some();
        let local = self.inner.config.models_dir.join(owner).join(name);
        if !external && validate_model_dir(&local).is_ok() && !download_in_progress(&local) {
            return Ok(());
        }
        let status = self.status();
        // `dade` does not download; Didactum fetches for it.
        let dade = self.running_kind() == Some(EngineKind::Dade);
        if external || (status.running && !status.offline_mode && !dade) {
            let server = self
                .server()
                .ok_or_else(|| {
                    OmlxError::Unavailable(format!("{} is not running", self.serving_name()))
                })?;
            let poll = Duration::from_secs(1);
            let stall = self.download_stall;
            match download::through_server(&server, repo_id, progress, poll, stall).await? {
                AdminOutcome::Done => {
                    let _ = server.call(Method::POST, "/admin/api/reload", None).await;
                    return Ok(());
                }
                AdminOutcome::Unsupported(why) => {
                    tracing::warn!(%why, external, "the server cannot download; fetching directly");
                }
            }
        }

        // Another oMLX can be pointed at this folder and load it; `dade` or nothing cannot.
        let omlx_elsewhere = external && self.state().external_kind == Some(EngineKind::Omlx);
        if is_omlx_only_entry(repo_id) && self.is_dade_only() && !omlx_elsewhere {
            return Err(needs_omlx(name));
        }
        let models_dir = &self.inner.config.models_dir;
        download::direct(
            &self.hf_endpoint,
            repo_id,
            models_dir,
            progress,
            &self.download_retry,
            &self.metadata_retry,
        )
        .await?;
        if !external && models_dir_has_qwen4(models_dir) && self.restart_to_trust_remote_code().await? {
            return Ok(());
        }
        if let Some(server) = self.server().filter(|_| self.status().running) {
            if let Err(error) = server.call(Method::POST, "/admin/api/reload", None).await {
                tracing::warn!(%error, "oMLX did not rescan its models");
            }
        }
        Ok(())
    }

    /// All non-helper model IDs advertised by the running server (loaded and unloaded on disk).
    pub fn server_models(&self) -> Vec<String> {
        self.state().server_models.clone()
    }

    /// Whether a server was set aside for the built-in engine, so discovery stays off.
    #[doc(hidden)]
    pub fn prefers_managed(&self) -> bool {
        self.state().prefer_managed
    }

    /// True when bound to an externally managed oMLX server rather than Didactum's child process.
    pub fn is_external(&self) -> bool {
        self.external_url().is_some()
    }

    /// Query the running oMLX server for its model list and resolve `requested` against exact,
    /// case-insensitive, or leaf-segment (`owner/name` <-> `name`) matches.
    async fn resolve_server_model_id(server: &Server, requested: &str) -> Option<String> {
        let mut candidates: Vec<String> = Vec::new();
        if let Ok((200, val)) = server.call(Method::GET, "/v1/models/status", None).await {
            candidates.extend(extract_all_status_models(&val));
        }
        if let Ok((200, val)) = server.call(Method::GET, "/v1/models", None).await {
            for id in val["data"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m["id"].as_str())
            {
                if !candidates.iter().any(|c| c == id) {
                    candidates.push(id.to_string());
                }
            }
        }
        match_server_model_id(&candidates, requested)
    }

    /// Restart a running managed oMLX process so it rescans `models_dir` on boot.
    async fn restart_to_rescan_models(&self) -> Result<bool> {
        tracing::info!("restarting the managed server so it rescans newly downloaded models");
        self.restart_managed().await
    }

    /// Restart the managed server, if one is running.
    async fn restart_managed(&self) -> Result<bool> {
        let generation = self.state().generation;
        let _lifecycle = self.inner.lifecycle.lock().await;
        if self.state().process.is_none() {
            return Ok(false);
        }
        self.terminate().await?;
        if let Err(error) = self.launch(generation).await {
            let mut state = self.state();
            if state.generation == generation {
                state.last_error = Some(error.to_string());
            }
            return Err(error);
        }
        Ok(true)
    }

    /// A Qwen4 model that arrived after launch needs a server started with
    /// `OMLX_TRUST_REMOTE_CODE=1`. Restart a running managed server that lacks it, keeping
    /// the active model. Returns whether a restart happened.
    async fn restart_to_trust_remote_code(&self) -> Result<bool> {
        let generation = self.state().generation;
        let _lifecycle = self.inner.lifecycle.lock().await;
        let (needed, prev_active) = {
            let state = self.state();
            // Only oMLX runs model code; a `dade` server is left running.
            let needed = state.process.is_some()
                && state.engine == Some(EngineKind::Omlx)
                && !state.trusts_remote_code
                && models_dir_has_qwen4(&self.inner.config.models_dir);
            (needed, state.active_model.clone())
        };
        if !needed {
            return Ok(false);
        }
        tracing::info!("restarting oMLX so it may run the Qwen4 model code");
        self.terminate().await?;
        if let Err(error) = self.launch(generation).await {
            let mut state = self.state();
            if state.generation == generation {
                state.last_error = Some(error.to_string());
            }
            return Err(error);
        }
        if let Some(prev) = prev_active.filter(|m| !m.is_empty()) {
            let need_restore = {
                let state = self.state();
                state.generation == generation
                    && state.active_model.as_deref() != Some(prev.as_str())
            };
            if need_restore {
                if let Some(server) = self.server() {
                    let path = format!("/v1/models/{}/load", encode_segment(&prev));
                    match server
                        .call_within(Method::POST, &path, None, MODEL_LOAD_TIMEOUT)
                        .await
                    {
                        Ok((200, _)) => {
                            let mut state = self.state();
                            if state.generation == generation {
                                state.active_model = Some(prev.clone());
                                if !state.loaded_models.iter().any(|m| m == &prev) {
                                    state.loaded_models.push(prev);
                                }
                            }
                        }
                        Ok((status, body)) => {
                            tracing::warn!(
                                model = %prev,
                                status,
                                body = %body,
                                "could not reload previous active model after Qwen4 remote-code restart"
                            );
                        }
                        Err(error) => {
                            tracing::warn!(
                                model = %prev,
                                %error,
                                "could not reload previous active model after Qwen4 remote-code restart"
                            );
                        }
                    }
                }
            }
        }
        Ok(true)
    }

    /// (watchdog pid, omlx pid) of the managed server, for diagnostics.
    pub fn process_ids(&self) -> Option<(u32, u32)> {
        self.state().process.as_ref().map(ManagedProcess::pids)
    }

    /// Close the watchdog pipe without stopping, as the death of this app would.
    #[doc(hidden)]
    pub fn close_watchdog_stdin(&self) {
        if let Some(process) = self.state().process.as_mut() {
            process.close_stdin();
        }
    }

    fn signal_pending_heal_backoff(&self, kind: BackoffCancel) {
        let control = self
            .inner
            .heal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .backoff
            .as_ref()
            .map(|b| Arc::clone(&b.control));
        if let Some(control) = control {
            control.signal(kind);
        }
    }

    fn aborted_heal_outcome(&self, generation: u64) -> HealOutcome {
        let state = self.state();
        if state.discovered.is_some() {
            HealOutcome::NotManaged
        } else if state.stopped_by_user || state.generation != generation {
            HealOutcome::UserStopped
        } else {
            HealOutcome::Healthy
        }
    }

    async fn wait_for_pending_backoff(&self, pending: PendingBackoff, expedite: bool) -> HealOutcome {
        if expedite {
            pending.control.signal(BackoffCancel::Expedite);
        }
        pending.control.wait_done().await;
        self.reap();
        if let Some(url) = self.configured_external_url() {
            return self.reattach_external(&url).await;
        }
        let state = self.state();
        if state.discovered.is_some() {
            HealOutcome::NotManaged
        } else if state.stopped_by_user || state.generation != pending.generation {
            HealOutcome::UserStopped
        } else if state.process.is_some() || self.inner.lifecycle.try_lock().is_err() {
            HealOutcome::Healthy
        } else {
            HealOutcome::Failed(
                state
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "oMLX did not come back after an automatic restart".into()),
            )
        }
    }

    /// Restart a managed server that crashed, or re-attach a configured external one that
    /// came back. Never touches a server the user stopped, never downloads, and in Strict
    /// Offline Mode contacts nothing but loopback. Restarts go through the circuit breaker
    /// of [`HealPolicy`]; each one, and each opening of the circuit, is reported as a fault.
    pub async fn heal_if_crashed(&self) -> HealOutcome {
        self.heal_if_crashed_inner(false).await
    }

    async fn heal_if_crashed_inner(&self, expedite: bool) -> HealOutcome {
        self.reap();
        if let Some(url) = self.configured_external_url() {
            return self.reattach_external(&url).await;
        }
        // A start, stop or restart is under way; it owns the server right now.
        if self.inner.lifecycle.try_lock().is_err() {
            return HealOutcome::Healthy;
        }
        let generation = {
            let state = self.state();
            if state.discovered.is_some() || !state.ever_started {
                return HealOutcome::NotManaged;
            }
            if state.stopped_by_user {
                return HealOutcome::UserStopped;
            }
            if state.process.is_some() {
                return HealOutcome::Healthy;
            }
            state.generation
        };
        let existing = {
            self.inner
                .heal
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .backoff
                .as_ref()
                .filter(|b| b.generation == generation)
                .cloned()
        };
        if let Some(pending) = existing {
            return self.wait_for_pending_backoff(pending, expedite).await;
        }

        enum NextStep<'a> {
            Done(HealOutcome),
            LaunchNow {
                _recovery: tokio::sync::MutexGuard<'a, ()>,
                attempt: u32,
                model_epoch: u64,
                prev_active: Option<String>,
            },
            SleepThenLaunch {
                attempt: u32,
                delay: Duration,
                model_epoch: u64,
                prev_active: Option<String>,
                control: Arc<BackoffControl>,
                guard: BackoffGuard<'a>,
            },
        }

        let step = {
            let _recovery = self.inner.recovery.lock().await;
            let pending = self
                .inner
                .heal
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .backoff
                .as_ref()
                .filter(|b| b.generation == generation)
                .cloned();
            if let Some(pending) = pending {
                drop(_recovery);
                return self.wait_for_pending_backoff(pending, expedite).await;
            }
            let pre = {
                let state = self.state();
                if state.discovered.is_some() {
                    Some(HealOutcome::NotManaged)
                } else if state.stopped_by_user || state.generation != generation {
                    Some(HealOutcome::UserStopped)
                } else if state.process.is_some() {
                    Some(HealOutcome::Healthy)
                } else {
                    None
                }
            };
            if let Some(outcome) = pre {
                NextStep::Done(outcome)
            } else {
                // The crash leaves `active_model` intact; the relaunch may re-pick a default over it.
                let (model_epoch, prev_active) = {
                    let state = self.state();
                    (state.model_epoch, state.active_model.clone())
                };
                let mut tracker = self
                    .inner
                    .heal
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                match tracker.admit(Instant::now(), &self.heal_policy) {
                    Admission::Open { newly, restarts } => {
                        drop(tracker);
                        drop(_recovery);
                        if newly {
                            tracing::warn!(
                                restarts,
                                "oMLX keeps crashing; automatic restarts paused"
                            );
                            self.report(OmlxFault::HealCircuitOpen { restarts });
                        }
                        NextStep::Done(HealOutcome::CircuitOpen)
                    }
                    Admission::Restart { attempt, delay } if delay.is_zero() => {
                        drop(tracker);
                        NextStep::LaunchNow {
                            _recovery,
                            attempt,
                            model_epoch,
                            prev_active,
                        }
                    }
                    Admission::Restart { attempt, delay } => {
                        tracker.next_backoff_id = tracker.next_backoff_id.wrapping_add(1);
                        let id = tracker.next_backoff_id;
                        let control = Arc::new(BackoffControl::new());
                        tracker.backoff = Some(PendingBackoff {
                            id,
                            generation,
                            control: Arc::clone(&control),
                        });
                        let guard = BackoffGuard {
                            heal: &self.inner.heal,
                            id,
                            control: Arc::clone(&control),
                        };
                        drop(tracker);
                        drop(_recovery);
                        NextStep::SleepThenLaunch {
                            attempt,
                            delay,
                            model_epoch,
                            prev_active,
                            control,
                            guard,
                        }
                    }
                }
            }
        };

        let (attempt, model_epoch, prev_active, launch_result) = match step {
            NextStep::Done(outcome) => return outcome,
            NextStep::LaunchNow {
                _recovery,
                attempt,
                model_epoch,
                prev_active,
            } => {
                let _lifecycle = self.inner.lifecycle.lock().await;
                self.reap();
                {
                    let state = self.state();
                    if state.discovered.is_some() {
                        return HealOutcome::NotManaged;
                    }
                    if state.stopped_by_user || state.generation != generation {
                        return HealOutcome::UserStopped;
                    }
                    if state.process.is_some() {
                        return HealOutcome::Healthy;
                    }
                }
                let res = self.launch(generation).await;
                drop(_lifecycle);
                drop(_recovery);
                (attempt, model_epoch, prev_active, res)
            }
            NextStep::SleepThenLaunch {
                attempt,
                delay,
                model_epoch,
                prev_active,
                control,
                guard,
            } => {
                tracing::warn!(
                    attempt,
                    delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                    "oMLX crashed; restarting it"
                );
                let wake_reason = tokio::select! {
                    biased;
                    reason = control.wait_wake() => Some(reason),
                    () = tokio::time::sleep(delay) => None,
                };
                if wake_reason == Some(BackoffCancel::Abort) {
                    drop(guard);
                    return self.aborted_heal_outcome(generation);
                }
                let _recovery = self.inner.recovery.lock().await;
                if control.cancel_reason() == Some(BackoffCancel::Abort) {
                    drop(_recovery);
                    drop(guard);
                    return self.aborted_heal_outcome(generation);
                }
                let _lifecycle = self.inner.lifecycle.lock().await;
                self.reap();
                {
                    let state = self.state();
                    if state.discovered.is_some() {
                        drop(state);
                        drop(_lifecycle);
                        drop(_recovery);
                        drop(guard);
                        return HealOutcome::NotManaged;
                    }
                    if state.stopped_by_user || state.generation != generation {
                        drop(state);
                        drop(_lifecycle);
                        drop(_recovery);
                        drop(guard);
                        return HealOutcome::UserStopped;
                    }
                    if state.process.is_some() {
                        drop(state);
                        drop(_lifecycle);
                        drop(_recovery);
                        drop(guard);
                        return HealOutcome::Healthy;
                    }
                }
                let res = self.launch(generation).await;
                drop(_lifecycle);
                drop(_recovery);
                drop(guard);
                (attempt, model_epoch, prev_active, res)
            }
        };

        match launch_result {
            Ok(()) => {
                self.report(OmlxFault::SelfHealed { attempt });
                self.reload_model(generation, model_epoch, prev_active).await;
                HealOutcome::Healed { attempt }
            }
            Err(error) => {
                let why = error.to_string();
                let mut state = self.state();
                if state.generation == generation {
                    state.last_error = Some(why.clone());
                }
                drop(state);
                tracing::warn!(attempt, "oMLX did not come back after an automatic restart");
                HealOutcome::Failed(why)
            }
        }
    }

    /// Load `model` into the running server and make it active again, so a restart does not
    /// leave the learner's weights cold. Best effort: a failure is logged, not raised.
    async fn reload_model(&self, generation: u64, model_epoch: u64, model: Option<String>) {
        let Some(model) = model.filter(|m| !m.trim().is_empty()) else {
            return;
        };
        {
            let state = self.state();
            if state.generation != generation || state.model_epoch != model_epoch {
                return;
            }
        }
        let Some(server) = self.server() else {
            return;
        };
        let path = format!("/v1/models/{}/load", encode_segment(&model));
        match server
            .call_within(Method::POST, &path, None, MODEL_LOAD_TIMEOUT)
            .await
        {
            Ok((200, _)) => {
                let mut state = self.state();
                if state.generation == generation && state.model_epoch == model_epoch {
                    state.active_model = Some(model.clone());
                    if !state.loaded_models.iter().any(|m| m == &model) {
                        state.loaded_models.push(model);
                    }
                }
            }
            Ok((status, _)) => {
                tracing::warn!(model = %model, status, "could not reload the active model");
            }
            Err(error) => {
                tracing::warn!(model = %model, %error, "could not reload the active model");
            }
        }
    }

    /// Remember the learner's stored model before the server is up, so a first start loads it.
    pub fn restore_active_model(&self, model: Option<String>) {
        let mut state = self.state();
        if state.active_model.as_deref().is_none_or(|m| m.trim().is_empty()) {
            state.active_model = model.filter(|m| !m.trim().is_empty());
        }
        drop(state);
        if self.chose_on_device() {
            self.detach_server();
        }
    }

    /// Start an installed managed server that is not running and was not stopped by the
    /// user, then load the remembered model. Returns whether a start happened.
    pub async fn ensure_started(&self) -> Result<bool> {
        let started = self.warm().await;
        *self.startup_probed() = None;
        started
    }

    async fn warm(&self) -> Result<bool> {
        let model = self.state().active_model.clone();
        if self.external_url().is_some() || self.select_engine(model.as_deref()).is_none() {
            return Ok(false);
        }
        {
            let state = self.state();
            if state.stopped_by_user || state.discovered.is_some() {
                return Ok(false);
            }
        }
        let (generation, model_epoch, prev) = {
            let _recovery = self.inner.recovery.lock().await;
            if self.status().running {
                return Ok(false);
            }
            let (generation, model_epoch, prev) = {
                let state = self.state();
                (state.generation, state.model_epoch, state.active_model.clone())
            };
            self.start().await?;
            (generation, model_epoch, prev)
        };
        self.reload_model(generation, model_epoch, prev).await;
        Ok(true)
    }

    /// Whether a turn can go straight out: a server is up and nothing is starting or loading.
    pub fn is_serving(&self) -> bool {
        let up = self.base_url().is_some();
        up && !self.state().loading && self.inner.recovery.try_lock().is_ok()
    }

    /// Wait up to `limit` for a server that can take a turn: restart one that crashed or was
    /// never warmed, let a start and its model reload finish, and sit out `loading`.
    /// `false` when there is nothing to wait for or `limit` passed.
    pub async fn await_ready(&self, limit: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + limit;
        tokio::time::timeout_at(deadline, self.ready_or_hopeless())
            .await
            .unwrap_or(false)
    }

    async fn ready_or_hopeless(&self) -> bool {
        let mut unreachable_since = None;
        loop {
            // Detached, so a caller that gives up never cancels a launch halfway.
            let this = self.clone();
            let _ = tokio::spawn(async move { this.recover().await }).await;
            let generation = self.state().generation;
            let Some(server) = self.server() else {
                return false;
            };
            let limit = tokio::time::Instant::now() + self.probe_deadline;
            match probe(&server, self.serving_engine(), limit).await.0 {
                HealthProbe::Ready {
                    default_model,
                    version,
                } => {
                    // Records that loading is over, and the models a turn chooses from.
                    let stale = {
                        let state = self.state();
                        state.loading || state.loaded_models.is_empty()
                    };
                    if stale {
                        let health = HealthProbe::Ready {
                            default_model,
                            version,
                        };
                        self.apply(generation, &server, health, limit).await;
                    }
                    return true;
                }
                HealthProbe::Loading => unreachable_since = None,
                // It answers, just not on `/health`.
                HealthProbe::Down(_) if server.call(Method::GET, "/health", None).await.is_ok() => {
                    return true;
                }
                // A server of ours that is alive will listen. Anyone else's gets a short grace.
                HealthProbe::Down(_) => {
                    let since = *unreachable_since.get_or_insert_with(Instant::now);
                    if self.state().process.is_none() && since.elapsed() >= EXTERNAL_GRACE {
                        return false;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Bring a server up if none is, after any start or reload already under way.
    async fn recover(&self) {
        self.signal_pending_heal_backoff(BackoffCancel::Expedite);
        drop(self.inner.recovery.lock().await);
        drop(self.inner.lifecycle.lock().await);
        // A crash goes through the circuit breaker; only a never-started server starts afresh.
        if self.heal_if_crashed_inner(true).await == HealOutcome::NotManaged {
            if let Err(error) = self.ensure_started().await {
                tracing::warn!(%error, "could not start oMLX for a turn");
            }
        }
    }

    async fn reattach_external(&self, url: &str) -> HealOutcome {
        let (stopped, connected, offline) = {
            let state = self.state();
            (state.stopped_by_user, state.connected, state.offline_mode)
        };
        if stopped {
            return HealOutcome::UserStopped;
        }
        if connected {
            return HealOutcome::Healthy;
        }
        if offline && !http::is_loopback_url(url) {
            return HealOutcome::Offline;
        }
        let status = self.refresh_health().await;
        if status.running {
            HealOutcome::Reattached
        } else {
            HealOutcome::Failed(
                status
                    .last_error
                    .unwrap_or_else(|| "the connected server is not reachable".into()),
            )
        }
    }

    /// Every `interval`, notice a managed server that died and heal it (see
    /// [`Self::heal_if_crashed`]), until `cancel` completes. The loop borrows this
    /// supervisor, so a spawned loop keeps the server's owner alive until cancelled.
    pub async fn run_self_heal_loop(&self, interval: Duration, cancel: impl Future<Output = ()>) {
        tokio::pin!(cancel);
        loop {
            tokio::select! {
                biased;
                () = &mut cancel => return,
                () = tokio::time::sleep(interval) => {}
            }
            let outcome = tokio::select! {
                biased;
                () = &mut cancel => return,
                outcome = self.heal_if_crashed() => outcome,
            };
            match outcome {
                HealOutcome::Healed { attempt } => {
                    tracing::info!(attempt, "oMLX is back after a crash");
                }
                HealOutcome::Reattached => tracing::info!("the external oMLX is back"),
                HealOutcome::Failed(_) => tracing::debug!("oMLX self-heal did not succeed"),
                _ => {}
            }
        }
    }
}

/// Server-side downloads write into the final folder and keep `.incomplete`
/// files beside it until each one finishes.
/// One download per repository at a time.
struct Claim<'a> {
    set: &'a Mutex<HashSet<String>>,
    repo_id: String,
}

impl<'a> Claim<'a> {
    fn new(set: &'a Mutex<HashSet<String>>, repo_id: &str) -> Result<Self> {
        let repo_id = repo_id.to_ascii_lowercase();
        let mut held = set.lock().unwrap_or_else(PoisonError::into_inner);
        if !held.insert(repo_id.clone()) {
            return Err(OmlxError::Conflict(format!(
                "{repo_id} is already downloading"
            )));
        }
        Ok(Self { set, repo_id })
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.set
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.repo_id);
    }
}

/// A GET bounded by what is left of a probe's budget.
async fn get_by(
    server: &Server,
    path: &str,
    deadline: tokio::time::Instant,
) -> Result<(u16, serde_json::Value)> {
    let left = deadline.saturating_duration_since(tokio::time::Instant::now());
    let limit = left.min(Duration::from_secs(10));
    server.call_within(Method::GET, path, None, limit).await
}

async fn probe(
    server: &Server,
    engine: &dyn LocalEngine,
    deadline: tokio::time::Instant,
) -> (HealthProbe, Option<EngineKind>) {
    let left = deadline.saturating_duration_since(tokio::time::Instant::now());
    match server
        .call_within(Method::GET, "/health", None, left.min(Duration::from_secs(5)))
        .await
    {
        Ok((status, body)) => (
            engine.parse_health(status, body.to_string().as_bytes()),
            discover::server_engine(&body),
        ),
        Err(error) => (HealthProbe::Down(error.to_string()), None),
    }
}

/// Collect all non-helper models from `/v1/models/status` (both loaded and unloaded on disk).
fn extract_all_status_models(value: &serde_json::Value) -> Vec<String> {
    value["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["is_helper"] != true)
        .filter_map(|m| m["id"].as_str().map(str::to_string))
        .collect()
}

fn match_server_model_id(candidates: &[String], requested: &str) -> Option<String> {
    if let Some(exact) = candidates.iter().find(|c| c.as_str() == requested) {
        return Some(exact.clone());
    }
    if let Some(ci) = candidates.iter().find(|c| c.eq_ignore_ascii_case(requested)) {
        return Some(ci.clone());
    }
    let req_leaf = requested.rsplit('/').next().unwrap_or(requested);
    candidates
        .iter()
        .find(|c| c.rsplit('/').next().unwrap_or(c).eq_ignore_ascii_case(req_leaf))
        .cloned()
}

fn models_dir_has_model(models_dir: &Path, model_id: &str) -> bool {
    let req_leaf = model_id.rsplit('/').next().unwrap_or(model_id);
    scan_models_dir(models_dir).into_iter().any(|m| {
        m.id.eq_ignore_ascii_case(model_id)
            || m.relative.eq_ignore_ascii_case(model_id)
            || m.id.eq_ignore_ascii_case(req_leaf)
    })
}

/// Collect loaded models from `/v1/models/status`. If no model is currently
/// loaded (lazy-load oMLX servers), include non-helper available models.
fn extract_status_models(value: &serde_json::Value) -> Vec<String> {
    let entries = value["models"].as_array().into_iter().flatten();
    let loaded: Vec<String> = entries
        .clone()
        .filter(|m| m["loaded"] == true)
        .filter_map(|m| m["id"].as_str().map(str::to_string))
        .collect();
    if !loaded.is_empty() {
        return loaded;
    }
    entries
        .filter(|m| m["is_helper"] != true)
        .filter_map(|m| m["id"].as_str().map(str::to_string))
        .collect()
}

fn needs_omlx(model_id: &str) -> OmlxError {
    OmlxError::Unavailable(format!(
        "Didactum's engine cannot run {} yet; choose another model or install oMLX",
        model_short_name(model_id)
    ))
}

fn qwen4_version_hint(
    external: bool,
    omlx_version: Option<&str>,
    active_model: Option<&str>,
    loaded_models: &[String],
    models_dir: &Path,
) -> Option<String> {
    if external {
        return None;
    }
    let version = omlx_version?;
    if compare_versions(version, QWEN4_MIN_OMLX_VERSION) != Ordering::Less {
        return None;
    }
    let qwen4_active = active_model.is_some_and(|m| is_qwen4_model(m, models_dir))
        || loaded_models.iter().any(|m| is_qwen4_model(m, models_dir));
    qwen4_active.then(|| QWEN4_MIN_VERSION_HINT.to_string())
}

fn is_qwen4_model(model_id: &str, models_dir: &Path) -> bool {
    if model_family(model_id) == QWEN4_FAMILY {
        return true;
    }
    scan_models_dir(models_dir).into_iter().any(|m| {
        (m.id == model_id || m.relative == model_id)
            && m.model_type
                .as_deref()
                .is_some_and(|t| model_family(t) == QWEN4_FAMILY)
    })
}

fn models_dir_has_qwen4(models_dir: &Path) -> bool {
    if scan_models_dir(models_dir).into_iter().any(|m| {
        model_family(&m.id) == QWEN4_FAMILY
            || m.model_type
                .as_deref()
                .is_some_and(|t| model_family(t) == QWEN4_FAMILY)
    }) {
        return true;
    }
    // Also check config.json directly (1-2 levels deep) in case weights are still partial.
    let Ok(entries) = std::fs::read_dir(models_dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if dir_looks_like_qwen4(&path) {
            return true;
        }
        if let Ok(sub) = std::fs::read_dir(&path) {
            for child in sub.flatten() {
                if child.path().is_dir() && dir_looks_like_qwen4(&child.path()) {
                    return true;
                }
            }
        }
    }
    false
}

fn dir_looks_like_qwen4(dir: &Path) -> bool {
    let name_match = dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| !n.starts_with('.') && model_family(n) == QWEN4_FAMILY);
    if name_match && dir.join("config.json").is_file() {
        return true;
    }
    let Ok(raw) = std::fs::read_to_string(dir.join("config.json")) else {
        return false;
    };
    raw.to_ascii_lowercase().contains("qwen4")
}

/// `omlx serve --help`, or empty when it cannot be read. Kept on disk per binary path,
/// mtime and version: a Python CLI takes seconds to print it, on every cold launch.
async fn serve_help(binary: &Path, cache: &Path) -> String {
    let mtime = std::fs::metadata(binary)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().to_string());
    // A wrapper script keeps its mtime across an upgrade of what it wraps.
    let key = serde_json::json!([binary, mtime, detect_omlx_version_cached(binary)]);
    let saved = std::fs::read(cache)
        .ok()
        .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok());
    if let Some(help) = saved
        .filter(|saved| saved["key"] == key)
        .and_then(|saved| saved["help"].as_str().map(str::to_string))
    {
        return help;
    }
    let mut cmd = tokio::process::Command::new(binary);
    cmd.args(["serve", "--help"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = match tokio::time::timeout(Duration::from_secs(10), cmd.output()).await {
        Ok(Ok(output)) => output,
        _ => return String::new(),
    };
    let help = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // A broken install is asked again next time.
    if output.status.success() {
        let record = serde_json::json!({ "key": key, "help": help });
        if let Err(error) = std::fs::write(cache, record.to_string()) {
            tracing::debug!(%error, "could not save the oMLX flag list");
        }
    }
    help
}

/// Prefix-cache flags tuned for a learner: one long system prompt and a growing
/// conversation, so the KV prefix is reused turn after turn. Only flags this oMLX
/// advertises are passed; an older build simply runs without them.
pub(crate) fn learner_cache_args(help: &str, base_dir: &Path, total_ram_gb: f64) -> Vec<std::ffi::OsString> {
    let supports = |flag: &str| {
        help.split(|c: char| c.is_whitespace() || matches!(c, ',' | '[' | ']' | '='))
            .any(|word| word == flag)
    };
    let mut args: Vec<std::ffi::OsString> = Vec::new();
    if supports("--paged-ssd-cache-dir") {
        args.push("--paged-ssd-cache-dir".into());
        args.push(base_dir.join("cache").into_os_string());
        if supports("--paged-ssd-cache-max-size") {
            args.extend(["--paged-ssd-cache-max-size".into(), "20GB".into()]);
        }
    }
    let hot = hot_cache_size(total_ram_gb);
    if supports("--hot-cache-max-size") {
        args.extend(["--hot-cache-max-size".into(), hot.into()]);
        if hot != "0" && supports("--hot-cache-write-through") {
            args.push("--hot-cache-write-through".into());
        }
    }
    args
}

/// In-RAM prefix cache by host RAM: none where the model already fills memory.
fn hot_cache_size(total_ram_gb: f64) -> &'static str {
    match total_ram_gb {
        gb if gb >= 47.5 => "8GB",
        gb if gb >= 35.5 => "4GB",
        gb if gb >= 23.5 => "2GB",
        _ => "0",
    }
}

/// After an upgrade to the slab SSD cache backend, remove orphaned legacy
/// per-block `.safetensors` shards (`0/`..`f/`) so upgraded Macs do not keep
/// up to 20 GB of unreachable prefix files on disk.
///
/// Only runs once `kv_slab_index.sqlite` exists, leaving legacy caches intact
/// for users still running an older oMLX build.
pub(crate) fn reclaim_legacy_safetensors_cache(cache_dir: &Path) {
    if !cache_dir.join("kv_slab_index.sqlite").is_file() {
        return;
    }
    for shard in [
        "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "a", "b", "c", "d", "e", "f",
    ] {
        let dir = cache_dir.join(shard);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if path.is_file()
                && (name.ends_with(".safetensors") || name.ends_with(".safetensors.tmp"))
            {
                let _ = std::fs::remove_file(&path);
            }
        }
        let _ = std::fs::remove_dir(&dir);
    }
}

fn choose_port(host: &str, preferred: u16) -> Result<u16> {
    let host = match host {
        "0.0.0.0" | "::" => Ipv4Addr::LOCALHOST.to_string(),
        host => host.to_string(),
    };
    let free = |port: u16| {
        TcpStream::connect((host.as_str(), port)).is_err()
            && TcpListener::bind((host.as_str(), port)).is_ok()
    };
    if preferred != 0 && free(preferred) {
        return Ok(preferred);
    }
    TcpListener::bind((host.as_str(), 0))
        .and_then(|listener| listener.local_addr())
        .map(|address| address.port())
        .map_err(OmlxError::io("find a free port"))
}

fn new_api_key() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    format!("{KEY_PREFIX}{}", hex::encode(bytes))
}

/// oMLX saves its settings with whatever key it was given in the environment.
/// Remove ours so it never stays on disk. Other keys are left alone.
fn scrub_persisted_key(base_dir: &Path) {
    let path = base_dir.join("settings.json");
    let Some(mut settings) = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
    else {
        return;
    };
    let ours = settings["auth"]["api_key"]
        .as_str()
        .is_some_and(|key| key.starts_with(KEY_PREFIX));
    if !ours {
        return;
    }
    settings["auth"]["api_key"] = serde_json::Value::Null;
    if let Err(error) =
        protocol::fs::write_json_atomic(&path, &settings, protocol::fs::JsonFileMode::Private0600)
    {
        tracing::warn!(%error, "could not remove the API key from oMLX settings");
    }
}

fn encode_segment(segment: &str) -> String {
    segment
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

/// Extract parenthesized memory sizes like `(21.92GB)` or `(15.06 GiB)` from an oMLX 507 detail string.
fn extract_parenthesized_sizes(detail: &str) -> Vec<String> {
    let mut sizes = Vec::new();
    let bytes = detail.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'(' {
            if let Some(close_rel) = detail[i + 1..].find(')') {
                let inner = detail[i + 1..i + 1 + close_rel].trim();
                let lower = inner.to_ascii_lowercase();
                let unit_len = if lower.ends_with("gib") || lower.ends_with("mib") {
                    3
                } else if lower.ends_with("gb") || lower.ends_with("mb") {
                    2
                } else {
                    0
                };
                if unit_len > 0 {
                    let num_part = inner[..inner.len() - unit_len].trim();
                    if !num_part.is_empty()
                        && num_part.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                    {
                        if let Ok(val) = num_part.parse::<f64>() {
                            let unit = if lower.ends_with("mb") || lower.ends_with("mib") {
                                "MB"
                            } else {
                                "GB"
                            };
                            sizes.push(format!("{val:.1} {unit}"));
                        }
                    }
                }
                i += close_rel + 2;
                continue;
            }
        }
        i += 1;
    }
    sizes
}

/// True when an auto-discovered external oMLX server reports a version strictly older
/// than Didactum's own locally installed managed engine.
pub(crate) fn is_stale_discovered_version(
    discovered_version: Option<&str>,
    managed_version: Option<&str>,
) -> bool {
    match (discovered_version, managed_version) {
        (Some(ext), Some(managed)) => compare_versions(ext, managed) == Ordering::Less,
        _ => false,
    }
}

fn parse_size_gb(formatted: &str) -> Option<f64> {
    let trimmed = formatted.trim();
    if let Some(gb) = trimmed.strip_suffix(" GB") {
        gb.trim().parse::<f64>().ok()
    } else if let Some(mb) = trimmed.strip_suffix(" MB") {
        mb.trim().parse::<f64>().ok().map(|v| v / 1024.0)
    } else {
        None
    }
}

/// Translate oMLX's raw HTTP 507 memory-guard detail into a clear, jargon-free message for learners.
fn friendly_oom_message(model_id: &str, detail: &str) -> String {
    let display = model_id.rsplit('/').next().unwrap_or(model_id);
    let sizes = extract_parenthesized_sizes(detail);
    let is_ultra_compact = display.to_ascii_lowercase().contains("qwen3.5-4b");
    if sizes.len() >= 2 {
        let low_headroom = parse_size_gb(&sizes[1]).is_some_and(|gb| gb < 5.0);
        if low_headroom && !is_ultra_compact {
            format!(
                "not enough memory to load {display} (needs {}, {} available). Close other apps or try Qwen 3.5 4B (3.1 GB).",
                sizes[0], sizes[1]
            )
        } else {
            format!(
                "not enough memory to load {display} (needs {}, {} available). Close other apps or choose a smaller model.",
                sizes[0], sizes[1]
            )
        }
    } else {
        format!(
            "not enough memory to load {display}. Close other apps or choose a smaller model."
        )
    }
}

#[cfg(test)]
mod learner_tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn serve_help_is_asked_once_per_binary_across_launches() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (binary, cache, calls) = (
            dir.path().join("omlx"),
            dir.path().join("help.json"),
            dir.path().join("calls"),
        );
        let script = format!("#!/bin/sh\necho x >> '{}'\necho --hot-cache-max-size\n", calls.display());
        std::fs::write(&binary, script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let spawned = || std::fs::read_to_string(&calls).unwrap().lines().count();

        for _ in 0..2 {
            assert!(serve_help(&binary, &cache).await.contains("--hot-cache-max-size"));
        }
        assert_eq!(spawned(), 1);

        // An upgrade moves the mtime: ask the new binary.
        let file = std::fs::File::options().append(true).open(&binary).unwrap();
        file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000)).unwrap();
        drop(file);
        serve_help(&binary, &cache).await;
        assert_eq!(spawned(), 2);
    }

    #[test]
    fn the_heal_circuit_reopens_once_the_oldest_restart_leaves_the_window() {
        let policy = HealPolicy::default();
        let mut tracker = HealTracker::default();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let restart = |attempt, delay| Admission::Restart { attempt, delay: Duration::from_secs(delay) };
        assert_eq!(tracker.admit(at(0), &policy), restart(1, 2));
        assert_eq!(tracker.admit(at(60), &policy), restart(2, 5));
        assert_eq!(tracker.admit(at(120), &policy), restart(3, 15));
        assert_eq!(tracker.admit(at(180), &policy), Admission::Open { newly: true, restarts: 3 });
        assert_eq!(tracker.admit(at(599), &policy), Admission::Open { newly: false, restarts: 3 });
        // Ten minutes after the first restart, one slot is free again.
        assert_eq!(tracker.admit(at(600), &policy), restart(3, 15));
    }

    #[test]
    fn the_log_ring_keeps_the_newest_30_lines_with_minted_keys_masked() {
        let ring = LogRing::new();
        for n in 0..45 {
            ring.push(&format!("line {n}\n\n"));
        }
        ring.push("auth didactum-0123456789abcdef0123456789abcdef ok; didactum-app stays");
        let lines = ring.snapshot();
        assert_eq!(lines.len(), LOG_RING_LINES);
        assert_eq!(lines[0], "line 16", "the oldest lines were evicted");
        assert_eq!(lines[29], "auth <api-key> ok; didactum-app stays");
        assert_eq!(ring.try_snapshot(), lines);
    }

    #[test]
    fn the_log_tail_drops_a_leading_fragment_and_keeps_the_last_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("omlx.log");
        let body: String = (0..5000).map(|n| format!("log line {n}\n")).collect();
        std::fs::write(&path, body).unwrap();
        let tail = read_log_tail(&path, LOG_RING_LINES);
        assert_eq!(tail.len(), LOG_RING_LINES);
        assert_eq!(tail.last().map(String::as_str), Some("log line 4999"));
        assert!(read_log_tail(&dir.path().join("missing.log"), 5).is_empty());
    }

    const HELP: &str = "usage: omlx serve [--paged-ssd-cache-dir DIR] [--paged-ssd-cache-max-size SIZE]\n  --hot-cache-max-size SIZE\n  --hot-cache-write-through";

    fn args(help: &str, ram: f64) -> Vec<String> {
        learner_cache_args(help, Path::new("/base"), ram)
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn learner_cache_flags_scale_with_ram_and_follow_the_help_text() {
        assert_eq!(
            args(HELP, 64.0),
            [
                "--paged-ssd-cache-dir", "/base/cache", "--paged-ssd-cache-max-size", "20GB",
                "--hot-cache-max-size", "8GB", "--hot-cache-write-through",
            ]
        );
        for (ram, hot) in [(16.0, "0"), (24.0, "2GB"), (32.0, "2GB"), (36.0, "4GB"), (48.0, "8GB"), (128.0, "8GB")] {
            let got = args(HELP, ram);
            let at = got.iter().position(|a| a == "--hot-cache-max-size").unwrap();
            assert_eq!(got[at + 1], hot, "{ram} GB");
            assert_eq!(got.contains(&"--hot-cache-write-through".to_string()), hot != "0", "{ram} GB");
        }
        // An oMLX that does not know the flags gets none of them, not a failed launch.
        assert!(args("usage: omlx serve [--host HOST] [--port PORT]", 64.0).is_empty());
        // A flag named only as a prefix of another is not support.
        assert!(args("--hot-cache-max-size-mb N", 64.0).is_empty());
    }

    #[test]
    fn reclaim_legacy_safetensors_cache_waits_until_slab_index_exists() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        std::fs::create_dir_all(cache.join("0")).unwrap();
        std::fs::create_dir_all(cache.join("a")).unwrap();
        let legacy_a = cache.join("0/deadbeef.safetensors");
        let legacy_tmp = cache.join("a/partial.safetensors.tmp");
        let keep_note = cache.join("a/keep.txt");
        std::fs::write(&legacy_a, b"old").unwrap();
        std::fs::write(&legacy_tmp, b"tmp").unwrap();
        std::fs::write(&keep_note, b"keep").unwrap();

        // Without kv_slab_index.sqlite, older oMLX caches stay completely intact.
        reclaim_legacy_safetensors_cache(&cache);
        assert!(legacy_a.is_file());
        assert!(legacy_tmp.is_file());

        // Once the slab store has initialized, stale legacy shards are reclaimed.
        let slab_index = cache.join("kv_slab_index.sqlite");
        let slab_bin = cache.join("kv_slab.bin");
        std::fs::write(&slab_index, b"sqlite").unwrap();
        std::fs::write(&slab_bin, b"slab").unwrap();
        reclaim_legacy_safetensors_cache(&cache);
        assert!(!legacy_a.exists());
        assert!(!legacy_tmp.exists());
        assert!(!cache.join("0").exists());
        assert!(keep_note.is_file());
        assert!(slab_index.is_file());
        assert!(slab_bin.is_file());
    }

    #[test]
    fn friendly_oom_message_strips_omlx_backend_jargon() {
        let raw = "Model 'Qwen4-35B-A3B-oQ4e-mtp' (21.92GB) does not fit under the dynamic memory ceiling (15.06GB). Close other apps to free RAM (macOS and other apps leave oMLX 15.06GB of the 29.00GB static cap, and oMLX itself uses 211.38MB of that), raise memory_guard_tier (safe -> balanced -> aggressive), or use a smaller model.";
        let msg = friendly_oom_message("mlx-community/Qwen4-35B-A3B-oQ4e-mtp", raw);
        assert_eq!(
            msg,
            "not enough memory to load Qwen4-35B-A3B-oQ4e-mtp (needs 21.9 GB, 15.1 GB available). Close other apps or choose a smaller model."
        );
        assert!(!msg.contains("memory_guard_tier"));
        assert!(!msg.contains("static cap"));

        let fallback = friendly_oom_message("Qwen4-35B-A3B-oQ4e-mtp", "out of memory");
        assert_eq!(
            fallback,
            "not enough memory to load Qwen4-35B-A3B-oQ4e-mtp. Close other apps or choose a smaller model."
        );

        let compact_raw = "Model 'gemma-4-12B-it-MLX-4bit' (6.59GB) does not fit under the dynamic memory ceiling (1.61GB). Close other apps to free RAM";
        let compact_msg = friendly_oom_message("lmstudio-community/gemma-4-12B-it-MLX-4bit", compact_raw);
        assert_eq!(
            compact_msg,
            "not enough memory to load gemma-4-12B-it-MLX-4bit (needs 6.6 GB, 1.6 GB available). Close other apps or try Qwen 3.5 4B (3.1 GB)."
        );
    }

    #[test]
    fn stale_discovered_version_compares_semver_cleanly() {
        assert!(is_stale_discovered_version(Some("0.8.5"), Some("0.8.6.4")));
        assert!(is_stale_discovered_version(Some("0.8.6.2"), Some("0.8.6.4")));
        assert!(!is_stale_discovered_version(Some("0.8.6.4"), Some("0.8.6.4")));
        assert!(!is_stale_discovered_version(Some("0.9.0"), Some("0.8.6.4")));
        assert!(!is_stale_discovered_version(None, Some("0.8.6.4")));
        assert!(!is_stale_discovered_version(Some("0.8.5"), None));
    }

    #[tokio::test]
    async fn backoff_control_mark_done_before_wait_done_does_not_hang() {
        let control = BackoffControl::new();
        control.mark_done();
        tokio::time::timeout(std::time::Duration::from_millis(200), control.wait_done())
            .await
            .expect("wait_done() after mark_done() with zero receivers must not hang");
    }
}
