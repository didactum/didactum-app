//! Anonymous diagnostics: what the learner's Mac is, how fast the model runs on it, and what
//! broke. Never prompts, learner text, file names or hardware serials.
//!
//! Events are sanitized against the same per-source allowlists the server enforces (under our own
//! names, which [`to_wire`] translates), then wait in the SQLite `telemetry_queue` ring. They are
//! queued only with consent, and they leave the Mac only with consent AND Strict Offline Mode off.
//! A row is deleted only after a 2xx.
//!
//! Crash and error reports (a Rust panic, an engine crash, a frontend error) carry a short summary
//! and at most 30 log lines, each passed through [`scrub_diagnostic_line`] before it is stored.
//! A panic's report has no log lines, and no message that was put together while running.
//! They wait in the `telemetry_diagnostics` ring under the same consent rules, so a panic written
//! while the process dies ships on the next online launch.

use protocol::clock::now_secs;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use db::DidactumDb;
use local_engine::{LocalEngineFault, PostOutcome};
use protocol::{ExplainerKind, HardwareProfile};
use rand::Rng;
use regex::{Captures, Regex};
use serde_json::{json, Map, Value};
use tokio::sync::Notify;
use tutor::{GuardBlockEvent, InferenceSample, TurnFault};

use crate::state::AppSettings;

/// The brand's own server; empty for a brand without one, which then sends nothing.
pub const DEFAULT_ENDPOINT: &str = protocol::product::TELEMETRY_URL;
pub const ENDPOINT_ENV: &str = protocol::brand_env!("TELEMETRY_URL");
pub const DIAGNOSTICS_ENDPOINT_ENV: &str = protocol::brand_env!("DIAGNOSTICS_URL");
pub const PROPERTY: &str = "didactum-app";

pub const SETTING_INSTALL_ID: &str = "telemetry_install_id";
pub const SETTING_LAST_HW_TS: &str = "telemetry_last_hw_ts";
pub const SETTING_LAST_HW_SIG: &str = "telemetry_last_hw_sig";

pub const MAX_BATCH_EVENTS: usize = 20;
pub const MAX_BATCH_BYTES: usize = 14 * 1024;
const HARDWARE_EVERY_SECS: i64 = 24 * 60 * 60;
const POST_TIMEOUT: Duration = Duration::from_secs(20);
const IDLE_INTERVAL: Duration = Duration::from_secs(10 * 60);
const BACKOFF_FIRST: Duration = Duration::from_secs(30);
const BACKOFF_MAX: Duration = Duration::from_secs(60 * 60);
const RETRY_AFTER_MAX: Duration = Duration::from_secs(24 * 60 * 60);

/// Diagnostic reports sent per flush, one request each (the server allows 6 a minute).
pub const MAX_DIAGNOSTICS_PER_FLUSH: usize = 5;
/// Log lines a report carries at most.
pub const DIAGNOSTIC_LOG_LINES: usize = 30;
/// A scrubbed summary or log line is cut to this many characters.
pub const DIAGNOSTIC_LINE_MAX: usize = 240;
/// Frontend errors accepted per rolling minute; the rest are dropped.
pub const FRONTEND_ERRORS_PER_MINUTE: usize = 5;
/// The report kinds the server accepts, under our own names; see [`to_wire`].
pub const DIAGNOSTIC_KINDS: &[&str] = &[
    "rust_panic",
    "frontend_error",
    "local_engine_crash",
    "updater_failure",
    "runtime_error",
];
/// How long a panic waits for its report to reach SQLite before the process goes on dying.
const PANIC_WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// The seven sources the server accepts from the Mac app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Hardware,
    Inference,
    Error,
    Explainer,
    Update,
    Guard,
    Study,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hardware => "app.hardware",
            Self::Inference => "app.inference",
            Self::Error => "app.error",
            Self::Explainer => "app.explainer",
            Self::Update => "app.update",
            Self::Guard => "app.guard",
            Self::Study => "app.study",
        }
    }
}

/* ---------------- the allowlist ---------------- */

#[derive(Clone, Copy)]
enum Rule {
    /// Lowercase enum-like token: no spaces, `@` or `/`, so no name, path or sentence fits.
    Token,
    Version,
    InstallId,
    Chip,
    Locale,
    Day,
    Int(i64, i64),
    Num(f64, f64),
    Bool,
    OneOf(&'static [&'static str]),
}

pub const STUDY_SESSION_KINDS: &[&str] = &[
    "review_round",
    "quiz",
    "practice_exam",
    "teach_back",
];

pub const ERROR_CATEGORIES: &[&str] = &[
    "local_engine_crash_exit",
    "local_engine_gpu_hang",
    "local_engine_startup_timeout",
    "local_engine_oom_507",
    "local_engine_auth_401",
    "local_engine_http_error",
    "local_engine_self_healed",
    "local_engine_heal_circuit_open",
    "tutor_stream_error",
    "tutor_tool_malformed_json",
    "tutor_max_turns",
    "updater_error",
    "airdrop_error",
    "db_error",
    "rust_panic",
    "frontend_error",
    "kiosk_error",
    "dependency_healed",
    "dependency_incident",
    "hot_update_rollback",
];
const FINISH_REASONS: &[&str] = &["stop", "length", "tool_calls", "cancelled", "error"];
pub const KIT_FAULT_KINDS: &[&str] = &[
    "type_error",
    "reference_error",
    "syntax_error",
    "range_error",
    "security_error",
    "network_error",
    "other",
];

const MS: Rule = Rule::Int(0, 3_600_000);
const TOKENS: Rule = Rule::Int(0, 10_000_000);

fn fields(source: Source) -> &'static [(&'static str, Rule)] {
    match source {
        Source::Hardware => &[
            ("chip_model", Rule::Chip),
            ("gpu_cores", Rule::Int(0, 256)),
            ("ram_gb", Rule::Int(0, 4096)),
            ("ram_tier", Rule::Token),
            ("wired_limit_mb", Rule::Int(0, 4_194_304)),
            ("free_disk_gb", Rule::Int(0, 1_000_000)),
            ("macos_major", Rule::Int(0, 99)),
            ("app_version", Rule::Version),
            ("local_engine_version", Rule::Version),
            ("local_engine_source", Rule::Token),
            ("has_native_kernels", Rule::Bool),
            ("model_family", Rule::Token),
            ("model_quant", Rule::Token),
            ("swap_used_mb", Rule::Int(0, 4_194_304)),
            ("thermal_state", Rule::OneOf(&["nominal", "fair", "serious", "critical"])),
            ("low_power_mode", Rule::Bool),
            ("install_id", Rule::InstallId),
        ],
        Source::Inference => &[
            ("model_family", Rule::Token),
            ("model_quant", Rule::Token),
            ("thinking_enabled", Rule::Bool),
            ("prompt_tokens", TOKENS),
            ("completion_tokens", TOKENS),
            ("cached_tokens", TOKENS),
            ("cache_hit_ratio", Rule::Num(0.0, 1.0)),
            ("model_load_ms", MS),
            ("ttft_ms", MS),
            ("first_visible_ms", MS),
            ("total_ms", MS),
            ("prompt_tok_s", Rule::Num(0.0, 100_000.0)),
            ("decode_tok_s", Rule::Num(0.0, 100_000.0)),
            ("memory_pressure", Rule::OneOf(&["normal", "warn", "critical"])),
            ("finish_reason", Rule::OneOf(FINISH_REASONS)),
            ("tool_calls", Rule::Int(0, 1000)),
            ("install_id", Rule::InstallId),
        ],
        Source::Error => &[
            ("category", Rule::OneOf(ERROR_CATEGORIES)),
            ("dependency", Rule::Token),
            ("recovery", Rule::Token),
            ("kind", Rule::Token),
            ("exit_code", Rule::Int(-255, 255)),
            ("signal", Rule::Int(0, 64)),
            ("http_status", Rule::Int(0, 599)),
            ("uptime_s", Rule::Int(0, 31_536_000)),
            ("turn_index", Rule::Int(0, 10_000)),
            ("attempt", Rule::Int(0, 10_000)),
            ("restarts", Rule::Int(0, 10_000)),
            ("app_version", Rule::Version),
            ("local_engine_version", Rule::Version),
            ("install_id", Rule::InstallId),
        ],
        Source::Explainer => &[
            ("explainer_kind", Rule::Token),
            ("render_ms", MS),
            ("sanitizer_stripped_count", Rule::Int(0, 100_000)),
            ("sanitizer_rejected", Rule::Bool),
            ("kit_fault_kind", Rule::OneOf(KIT_FAULT_KINDS)),
            ("locale", Rule::Locale),
            ("app_version", Rule::Version),
            ("install_id", Rule::InstallId),
        ],
        Source::Update => &[
            ("from_version", Rule::Version),
            ("to_version", Rule::Version),
            ("source_kind", Rule::OneOf(&["local_dir", "lan_http", "github"])),
            ("outcome", Rule::OneOf(&["staged", "applied", "rolled_back", "failed"])),
            ("error_code", Rule::Token),
            ("trigger", Rule::OneOf(&["quit", "sleep", "idle", "manual"])),
            ("in_kiosk", Rule::Bool),
            ("install_id", Rule::InstallId),
        ],
        Source::Guard => &[
            ("guard", Rule::OneOf(&["answer_leak"])),
            ("answer_source", Rule::OneOf(&["quiz", "exam", "attachment_key", "solve", "flashcard", "misconception"])),
            ("action", Rule::OneOf(&["rewritten"])),
            ("attempt_rung", Rule::Int(1, 100)),
            ("explicit_solution_request", Rule::Bool),
            ("offline", Rule::Bool),
            ("day", Rule::Day),
            ("count", Rule::Int(1, 1_000_000)),
            ("session_id", Rule::InstallId),
            ("model_family", Rule::Token),
            ("model_quant", Rule::Token),
            ("app_version", Rule::Version),
            ("install_id", Rule::InstallId),
        ],
        Source::Study => &[
            ("session_kind", Rule::OneOf(STUDY_SESSION_KINDS)),
            ("offline", Rule::Bool),
            ("day", Rule::Day),
            ("count", Rule::Int(1, 1_000_000)),
            ("session_id", Rule::InstallId),
            ("app_version", Rule::Version),
            ("install_id", Rule::InstallId),
        ],
    }
}

fn chars_ok(s: &str, max: usize, first: impl Fn(char) -> bool, rest: impl Fn(char) -> bool) -> bool {
    let mut chars = s.chars();
    s.len() <= max && chars.next().is_some_and(first) && chars.all(rest)
}

fn check(rule: Rule, value: &Value) -> Option<Value> {
    let lower_alnum = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    match rule {
        Rule::Token => {
            let s = value.as_str()?;
            chars_ok(s, 48, lower_alnum, |c| lower_alnum(c) || matches!(c, '_' | '.' | '-'))
                .then(|| value.clone())
        }
        Rule::Version => {
            let s = value.as_str()?;
            chars_ok(s, 32, |c| c.is_ascii_alphanumeric(), |c| {
                c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-')
            })
            .then(|| value.clone())
        }
        Rule::InstallId => {
            let s = value.as_str()?;
            (s.len() >= 8 && s.len() <= 64 && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-'))
                .then(|| value.clone())
        }
        Rule::Chip => {
            let s = value.as_str()?;
            let rest = s.strip_prefix("Apple M")?;
            let (gen, tier) = rest.split_once(' ').unwrap_or((rest, ""));
            let gen_ok = (1..=2).contains(&gen.len()) && gen.chars().all(|c| c.is_ascii_digit());
            (gen_ok && matches!(tier, "" | "Pro" | "Max" | "Ultra")).then(|| value.clone())
        }
        Rule::Locale => {
            let s = value.as_str()?;
            let (lang, region) = s.split_once('-').unwrap_or((s, ""));
            let lang_ok = (2..=3).contains(&lang.len()) && lang.chars().all(|c| c.is_ascii_lowercase());
            let region_ok = region.is_empty()
                || ((2..=4).contains(&region.len()) && region.chars().all(|c| c.is_ascii_alphabetic()));
            (lang_ok && region_ok && !s.ends_with('-')).then(|| value.clone())
        }
        Rule::Day => {
            let s = value.as_str()?;
            let b = s.as_bytes();
            (b.len() == 10
                && b[4] == b'-'
                && b[7] == b'-'
                && b[..4].iter().all(u8::is_ascii_digit)
                && b[5..7].iter().all(u8::is_ascii_digit)
                && b[8..10].iter().all(u8::is_ascii_digit))
            .then(|| value.clone())
        }
        Rule::Int(lo, hi) => {
            let n = value.as_f64().filter(|n| n.is_finite())?;
            Some(json!((n as i64).clamp(lo, hi)))
        }
        Rule::Num(lo, hi) => {
            let n = value.as_f64().filter(|n| n.is_finite())?;
            Some(json!((n.clamp(lo, hi) * 10_000.0).round() / 10_000.0))
        }
        Rule::Bool => value.as_bool().map(Value::Bool),
        Rule::OneOf(allowed) => allowed.contains(&value.as_str()?).then(|| value.clone()),
    }
}

/// Keep only the allowlisted fields whose values pass their check; anything else (a prompt,
/// a path, an email, an unknown key) is dropped. `None` when the event must not be sent at all.
pub fn sanitize(source: Source, raw: &Map<String, Value>) -> Option<Map<String, Value>> {
    let mut out = Map::new();
    for (key, rule) in fields(source) {
        if let Some(value) = raw.get(*key).and_then(|v| check(*rule, v)) {
            out.insert((*key).to_string(), value);
        }
    }
    if source == Source::Error && !out.contains_key("category") {
        return None;
    }
    if source == Source::Study && !out.contains_key("session_kind") {
        return None;
    }
    if source == Source::Guard && (!out.contains_key("guard") || !out.contains_key("answer_source")) {
        return None;
    }
    Some(out)
}

/* ---------------- the diagnostic line scrubber ---------------- */

struct Scrubber {
    query: Regex,
    bearer: Regex,
    vendor_token: Regex,
    assignment: Regex,
    long_hex: Regex,
    email: Regex,
    home: Regex,
    windows_home: Regex,
    ipv4: Regex,
    ipv6: Regex,
}

fn scrubber() -> &'static Scrubber {
    static SCRUBBER: OnceLock<Scrubber> = OnceLock::new();
    SCRUBBER.get_or_init(|| {
        let re = |pattern: &str| Regex::new(pattern).expect("scrubber pattern compiles");
        Scrubber {
            // `?name=value...` up to whitespace: a URL's query, or one glued to a path.
            query: re(r"\?[A-Za-z0-9_.%\[\]-]+=[^\s]*"),
            bearer: re(r"(?i)\bbearer\s+[A-Za-z0-9._~+/=-]+"),
            vendor_token: re(r"\b(?:gh[pousr]_[A-Za-z0-9]{8,}|github_pat_[A-Za-z0-9_]{8,}|sk-[A-Za-z0-9_-]{8,})"),
            assignment: re(
                r#"(?i)\b(token|access_token|api_?key|apikey|secret|password|passwd|pwd|cookie|set-cookie|authorization)(\s*[=:]\s*)("[^"]*"|'[^']*'|[^\s,;&]+)"#,
            ),
            long_hex: re(r"\b[0-9A-Fa-f]{32,}\b"),
            email: re(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}"),
            home: re(r"/(Users|home)/[^/\s]+"),
            windows_home: re(r"(?i)\b([A-Z]):\\Users\\[^\\\s]+"),
            ipv4: re(r"\b(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})\b"),
            // Full eight-group addresses, or compressed ones with `::` and at least one group.
            ipv6: re(concat!(
                r"(?i)\b(?:[0-9a-f]{1,4}:){7}[0-9a-f]{1,4}\b",
                r"|\b(?:[0-9a-f]{1,4}:){1,6}(?::[0-9a-f]{1,4}\b){1,6}",
                r"|(?:^|[^0-9A-Za-z:])::(?:[0-9a-f]{1,4}:){0,5}[0-9a-f]{1,4}\b",
            )),
        }
    })
}

/// Make one line of log or error text safe to leave the Mac: user home folders, emails, public IP
/// addresses, bearer and vendor tokens, `secret=...` assignments, long hex secrets and URL query
/// strings are replaced; control characters become spaces; the result is trimmed and cut to
/// [`DIAGNOSTIC_LINE_MAX`] characters. Loopback (`127.0.0.1`, `::1`) and `0.0.0.0` are kept.
pub fn scrub_diagnostic_line(line: &str) -> String {
    let s = scrubber();
    let text: String = line
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let text = s.query.replace_all(&text, "");
    let text = s.bearer.replace_all(&text, "[REDACTED]");
    let text = s.vendor_token.replace_all(&text, "[REDACTED]");
    let text = s.assignment.replace_all(&text, "${1}${2}[REDACTED]");
    let text = s.long_hex.replace_all(&text, "[REDACTED]");
    let text = s.email.replace_all(&text, "<redacted-email>");
    let text = s.home.replace_all(&text, |c: &Captures| format!("/{}/<redacted>", &c[1]));
    let text = s
        .windows_home
        .replace_all(&text, |c: &Captures| format!("{}:\\Users\\<redacted>", &c[1]));
    let text = s.ipv4.replace_all(&text, |c: &Captures| {
        let octets: Vec<u16> = (1..=4).filter_map(|i| c[i].parse().ok()).collect();
        let valid = octets.len() == 4 && octets.iter().all(|o| *o <= 255);
        let kept = !valid || octets[0] == 127 || octets == [0, 0, 0, 0];
        if kept { c[0].to_string() } else { "<redacted-ip>".into() }
    });
    // Rust paths (`db::Error`) look like compressed IPv6; an address has a digit.
    let text = s.ipv6.replace_all(&text, |c: &Captures| {
        let found = &c[0];
        let lead = found.chars().take_while(|ch| !ch.is_ascii_hexdigit() && *ch != ':').collect::<String>();
        let address = &found[lead.len()..];
        if address == "::1" || !address.bytes().any(|b| b.is_ascii_digit()) {
            found.to_string()
        } else {
            format!("{lead}<redacted-ip>")
        }
    });
    let squeezed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    squeezed.chars().take(DIAGNOSTIC_LINE_MAX).collect()
}

/* ---------------- consent ---------------- */

/// What the learner allowed. Read straight from SQLite so recording never waits on the local engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Consent {
    pub enabled: bool,
    pub offline_mode: bool,
}

impl Consent {
    pub fn read(db: &DidactumDb) -> Self {
        let defaults = AppSettings::default();
        let flag = |key: &str, default: bool| {
            db.get_setting(key)
                .ok()
                .flatten()
                .and_then(|v| v.as_bool())
                .unwrap_or(default)
        };
        Self {
            enabled: flag("telemetry_enabled", defaults.telemetry_enabled),
            offline_mode: flag("offline_mode", defaults.offline_mode),
        }
    }

    /// Strict Offline Mode means nothing leaves the Mac, whatever else is set.
    pub fn may_send(self) -> bool {
        self.enabled && !self.offline_mode
    }
}

/* ---------------- transport ---------------- */

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait Transport: Send + Sync {
    fn post<'a>(&'a self, url: &'a str, body: Value) -> BoxFuture<'a, Result<PostOutcome, String>>;
}

/// The local engine crate's rustls client: no extra HTTP stack for diagnostics.
struct RustlsTransport;

impl Transport for RustlsTransport {
    fn post<'a>(&'a self, url: &'a str, body: Value) -> BoxFuture<'a, Result<PostOutcome, String>> {
        Box::pin(async move {
            local_engine::post_json(url, body, POST_TIMEOUT)
                .await
                .map_err(|e| e.to_string())
        })
    }
}

/* ---------------- the recorder and shipper ---------------- */

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlushOutcome {
    /// Not allowed to send: no request was made.
    NotAllowed,
    Empty,
    /// Delivered and deleted this many rows.
    Sent(usize),
    /// 429: wait this long; the rows stay queued.
    RetryAfter(Duration),
    /// Offline, 5xx or another refusal; the rows stay queued.
    Failed,
}

/// Facts about the Mac a crash report carries, captured at launch so a panic never probes.
#[derive(Debug, Clone, Default)]
struct HostFacts {
    chip_model: Option<String>,
    ram_tier: Option<String>,
    macos_major: Option<u32>,
}

#[derive(Clone)]
pub struct Telemetry {
    db: DidactumDb,
    endpoint: Option<String>,
    diagnostics_endpoint: Option<String>,
    transport: Arc<dyn Transport>,
    /// The local engine version last seen, for error events raised where asking would recurse.
    local_engine_version: Arc<Mutex<Option<String>>>,
    host: Arc<Mutex<HostFacts>>,
    /// When each recent frontend error was accepted, for the per-minute cap.
    frontend_errors: Arc<Mutex<VecDeque<Instant>>>,
    wakeup: Arc<Notify>,
    started: Instant,
}

/// `Some(None)` when `var` turns shipping off (`off` or empty), `None` when it is unset.
fn endpoint_from_env(var: &str) -> Option<Option<String>> {
    match std::env::var(var) {
        Ok(raw) if raw.trim().is_empty() || raw.trim().eq_ignore_ascii_case("off") => Some(None),
        Ok(raw) => Some(Some(raw.trim().to_string())),
        Err(_) => None,
    }
}

/// The diagnostics endpoint beside an events endpoint (`.../events` -> `.../diagnostics`), so a
/// staging events URL never sends crash reports to production. `None` for any other shape.
pub fn diagnostics_endpoint_for(events: Option<&str>) -> Option<String> {
    let base = events?.trim_end_matches('/').strip_suffix("/events")?;
    Some(format!("{base}/diagnostics"))
}

impl Telemetry {
    /// `DIDACTUM_TELEMETRY_URL` overrides the endpoint; `off` (or empty) disables shipping.
    /// `DIDACTUM_DIAGNOSTICS_URL` does the same for crash reports, which otherwise go beside the
    /// events endpoint.
    pub fn new(db: DidactumDb) -> Self {
        let endpoint = endpoint_from_env(ENDPOINT_ENV)
            .unwrap_or_else(|| Some(DEFAULT_ENDPOINT.to_string()).filter(|url| !url.is_empty()));
        let diagnostics = endpoint_from_env(DIAGNOSTICS_ENDPOINT_ENV)
            .unwrap_or_else(|| diagnostics_endpoint_for(endpoint.as_deref()));
        Self::with_transport(db, endpoint, Arc::new(RustlsTransport)).with_diagnostics_endpoint(diagnostics)
    }

    pub fn with_transport(db: DidactumDb, endpoint: Option<String>, transport: Arc<dyn Transport>) -> Self {
        Self {
            diagnostics_endpoint: diagnostics_endpoint_for(endpoint.as_deref()),
            db,
            endpoint,
            transport,
            local_engine_version: Arc::new(Mutex::new(None)),
            host: Arc::new(Mutex::new(HostFacts::default())),
            frontend_errors: Arc::new(Mutex::new(VecDeque::new())),
            wakeup: Arc::new(Notify::new()),
            started: Instant::now(),
        }
    }

    /// Wake the background shipping loop from an idle sleep.
    pub fn wake(&self) {
        self.wakeup.notify_one();
    }

    pub fn with_diagnostics_endpoint(mut self, endpoint: Option<String>) -> Self {
        self.diagnostics_endpoint = endpoint;
        self
    }

    /// Capture what a crash report says about the Mac, once, while probing is still safe.
    pub fn set_host_facts(&self, hardware: &HardwareProfile) {
        let facts = HostFacts {
            chip_model: chip_and_cores().0.clone(),
            ram_tier: Some(hardware.tier.clone()),
            macos_major: hardware.macos_version.trim().split('.').next().and_then(|m| m.parse().ok()),
        };
        *self.host.lock().unwrap_or_else(PoisonError::into_inner) = facts;
    }

    pub fn set_local_engine_version(&self, version: Option<String>) {
        *self.local_engine_version.lock().unwrap_or_else(PoisonError::into_inner) = version;
    }

    fn local_engine_version(&self) -> Option<String> {
        self.local_engine_version.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Sanitize and queue one event, if the learner consented. Never fails the caller. Every
    /// event carries the anonymous install id, so the server can tie it to its host profile.
    pub fn record(&self, source: Source, mut raw: Map<String, Value>) -> bool {
        if !Consent::read(&self.db).enabled {
            return false;
        }
        if !raw.contains_key("install_id") {
            if let Some(id) = self.install_id() {
                raw.insert("install_id".into(), id.into());
            }
        }
        let Some(mut event) = sanitize(source, &raw) else {
            return false;
        };
        let now = now_secs();
        event.insert("type".into(), source.as_str().into());
        event.insert("property".into(), PROPERTY.into());
        event.insert("product".into(), PROPERTY.into());
        event.insert("ts".into(), iso8601(now).into());
        let payload = Value::Object(event).to_string();
        match self.db.enqueue_telemetry(source.as_str(), &payload, now) {
            Ok(_) => true,
            Err(error) => {
                tracing::debug!(%error, "could not queue a diagnostics event");
                false
            }
        }
    }

    /// Sanitize and fold one event into the lossless per-day aggregate counter ledger, if the
    /// learner consented. Flagged offline or online from Strict Offline Mode, and deduped on
    /// `session_id` when provided.
    fn record_counter(&self, source: Source, mut raw: Map<String, Value>, session_id: Option<&str>) -> bool {
        let consent = Consent::read(&self.db);
        if !consent.enabled {
            return false;
        }
        raw.insert("offline".into(), consent.offline_mode.into());
        if !raw.contains_key("install_id") {
            if let Some(id) = self.install_id() {
                raw.insert("install_id".into(), id.into());
            }
        }
        let Some(sanitized) = sanitize(source, &raw) else {
            return false;
        };
        let now = now_secs();
        let day = utc_day(now);
        // serde_json::Map is a BTreeMap, so the serialized keys form a deterministic bucket key.
        let payload_json = Value::Object(sanitized).to_string();
        match self.db.increment_daily_counter(
            &day,
            source.as_str(),
            &payload_json,
            &payload_json,
            session_id,
            now,
        ) {
            Ok(counted) => counted,
            Err(error) => {
                tracing::debug!(%error, "could not increment telemetry daily counter");
                false
            }
        }
    }

    /// Send one batch of events (at most 20 events and 14 KB), then up to
    /// [`MAX_DIAGNOSTICS_PER_FLUSH`] crash reports; each row is deleted only on 2xx. No request
    /// at all without consent or with Strict Offline Mode on.
    pub async fn flush_once(&self) -> FlushOutcome {
        let may_send = db_blocking(&self.db, |db| Consent::read(&db).may_send())
            .await
            .unwrap_or(false);
        if !may_send {
            return FlushOutcome::NotAllowed;
        }
        let events = self.flush_events().await;
        let diagnostics = self.flush_diagnostics().await;
        combine(events, diagnostics)
    }

    async fn flush_events(&self) -> FlushOutcome {
        let Some(endpoint) = self.endpoint.as_deref() else {
            return FlushOutcome::NotAllowed;
        };
        let prepared = db_blocking(&self.db, |db| {
            let Ok(rows) = db.peek_telemetry(MAX_BATCH_EVENTS) else {
                return Err(FlushOutcome::Failed);
            };
            let mut events = Vec::new();
            let mut queue_ids = Vec::new();
            let mut unusable_queue = Vec::new();
            // `{"events":[]}` plus a comma per event.
            let mut size = 13;
            for row in rows {
                let Ok(event) = serde_json::from_str::<Value>(&row.payload_json) else {
                    unusable_queue.push(row.id);
                    continue;
                };
                let len = row.payload_json.len() + usize::from(!events.is_empty());
                if 13 + len > MAX_BATCH_BYTES {
                    unusable_queue.push(row.id);
                    continue;
                }
                if size + len > MAX_BATCH_BYTES {
                    break;
                }
                size += len;
                events.push(event);
                queue_ids.push(row.id);
            }

            let mut counter_ids = Vec::new();
            let mut unusable_counters = Vec::new();
            if events.len() < MAX_BATCH_EVENTS {
                let room = MAX_BATCH_EVENTS - events.len();
                let Ok(counters) = db.peek_daily_counters(room) else {
                    return Err(FlushOutcome::Failed);
                };
                for row in counters {
                    let Ok(mut obj) = serde_json::from_str::<Map<String, Value>>(&row.payload_json) else {
                        unusable_counters.push(row.id);
                        continue;
                    };
                    obj.insert("type".into(), row.event_type.into());
                    obj.insert("property".into(), PROPERTY.into());
                    obj.insert("product".into(), PROPERTY.into());
                    obj.insert("day".into(), row.day.into());
                    obj.insert("count".into(), row.count.into());
                    obj.insert("session_id".into(), row.flush_id.into());
                    obj.insert("ts".into(), iso8601(row.updated_at).into());
                    let serialized = Value::Object(obj).to_string();
                    let len = serialized.len() + usize::from(!events.is_empty());
                    if 13 + len > MAX_BATCH_BYTES {
                        unusable_counters.push(row.id);
                        continue;
                    }
                    if size + len > MAX_BATCH_BYTES {
                        break;
                    }
                    let Ok(event) = serde_json::from_str::<Value>(&serialized) else {
                        unusable_counters.push(row.id);
                        continue;
                    };
                    size += len;
                    events.push(event);
                    counter_ids.push(row.id);
                }
            }

            // Rows that can never be sent would block the queue forever.
            if !unusable_queue.is_empty() {
                let _ = db.delete_telemetry(&unusable_queue);
            }
            if !unusable_counters.is_empty() {
                let _ = db.delete_daily_counters(&unusable_counters);
            }
            if events.is_empty() {
                Err(FlushOutcome::Empty)
            } else {
                if !counter_ids.is_empty() && db.seal_daily_counters(&counter_ids).is_err() {
                    return Err(FlushOutcome::Failed);
                }
                Ok((events, queue_ids, counter_ids))
            }
        })
        .await;
        let (events, queue_ids, counter_ids) = match prepared {
            Some(Ok(batch)) => batch,
            Some(Err(outcome)) => return outcome,
            None => return FlushOutcome::Failed,
        };
        match self.transport.post(endpoint, json!({ "events": events.into_iter().map(to_wire).collect::<Vec<_>>() })).await {
            Ok(outcome) if (200..300).contains(&outcome.status) => {
                let sent = queue_ids.len() + counter_ids.len();
                let _ = db_blocking(&self.db, move |db| {
                    let _ = db.delete_telemetry(&queue_ids);
                    let _ = db.delete_daily_counters(&counter_ids);
                })
                .await;
                FlushOutcome::Sent(sent)
            }
            Ok(PostOutcome { status: 429, retry_after }) => {
                FlushOutcome::RetryAfter(retry_after.unwrap_or(BACKOFF_FIRST).min(RETRY_AFTER_MAX))
            }
            Ok(outcome) => {
                tracing::debug!(status = outcome.status, "diagnostics batch refused");
                FlushOutcome::Failed
            }
            Err(error) => {
                tracing::debug!(%error, "diagnostics endpoint unreachable");
                FlushOutcome::Failed
            }
        }
    }

    /// One report per request, oldest first. A 429 or a failure stops the round and keeps the
    /// rest; a report the server refuses as malformed or too large (400, 413, 422) can never
    /// be sent, so it is dropped rather than block the queue.
    async fn flush_diagnostics(&self) -> FlushOutcome {
        let Some(endpoint) = self.diagnostics_endpoint.as_deref() else {
            return FlushOutcome::NotAllowed;
        };
        let prepared = db_blocking(&self.db, |db| {
            let Ok(rows) = db.peek_diagnostics(MAX_DIAGNOSTICS_PER_FLUSH) else {
                return Err(FlushOutcome::Failed);
            };
            let mut reports = Vec::with_capacity(rows.len());
            for row in rows {
                match serde_json::from_str::<Value>(&row.payload_json) {
                    Ok(report) => reports.push((row.id, report)),
                    Err(_) => {
                        let _ = db.delete_diagnostic(row.id);
                    }
                }
            }
            Ok(reports)
        })
        .await;
        let reports = match prepared {
            Some(Ok(reports)) => reports,
            Some(Err(outcome)) => return outcome,
            None => return FlushOutcome::Failed,
        };
        let mut sent = 0;
        for (id, report) in reports {
            match self.transport.post(endpoint, to_wire(report)).await {
                Ok(outcome) if (200..300).contains(&outcome.status) => {
                    let _ = db_blocking(&self.db, move |db| db.delete_diagnostic(id)).await;
                    sent += 1;
                }
                Ok(PostOutcome { status: 429, retry_after }) => {
                    return FlushOutcome::RetryAfter(retry_after.unwrap_or(BACKOFF_FIRST).min(RETRY_AFTER_MAX));
                }
                Ok(PostOutcome { status: 400 | 413 | 422, .. }) => {
                    tracing::debug!("a diagnostic report was refused as malformed; dropping it");
                    let _ = db_blocking(&self.db, move |db| db.delete_diagnostic(id)).await;
                }
                Ok(outcome) => {
                    tracing::debug!(status = outcome.status, "diagnostic report refused");
                    return FlushOutcome::Failed;
                }
                Err(error) => {
                    tracing::debug!(%error, "diagnostics endpoint unreachable");
                    return FlushOutcome::Failed;
                }
            }
        }
        if sent > 0 {
            FlushOutcome::Sent(sent)
        } else {
            FlushOutcome::Empty
        }
    }

    /// The learner turned sharing off: nothing already waiting may leave later.
    pub async fn forget_pending(&self) {
        let _ = db_blocking(&self.db, |db| {
            let _ = db.clear_telemetry();
            let _ = db.clear_diagnostics();
        })
        .await;
    }

    /// Ship forever: a random 5-45 s after launch, then whenever there is something to send.
    pub async fn run(self, hardware: impl Fn() -> Option<Map<String, Value>> + Send + 'static) {
        let jitter = Duration::from_secs(rand::thread_rng().gen_range(5..=45));
        self.run_with_initial_delay(jitter, hardware).await;
    }

    async fn run_with_initial_delay(
        &self,
        initial_delay: Duration,
        hardware: impl Fn() -> Option<Map<String, Value>> + Send + 'static,
    ) {
        if !initial_delay.is_zero() {
            tokio::select! {
                _ = tokio::time::sleep(initial_delay) => {}
                _ = self.wakeup.notified() => {}
            }
        }
        let mut backoff = BACKOFF_FIRST;
        loop {
            if let Some(snapshot) = hardware() {
                self.record_hardware(snapshot, now_secs()).await;
            }
            let (wait, wakeable) = match self.flush_once().await {
                FlushOutcome::Sent(_) => {
                    backoff = BACKOFF_FIRST;
                    let (reports, events) = db_blocking(&self.db, |db| {
                        (
                            db.diagnostics_len().unwrap_or(0),
                            db.telemetry_queue_len().unwrap_or(0) + db.daily_counters_len().unwrap_or(0),
                        )
                    })
                    .await
                    .unwrap_or((0, 0));
                    if reports > 0 {
                        // Reports go one per request, and the server allows 6 a minute.
                        (Duration::from_secs(60), false)
                    } else if events > 0 {
                        (Duration::from_secs(2), false)
                    } else {
                        (IDLE_INTERVAL, true)
                    }
                }
                FlushOutcome::NotAllowed | FlushOutcome::Empty => (IDLE_INTERVAL, true),
                FlushOutcome::RetryAfter(wait) => (wait.max(Duration::from_secs(1)), false),
                FlushOutcome::Failed => {
                    let wait = backoff + Duration::from_secs(rand::thread_rng().gen_range(0..=15));
                    backoff = (backoff * 2).min(BACKOFF_MAX);
                    (wait, false)
                }
            };
            if wakeable {
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = self.wakeup.notified() => {}
                }
            } else {
                tokio::time::sleep(wait).await;
            }
        }
    }

    /* ---- events ---- */

    /// The anonymous install id: a random UUID v4 minted once, never derived from the Mac.
    pub fn install_id(&self) -> Option<String> {
        if let Some(id) = self
            .db
            .get_setting(SETTING_INSTALL_ID)
            .ok()
            .flatten()
            .and_then(|v| v.as_str().map(str::to_string))
        {
            return Some(id);
        }
        let id = uuid::Uuid::new_v4().to_string();
        self.db.set_setting(SETTING_INSTALL_ID, &Value::String(id.clone())).ok()?;
        Some(id)
    }

    /// Queue the hardware snapshot once a day, or sooner when the app, engine or model changes.
    /// Returns whether it was queued.
    pub async fn record_hardware(&self, snapshot: Map<String, Value>, now: i64) -> bool {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.record_hardware_sync(snapshot, now))
            .await
            .unwrap_or(false)
    }

    fn record_hardware_sync(&self, snapshot: Map<String, Value>, now: i64) -> bool {
        // Without consent nothing is queued, and no install id is ever minted.
        if !Consent::read(&self.db).enabled {
            return false;
        }
        let signature = ["app_version", "local_engine_version", "model_family", "model_quant"]
            .iter()
            .map(|k| snapshot.get(*k).and_then(Value::as_str).unwrap_or(""))
            .collect::<Vec<_>>()
            .join("|");
        let setting = |key| self.db.get_setting(key).ok().flatten();
        let last_ts = setting(SETTING_LAST_HW_TS).and_then(|v| v.as_i64());
        let last_sig = setting(SETTING_LAST_HW_SIG).and_then(|v| v.as_str().map(str::to_string));
        let fresh = last_ts.is_some_and(|ts| now - ts < HARDWARE_EVERY_SECS && ts <= now);
        if fresh && last_sig.as_deref() == Some(signature.as_str()) {
            return false;
        }
        if !self.record(Source::Hardware, snapshot) {
            return false;
        }
        let _ = self.db.set_setting(SETTING_LAST_HW_TS, &json!(now));
        let _ = self.db.set_setting(SETTING_LAST_HW_SIG, &Value::String(signature));
        true
    }

    fn enqueue_off_worker(&self, work: impl FnOnce(Self) + Send + 'static) {
        let this = self.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(move || work(this));
        } else {
            work(this);
        }
    }

    pub fn record_inference(&self, model_id: &str, thinking: bool, sample: &InferenceSample) {
        let model_id = model_id.to_string();
        let sample = sample.clone();
        self.enqueue_off_worker(move |this| this.record_inference_sync(&model_id, thinking, &sample));
    }

    fn record_inference_sync(&self, model_id: &str, thinking: bool, sample: &InferenceSample) {
        let mut raw = model_fields(model_id);
        raw.insert("thinking_enabled".into(), thinking.into());
        let finish = match sample.finish_reason.as_deref() {
            Some(reason @ ("stop" | "length" | "tool_calls")) => reason,
            Some(_) => "error",
            None => "stop",
        };
        raw.insert("finish_reason".into(), finish.into());
        raw.insert("tool_calls".into(), sample.tool_calls.into());
        raw.insert("total_ms".into(), sample.timing.total_ms.into());
        if let Some(ms) = sample.timing.ttft_ms {
            raw.insert("ttft_ms".into(), ms.into());
        }
        if let Some(ms) = sample.timing.first_visible_ms {
            raw.insert("first_visible_ms".into(), ms.into());
        }
        if let Some(usage) = &sample.usage {
            let mut put = |key: &str, value: Option<Value>| {
                if let Some(value) = value {
                    raw.insert(key.into(), value);
                }
            };
            put("prompt_tokens", usage.prompt_tokens.map(Value::from));
            put("completion_tokens", usage.completion_tokens.map(Value::from));
            put("cached_tokens", usage.cached_tokens().map(Value::from));
            if let (Some(cached), Some(prompt)) = (usage.cached_tokens(), usage.prompt_tokens.filter(|p| *p > 0)) {
                put("cache_hit_ratio", Some(json!(cached as f64 / prompt as f64)));
            }
            put("model_load_ms", usage.model_load_duration.map(|s| json!((s * 1000.0).round())));
            put("prompt_tok_s", usage.prompt_tokens_per_second.map(Value::from));
            put("decode_tok_s", usage.generation_tokens_per_second.map(Value::from));
        }
        if let Some(pressure) = local_engine::hardware::memory_pressure() {
            raw.insert("memory_pressure".into(), pressure.into());
        }
        self.record(Source::Inference, raw);
    }

    pub async fn record_error_async(&self, category: &str, extra: Map<String, Value>) {
        let this = self.clone();
        let category = category.to_string();
        let _ = tokio::task::spawn_blocking(move || this.record_error(&category, extra)).await;
    }

    pub fn record_error(&self, category: &str, extra: Map<String, Value>) {
        let mut raw = extra;
        raw.insert("category".into(), category.into());
        raw.insert("app_version".into(), app_version().into());
        if let Some(version) = self.local_engine_version() {
            raw.insert("local_engine_version".into(), version.into());
        }
        self.record(Source::Error, raw);
    }

    pub fn record_local_engine_fault(&self, fault: LocalEngineFault) {
        self.enqueue_off_worker(move |this| this.record_local_engine_fault_sync(fault));
    }

    fn record_local_engine_fault_sync(&self, fault: LocalEngineFault) {
        let mut extra = Map::new();
        let category = match fault {
            LocalEngineFault::CrashExit { exit_code, signal, uptime_s, .. } => {
                for (key, value) in [
                    ("exit_code", exit_code.map(i64::from)),
                    ("signal", signal.map(i64::from)),
                    ("uptime_s", uptime_s.map(|s| i64::try_from(s).unwrap_or(i64::MAX))),
                ] {
                    if let Some(value) = value {
                        extra.insert(key.into(), value.into());
                    }
                }
                "local_engine_crash_exit"
            }
            LocalEngineFault::GpuHang { uptime_s, .. } => {
                if let Some(uptime_s) = uptime_s.and_then(|s| i64::try_from(s).ok()) {
                    extra.insert("uptime_s".into(), uptime_s.into());
                }
                "local_engine_gpu_hang"
            }
            LocalEngineFault::StartupTimeout => "local_engine_startup_timeout",
            LocalEngineFault::Oom507 => {
                extra.insert("http_status".into(), 507.into());
                "local_engine_oom_507"
            }
            LocalEngineFault::Auth401 => {
                extra.insert("http_status".into(), 401.into());
                "local_engine_auth_401"
            }
            LocalEngineFault::Http(status) => {
                extra.insert("http_status".into(), status.into());
                "local_engine_http_error"
            }
            LocalEngineFault::SelfHealed { attempt } => {
                extra.insert("attempt".into(), attempt.into());
                "local_engine_self_healed"
            }
            LocalEngineFault::HealCircuitOpen { restarts } => {
                extra.insert("restarts".into(), restarts.into());
                "local_engine_heal_circuit_open"
            }
        };
        self.record_error(category, extra);
    }

    pub fn record_turn_fault(&self, fault: TurnFault, turn_index: usize) {
        self.enqueue_off_worker(move |this| this.record_turn_fault_sync(fault, turn_index));
    }

    fn record_turn_fault_sync(&self, fault: TurnFault, turn_index: usize) {
        let mut extra = Map::new();
        extra.insert("turn_index".into(), turn_index.into());
        let category = match fault {
            TurnFault::Stream { http_status: Some(status) } => {
                extra.insert("http_status".into(), status.into());
                match status {
                    507 => "local_engine_oom_507",
                    401 | 403 => "local_engine_auth_401",
                    _ => "local_engine_http_error",
                }
            }
            TurnFault::Stream { http_status: None } => "tutor_stream_error",
            TurnFault::MalformedToolJson => "tutor_tool_malformed_json",
            TurnFault::MaxTurns => "tutor_max_turns",
        };
        self.record_error(category, extra);
    }

    /// From the explainer stage: numbers and enums only, validated again here. `sanitizer` is
    /// what sanitizing model-authored HTML did: how many external references it stripped, and
    /// whether the HTML was refused as unrenderable.
    pub fn record_explainer(
        &self,
        kind: ExplainerKind,
        render_ms: Option<u64>,
        kit_fault_kind: Option<&str>,
        locale: Option<&str>,
        sanitizer: Option<(usize, bool)>,
    ) {
        let kit_fault_kind = kit_fault_kind.map(str::to_string);
        let locale = locale.map(str::to_string);
        self.enqueue_off_worker(move |this| {
            this.record_explainer_sync(
                kind,
                render_ms,
                kit_fault_kind.as_deref(),
                locale.as_deref(),
                sanitizer,
            );
        });
    }

    pub async fn record_explainer_async(
        &self,
        kind: ExplainerKind,
        render_ms: Option<u64>,
        kit_fault_kind: Option<&str>,
        locale: Option<&str>,
        sanitizer: Option<(usize, bool)>,
    ) {
        let this = self.clone();
        let kit_fault_kind = kit_fault_kind.map(str::to_string);
        let locale = locale.map(str::to_string);
        let _ = tokio::task::spawn_blocking(move || {
            this.record_explainer_sync(
                kind,
                render_ms,
                kit_fault_kind.as_deref(),
                locale.as_deref(),
                sanitizer,
            );
        })
        .await;
    }

    fn record_explainer_sync(
        &self,
        kind: ExplainerKind,
        render_ms: Option<u64>,
        kit_fault_kind: Option<&str>,
        locale: Option<&str>,
        sanitizer: Option<(usize, bool)>,
    ) {
        let mut raw = Map::new();
        raw.insert("explainer_kind".into(), kind.as_str().into());
        raw.insert("app_version".into(), app_version().into());
        if let Some((stripped, rejected)) = sanitizer {
            raw.insert("sanitizer_stripped_count".into(), stripped.into());
            raw.insert("sanitizer_rejected".into(), rejected.into());
        }
        if let Some(ms) = render_ms {
            raw.insert("render_ms".into(), ms.into());
        }
        if let Some(kind) = kit_fault_kind {
            raw.insert("kit_fault_kind".into(), kind.into());
        }
        if let Some(locale) = locale {
            raw.insert("locale".into(), locale.into());
        }
        self.record(Source::Explainer, raw);
    }

    pub async fn record_update_async(
        &self,
        to_version: Option<&str>,
        source_kind: &str,
        outcome: &str,
        error_code: Option<&str>,
    ) {
        let this = self.clone();
        let to_version = to_version.map(str::to_string);
        let source_kind = source_kind.to_string();
        let outcome = outcome.to_string();
        let error_code = error_code.map(str::to_string);
        let _ = tokio::task::spawn_blocking(move || {
            this.record_update(
                to_version.as_deref(),
                &source_kind,
                &outcome,
                error_code.as_deref(),
            );
        })
        .await;
    }

    pub fn record_update(&self, to_version: Option<&str>, source_kind: &str, outcome: &str, error_code: Option<&str>) {
        let mut raw = Map::new();
        raw.insert("from_version".into(), app_version().into());
        raw.insert("source_kind".into(), source_kind.into());
        raw.insert("outcome".into(), outcome.into());
        if let Some(version) = to_version {
            raw.insert("to_version".into(), version.into());
        }
        if let Some(code) = error_code {
            raw.insert("error_code".into(), code.into());
        }
        self.record(Source::Update, raw);
    }

    pub fn enqueue_guard(&self, model_id: &str, event: GuardBlockEvent) {
        let model_id = model_id.to_string();
        self.enqueue_off_worker(move |this| {
            let _ = this.record_guard(&model_id, event);
        });
    }

    pub fn record_guard(&self, model_id: &str, event: GuardBlockEvent) -> bool {
        let mut raw = if model_id.trim().is_empty() {
            Map::new()
        } else {
            model_fields(model_id)
        };
        raw.insert("guard".into(), "answer_leak".into());
        raw.insert("answer_source".into(), event.answer_source.into());
        raw.insert("action".into(), "rewritten".into());
        raw.insert("attempt_rung".into(), (event.attempt_rung.max(1) as i64).into());
        raw.insert(
            "explicit_solution_request".into(),
            event.explicit_solution_request.into(),
        );
        raw.insert("app_version".into(), app_version().into());
        self.record_counter(Source::Guard, raw, None)
    }

    /// Count one completed study session (`review_round`, `quiz`, `practice_exam`, `teach_back`)
    /// into the lossless daily counter ledger, deduped on `session_id` when provided.
    pub fn record_study(&self, session_kind: &str, session_id: Option<&str>) -> bool {
        let mut raw = Map::new();
        raw.insert("session_kind".into(), session_kind.into());
        raw.insert("app_version".into(), app_version().into());
        self.record_counter(Source::Study, raw, session_id)
    }

    /* ---- crash and error reports ---- */

    /// Queue a crash or error report, if the learner consented: `summary` and the newest
    /// [`DIAGNOSTIC_LOG_LINES`] of `log_lines` are scrubbed, and the report carries only the
    /// install id, versions and coarse host facts besides. An unknown kind or category is
    /// dropped. Returns whether it was queued.
    pub async fn record_diagnostic_async(
        &self,
        kind: &str,
        category: &str,
        summary: &str,
        log_lines: &[String],
        uptime_s: Option<u64>,
    ) -> bool {
        let this = self.clone();
        let kind = kind.to_string();
        let category = category.to_string();
        let summary = summary.to_string();
        let log_lines = log_lines.to_vec();
        tokio::task::spawn_blocking(move || {
            this.record_diagnostic(&kind, &category, &summary, &log_lines, uptime_s)
        })
        .await
        .unwrap_or(false)
    }

    pub fn record_diagnostic(
        &self,
        kind: &str,
        category: &str,
        summary: &str,
        log_lines: &[String],
        uptime_s: Option<u64>,
    ) -> bool {
        if !Consent::read(&self.db).enabled {
            return false;
        }
        let Some(report) = self.diagnostic_report(kind, category, summary, log_lines, uptime_s) else {
            return false;
        };
        match self.db.enqueue_diagnostic(&Value::Object(report).to_string(), now_secs()) {
            Ok(_) => {
                self.wake();
                true
            }
            Err(error) => {
                tracing::debug!(%error, "could not queue a diagnostic report");
                false
            }
        }
    }

    fn diagnostic_report(
        &self,
        kind: &str,
        category: &str,
        summary: &str,
        log_lines: &[String],
        uptime_s: Option<u64>,
    ) -> Option<Map<String, Value>> {
        if !DIAGNOSTIC_KINDS.contains(&kind) || !ERROR_CATEGORIES.contains(&category) {
            return None;
        }
        let install_id = self.install_id()?;
        let summary = match scrub_diagnostic_line(summary) {
            s if s.is_empty() => category.to_string(),
            s => s,
        };
        let lines: Vec<Value> = log_lines[log_lines.len().saturating_sub(DIAGNOSTIC_LOG_LINES)..]
            .iter()
            .map(|line| scrub_diagnostic_line(line))
            .filter(|line| !line.is_empty())
            .map(Value::from)
            .collect();
        let host = self.host.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let mut report = Map::new();
        report.insert("install_id".into(), install_id.into());
        report.insert("kind".into(), kind.into());
        report.insert("category".into(), category.into());
        report.insert("summary".into(), summary.into());
        report.insert("log_lines".into(), lines.into());
        // Optional facts pass the same checks as events, so the server never refuses a report
        // over a malformed version or chip name.
        let optional = [
            ("app_version", Rule::Version, Some(Value::from(app_version()))),
            ("local_engine_version", Rule::Version, self.local_engine_version().map(Value::from)),
            ("chip_model", Rule::Chip, host.chip_model.map(Value::from)),
            ("ram_tier", Rule::Token, host.ram_tier.map(Value::from)),
            ("macos_major", Rule::Int(0, 99), host.macos_major.map(Value::from)),
            ("uptime_s", Rule::Int(0, 31_536_000), uptime_s.map(Value::from)),
        ];
        for (key, rule, value) in optional {
            if let Some(value) = value.as_ref().and_then(|v| check(rule, v)) {
                report.insert(key.into(), value);
            }
        }
        Some(report)
    }

    /// Tell the brand's server, if it has one and the person turned reports on, how the engine
    /// went down: the kind of end and the kind of Mac. No log, no path, no model. `false` when
    /// this is not such a crash, or there is no such server, and nothing was done.
    pub fn send_engine_crash(&self, fault: LocalEngineFault, hardware: &HardwareProfile) -> bool {
        let crash = matches!(fault, LocalEngineFault::CrashExit { .. } | LocalEngineFault::GpuHang { .. });
        if protocol::product::API_BASE.is_empty() || !crash {
            return false;
        }
        let hardware = hardware.clone();
        let engine_version = self.local_engine_version();
        let this = self.clone();
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return false;
        };
        handle.spawn(async move {
            let report = tokio::task::spawn_blocking(move || {
                let consent = Consent::read(&this.db);
                let chip = chip_and_cores().0.as_deref();
                let base = protocol::product::API_BASE;
                engine_crash(base, consent, fault, &hardware, chip, engine_version.as_deref()).map(|r| (this.transport.clone(), r))
            });
            if let Ok(Some((transport, (url, body)))) = report.await {
                match transport.post(&url, body).await {
                    Ok(outcome) if (200..300).contains(&outcome.status) => {}
                    Ok(outcome) => tracing::info!(status = outcome.status, "engine crash report not accepted"),
                    Err(error) => tracing::info!(%error, "engine crash report not sent"),
                }
            }
        });
        true
    }

    /// A local engine crash, startup timeout or out-of-memory, with the newest engine log lines.
    /// Other faults are ordinary error events only.
    pub fn record_local_engine_crash_report(&self, fault: LocalEngineFault, log_lines: &[String]) -> bool {
        let (category, summary, uptime_s) = match fault {
            LocalEngineFault::GpuHang { uptime_s, .. } => {
                ("local_engine_gpu_hang", concat!(protocol::brand_display!(), " Engine stopped: the GPU no longer answered").into(), uptime_s)
            }
            LocalEngineFault::CrashExit { exit_code, signal, uptime_s, .. } => {
                let how = match (exit_code, signal) {
                    (_, Some(signal)) => format!("signal {signal}"),
                    (Some(code), None) => format!("exit code {code}"),
                    (None, None) => "an unknown status".into(),
                };
                ("local_engine_crash_exit", format!("{} Engine exited with {how}", protocol::brand::DISPLAY), uptime_s)
            }
            LocalEngineFault::StartupTimeout => {
                ("local_engine_startup_timeout", concat!(protocol::brand_display!(), " Engine did not answer before the startup deadline").into(), None)
            }
            LocalEngineFault::Oom507 => ("local_engine_oom_507", concat!(protocol::brand_display!(), " Engine ran out of memory loading a model (HTTP 507)").into(), None),
            LocalEngineFault::Auth401
            | LocalEngineFault::Http(_)
            | LocalEngineFault::SelfHealed { .. }
            | LocalEngineFault::HealCircuitOpen { .. } => return false,
        };
        self.record_diagnostic("local_engine_crash", category, &summary, log_lines, uptime_s)
    }

    /// A JavaScript error from the app window: at most [`FRONTEND_ERRORS_PER_MINUTE`] a minute,
    /// queued as an `app.error` event and a scrubbed report. `category` is `frontend_error`
    /// unless the window names `kiosk_error`.
    pub async fn report_frontend_error_async(
        &self,
        category: Option<&str>,
        summary: &str,
        stack_frame: Option<&str>,
    ) -> bool {
        let this = self.clone();
        let category = category.map(str::to_string);
        let summary = summary.to_string();
        let stack_frame = stack_frame.map(str::to_string);
        tokio::task::spawn_blocking(move || {
            this.report_frontend_error(category.as_deref(), &summary, stack_frame.as_deref())
        })
        .await
        .unwrap_or(false)
    }

    pub fn report_frontend_error(&self, category: Option<&str>, summary: &str, stack_frame: Option<&str>) -> bool {
        if !Consent::read(&self.db).enabled || !self.take_frontend_slot(Instant::now()) {
            return false;
        }
        let category = match category {
            Some("kiosk_error") => "kiosk_error",
            _ => "frontend_error",
        };
        let uptime_s = self.started.elapsed().as_secs();
        let mut extra = Map::new();
        extra.insert("uptime_s".into(), uptime_s.into());
        self.record_error(category, extra);
        let lines: Vec<String> = stack_frame.map(str::to_string).into_iter().collect();
        self.record_diagnostic("frontend_error", category, summary, &lines, Some(uptime_s))
    }

    fn take_frontend_slot(&self, now: Instant) -> bool {
        let mut recent = self.frontend_errors.lock().unwrap_or_else(PoisonError::into_inner);
        while recent.front().is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60)) {
            recent.pop_front();
        }
        if recent.len() >= FRONTEND_ERRORS_PER_MINUTE {
            return false;
        }
        recent.push_back(now);
        true
    }

    /// Queue a `rust_panic` report: `location` is `file.rs:line`, and `summary` is scrubbed and cut.
    /// No log lines go with it. It is written from a helper thread, waited for at most
    /// [`PANIC_WRITE_TIMEOUT`]: the panicking thread may hold the database lock, and a crash must
    /// never become a hang.
    pub fn record_app_panic_report(&self, location: Option<&str>, summary: &str) {
        let message = scrub_panic_message(summary);
        let summary = match location {
            Some(at) => format!("panicked at {at}: {message}"),
            None => format!("panicked: {message}"),
        };
        let telemetry = self.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("didactum-panic-report".into())
            .spawn(move || {
                let uptime_s = telemetry.started.elapsed().as_secs();
                if telemetry.record_diagnostic("rust_panic", "rust_panic", &summary, &[], Some(uptime_s)) {
                    let mut extra = Map::new();
                    extra.insert("uptime_s".into(), uptime_s.into());
                    telemetry.record_error("rust_panic", extra);
                }
                let _ = done_tx.send(());
            });
        if spawned.is_ok() {
            let _ = done_rx.recv_timeout(PANIC_WRITE_TIMEOUT);
        }
    }

    /// A swap's outcome, reported by the build that started after it: `from` is the
    /// build it replaced, and `trigger` / `in_kiosk` say how and where it went in.
    pub fn record_update_outcome(&self, report: &UpdateOutcome<'_>) {
        let mut raw = Map::new();
        raw.insert("from_version".into(), report.from_version.into());
        raw.insert("source_kind".into(), report.source_kind.into());
        raw.insert("outcome".into(), report.outcome.into());
        if let Some(version) = report.to_version {
            raw.insert("to_version".into(), version.into());
        }
        if let Some(trigger) = report.trigger {
            raw.insert("trigger".into(), trigger.into());
        }
        if let Some(in_kiosk) = report.in_kiosk {
            raw.insert("in_kiosk".into(), in_kiosk.into());
        }
        self.record(Source::Update, raw);
    }
}

/// An event or report as the telemetry server names it. Its allowlist and tables call the local
/// engine `omlx`, and it drops names it does not know, so ours are translated as they leave. Rows
/// queued by releases through 1.6.0 already carry the server's names and pass unchanged.
fn to_wire(mut event: Value) -> Value {
    const OURS: &str = "local_engine_";
    const SERVERS: &str = "omlx_";
    let Some(map) = event.as_object_mut() else {
        return event;
    };
    for key in ["kind", "category"] {
        if let Some(name) = map.get(key).and_then(Value::as_str).and_then(|v| v.strip_prefix(OURS)) {
            let name = format!("{SERVERS}{name}");
            map.insert(key.into(), name.into());
        }
    }
    for field in ["version", "source"] {
        if let Some(value) = map.remove(&format!("{OURS}{field}")) {
            map.insert(format!("{SERVERS}{field}"), value);
        }
    }
    event
}

async fn db_blocking<T: Send + 'static>(
    db: &DidactumDb,
    f: impl FnOnce(DidactumDb) -> T + Send + 'static,
) -> Option<T> {
    let db = db.clone();
    tokio::task::spawn_blocking(move || f(db)).await.ok()
}

fn combine(events: FlushOutcome, diagnostics: FlushOutcome) -> FlushOutcome {
    use FlushOutcome::*;
    match (events, diagnostics) {
        (RetryAfter(a), RetryAfter(b)) => RetryAfter(a.max(b)),
        (RetryAfter(wait), _) | (_, RetryAfter(wait)) => RetryAfter(wait),
        (Failed, _) | (_, Failed) => Failed,
        (Sent(a), Sent(b)) => Sent(a + b),
        (Sent(n), _) | (_, Sent(n)) => Sent(n),
        (NotAllowed, NotAllowed) => NotAllowed,
        _ => Empty,
    }
}

/// [`scrub_diagnostic_line`], and for a panic also: a home folder is `<home>`, even one whose name
/// has spaces, and any long unbroken run, such as a key or an encoded payload, is gone.
fn scrub_panic_message(message: &str) -> String {
    static HOME_AND_BLOB: OnceLock<[Regex; 2]> = OnceLock::new();
    let [home, blob] = HOME_AND_BLOB.get_or_init(|| {
        [r#"/(?:Users|home)/(?:[^/\s:'"`\n]+(?: [^/\s:'"`\n]+)*/|[^/\s:'"`\n]+)"#, r"[A-Za-z0-9_+=.-]{40,}"]
            .map(|pattern| Regex::new(pattern).expect("panic pattern compiles"))
    });
    let text = home.replace_all(message, |c: &Captures| if c[0].ends_with('/') { "<home>/" } else { "<home>" });
    scrub_diagnostic_line(&blob.replace_all(&text, "[REDACTED]"))
}

/// What a panic may say of itself. A literal is part of the source. A message put together while
/// running can hold anything, a chat or a file's name included, so of those only the standard
/// library's own, which carry numbers alone, are kept.
fn panic_message(payload: &dyn std::any::Any) -> String {
    if let Some(literal) = payload.downcast_ref::<&'static str>() {
        return (*literal).to_string();
    }
    static NUMBERS_ONLY: OnceLock<Regex> = OnceLock::new();
    let numbers_only = NUMBERS_ONLY.get_or_init(|| {
        Regex::new(concat!(
            r"^(?:index out of bounds: the len is \d+ but the index is \d+",
            r"|range (?:start|end) index \d+ out of range for slice of length \d+",
            r"|slice index starts at \d+ but ends at \d+",
            r"|called `Result::unwrap\(\)` on an `Err` value)",
        ))
        .expect("panic shape compiles")
    });
    payload
        .downcast_ref::<String>()
        .and_then(|text| numbers_only.find(text))
        .map_or("message withheld", |found| found.as_str())
        .to_string()
}

/// Record every Rust panic as a `rust_panic` report (`file.rs:line` and [`panic_message`]) in
/// SQLite before the process dies, so it ships on the next online launch; then hand over to the
/// hook that was installed before.
pub fn install_panic_hook(telemetry: Telemetry) {
    let previous = std::panic::take_hook();
    let busy = AtomicBool::new(false);
    std::panic::set_hook(Box::new(move |info| {
        // A panic while reporting a panic only chains.
        if !busy.swap(true, Ordering::SeqCst) {
            let location = info.location().map(|at| {
                let file = at.file().rsplit(['/', '\\']).next().unwrap_or_default();
                format!("{file}:{}", at.line())
            });
            telemetry.record_app_panic_report(location.as_deref(), &panic_message(info.payload()));
            busy.store(false, Ordering::SeqCst);
        }
        previous(info);
    }));
}

/// See [`Telemetry::record_update_outcome`].
#[derive(Debug, Clone, Copy)]
pub struct UpdateOutcome<'a> {
    pub from_version: &'a str,
    pub to_version: Option<&'a str>,
    pub source_kind: &'a str,
    pub outcome: &'a str,
    pub trigger: Option<&'a str>,
    pub in_kiosk: Option<bool>,
}

/* ---------------- facts ---------------- */

pub fn app_version() -> &'static str {
    crate::updater::current_version()
}

/// `model_family` and `model_quant` for a model id; the id itself is never sent.
pub fn model_fields(model_id: &str) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("model_family".into(), local_engine::model_family(model_id).into());
    out.insert("model_quant".into(), model_quant(model_id).into());
    out
}

/// The quantization named in a model id (`4bit`, `bf16`, `mxfp4`...), or `unknown`.
pub fn model_quant(model_id: &str) -> &'static str {
    const KNOWN: &[&str] = &[
        "mxfp4", "nvfp4", "bf16", "fp16", "fp8", "8bit", "6bit", "5bit", "4bit", "3bit", "2bit",
        "q8", "q6", "q5", "q4", "q3",
    ];
    let lower = model_id.to_ascii_lowercase();
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find_map(|part| KNOWN.iter().find(|k| **k == part).copied())
        .unwrap_or("unknown")
}

/// Where the update came from, as a kind: never the path or URL.
pub fn update_source_kind(setting: Option<&str>) -> &'static str {
    match setting.map(crate::updater::parse_location) {
        None => "github",
        Some(Ok(crate::updater::Location::Path(_))) => "local_dir",
        Some(Ok(crate::updater::Location::Url(url))) if url.contains("github") => "github",
        Some(_) => "lan_http",
    }
}

/// A local engine install source reduced to a token; discovered servers describe themselves in prose.
pub fn local_engine_source_token(source: Option<&str>) -> Option<&'static str> {
    Some(match source? {
        "external" => "external",
        s if s.contains("router") => "router",
        _ => "discovered",
    })
}

/// Where an engine crash is reported and what is said, or `None` when it must stay here. The
/// signature carries the signal by name: servers group crashes with the numbers left out.
fn engine_crash(
    api_base: &str,
    consent: Consent,
    fault: LocalEngineFault,
    hardware: &HardwareProfile,
    chip: Option<&str>,
    engine_version: Option<&str>,
) -> Option<(String, Value)> {
    let base = api_base.trim_end_matches('/');
    if base.is_empty() || !consent.may_send() {
        return None;
    }
    let (how, safe_mode) = match fault {
        LocalEngineFault::GpuHang { safe_mode, .. } => ("signal=GPU_HANG exit_code=none".to_string(), safe_mode),
        // It ended cleanly: nothing crashed.
        LocalEngineFault::CrashExit { exit_code: Some(0), .. } => return None,
        LocalEngineFault::CrashExit { exit_code, signal, safe_mode, .. } => {
            let signal = match signal {
                Some(4) => "SIGILL".into(),
                Some(5) => "SIGTRAP".into(),
                Some(6) => "SIGABRT".into(),
                Some(9) => "SIGKILL".into(),
                Some(10) => "SIGBUS".into(),
                Some(11) => "SIGSEGV".into(),
                Some(15) => "SIGTERM".into(),
                Some(other) => other.to_string(),
                None => "none".to_string(),
            };
            let code = exit_code.map_or("none".into(), |code| code.to_string());
            (format!("signal={signal} exit_code={code}"), safe_mode)
        }
        _ => return None,
    };
    let mut body = json!({
        "app_version": app_version(),
        "channel": crate::updater::compiled_channel().as_str(),
        "os_version": hardware.macos_version,
        "chip_id": chip?,
        "ram_gb": hardware.total_ram_gb.round() as u32,
        "panic_signature": format!("engine exit {how} safe_mode={safe_mode}"),
        "backtrace_hashes": [],
    });
    if let Some(version) = engine_version {
        body["engine_version"] = version.into();
    }
    Some((format!("{base}/v1/telemetry/crash"), body))
}

/// The chip name and GPU core count: fixed for the life of the process, and `ioreg` is not free,
/// so probed once.
pub(crate) fn chip_and_cores() -> &'static (Option<String>, Option<u64>) {
    static CHIP: OnceLock<(Option<String>, Option<u64>)> = OnceLock::new();
    CHIP.get_or_init(|| (local_engine::hardware::chip_model(), local_engine::hardware::gpu_core_count()))
}

/// The hardware snapshot: chip, cores, memory, disk, versions and the active model's kind.
pub fn hardware_snapshot(
    hardware: &HardwareProfile,
    local_engine_version: Option<&str>,
    local_engine_source: Option<&str>,
    active_model: Option<&str>,
) -> Map<String, Value> {
    let mut raw = Map::new();
    let mut put = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            raw.insert(key.into(), value);
        }
    };
    let (chip, cores) = chip_and_cores();
    put("chip_model", chip.clone().map(Value::from));
    put("gpu_cores", cores.map(Value::from));
    put("ram_gb", Some(json!(hardware.total_ram_gb.round())));
    put("ram_tier", Some(hardware.tier.clone().into()));
    put("wired_limit_mb", local_engine::hardware::wired_limit_mb().map(Value::from));
    put("free_disk_gb", Some(json!(hardware.free_disk_gb.round())));
    put("macos_major", local_engine::hardware::macos_major_version().map(Value::from));
    put("swap_used_mb", local_engine::hardware::swap_used_mb().map(Value::from));
    put("thermal_state", local_engine::hardware::thermal_state().map(Value::from));
    put("low_power_mode", local_engine::hardware::low_power_mode().map(Value::from));
    put("app_version", Some(app_version().into()));
    put("local_engine_version", local_engine_version.map(Value::from));
    put("local_engine_source", local_engine_source_token(local_engine_source).map(Value::from));
    if let Some(model) = active_model {
        for (key, value) in model_fields(model) {
            raw.insert(key, value);
        }
    }
    raw
}

/// `(year, month, day)` in UTC (proleptic Gregorian).
fn utc_ymd(secs: i64) -> (i64, i64, i64) {
    let days = secs.div_euclid(86_400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// `2026-12-05`, from Unix seconds (UTC).
pub fn utc_day(secs: i64) -> String {
    let (year, month, day) = utc_ymd(secs);
    format!("{year:04}-{month:02}-{day:02}")
}

/// `2026-12-05T17:21:00Z`, from Unix seconds (UTC, proleptic Gregorian).
pub fn iso8601(secs: i64) -> String {
    let (year, month, day) = utc_ymd(secs);
    let rem = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Answers every POST with `status` (and `retry_after`), counting calls.
    struct Fake {
        calls: AtomicUsize,
        status: u16,
        retry_after: Option<Duration>,
        last_body: Mutex<Option<Value>>,
        bodies: Mutex<Vec<Value>>,
        urls: Mutex<Vec<String>>,
        posted: Notify,
    }

    impl Fake {
        fn answering(status: u16, retry_after: Option<Duration>) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                status,
                retry_after,
                last_body: Mutex::new(None),
                bodies: Mutex::new(Vec::new()),
                urls: Mutex::new(Vec::new()),
                posted: Notify::new(),
            })
        }
        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl Transport for Fake {
        fn post<'a>(&'a self, url: &'a str, body: Value) -> BoxFuture<'a, Result<PostOutcome, String>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.urls.lock().unwrap().push(url.to_string());
            self.bodies.lock().unwrap().push(body.clone());
            *self.last_body.lock().unwrap() = Some(body);
            self.posted.notify_one();
            let outcome = PostOutcome { status: self.status, retry_after: self.retry_after };
            Box::pin(async move { Ok(outcome) })
        }
    }

    fn setup(enabled: bool, offline: bool, fake: &Arc<Fake>) -> Telemetry {
        let db = DidactumDb::open_in_memory().unwrap();
        db.set_setting("telemetry_enabled", &Value::Bool(enabled)).unwrap();
        db.set_setting("offline_mode", &Value::Bool(offline)).unwrap();
        let transport: Arc<dyn Transport> = fake.clone();
        Telemetry::with_transport(db, Some("https://example.invalid/events".into()), transport)
    }

    fn error_event() -> Map<String, Value> {
        json!({ "category": "db_error" }).as_object().unwrap().clone()
    }

    #[tokio::test]
    async fn strict_offline_mode_never_makes_a_request() {
        let fake = Fake::answering(204, None);
        let telemetry = setup(true, true, &fake);
        assert!(telemetry.record(Source::Error, error_event()), "queued while offline");
        assert_eq!(telemetry.flush_once().await, FlushOutcome::NotAllowed);
        assert_eq!(fake.calls(), 0);
        assert_eq!(telemetry.db.telemetry_queue_len().unwrap(), 1, "kept for later");
    }

    #[tokio::test]
    async fn without_consent_nothing_is_queued_or_sent() {
        let fake = Fake::answering(204, None);
        let telemetry = setup(false, false, &fake);
        assert!(!telemetry.record(Source::Error, error_event()));
        assert!(!telemetry.record_hardware(error_event(), 1_000).await);
        assert_eq!(telemetry.db.telemetry_queue_len().unwrap(), 0);
        assert_eq!(telemetry.db.get_setting(SETTING_INSTALL_ID).unwrap(), None, "no id minted");
        assert_eq!(telemetry.flush_once().await, FlushOutcome::NotAllowed);
        assert_eq!(fake.calls(), 0);
    }

    #[tokio::test]
    async fn a_429_keeps_the_rows_and_honours_retry_after_and_a_2xx_deletes_them() {
        let limited = Fake::answering(429, Some(Duration::from_secs(42)));
        let telemetry = setup(true, false, &limited);
        for _ in 0..25 {
            telemetry.record(Source::Error, error_event());
        }
        assert_eq!(telemetry.flush_once().await, FlushOutcome::RetryAfter(Duration::from_secs(42)));
        assert_eq!(telemetry.db.telemetry_queue_len().unwrap(), 25);

        let ok = Fake::answering(204, None);
        let transport: Arc<dyn Transport> = ok.clone();
        let telemetry = Telemetry::with_transport(telemetry.db.clone(), telemetry.endpoint.clone(), transport);
        assert_eq!(telemetry.flush_once().await, FlushOutcome::Sent(MAX_BATCH_EVENTS));
        let body = ok.last_body.lock().unwrap().clone().unwrap();
        assert!(body.to_string().len() <= MAX_BATCH_BYTES);
        let first = &body["events"][0];
        assert_eq!((first["type"].as_str(), first["property"].as_str()), (Some("app.error"), Some(PROPERTY)));
        assert_eq!(telemetry.db.telemetry_queue_len().unwrap(), 5);

        let down = Fake::answering(503, None);
        let transport: Arc<dyn Transport> = down.clone();
        let telemetry = Telemetry::with_transport(telemetry.db.clone(), telemetry.endpoint.clone(), transport);
        assert_eq!(telemetry.flush_once().await, FlushOutcome::Failed);
        assert_eq!(telemetry.db.telemetry_queue_len().unwrap(), 5);
    }

    #[test]
    fn the_sanitizer_never_emits_text_paths_or_unknown_keys() {
        let raw = json!({
            "category": "tutor_stream_error",
            "message": "my essay about grandma",
            "prompt": "what is 2+2",
            "path": "/private/var/folders/x/notes.pdf",
            "email": "someone@example.com",
            "http_status": 9999,
            "turn_index": "3",
            "app_version": "1.0 beta with spaces",
            "local_engine_version": "0.8.1",
        });
        let out = sanitize(Source::Error, raw.as_object().unwrap()).unwrap();
        assert_eq!(
            Value::Object(out),
            json!({ "category": "tutor_stream_error", "http_status": 599, "local_engine_version": "0.8.1" })
        );
        // No known category: the event is dropped whole.
        let bogus = json!({ "category": "arbitrary text" });
        assert!(sanitize(Source::Error, bogus.as_object().unwrap()).is_none());

        let hw = json!({
            "chip_model": "Apple M3 Pro", "ram_tier": "Compact Tier", "model_family": "inkling",
            "local_engine_source": "running local server (127.0.0.1:8000)", "hostname": "someones-mac",
        });
        let out = sanitize(Source::Hardware, hw.as_object().unwrap()).unwrap();
        assert_eq!(Value::Object(out), json!({ "chip_model": "Apple M3 Pro", "model_family": "inkling" }));
        assert_eq!(local_engine_source_token(Some("running local server (127.0.0.1:8000)")), Some("discovered"));
    }

    #[tokio::test]
    async fn hardware_is_sent_once_a_day_unless_a_version_or_model_changes() {
        let fake = Fake::answering(204, None);
        let telemetry = setup(true, false, &fake);
        let snap = |model: &str| -> Map<String, Value> {
            json!({ "app_version": "0.1.0", "local_engine_version": "0.8.1", "model_family": "inkling", "model_quant": model })
                .as_object()
                .unwrap()
                .clone()
        };
        let day = HARDWARE_EVERY_SECS;
        assert!(telemetry.record_hardware(snap("4bit"), 1_000).await);
        assert!(!telemetry.record_hardware(snap("4bit"), 1_000 + day - 1).await);
        assert!(telemetry.record_hardware(snap("8bit"), 1_000 + day - 1).await, "model changed");
        assert!(!telemetry.record_hardware(snap("8bit"), 1_000 + day).await);
        assert!(telemetry.record_hardware(snap("8bit"), 1_000 + 2 * day).await, "a day later");
        assert_eq!(telemetry.db.telemetry_queue_len().unwrap(), 3);

        let row = &telemetry.db.peek_telemetry(1).unwrap()[0];
        let event: Value = serde_json::from_str(&row.payload_json).unwrap();
        let id = event["install_id"].as_str().unwrap();
        assert!(uuid::Uuid::parse_str(id).is_ok_and(|u| u.get_version_num() == 4));
    }

    #[test]
    fn model_ids_reduce_to_family_and_quant_and_timestamps_format() {
        assert_eq!(model_quant("mlx-community/Inkling-2-Mini-4bit"), "4bit");
        assert_eq!(model_quant("Qwen4-8B-MXFP4"), "mxfp4");
        assert_eq!(model_quant("my-model"), "unknown");
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(1_796_491_260), "2026-12-05T17:21:00Z");
    }

    /// Built at runtime so this file never holds a literal home path, address or token.
    fn home(name: &str) -> String {
        format!("/{}/{name}", ["Us", "ers"].concat())
    }

    fn report_rows(telemetry: &Telemetry) -> Vec<Value> {
        telemetry
            .db
            .peek_diagnostics(100)
            .unwrap()
            .iter()
            .map(|row| serde_json::from_str(&row.payload_json).unwrap())
            .collect()
    }

    #[test]
    fn the_scrubber_removes_paths_people_addresses_and_secrets() {
        let ghp = format!("{}_{}", "ghp", "A1b2C3d4E5f6G7h8I9j0K1l2");
        let pat = format!("{}_{}", "github_pat", "11ABCDEFG0123456789_abcdef");
        let hex = "0123456789abcdef".repeat(3);
        let cases: Vec<(String, String)> = vec![
            (format!("open {}/Library/notes.pdf failed", home("alice")), format!("open {} failed", "/Users/<redacted>/Library/notes.pdf")),
            ("cd /home/bob/src && run".into(), "cd /home/<redacted>/src && run".into()),
            (r"C:\Users\carol\AppData\x.log".into(), r"C:\Users\<redacted>\AppData\x.log".into()),
            ("mail jane.doe+x@example.com now".into(), "mail <redacted-email> now".into()),
            ("peer 203.0.113.7:443 and 8.8.8.8".into(), "peer <redacted-ip>:443 and <redacted-ip>".into()),
            ("bind 127.0.0.1:8000 and 0.0.0.0".into(), "bind 127.0.0.1:8000 and 0.0.0.0".into()),
            ("v6 2001:db8::8a2e:370:7334 fe80::1 ::1".into(), "v6 <redacted-ip> <redacted-ip> ::1".into()),
            ("Authorization: Bearer abc.def-ghi".into(), "Authorization: [REDACTED]".into()),
            (format!("token {ghp} and {pat}"), "token [REDACTED] and [REDACTED]".into()),
            ("key sk-abcdefghijklmnop".into(), "key [REDACTED]".into()),
            ("password=hunter2, cookie=sid=1 token: 'x y'".into(), "password=[REDACTED], cookie=[REDACTED] token: [REDACTED]".into()),
            (format!("digest {hex} done"), "digest [REDACTED] done".into()),
            ("GET https://hf.co/api/models?search=my+essay&x=1 404".into(), "GET https://hf.co/api/models 404".into()),
            ("line\none\r\ttab\u{7}".into(), "line one tab".into()),
            // Not addresses: timestamps, versions, Rust paths.
            ("12:34:56 db::Error at std::panic v0.8.1".into(), "12:34:56 db::Error at std::panic v0.8.1".into()),
        ];
        for (raw, want) in cases {
            assert_eq!(scrub_diagnostic_line(&raw), want, "scrubbing {raw:?}");
        }
        let long = scrub_diagnostic_line(&"x".repeat(1000));
        assert_eq!(long.chars().count(), DIAGNOSTIC_LINE_MAX);
    }

    #[tokio::test]
    async fn every_source_carries_the_install_id_and_the_new_host_fields_pass() {
        let fake = Fake::answering(204, None);
        let telemetry = setup(true, false, &fake);
        telemetry.record_hardware(
            json!({ "swap_used_mb": 4890, "thermal_state": "serious", "low_power_mode": true })
                .as_object()
                .unwrap()
                .clone(),
            1_000,
        ).await;
        telemetry.record_inference_sync("mlx-community/Inkling-2-Mini-4bit", false, &InferenceSample::default());
        telemetry.record_error("rust_panic", Map::new());
        telemetry.record_explainer_sync(ExplainerKind::Explainer, Some(12), None, None, Some((3, true)));
        telemetry.record(
            Source::Update,
            json!({ "outcome": "applied", "trigger": "idle", "in_kiosk": false }).as_object().unwrap().clone(),
        );
        assert!(telemetry.record_guard(
            "mlx-community/Inkling-2-Mini-4bit",
            GuardBlockEvent {
                answer_source: "quiz",
                attempt_rung: 2,
                explicit_solution_request: false,
            },
        ));
        assert!(telemetry.record_study("review_round", Some("round-1")));
        assert_eq!(telemetry.flush_once().await, FlushOutcome::Sent(7));
        let body = fake.last_body.lock().unwrap().clone().unwrap();
        let events = body["events"].as_array().unwrap().clone();
        let id = telemetry.install_id().unwrap();
        let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
        assert_eq!(types, ["app.hardware", "app.inference", "app.error", "app.explainer", "app.update", "app.guard", "app.study"]);
        assert!(events.iter().all(|e| e["install_id"] == id.as_str()), "{events:?}");
        assert_eq!(
            (&events[0]["swap_used_mb"], &events[0]["thermal_state"], &events[0]["low_power_mode"]),
            (&json!(4890), &json!("serious"), &json!(true))
        );
        assert_eq!((&events[3]["sanitizer_stripped_count"], &events[3]["sanitizer_rejected"]), (&json!(3), &json!(true)));
        assert_eq!((&events[4]["trigger"], &events[4]["in_kiosk"]), (&json!("idle"), &json!(false)));
        assert_eq!(
            (&events[5]["guard"], &events[5]["answer_source"], &events[5]["action"], &events[5]["attempt_rung"], &events[5]["explicit_solution_request"], &events[5]["offline"], &events[5]["count"]),
            (&json!("answer_leak"), &json!("quiz"), &json!("rewritten"), &json!(2), &json!(false), &json!(false), &json!(1))
        );
        assert_eq!(
            (&events[6]["session_kind"], &events[6]["offline"], &events[6]["count"]),
            (&json!("review_round"), &json!(false), &json!(1))
        );
        assert!(events[5]["session_id"].as_str().is_some_and(|s| s.len() >= 8));
        assert!(events[6]["session_id"].as_str().is_some_and(|s| s.len() >= 8));
        let leaked = json!({ "guard": "answer_leak", "answer_source": "exam", "action": "rewritten", "answer_text": "42", "prompt": "solve x" });
        let guard_out = sanitize(Source::Guard, leaked.as_object().unwrap()).unwrap();
        assert!(!guard_out.contains_key("answer_text") && !guard_out.contains_key("prompt"));
        let study_leaked = json!({ "session_kind": "quiz", "offline": true, "lesson_title": "Secret", "answer": "42" });
        let study_out = sanitize(Source::Study, study_leaked.as_object().unwrap()).unwrap();
        assert_eq!(Value::Object(study_out), json!({ "session_kind": "quiz", "offline": true }));
        assert!(sanitize(Source::Study, json!({ "session_kind": "free text" }).as_object().unwrap()).is_none());
        let hot = json!({ "thermal_state": "on fire", "swap_used_mb": -5 });
        let out = sanitize(Source::Hardware, hot.as_object().unwrap()).unwrap();
        assert_eq!(Value::Object(out), json!({ "swap_used_mb": 0 }));
    }

    #[tokio::test]
    async fn diagnostics_ship_one_per_request_only_with_consent_and_online() {
        let fake = Fake::answering(204, None);
        let offline = setup(true, true, &fake);
        let line = vec![format!("loading {}/models/x", home("dana"))];
        assert!(offline.record_diagnostic("local_engine_crash", "local_engine_crash_exit", "boom", &line, Some(3)));
        assert_eq!(offline.flush_once().await, FlushOutcome::NotAllowed);
        assert_eq!(fake.calls(), 0, "Strict Offline Mode makes no request");

        let refused = setup(false, false, &fake);
        assert!(!refused.record_diagnostic("rust_panic", "rust_panic", "boom", &[], None));
        assert_eq!(refused.flush_once().await, FlushOutcome::NotAllowed);
        assert_eq!((fake.calls(), refused.db.diagnostics_len().unwrap()), (0, 0));

        let limited = Fake::answering(429, Some(Duration::from_secs(90)));
        let transport: Arc<dyn Transport> = limited.clone();
        let online = setup(true, false, &limited);
        for n in 0..7 {
            online.record_diagnostic("runtime_error", "db_error", &format!("fault {n}"), &[], None);
        }
        assert!(!online.record_diagnostic("made_up", "db_error", "x", &[], None), "unknown kind");
        assert!(!online.record_diagnostic("runtime_error", "free text", "x", &[], None), "unknown category");
        assert_eq!(online.flush_once().await, FlushOutcome::RetryAfter(Duration::from_secs(90)));
        assert_eq!(online.db.diagnostics_len().unwrap(), 7, "a 429 keeps every report");
        drop(transport);

        let down = Fake::answering(503, None);
        let retry = Telemetry::with_transport(online.db.clone(), online.endpoint.clone(), down.clone());
        assert_eq!(retry.flush_once().await, FlushOutcome::Failed);
        assert_eq!((down.calls(), retry.db.diagnostics_len().unwrap()), (1, 7), "a 5xx keeps them");

        let ok = Fake::answering(202, None);
        let ship = Telemetry::with_transport(online.db.clone(), online.endpoint.clone(), ok.clone());
        assert_eq!(ship.flush_once().await, FlushOutcome::Sent(MAX_DIAGNOSTICS_PER_FLUSH));
        assert_eq!(ship.db.diagnostics_len().unwrap(), 2);
        assert!(ok.urls.lock().unwrap().iter().all(|u| u == "https://example.invalid/diagnostics"));
        let body = ok.last_body.lock().unwrap().clone().unwrap();
        assert_eq!((body["kind"].as_str(), body["summary"].as_str()), (Some("runtime_error"), Some("fault 4")));
        assert_eq!(body["install_id"], ship.install_id().unwrap().as_str());

        let bad = Fake::answering(400, None);
        let drop_bad = Telemetry::with_transport(online.db.clone(), online.endpoint.clone(), bad.clone());
        assert_eq!(drop_bad.flush_once().await, FlushOutcome::Empty);
        assert_eq!(drop_bad.db.diagnostics_len().unwrap(), 0, "a malformed report cannot block the queue");
    }

    #[test]
    fn a_local_engine_crash_report_carries_the_scrubbed_last_30_lines() {
        let fake = Fake::answering(204, None);
        let telemetry = setup(true, false, &fake);
        telemetry.set_local_engine_version(Some("0.8.1".into()));
        let mut lines: Vec<String> = (0..40).map(|n| format!("step {n}")).collect();
        lines.push(format!("Traceback: {}/venv/lib/x.py contact ops@example.com", home("erin")));
        let fault = LocalEngineFault::CrashExit { exit_code: None, signal: Some(9), uptime_s: Some(42), safe_mode: false };
        assert!(telemetry.record_local_engine_crash_report(fault, &lines));
        assert!(!telemetry.record_local_engine_crash_report(LocalEngineFault::Auth401, &lines), "only crashes carry logs");
        let report = &report_rows(&telemetry)[0];
        assert_eq!((report["kind"].as_str(), report["category"].as_str()), (Some("local_engine_crash"), Some("local_engine_crash_exit")));
        assert_eq!(report["summary"], "Didactum Engine exited with signal 9");
        assert_eq!((&report["uptime_s"], &report["local_engine_version"]), (&json!(42), &json!("0.8.1")));
        let logs = report["log_lines"].as_array().unwrap();
        assert_eq!(logs.len(), DIAGNOSTIC_LOG_LINES);
        assert_eq!(logs[0], "step 11");
        assert_eq!(logs[29], "Traceback: /Users/<redacted>/venv/lib/x.py contact <redacted-email>");
    }

    /// The server drops names outside its allowlist without a word, so a miss here loses every
    /// engine crash. These are the names `didactum.org` accepts.
    #[tokio::test]
    async fn engine_faults_leave_under_the_names_the_server_accepts() {
        let fake = Fake::answering(204, None);
        let telemetry = setup(true, false, &fake);
        telemetry.set_local_engine_version(Some("0.8.1".into()));
        // Queued by 1.6.0, before the rename.
        let queued = json!({ "type": "app.error", "category": "omlx_auth_401", "omlx_version": "0.8.0" });
        telemetry.db.enqueue_telemetry("app.error", &queued.to_string(), now_secs()).unwrap();
        telemetry.record_error("local_engine_oom_507", Map::new());
        let snapshot = json!({ "local_engine_version": "0.8.1", "local_engine_source": "router" });
        assert!(telemetry.record(Source::Hardware, snapshot.as_object().unwrap().clone()));

        assert_eq!(telemetry.flush_events().await, FlushOutcome::Sent(3));
        let body = fake.last_body.lock().unwrap().clone().unwrap();
        assert!(!body.to_string().contains("local_engine"), "{body}");
        let events = &body["events"];
        assert_eq!(events[0], queued);
        assert_eq!((&events[1]["category"], &events[1]["omlx_version"]), (&json!("omlx_oom_507"), &json!("0.8.1")));
        assert_eq!((&events[2]["omlx_version"], &events[2]["omlx_source"]), (&json!("0.8.1"), &json!("router")));

        assert!(telemetry.record_local_engine_crash_report(LocalEngineFault::StartupTimeout, &[]));
        assert_eq!(telemetry.flush_diagnostics().await, FlushOutcome::Sent(1));
        let report = fake.last_body.lock().unwrap().clone().unwrap();
        assert_eq!((&report["kind"], &report["category"]), (&json!("omlx_crash"), &json!("omlx_startup_timeout")));
        assert_eq!(report["omlx_version"], "0.8.1");
        assert!(!report.to_string().contains("local_engine"), "{report}");
    }

    #[test]
    fn an_engine_crash_says_how_it_ended_on_what_kind_of_mac_and_only_with_consent() {
        let yes = Consent { enabled: true, offline_mode: false };
        let hardware = local_engine::classify_hardware("arm64", "27.3", 32 << 30, None, 0);
        let killed = LocalEngineFault::CrashExit { exit_code: None, signal: Some(9), uptime_s: Some(42), safe_mode: true };
        let sent = |base, consent, fault| engine_crash(base, consent, fault, &hardware, Some("Apple M5"), Some("0.2.3"));

        let (url, body) = sent("https://api.example.test/", yes, killed).unwrap();
        assert_eq!(url, "https://api.example.test/v1/telemetry/crash");
        assert_eq!(
            body,
            json!({
                "app_version": app_version(), "channel": "stable", "os_version": "27.3", "chip_id": "Apple M5", "ram_gb": 32,
                "engine_version": "0.2.3", "panic_signature": "engine exit signal=SIGKILL exit_code=none safe_mode=true",
                "backtrace_hashes": []
            })
        );
        let clean = LocalEngineFault::CrashExit { exit_code: Some(0), signal: None, uptime_s: None, safe_mode: false };
        assert!(sent("https://api.example.test", yes, clean).is_none());
        assert!(sent("", yes, killed).is_none());
        for no in [Consent { enabled: false, ..yes }, Consent { offline_mode: true, ..yes }] {
            assert!(sent("https://api.example.test", no, killed).is_none());
        }
    }

    #[test]
    fn frontend_errors_are_scrubbed_and_capped_at_five_a_minute() {
        let fake = Fake::answering(204, None);
        let telemetry = setup(true, false, &fake);
        let summary = format!("TypeError: cannot read {}/Desktop/essay.txt", home("finn"));
        let accepted: Vec<bool> = (0..7)
            .map(|_| telemetry.report_frontend_error(Some("anything"), &summary, Some("at app.js:12:5")))
            .collect();
        assert_eq!(accepted, [true, true, true, true, true, false, false]);
        let reports = report_rows(&telemetry);
        assert_eq!(reports.len(), FRONTEND_ERRORS_PER_MINUTE);
        assert_eq!(reports[0]["summary"], "TypeError: cannot read /Users/<redacted>/Desktop/essay.txt");
        assert_eq!((reports[0]["kind"].as_str(), reports[0]["category"].as_str()), (Some("frontend_error"), Some("frontend_error")));
        assert_eq!(reports[0]["log_lines"], json!(["at app.js:12:5"]));
        assert_eq!(telemetry.db.telemetry_queue_len().unwrap(), 5, "one app.error event each");
        // The window rolls: a minute later there is room again.
        assert!(telemetry.take_frontend_slot(Instant::now() + Duration::from_secs(61)));
    }

    #[test]
    fn a_panic_report_holds_no_home_folder_key_or_payload() {
        let fake = Fake::answering(204, None);
        let telemetry = setup(true, false, &fake);
        let signed = format!("ACME1.{}.{}", "a1".repeat(30), "b2".repeat(30));
        let spaced = home("Gail Example");
        let token = format!("{}_{}", "sk-live", "A1b2C3d4E5f6");
        let summary = format!("open {spaced}/essay.txt and {}: {token} {signed} gail@example.com {}", home("finn"), "word ".repeat(100));
        telemetry.record_app_panic_report(Some("state.rs:12"), &summary);

        let reports = report_rows(&telemetry);
        let sent = reports[0]["summary"].as_str().unwrap();
        assert!(
            sent.starts_with("panicked at state.rs:12: open <home>/essay.txt and <home>: [REDACTED] [REDACTED] <redacted-email> word"),
            "{sent}"
        );
        assert!(sent.chars().count() <= 256);
        assert_eq!(reports[0]["log_lines"], json!([]));

        // Without consent, nothing is kept.
        let off = setup(false, false, &fake);
        off.record_app_panic_report(None, "boom");
        assert_eq!(off.db.diagnostics_len().unwrap(), 0);
    }

    #[test]
    fn only_a_literal_or_numbers_are_said_of_a_panic() {
        let said = |text: &str| panic_message(&text.to_string());
        assert_eq!(panic_message(&"the deck is empty"), "the deck is empty");
        for kept in ["index out of bounds: the len is 3 but the index is 7", "range end index 9 out of range for slice of length 4"] {
            assert_eq!(said(kept), kept);
        }
        assert_eq!(said("called `Result::unwrap()` on an `Err` value: Custom(\"my essay\")"), "called `Result::unwrap()` on an `Err` value");
        for private in [
            "no chat called Tax return",
            "byte index 1 is not a char boundary; it is inside 'é' (bytes 0..2) of `élan, my essay`",
        ] {
            assert_eq!(said(private), "message withheld");
        }
    }

    #[tokio::test]
    async fn a_panic_is_written_before_the_thread_dies_and_ships_on_the_next_launch() {
        let fake = Fake::answering(204, None);
        let telemetry = setup(true, false, &fake);
        install_panic_hook(telemetry.clone());

        let secret = home("gail");
        let joined = std::thread::Builder::new()
            .name("lesson-worker".into())
            .spawn(move || panic!("could not open {secret}/notes.md"))
            .unwrap()
            .join();
        assert!(joined.is_err());
        assert!(std::thread::spawn(|| panic!("the lesson worker gave up")).join().is_err());

        // The hook is process-wide: other tests' panics may be queued beside these.
        let reports = report_rows(&telemetry);
        let summaries: Vec<&str> = reports.iter().filter_map(|r| r["summary"].as_str()).collect();
        let literal = summaries
            .iter()
            .find(|s| s.ends_with(": the lesson worker gave up"))
            .unwrap_or_else(|| panic!("the panic was persisted: {summaries:?}"));
        assert!(literal.starts_with("panicked at telemetry.rs:"), "{literal}");
        assert!(summaries.iter().any(|s| s.starts_with("panicked at telemetry.rs:") && s.ends_with(": message withheld")));
        assert!(!summaries.iter().any(|s| s.contains("notes.md") || s.contains("gail")), "{summaries:?}");

        // The next launch: a fresh recorder over the same database ships it.
        let next = Telemetry::with_transport(telemetry.db.clone(), telemetry.endpoint.clone(), fake.clone());
        assert!(matches!(next.flush_once().await, FlushOutcome::Sent(n) if n >= 2));
        assert_eq!(next.db.diagnostics_len().unwrap(), 0);
        assert!(fake.urls.lock().unwrap().iter().any(|u| u.ends_with("/diagnostics")));
    }

    #[test]
    fn diagnostics_follow_a_custom_events_endpoint_and_never_guess_otherwise() {
        assert_eq!(diagnostics_endpoint_for(Some(DEFAULT_ENDPOINT)).as_deref(), Some("https://didactum.org/api/telemetry/diagnostics"));
        assert_eq!(
            diagnostics_endpoint_for(Some("https://staging.example/api/telemetry/events/")).as_deref(),
            Some("https://staging.example/api/telemetry/diagnostics")
        );
        assert_eq!(diagnostics_endpoint_for(Some("https://collector.example/ingest")), None);
        assert_eq!(diagnostics_endpoint_for(None), None);
    }

    #[test]
    fn every_local_engine_fault_turn_fault_and_crate_error_category_passes_sanitization() {
        let fake = Fake::answering(204, None);
        let telemetry = setup(true, false, &fake);

        let sample_local_engine = LocalEngineFault::StartupTimeout;
        match sample_local_engine {
            LocalEngineFault::CrashExit { .. }
            | LocalEngineFault::GpuHang { .. }
            | LocalEngineFault::StartupTimeout
            | LocalEngineFault::Oom507
            | LocalEngineFault::Auth401
            | LocalEngineFault::Http(_)
            | LocalEngineFault::SelfHealed { .. }
            | LocalEngineFault::HealCircuitOpen { .. } => {}
        }
        let local_engine_faults = [
            (
                LocalEngineFault::CrashExit { exit_code: Some(1), signal: Some(9), uptime_s: Some(42), safe_mode: false },
                "local_engine_crash_exit",
                None,
            ),
            (LocalEngineFault::GpuHang { uptime_s: Some(42), safe_mode: false }, "local_engine_gpu_hang", None),
            (LocalEngineFault::StartupTimeout, "local_engine_startup_timeout", None),
            (LocalEngineFault::Oom507, "local_engine_oom_507", Some(("http_status", json!(507)))),
            (LocalEngineFault::Auth401, "local_engine_auth_401", Some(("http_status", json!(401)))),
            (LocalEngineFault::Http(502), "local_engine_http_error", Some(("http_status", json!(502)))),
            (LocalEngineFault::SelfHealed { attempt: 2 }, "local_engine_self_healed", Some(("attempt", json!(2)))),
            (LocalEngineFault::HealCircuitOpen { restarts: 3 }, "local_engine_heal_circuit_open", Some(("restarts", json!(3)))),
        ];
        for (fault, expected_category, expected_field) in local_engine_faults {
            let before = telemetry.db.telemetry_queue_len().unwrap();
            telemetry.record_local_engine_fault(fault);
            let rows = telemetry.db.peek_telemetry(50).unwrap();
            assert_eq!(rows.len() as i64, before + 1, "LocalEngineFault::{fault:?} must not be dropped");
            let payload: Value = serde_json::from_str(&rows.last().unwrap().payload_json).unwrap();
            assert_eq!(payload["category"], expected_category);
            if let Some((key, val)) = expected_field {
                assert_eq!(payload[key], val, "field {key} on {expected_category}");
            }
            let raw = payload.as_object().unwrap();
            assert!(sanitize(Source::Error, raw).is_some(), "{expected_category} must sanitize");
        }

        let sample_turn = TurnFault::MaxTurns;
        match sample_turn {
            TurnFault::Stream { .. } | TurnFault::MalformedToolJson | TurnFault::MaxTurns => {}
        }
        let turn_faults = [
            (TurnFault::Stream { http_status: Some(507) }, "local_engine_oom_507"),
            (TurnFault::Stream { http_status: Some(401) }, "local_engine_auth_401"),
            (TurnFault::Stream { http_status: Some(403) }, "local_engine_auth_401"),
            (TurnFault::Stream { http_status: Some(503) }, "local_engine_http_error"),
            (TurnFault::Stream { http_status: None }, "tutor_stream_error"),
            (TurnFault::MalformedToolJson, "tutor_tool_malformed_json"),
            (TurnFault::MaxTurns, "tutor_max_turns"),
        ];
        for (fault, expected_category) in turn_faults {
            let before = telemetry.db.telemetry_queue_len().unwrap();
            telemetry.record_turn_fault(fault, 4);
            let rows = telemetry.db.peek_telemetry(50).unwrap();
            assert_eq!(rows.len() as i64, before + 1, "TurnFault::{fault:?} must not be dropped");
            let payload: Value = serde_json::from_str(&rows.last().unwrap().payload_json).unwrap();
            assert_eq!((payload["category"].as_str(), &payload["turn_index"]), (Some(expected_category), &json!(4)));
            assert!(sanitize(Source::Error, payload.as_object().unwrap()).is_some());
        }

        let crate_error_cases: &[(&str, Value)] = &[
            ("local_engine_crash_exit", json!({ "exit_code": 1, "uptime_s": 5 })),
            ("local_engine_gpu_hang", json!({ "uptime_s": 5 })),
            ("local_engine_startup_timeout", json!({})),
            ("local_engine_oom_507", json!({ "http_status": 507 })),
            ("local_engine_auth_401", json!({ "http_status": 401 })),
            ("local_engine_http_error", json!({ "http_status": 500 })),
            ("local_engine_self_healed", json!({ "attempt": 1 })),
            ("local_engine_heal_circuit_open", json!({ "restarts": 3 })),
            ("tutor_stream_error", json!({ "turn_index": 0 })),
            ("tutor_tool_malformed_json", json!({ "turn_index": 1 })),
            ("tutor_max_turns", json!({ "turn_index": 8 })),
            ("updater_error", json!({})),
            ("airdrop_error", json!({})),
            ("db_error", json!({})),
            ("rust_panic", json!({ "uptime_s": 10 })),
            ("frontend_error", json!({ "uptime_s": 10 })),
            ("kiosk_error", json!({})),
            ("dependency_healed", json!({ "dependency": "agy", "recovery": "reprobe" })),
            ("dependency_incident", json!({ "dependency": "claude", "kind": "unavailable" })),
            ("hot_update_rollback", json!({ "kind": "unconfirmed_boot" })),
        ];
        for (category, extra) in crate_error_cases {
            let mut raw = extra.as_object().unwrap().clone();
            raw.insert("category".into(), json!(category));
            let sanitized = sanitize(Source::Error, &raw)
                .unwrap_or_else(|| panic!("category {category} dropped by sanitize"));
            for (k, v) in extra.as_object().unwrap() {
                assert_eq!(sanitized.get(k), Some(v), "field {k} dropped for {category}");
            }
            let before = telemetry.db.telemetry_queue_len().unwrap();
            telemetry.record_error(category, extra.as_object().unwrap().clone());
            assert_eq!(telemetry.db.telemetry_queue_len().unwrap(), before + 1, "record_error({category}) dropped");
        }
        for category in ERROR_CATEGORIES {
            assert!(
                crate_error_cases.iter().any(|(c, _)| c == category),
                "ERROR_CATEGORIES entry {category} missing from test coverage"
            );
        }
    }

    #[tokio::test]
    async fn queuing_a_diagnostic_wakes_run_from_idle_sleep_immediately() {
        let fake = Fake::answering(202, None);
        let telemetry = setup(true, false, &fake);
        let runner = telemetry.clone();
        let handle = tokio::spawn(async move {
            runner.run_with_initial_delay(Duration::ZERO, || None).await;
        });

        // Let the first Empty flush finish and park on the 600 s IDLE_INTERVAL sleep.
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(fake.calls(), 0);

        let notified = fake.posted.notified();
        assert!(telemetry.record_diagnostic("local_engine_crash", "local_engine_crash_exit", "boom", &[], Some(1)));
        tokio::time::timeout(Duration::from_secs(2), notified)
            .await
            .expect("Notify must wake flush_once within 2 s instead of waiting 600 s");
        // Allow the post-response delete_diagnostic spawn_blocking to complete.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(fake.calls(), 1);
        assert_eq!(telemetry.db.diagnostics_len().unwrap(), 0);
        handle.abort();
    }

    #[tokio::test]
    async fn turning_offline_mode_off_wakes_flush_once_immediately() {
        let fake = Fake::answering(202, None);
        let telemetry = setup(true, true, &fake);
        assert!(telemetry.record_diagnostic("local_engine_crash", "local_engine_crash_exit", "offline crash", &[], Some(2)));
        let runner = telemetry.clone();
        let handle = tokio::spawn(async move {
            runner.run_with_initial_delay(Duration::ZERO, || None).await;
        });

        // Let the NotAllowed flush finish and park on the 600 s IDLE_INTERVAL sleep.
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(fake.calls(), 0);
        assert_eq!(telemetry.db.diagnostics_len().unwrap(), 1);

        let notified = fake.posted.notified();
        telemetry.db.set_setting("offline_mode", &Value::Bool(false)).unwrap();
        telemetry.wake();
        tokio::time::timeout(Duration::from_secs(2), notified)
            .await
            .expect("Notify must wake flush_once within 2 s when offline_mode turns off");
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(fake.calls(), 1);
        assert_eq!(telemetry.db.diagnostics_len().unwrap(), 0);
        handle.abort();
    }

    #[tokio::test]
    async fn simulated_30_day_offline_run_of_200_sessions_flushes_200_counted_exactly_once() {
        /// Server simulator that ingests every posted batch, dedupes by `session_id`, and
        /// drops the 2xx response on the first batch carrying `app.study` to prove retry idempotency.
        struct DedupeServer {
            dropped_study_ack: AtomicBool,
            seen_session_ids: Mutex<std::collections::HashSet<String>>,
            ingested: Mutex<Vec<Value>>,
        }
        impl Transport for DedupeServer {
            fn post<'a>(&'a self, _url: &'a str, body: Value) -> BoxFuture<'a, Result<PostOutcome, String>> {
                let mut seen = self.seen_session_ids.lock().unwrap();
                let mut ingested = self.ingested.lock().unwrap();
                let mut has_study = false;
                for event in body["events"].as_array().into_iter().flatten() {
                    if event["type"] == "app.study" {
                        has_study = true;
                    }
                    if let Some(sid) = event["session_id"].as_str() {
                        if !seen.insert(sid.to_string()) {
                            continue;
                        }
                    }
                    ingested.push(event.clone());
                }
                if has_study && !self.dropped_study_ack.swap(true, Ordering::SeqCst) {
                    // Server received and persisted the study batch, but the 2xx response was lost.
                    Box::pin(async { Err("simulated 2xx loss".to_string()) })
                } else {
                    Box::pin(async { Ok(PostOutcome { status: 204, retry_after: None }) })
                }
            }
        }

        let server = Arc::new(DedupeServer {
            dropped_study_ack: AtomicBool::new(false),
            seen_session_ids: Mutex::new(std::collections::HashSet::new()),
            ingested: Mutex::new(Vec::new()),
        });
        let db = DidactumDb::open_in_memory().unwrap();
        db.set_setting("telemetry_enabled", &Value::Bool(true)).unwrap();
        db.set_setting("offline_mode", &Value::Bool(true)).unwrap();
        let telemetry = Telemetry::with_transport(
            db,
            Some("https://example.invalid/events".into()),
            server.clone(),
        );

        let base_ms: i64 = 1_796_000_000_000;
        let clock_ms = Arc::new(std::sync::atomic::AtomicI64::new(base_ms));
        // 30-day offline run: 650 inference events (overflowing the 500-ring), 200 study
        // sessions across all 4 kinds (plus duplicate retries), and 12 guard blocks.
        for i in 0..650_i64 {
            let day = i % 30;
            clock_ms.store(base_ms + day * 86_400_000 + i * 1_000, Ordering::SeqCst);
            let clk = Arc::clone(&clock_ms);
            protocol::clock::with_source(move || clk.load(Ordering::SeqCst), || {
                telemetry.record_inference_sync("mlx-community/Inkling-2-Mini-4bit", false, &InferenceSample::default());
            });
        }
        for i in 0..200_i64 {
            let day = i % 30;
            let kind = STUDY_SESSION_KINDS[(i as usize) % STUDY_SESSION_KINDS.len()];
            let sid = format!("study-session-{i}");
            clock_ms.store(base_ms + day * 86_400_000 + 3_600_000 + i * 1_000, Ordering::SeqCst);
            let clk = Arc::clone(&clock_ms);
            protocol::clock::with_source(move || clk.load(Ordering::SeqCst), || {
                assert!(telemetry.record_study(kind, Some(&sid)));
                // Duplicate call for the same session id must not double count.
                assert!(!telemetry.record_study(kind, Some(&sid)));
            });
        }
        for i in 0..12_i64 {
            let day = i % 30;
            clock_ms.store(base_ms + day * 86_400_000 + 7_200_000, Ordering::SeqCst);
            let clk = Arc::clone(&clock_ms);
            protocol::clock::with_source(move || clk.load(Ordering::SeqCst), || {
                assert!(telemetry.record_guard(
                    "mlx-community/Inkling-2-Mini-4bit",
                    GuardBlockEvent {
                        answer_source: "quiz",
                        attempt_rung: 1,
                        explicit_solution_request: false,
                    },
                ));
            });
        }

        // While offline, nothing leaves the Mac, and the 200 study sessions + 12 guards survive intact.
        assert_eq!(telemetry.flush_once().await, FlushOutcome::NotAllowed);
        assert!(!server.dropped_study_ack.load(Ordering::SeqCst));
        assert_eq!(telemetry.db.telemetry_queue_len().unwrap(), db::TELEMETRY_QUEUE_CAP);
        assert_eq!(telemetry.db.daily_counters_total_count().unwrap(), 212);

        // Come back online on day 31 and add 5 online sessions.
        telemetry.db.set_setting("offline_mode", &Value::Bool(false)).unwrap();
        clock_ms.store(base_ms + 31 * 86_400_000, Ordering::SeqCst);
        for i in 0..5 {
            let clk = Arc::clone(&clock_ms);
            let sid = format!("online-session-{i}");
            protocol::clock::with_source(move || clk.load(Ordering::SeqCst), || {
                assert!(telemetry.record_study("quiz", Some(&sid)));
            });
        }

        // Flush until empty; one study batch hits the simulated 2xx loss and is retried.
        let mut saw_loss = false;
        loop {
            match telemetry.flush_once().await {
                FlushOutcome::Sent(_) => continue,
                FlushOutcome::Failed => {
                    assert!(!saw_loss, "only the simulated 2xx loss should fail");
                    saw_loss = true;
                }
                FlushOutcome::Empty => break,
                other => panic!("unexpected flush outcome: {other:?}"),
            }
        }
        assert!(saw_loss && server.dropped_study_ack.load(Ordering::SeqCst));
        assert_eq!(telemetry.db.telemetry_queue_len().unwrap(), 0);
        assert_eq!(telemetry.db.daily_counters_len().unwrap(), 0);

        let ingested = server.ingested.lock().unwrap();
        let offline_study_count: i64 = ingested
            .iter()
            .filter(|e| e["type"] == "app.study" && e["offline"] == true)
            .map(|e| e["count"].as_i64().unwrap())
            .sum();
        let online_study_count: i64 = ingested
            .iter()
            .filter(|e| e["type"] == "app.study" && e["offline"] == false)
            .map(|e| e["count"].as_i64().unwrap())
            .sum();
        let guard_count: i64 = ingested
            .iter()
            .filter(|e| e["type"] == "app.guard" && e["offline"] == true)
            .map(|e| e["count"].as_i64().unwrap())
            .sum();

        assert_eq!(offline_study_count, 200);
        assert_eq!(online_study_count, 5);
        assert_eq!(guard_count, 12);
    }

    #[tokio::test]
    async fn study_and_guard_respect_consent_and_forget_pending() {
        let fake = Fake::answering(204, None);
        let refused = setup(false, false, &fake);
        assert!(!refused.record_study("review_round", Some("s-1")));
        assert!(!refused.record_guard(
            "mlx-community/Inkling-2-Mini-4bit",
            GuardBlockEvent { answer_source: "quiz", attempt_rung: 1, explicit_solution_request: false },
        ));
        assert_eq!(refused.db.daily_counters_len().unwrap(), 0);
        assert_eq!(refused.db.get_setting(SETTING_INSTALL_ID).unwrap(), None);

        let consented = setup(true, true, &fake);
        assert!(consented.record_study("teach_back", Some("s-2")));
        assert!(!consented.record_study("not_a_kind", Some("s-3")));
        assert_eq!(consented.db.daily_counters_total_count().unwrap(), 1);
        consented.forget_pending().await;
        assert_eq!(consented.db.daily_counters_len().unwrap(), 0);
    }
}
