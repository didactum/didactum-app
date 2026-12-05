//! Anonymous diagnostics: what the learner's Mac is, how fast the model runs on it, and what
//! broke. Never prompts, learner text, file names, paths, log lines or hardware serials.
//!
//! Events are sanitized against the same per-source allowlists the server enforces, then wait
//! in the SQLite `telemetry_queue` ring. They are queued only with consent, and they leave the
//! Mac only with consent AND Strict Offline Mode off. A row is deleted only after a 2xx.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use db::DidactumDb;
use omlx::{OmlxFault, PostOutcome};
use protocol::{ExplainerKind, HardwareProfile};
use rand::Rng;
use serde_json::{json, Map, Value};
use tutor::{InferenceSample, TurnFault};

use crate::state::AppSettings;

pub const DEFAULT_ENDPOINT: &str = "https://didactum.org/api/telemetry/events";
pub const ENDPOINT_ENV: &str = "DIDACTUM_TELEMETRY_URL";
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

/// The five sources the server accepts from the Mac app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Hardware,
    Inference,
    Error,
    Explainer,
    Update,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hardware => "app.hardware",
            Self::Inference => "app.inference",
            Self::Error => "app.error",
            Self::Explainer => "app.explainer",
            Self::Update => "app.update",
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
    Int(i64, i64),
    Num(f64, f64),
    Bool,
    OneOf(&'static [&'static str]),
}

pub const ERROR_CATEGORIES: &[&str] = &[
    "omlx_crash_exit",
    "omlx_startup_timeout",
    "omlx_oom_507",
    "omlx_auth_401",
    "omlx_http_error",
    "tutor_stream_error",
    "tutor_tool_malformed_json",
    "tutor_max_turns",
    "updater_error",
    "airdrop_error",
    "db_error",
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
            ("omlx_version", Rule::Version),
            ("omlx_source", Rule::Token),
            ("has_native_kernels", Rule::Bool),
            ("model_family", Rule::Token),
            ("model_quant", Rule::Token),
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
        ],
        Source::Error => &[
            ("category", Rule::OneOf(ERROR_CATEGORIES)),
            ("exit_code", Rule::Int(-255, 255)),
            ("signal", Rule::Int(0, 64)),
            ("http_status", Rule::Int(0, 599)),
            ("uptime_s", Rule::Int(0, 31_536_000)),
            ("turn_index", Rule::Int(0, 10_000)),
            ("app_version", Rule::Version),
            ("omlx_version", Rule::Version),
        ],
        Source::Explainer => &[
            ("explainer_kind", Rule::Token),
            ("render_ms", MS),
            ("sanitizer_stripped_count", Rule::Int(0, 100_000)),
            ("sanitizer_rejected", Rule::Bool),
            ("kit_fault_kind", Rule::OneOf(KIT_FAULT_KINDS)),
            ("locale", Rule::Locale),
            ("app_version", Rule::Version),
        ],
        Source::Update => &[
            ("from_version", Rule::Version),
            ("to_version", Rule::Version),
            ("source_kind", Rule::OneOf(&["local_dir", "lan_http", "github"])),
            ("outcome", Rule::OneOf(&["staged", "applied", "rolled_back", "failed"])),
            ("error_code", Rule::Token),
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
    Some(out)
}

/* ---------------- consent ---------------- */

/// What the learner allowed. Read straight from SQLite so recording never waits on oMLX.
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

/// The oMLX crate's rustls client: no extra HTTP stack for diagnostics.
struct RustlsTransport;

impl Transport for RustlsTransport {
    fn post<'a>(&'a self, url: &'a str, body: Value) -> BoxFuture<'a, Result<PostOutcome, String>> {
        Box::pin(async move {
            omlx::post_json(url, body, POST_TIMEOUT)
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

#[derive(Clone)]
pub struct Telemetry {
    db: DidactumDb,
    endpoint: Option<String>,
    transport: Arc<dyn Transport>,
    /// The oMLX version last seen, for error events raised where asking would recurse.
    omlx_version: Arc<Mutex<Option<String>>>,
}

impl Telemetry {
    /// `DIDACTUM_TELEMETRY_URL` overrides the endpoint; `off` (or empty) disables shipping.
    pub fn new(db: DidactumDb) -> Self {
        let endpoint = match std::env::var(ENDPOINT_ENV) {
            Ok(raw) if raw.trim().is_empty() || raw.trim().eq_ignore_ascii_case("off") => None,
            Ok(raw) => Some(raw.trim().to_string()),
            Err(_) => Some(DEFAULT_ENDPOINT.to_string()),
        };
        Self::with_transport(db, endpoint, Arc::new(RustlsTransport))
    }

    pub fn with_transport(db: DidactumDb, endpoint: Option<String>, transport: Arc<dyn Transport>) -> Self {
        Self {
            db,
            endpoint,
            transport,
            omlx_version: Arc::new(Mutex::new(None)),
        }
    }

    pub fn set_omlx_version(&self, version: Option<String>) {
        *self.omlx_version.lock().unwrap_or_else(PoisonError::into_inner) = version;
    }

    fn omlx_version(&self) -> Option<String> {
        self.omlx_version.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Sanitize and queue one event, if the learner consented. Never fails the caller.
    pub fn record(&self, source: Source, raw: Map<String, Value>) -> bool {
        if !Consent::read(&self.db).enabled {
            return false;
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

    /// Send one batch (at most 20 events and 14 KB) and delete it on 2xx.
    pub async fn flush_once(&self) -> FlushOutcome {
        let (Some(endpoint), true) = (self.endpoint.as_deref(), Consent::read(&self.db).may_send()) else {
            return FlushOutcome::NotAllowed;
        };
        let Ok(rows) = self.db.peek_telemetry(MAX_BATCH_EVENTS) else {
            return FlushOutcome::Failed;
        };
        let mut events = Vec::new();
        let mut ids = Vec::new();
        let mut unusable = Vec::new();
        // `{"events":[]}` plus a comma per event.
        let mut size = 13;
        for row in rows {
            let Ok(event) = serde_json::from_str::<Value>(&row.payload_json) else {
                unusable.push(row.id);
                continue;
            };
            let len = row.payload_json.len() + usize::from(!events.is_empty());
            if 13 + len > MAX_BATCH_BYTES {
                unusable.push(row.id);
                continue;
            }
            if size + len > MAX_BATCH_BYTES {
                break;
            }
            size += len;
            events.push(event);
            ids.push(row.id);
        }
        // A row that can never be sent would block the queue forever.
        let _ = self.db.delete_telemetry(&unusable);
        if events.is_empty() {
            return FlushOutcome::Empty;
        }
        match self.transport.post(endpoint, json!({ "events": events })).await {
            Ok(outcome) if (200..300).contains(&outcome.status) => {
                let _ = self.db.delete_telemetry(&ids);
                FlushOutcome::Sent(ids.len())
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

    /// Ship forever: a random 5-45 s after launch, then whenever there is something to send.
    pub async fn run(self, hardware: impl Fn() -> Option<Map<String, Value>> + Send + 'static) {
        let jitter = rand::thread_rng().gen_range(5..=45);
        tokio::time::sleep(Duration::from_secs(jitter)).await;
        let mut backoff = BACKOFF_FIRST;
        loop {
            if let Some(snapshot) = hardware() {
                self.record_hardware(snapshot, now_secs());
            }
            let wait = match self.flush_once().await {
                FlushOutcome::Sent(_) => {
                    backoff = BACKOFF_FIRST;
                    match self.db.telemetry_queue_len() {
                        Ok(n) if n > 0 => Duration::from_secs(2),
                        _ => IDLE_INTERVAL,
                    }
                }
                FlushOutcome::NotAllowed | FlushOutcome::Empty => IDLE_INTERVAL,
                FlushOutcome::RetryAfter(wait) => wait.max(Duration::from_secs(1)),
                FlushOutcome::Failed => {
                    let wait = backoff + Duration::from_secs(rand::thread_rng().gen_range(0..=15));
                    backoff = (backoff * 2).min(BACKOFF_MAX);
                    wait
                }
            };
            tokio::time::sleep(wait).await;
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

    /// Queue the hardware snapshot once a day, or sooner when the app, oMLX or model changes.
    /// Returns whether it was queued.
    pub fn record_hardware(&self, mut snapshot: Map<String, Value>, now: i64) -> bool {
        // Without consent nothing is queued, and no install id is ever minted.
        if !Consent::read(&self.db).enabled {
            return false;
        }
        let signature = ["app_version", "omlx_version", "model_family", "model_quant"]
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
        if let Some(id) = self.install_id() {
            snapshot.insert("install_id".into(), id.into());
        }
        if !self.record(Source::Hardware, snapshot) {
            return false;
        }
        let _ = self.db.set_setting(SETTING_LAST_HW_TS, &json!(now));
        let _ = self.db.set_setting(SETTING_LAST_HW_SIG, &Value::String(signature));
        true
    }

    pub fn record_inference(&self, model_id: &str, thinking: bool, sample: &InferenceSample) {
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
        if let Some(pressure) = omlx::hardware::memory_pressure() {
            raw.insert("memory_pressure".into(), pressure.into());
        }
        self.record(Source::Inference, raw);
    }

    pub fn record_error(&self, category: &str, extra: Map<String, Value>) {
        let mut raw = extra;
        raw.insert("category".into(), category.into());
        raw.insert("app_version".into(), app_version().into());
        if let Some(version) = self.omlx_version() {
            raw.insert("omlx_version".into(), version.into());
        }
        self.record(Source::Error, raw);
    }

    pub fn record_omlx_fault(&self, fault: OmlxFault) {
        let mut extra = Map::new();
        let category = match fault {
            OmlxFault::CrashExit { exit_code, signal, uptime_s } => {
                for (key, value) in [
                    ("exit_code", exit_code.map(i64::from)),
                    ("signal", signal.map(i64::from)),
                    ("uptime_s", uptime_s.map(|s| i64::try_from(s).unwrap_or(i64::MAX))),
                ] {
                    if let Some(value) = value {
                        extra.insert(key.into(), value.into());
                    }
                }
                "omlx_crash_exit"
            }
            OmlxFault::StartupTimeout => "omlx_startup_timeout",
            OmlxFault::Oom507 => {
                extra.insert("http_status".into(), 507.into());
                "omlx_oom_507"
            }
            OmlxFault::Auth401 => {
                extra.insert("http_status".into(), 401.into());
                "omlx_auth_401"
            }
            OmlxFault::Http(status) => {
                extra.insert("http_status".into(), status.into());
                "omlx_http_error"
            }
        };
        self.record_error(category, extra);
    }

    pub fn record_turn_fault(&self, fault: TurnFault, turn_index: usize) {
        let mut extra = Map::new();
        extra.insert("turn_index".into(), turn_index.into());
        let category = match fault {
            TurnFault::Stream { http_status: Some(status) } => {
                extra.insert("http_status".into(), status.into());
                match status {
                    507 => "omlx_oom_507",
                    401 | 403 => "omlx_auth_401",
                    _ => "omlx_http_error",
                }
            }
            TurnFault::Stream { http_status: None } => "tutor_stream_error",
            TurnFault::MalformedToolJson => "tutor_tool_malformed_json",
            TurnFault::MaxTurns => "tutor_max_turns",
        };
        self.record_error(category, extra);
    }

    /// From the explainer stage: numbers and enums only, validated again here.
    pub fn record_explainer(
        &self,
        kind: ExplainerKind,
        render_ms: Option<u64>,
        kit_fault_kind: Option<&str>,
        locale: Option<&str>,
    ) {
        let mut raw = Map::new();
        raw.insert("explainer_kind".into(), kind.as_str().into());
        raw.insert("app_version".into(), app_version().into());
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
}

/* ---------------- facts ---------------- */

pub fn app_version() -> &'static str {
    crate::updater::current_version()
}

/// `model_family` and `model_quant` for a model id; the id itself is never sent.
pub fn model_fields(model_id: &str) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("model_family".into(), omlx::model_family(model_id).into());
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

/// An oMLX install source reduced to a token; discovered servers describe themselves in prose.
pub fn omlx_source_token(source: Option<&str>) -> Option<&'static str> {
    Some(match source? {
        "didactum-app" => "didactum-app",
        "didactum-venv" => "didactum-venv",
        "external" => "external",
        s if s.contains("router") => "router",
        _ => "discovered",
    })
}

/// The hardware snapshot: chip, cores, memory, disk, versions and the active model's kind.
pub fn hardware_snapshot(
    hardware: &HardwareProfile,
    omlx_version: Option<&str>,
    omlx_source: Option<&str>,
    active_model: Option<&str>,
) -> Map<String, Value> {
    let mut raw = Map::new();
    let mut put = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            raw.insert(key.into(), value);
        }
    };
    // Fixed for the life of the process, and `ioreg` is not free: probe once.
    static CHIP: OnceLock<(Option<String>, Option<u64>)> = OnceLock::new();
    let (chip, cores) = CHIP.get_or_init(|| (omlx::hardware::chip_model(), omlx::hardware::gpu_core_count()));
    put("chip_model", chip.clone().map(Value::from));
    put("gpu_cores", cores.map(Value::from));
    put("ram_gb", Some(json!(hardware.total_ram_gb.round())));
    put("ram_tier", Some(hardware.tier.clone().into()));
    put("wired_limit_mb", omlx::hardware::wired_limit_mb().map(Value::from));
    put("free_disk_gb", Some(json!(hardware.free_disk_gb.round())));
    put("macos_major", omlx::hardware::macos_major_version().map(Value::from));
    put("app_version", Some(app_version().into()));
    put("omlx_version", omlx_version.map(Value::from));
    put("omlx_source", omlx_source_token(omlx_source).map(Value::from));
    // The oMLX app ships precompiled Metal kernels; a source build in a venv does not.
    put(
        "has_native_kernels",
        match omlx_source {
            Some("didactum-app") => Some(true.into()),
            Some("didactum-venv") => Some(false.into()),
            _ => None,
        },
    );
    if let Some(model) = active_model {
        for (key, value) in model_fields(model) {
            raw.insert(key, value);
        }
    }
    raw
}

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// `2026-12-05T17:21:00Z`, from Unix seconds (UTC, proleptic Gregorian).
pub fn iso8601(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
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
    }

    impl Fake {
        fn answering(status: u16, retry_after: Option<Duration>) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                status,
                retry_after,
                last_body: Mutex::new(None),
            })
        }
        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl Transport for Fake {
        fn post<'a>(&'a self, _url: &'a str, body: Value) -> BoxFuture<'a, Result<PostOutcome, String>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.last_body.lock().unwrap() = Some(body);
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
        assert!(!telemetry.record_hardware(error_event(), 1_000));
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
            "omlx_version": "0.8.1",
        });
        let out = sanitize(Source::Error, raw.as_object().unwrap()).unwrap();
        assert_eq!(
            Value::Object(out),
            json!({ "category": "tutor_stream_error", "http_status": 599, "omlx_version": "0.8.1" })
        );
        // No known category: the event is dropped whole.
        let bogus = json!({ "category": "arbitrary text" });
        assert!(sanitize(Source::Error, bogus.as_object().unwrap()).is_none());

        let hw = json!({
            "chip_model": "Apple M3 Pro", "ram_tier": "Compact Tier", "model_family": "inkling",
            "omlx_source": "running oMLX (127.0.0.1:8000)", "hostname": "someones-mac",
        });
        let out = sanitize(Source::Hardware, hw.as_object().unwrap()).unwrap();
        assert_eq!(Value::Object(out), json!({ "chip_model": "Apple M3 Pro", "model_family": "inkling" }));
        assert_eq!(omlx_source_token(Some("running oMLX (127.0.0.1:8000)")), Some("discovered"));
    }

    #[test]
    fn hardware_is_sent_once_a_day_unless_a_version_or_model_changes() {
        let fake = Fake::answering(204, None);
        let telemetry = setup(true, false, &fake);
        let snap = |model: &str| -> Map<String, Value> {
            json!({ "app_version": "0.1.0", "omlx_version": "0.8.1", "model_family": "inkling", "model_quant": model })
                .as_object()
                .unwrap()
                .clone()
        };
        let day = HARDWARE_EVERY_SECS;
        assert!(telemetry.record_hardware(snap("4bit"), 1_000));
        assert!(!telemetry.record_hardware(snap("4bit"), 1_000 + day - 1));
        assert!(telemetry.record_hardware(snap("8bit"), 1_000 + day - 1), "model changed");
        assert!(!telemetry.record_hardware(snap("8bit"), 1_000 + day));
        assert!(telemetry.record_hardware(snap("8bit"), 1_000 + 2 * day), "a day later");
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
}
