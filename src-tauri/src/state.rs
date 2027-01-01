use protocol::clock::now_millis;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use content::{
    BlobStore, ContentError, ContentServerHandle, RuntimeAssetsOverride, RuntimeAssetsSlot,
    ShowingRegistry, StoreSlot,
};
use db::{CreateExplainerInput, DidactumDb};
use local_engine::{LocalEngineConfig, LocalEngineSupervisor};
use protocol::{
    ApiError, ErrorCode, ExplainerDetail, InstallProgress, KioskStatus, LocalEngineStatus, ProfileSummary,
    ProfilesState, TutorStreamEvent,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tutor::CancelToken;

use crate::agy::{canonical_provider, AgyManager, DEFAULT_EFFORT, PROVIDER_AGY, PROVIDER_CUSTOM, PROVIDER_LOCAL_ENGINE};
use crate::airdrop::{AirDropConfig, AirDropInbox};
use crate::cast::{CastFrameEvent, CastReceiver, CastStatus, DeckCommandEvent};
pub use crate::cast::{EVENT_CAST_FRAME, EVENT_CAST_STATUS, EVENT_DECK_COMMAND};
pub use crate::cast_sender::EVENT_CAST_SEND_STATUS;
use crate::cast_sender::{CastSendStatus, CastSender};
pub use crate::cast_sight::EVENT_CAST_SIGHT_UPDATE;
use crate::cast_sight::{CastSightEngine, CastSightState};
use crate::claude_cli::{ClaudeCliManager, DEFAULT_CLAUDE_MODEL, PROVIDER_CLAUDE};
use crate::hot_update::{HotBundleManager, HotProtocolResponse, HotStartupOutcome};
use crate::kiosk::KioskManager;
pub use crate::kiosk::{EVENT_KIOSK_STATUS, EVENT_KIOSK_UNLOCK_REQUESTED};
pub use crate::phone_drop::EVENT_PHONE_DROP_ATTACHED;
use crate::phone_drop::{PhoneDropAttachedEvent, PhoneDropServer};
use crate::profiles::{ActiveProfile, ProfileManager};
use crate::steward::StewardEngine;
use crate::telemetry::Telemetry;
use crate::updater::{Tools as UpdaterTools, Updater};

/// Sent to every reader after the bus dropped events for it.
pub const EVENT_RESYNC: &str = protocol::brand_msg!("resync");

pub const EVENT_TUTOR: &str = protocol::brand_msg!("tutor-event");
pub const EVENT_INSTALL_PROGRESS: &str = protocol::brand_msg!("install-progress");
pub const EVENT_LIBRARY_CHANGED: &str = protocol::brand_msg!("library-changed");
pub const EVENT_LESSON_BUILD: &str = protocol::brand_msg!("lesson-build");
pub const EVENT_LICENSE_INVITE: &str = protocol::brand_msg!("license-invite");
pub const EVENT_TASK: &str = protocol::brand_msg!("task");
pub const EVENT_LOCAL_ENGINE_STATUS: &str = protocol::brand_msg!("local-engine-status");
pub const EVENT_AIRDROP_RECEIVED: &str = protocol::brand_msg!("airdrop-received");
pub const EVENT_AIRDROP_WARNING: &str = protocol::brand_msg!("airdrop-warning");
pub const EVENT_APP_UPDATE_READY: &str = protocol::brand_msg!("app-update-ready");
pub const EVENT_HOT_UPDATE_APPLIED: &str = protocol::brand_msg!("hot-update-applied");
pub const EVENT_PROFILE_SWITCHED: &str = protocol::brand_msg!("profile-switched");
pub const EVENT_LANGUAGE_CHANGED: &str = protocol::brand_msg!("language-changed");
pub const EVENT_STAGE_PULSE: &str = protocol::brand_msg!("stage-pulse");
pub const EVENT_STAGE_RPC_OPS: &str = protocol::brand_msg!("stage-rpc-ops");
pub const EVENT_CONTROL: &str = protocol::brand_msg!("control");
pub const EVENT_MENU: &str = protocol::brand_msg!("menu");

const DEFAULT_APP_ORIGINS: &[&str] = &[
    "tauri://localhost",
    "http://tauri.localhost",
    "http://localhost:1420",
    "http://127.0.0.1:1420",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryChangedPayload {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explainer_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<i64>,
    /// The explainer is the recap of a Cast session that just ended.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cast_recap: bool,
    /// True only when new work arrived (new lesson, new version, or flashcards).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fresh: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Set when a background build saved this, with the chat that asked for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_id: Option<String>,
}

/// Unified event envelope broadcast to both Tauri windows and headless SSE subscribers.
#[derive(Debug, Clone)]
pub enum AppEvent {
    /// An event of a reply, and the turn it belongs to: a late one must not end the next turn.
    TutorEvent(TutorStreamEvent, Option<Arc<str>>),
    InstallProgress(InstallProgress),
    LibraryChanged(LibraryChangedPayload),
    /// One background lesson build changed or moved on.
    LessonBuild(protocol::types::LessonBuildView),
    /// An invite link was opened. `code` waits for the person when a licence is already here.
    LicenseInvite {
        code: Option<String>,
        error: Option<String>,
    },
    /// The folder task moved on.
    Task(Box<crate::tasks::TaskView>),
    LocalEngineStatus(LocalEngineStatus),
    KioskStatus(KioskStatus),
    KioskUnlockRequested,
    AirDropReceived {
        id: String,
        path: String,
        filename: String,
        size_bytes: u64,
        kind: String,
        via_airdrop: bool,
        title: Option<String>,
        source_app: Option<String>,
        service_action: Option<String>,
        original_chars: Option<usize>,
        kept_chars: Option<usize>,
    },
    /// The AirDrop watcher cannot do its job (for example, no access to Downloads).
    AirDropWarning {
        message: String,
    },
    AppUpdateReady {
        version: String,
        notes: String,
    },
    /// A live hot bundle was activated in-place with zero restart; WebView should refresh cleanly.
    HotUpdateApplied {
        version: String,
        build_sha: Option<String>,
        notes: String,
    },
    /// Another learner is now active: everything learner-specific must be reloaded.
    ProfileSwitched(ProfileSummary),
    /// The learner's language changed (from Settings or from the tutor).
    LanguageChanged(protocol::locale::Locale),
    /// LAN Cast receiver state changed (started, stopped, connected device, sight config).
    CastStatus(CastStatus),
    /// LAN Cast sender state changed (sending, target, frame count, PIN prompt).
    CastSendStatus(CastSendStatus),
    /// A new live frame arrived on the LAN Cast receiver.
    CastFrame(CastFrameEvent),
    /// Proactive Teacher Sight status or coaching feedback updated.
    CastSightUpdate(CastSightState),
    /// Remote presenter clicker command targeting the currently open `<didactum-deck>`.
    DeckCommand(DeckCommandEvent),
    /// A file uploaded over local Wi-Fi via "Attach → From phone" landed and was stored.
    PhoneDropAttached(PhoneDropAttachedEvent),
    /// A validated, rate-limited semantic Stage haptic pulse event broadcast to frontend listeners.
    StagePulse {
        kind: String,
        target: Option<String>,
    },
    /// Live Stage delta pushed by an external `stage_rpc` client (e.g. `didactum-mcp`),
    /// delivered off the tutor-turn stream so open chats never hang in `streaming` state.
    StageRpcOps {
        delta: Value,
        bet_gate: bool,
    },
    /// Agent control presence, consent, pointer and `show` events.
    Control(crate::control::ControlEvent),
    /// The event bus dropped events for a slow reader; reload everything that events keep fresh.
    Resync,
}

impl AppEvent {
    pub fn name(&self) -> &'static str {
        match self {
            Self::TutorEvent(..) => EVENT_TUTOR,
            Self::InstallProgress(_) => EVENT_INSTALL_PROGRESS,
            Self::LibraryChanged(_) => EVENT_LIBRARY_CHANGED,
            Self::LessonBuild(_) => EVENT_LESSON_BUILD,
            Self::LicenseInvite { .. } => EVENT_LICENSE_INVITE,
            Self::Task(_) => EVENT_TASK,
            Self::LocalEngineStatus(_) => EVENT_LOCAL_ENGINE_STATUS,
            Self::KioskStatus(_) => EVENT_KIOSK_STATUS,
            Self::KioskUnlockRequested => EVENT_KIOSK_UNLOCK_REQUESTED,
            Self::AirDropReceived { .. } => EVENT_AIRDROP_RECEIVED,
            Self::AirDropWarning { .. } => EVENT_AIRDROP_WARNING,
            Self::AppUpdateReady { .. } => EVENT_APP_UPDATE_READY,
            Self::HotUpdateApplied { .. } => EVENT_HOT_UPDATE_APPLIED,
            Self::ProfileSwitched(_) => EVENT_PROFILE_SWITCHED,
            Self::LanguageChanged(_) => EVENT_LANGUAGE_CHANGED,
            Self::CastStatus(_) => EVENT_CAST_STATUS,
            Self::CastSendStatus(_) => EVENT_CAST_SEND_STATUS,
            Self::CastFrame(_) => EVENT_CAST_FRAME,
            Self::CastSightUpdate(_) => EVENT_CAST_SIGHT_UPDATE,
            Self::DeckCommand(_) => EVENT_DECK_COMMAND,
            Self::PhoneDropAttached(_) => EVENT_PHONE_DROP_ATTACHED,
            Self::StagePulse { .. } => EVENT_STAGE_PULSE,
            Self::StageRpcOps { .. } => EVENT_STAGE_RPC_OPS,
            Self::Control(_) => EVENT_CONTROL,
            Self::Resync => EVENT_RESYNC,
        }
    }

    pub fn payload(&self) -> Value {
        match self {
            Self::TutorEvent(ev, turn_id) => {
                let mut value = serde_json::to_value(ev).unwrap_or_else(|_| json!({}));
                if let Some(turn_id) = turn_id {
                    value["turn_id"] = json!(&**turn_id);
                }
                value
            }
            Self::InstallProgress(p) => serde_json::to_value(p).unwrap_or_else(|_| json!({})),
            Self::LibraryChanged(p) => serde_json::to_value(p).unwrap_or_else(|_| json!({})),
            Self::LessonBuild(v) => serde_json::to_value(v).unwrap_or_else(|_| json!({})),
            Self::LicenseInvite { code, error } => json!({ "code": code, "error": error }),
            Self::Task(v) => serde_json::to_value(v).unwrap_or_else(|_| json!({})),
            Self::LocalEngineStatus(s) => serde_json::to_value(s).unwrap_or_else(|_| json!({})),
            Self::KioskStatus(s) => serde_json::to_value(s).unwrap_or_else(|_| json!({})),
            Self::KioskUnlockRequested => json!({}),
            Self::AirDropReceived {
                id,
                path,
                filename,
                size_bytes,
                kind,
                via_airdrop,
                title,
                source_app,
                service_action,
                original_chars,
                kept_chars,
            } => {
                let mut map = serde_json::Map::new();
                map.insert("id".into(), json!(id));
                map.insert("path".into(), json!(path));
                map.insert("filename".into(), json!(filename));
                map.insert("sizeBytes".into(), json!(size_bytes));
                map.insert("kind".into(), json!(kind));
                map.insert("viaAirdrop".into(), json!(via_airdrop));
                map.insert("title".into(), json!(title));
                if let Some(app) = source_app {
                    map.insert("sourceApp".into(), json!(app));
                }
                if let Some(action) = service_action {
                    map.insert("serviceAction".into(), json!(action));
                }
                if let Some(orig) = original_chars {
                    map.insert("originalChars".into(), json!(orig));
                }
                if let Some(kept) = kept_chars {
                    map.insert("keptChars".into(), json!(kept));
                }
                Value::Object(map)
            }
            Self::AirDropWarning { message } => json!({ "message": message }),
            Self::AppUpdateReady { version, notes } => {
                json!({ "version": version, "notes": notes })
            }
            Self::HotUpdateApplied {
                version,
                build_sha,
                notes,
            } => json!({ "version": version, "buildSha": build_sha, "notes": notes }),
            Self::ProfileSwitched(profile) => json!({ "profile": profile }),
            Self::LanguageChanged(locale) => json!({ "locale": locale.code, "dir": locale.dir() }),
            Self::CastStatus(s) => serde_json::to_value(s).unwrap_or_else(|_| json!({})),
            Self::CastSendStatus(s) => serde_json::to_value(s).unwrap_or_else(|_| json!({})),
            Self::CastFrame(f) => serde_json::to_value(f).unwrap_or_else(|_| json!({})),
            Self::CastSightUpdate(s) => serde_json::to_value(s).unwrap_or_else(|_| json!({})),
            Self::DeckCommand(c) => serde_json::to_value(c).unwrap_or_else(|_| json!({})),
            Self::PhoneDropAttached(e) => serde_json::to_value(e).unwrap_or_else(|_| json!({})),
            Self::StagePulse { kind, target } => json!({ "kind": kind, "target": target }),
            Self::StageRpcOps { delta, bet_gate } => {
                json!({ "delta": delta, "betGate": bet_gate })
            }
            Self::Control(ev) => serde_json::to_value(ev).unwrap_or_else(|_| json!({})),
            Self::Resync => json!({}),
        }
    }

    /// Something a learner did, even when it reached Didactum from outside (an AirDrop).
    pub fn is_learner_activity(&self) -> bool {
        matches!(
            self,
            Self::AirDropReceived { .. }
                | Self::ProfileSwitched(_)
                | Self::CastFrame(_)
                | Self::DeckCommand(_)
                | Self::PhoneDropAttached(_)
        )
    }

    pub fn library_changed(
        explainer_id: Option<String>,
        slug: Option<String>,
        version: Option<i64>,
    ) -> Self {
        Self::LibraryChanged(LibraryChangedPayload {
            explainer_id,
            slug,
            version,
            cast_recap: false,
            fresh: false,
            title: None,
            kind: None,
            conversation_id: None,
            build_id: None,
        })
    }

    pub fn arrived(detail: &ExplainerDetail) -> Self {
        Self::LibraryChanged(LibraryChangedPayload {
            explainer_id: Some(detail.summary.id.clone()),
            slug: Some(detail.summary.slug.clone()),
            version: Some(detail.summary.current_version),
            cast_recap: false,
            fresh: true,
            title: Some(detail.summary.title.clone()),
            kind: Some(detail.summary.kind.as_str().to_string()),
            conversation_id: None,
            build_id: None,
        })
    }

    pub fn cast_recap(explainer_id: String, slug: String) -> Self {
        Self::LibraryChanged(LibraryChangedPayload {
            explainer_id: Some(explainer_id),
            slug: Some(slug),
            version: None,
            cast_recap: true,
            fresh: false,
            title: None,
            kind: None,
            conversation_id: None,
            build_id: None,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub theme: String,
    #[serde(default = "protocol::markup::default_skin")]
    pub skin: String,
    pub offline_mode: bool,
    pub active_model: Option<String>,
    pub onboarding_completed: bool,
    /// Where to look for app updates; `None` means no update channel.
    #[serde(default)]
    pub update_url: Option<String>,
    /// The learner's consent to telemetry. Effective only when `offline_mode` is off.
    #[serde(default = "default_true")]
    pub telemetry_enabled: bool,
    #[serde(default = "default_true")]
    pub kiosk_allow_airdrop: bool,
    #[serde(default)]
    pub thinking_enabled: bool,
    /// Selected tutor engine provider: `"local_engine"` (local default), `"agy"`, or `"claude"`.
    #[serde(default = "default_engine_provider")]
    pub engine_provider: String,
    /// Selected `agy` CLI model id (clean base model id or full id) when using `agy`.
    #[serde(default)]
    pub agy_model: Option<String>,
    /// Selected `agy` CLI reasoning effort (`low | medium | high | xhigh | max`).
    #[serde(default = "default_agy_effort")]
    pub agy_effort: String,
    /// Selected Claude Code CLI model id (`sonnet | opus | haiku` or explicit id).
    #[serde(default = "default_claude_model")]
    pub claude_model: Option<String>,
    /// Selected Claude Code CLI reasoning effort (`low | medium | high | xhigh | max`).
    #[serde(default = "default_agy_effort")]
    pub claude_effort: String,
    /// The learner entered a key for an external model server. The key itself never leaves the backend.
    #[serde(default)]
    pub local_engine_api_key_set: bool,
    /// Endpoint of an Ollama, LM Studio, llama.cpp, MLX-LM or other OpenAI-compatible server.
    #[serde(default)]
    pub custom_endpoint_url: Option<String>,
    /// Model id served by that endpoint.
    #[serde(default)]
    pub custom_model: Option<String>,
    /// A key is stored for the endpoint. The key itself never leaves the backend.
    #[serde(default)]
    pub custom_api_key_set: bool,
    /// What the person asked of every reply, as the system prompt carries it.
    #[serde(default)]
    pub custom_instructions: Option<String>,
    #[serde(default = "default_true")]
    pub keep_awake: bool,
    /// The first steps were taken or skipped.
    #[serde(default)]
    pub walkthrough_completed: bool,
}

fn default_true() -> bool {
    true
}

fn default_engine_provider() -> String {
    PROVIDER_LOCAL_ENGINE.to_string()
}

fn default_agy_effort() -> String {
    DEFAULT_EFFORT.to_string()
}

fn default_claude_model() -> Option<String> {
    Some(DEFAULT_CLAUDE_MODEL.to_string())
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: protocol::markup::DEFAULT_THEME.to_string(),
            skin: protocol::markup::default_skin(),
            offline_mode: true,
            active_model: None,
            onboarding_completed: false,
            update_url: None,
            // Opt-out where a classroom's own policy covers it, opt-in everywhere else.
            telemetry_enabled: protocol::product::has_mode("study"),
            kiosk_allow_airdrop: true,
            thinking_enabled: false,
            engine_provider: default_engine_provider(),
            agy_model: None,
            agy_effort: default_agy_effort(),
            claude_model: default_claude_model(),
            claude_effort: default_agy_effort(),
            local_engine_api_key_set: false,
            custom_endpoint_url: None,
            custom_model: None,
            custom_api_key_set: false,
            custom_instructions: None,
            keep_awake: true,
            walkthrough_completed: false,
        }
    }
}

impl AppSettings {
    /// Telemetry may leave the machine only with consent AND offline mode off.
    pub fn telemetry_allowed(&self) -> bool {
        self.telemetry_enabled && !self.offline_mode
    }
}

/// Machine setting holding the key a learner entered for an external model server.
pub const SETTING_LOCAL_ENGINE_API_KEY: &str = "local_engine_api_key";
/// Where releases through 1.6.0 keep that key. Read until the learner next saves or clears it, so
/// an update that rolls back still finds it.
pub const LEGACY_SETTING_ENGINE_API_KEY: &str = "omlx_api_key";
/// Machine settings of the custom OpenAI-compatible engine.
pub const SETTING_CUSTOM_URL: &str = "custom_endpoint_url";
pub const SETTING_CUSTOM_MODEL: &str = "custom_model";
pub const SETTING_CUSTOM_API_KEY: &str = "custom_api_key";

/// What the person asked of every reply; each profile has its own.
pub const SETTING_CUSTOM_INSTRUCTIONS: &str = "custom_instructions";
pub const SETTING_KEEP_AWAKE: &str = "keep_awake";
pub const SETTING_WALKTHROUGH_COMPLETED: &str = "walkthrough_completed";

const ENGINE_DIR: &str = "local-engine";
/// The engine folder of releases through 1.6.0.
const LEGACY_ENGINE_DIR: &str = "omlx";

/// The engine folder in `data_dir`, moved from its old name on the first launch that finds one.
/// A link stays under the old name for a build that is rolled back to, and an old folder that
/// cannot be moved is used where it is.
fn engine_dir(data_dir: &Path) -> PathBuf {
    let (dir, legacy) = (data_dir.join(ENGINE_DIR), data_dir.join(LEGACY_ENGINE_DIR));
    let exists = |path: &Path| std::fs::symlink_metadata(path).is_ok();
    if exists(&dir) || !exists(&legacy) {
        return dir;
    }
    if let Err(error) = std::fs::rename(&legacy, &dir) {
        // Another process may have moved it first.
        if exists(&dir) {
            return dir;
        }
        tracing::warn!(%error, "could not rename the engine folder; using it where it is");
        return legacy;
    }
    #[cfg(unix)]
    if let Err(error) = std::os::unix::fs::symlink(ENGINE_DIR, &legacy) {
        tracing::warn!(%error, "could not link the old engine folder name");
    }
    dir
}

/// The saved server key, under its current or its old name. A cleared key is `null`, which wins.
fn stored_server_key(machine_db: &DidactumDb) -> Result<Option<Value>, ApiError> {
    Ok(match machine_db.get_setting(SETTING_LOCAL_ENGINE_API_KEY)? {
        None => machine_db.get_setting(LEGACY_SETTING_ENGINE_API_KEY)?,
        stored => stored,
    })
}

/// Saves the server key, or clears it with `null`, leaving no copy under the old name.
pub fn save_server_key(machine_db: &DidactumDb, key: &Value) -> Result<(), ApiError> {
    machine_db.set_setting(SETTING_LOCAL_ENGINE_API_KEY, key)?;
    machine_db.delete_setting(LEGACY_SETTING_ENGINE_API_KEY)?;
    Ok(())
}

pub const OFFLINE_CUSTOM_MSG: &str =
    "Strict Offline Mode only allows servers on this Mac. Turn it off to use a server on your network.";

/// Normalizes a learner-entered endpoint to `scheme://host[:port]` (a trailing `/v1` is dropped)
/// and refuses one that Strict Offline Mode forbids: only loopback hosts pass while it is on.
pub fn validate_custom_endpoint(raw: &str, offline_mode: bool) -> Result<String, ApiError> {
    let trimmed = raw.trim().trim_end_matches('/');
    let url = trimmed.strip_suffix("/v1").unwrap_or(trimmed).trim_end_matches('/');
    if !(url.starts_with("http://") || url.starts_with("https://")) || url.len() < 9 || url.contains(char::is_whitespace) {
        return Err(ApiError::bad_request("Enter the server address, like http://192.0.2.20:1234."));
    }
    if offline_mode && !local_engine::is_loopback_url(url) {
        return Err(ApiError::new(ErrorCode::Forbidden, OFFLINE_CUSTOM_MSG));
    }
    Ok(url.to_string())
}

/// Attachment id -> recovered page images, bounded with least-recently-used eviction.
#[derive(Default)]
pub struct VisionCache {
    map: HashMap<String, Vec<String>>,
    order: VecDeque<String>,
}

impl VisionCache {
    pub const CAPACITY: usize = 24;

    pub fn get(&self, id: &str) -> Option<&Vec<String>> {
        self.map.get(id)
    }

    /// Reads an entry and marks it most recently used.
    pub fn get_recent(&mut self, id: &str) -> Option<Vec<String>> {
        let hit = self.map.get(id).cloned()?;
        self.touch(id);
        Some(hit)
    }

    pub fn insert(&mut self, id: String, uris: Vec<String>) {
        if self.map.insert(id.clone(), uris).is_none() {
            while self.map.len() > Self::CAPACITY {
                match self.order.pop_front() {
                    Some(old) if old != id => {
                        self.map.remove(&old);
                    }
                    Some(_) => {}
                    None => break,
                }
            }
        }
        self.touch(&id);
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    fn touch(&mut self, id: &str) {
        self.order.retain(|k| k != id);
        self.order.push_back(id.to_string());
    }
}

#[derive(Debug, Clone)]
pub struct AppStateConfig {
    pub data_dir: PathBuf,
    pub extra_app_origins: Vec<String>,
    pub external_server_url: Option<String>,
    pub external_server_api_key: Option<String>,
    pub local_engine_binary_override: Option<PathBuf>,
}

/// Readiness gate for [`AppState`] so Tauri `setup` yields immediately to the AppKit
/// event loop while `AppState::init` finishes on the async runtime.
#[derive(Clone)]
pub struct AppStateGate {
    tx: tokio::sync::watch::Sender<Option<Result<Arc<AppState>, ApiError>>>,
}

impl AppStateGate {
    pub fn new() -> Self {
        let (tx, _) = tokio::sync::watch::channel(None);
        Self { tx }
    }

    pub fn resolve(&self, outcome: Result<Arc<AppState>, ApiError>) {
        // `send()` is a no-op when zero receivers exist (dropping the initial `_` receiver),
        // which would leave `None` stored forever and wedge every subsequent `wait()`.
        self.tx.send_replace(Some(outcome));
    }

    pub fn get_ready(&self) -> Option<Arc<AppState>> {
        self.tx
            .borrow()
            .as_ref()
            .and_then(|res| res.as_ref().ok().cloned())
    }

    pub async fn wait(&self) -> Result<Arc<AppState>, ApiError> {
        let mut rx = self.tx.subscribe();
        let outcome = rx
            .wait_for(|v| v.is_some())
            .await
            .map_err(|_| ApiError::internal("backend initialization channel closed"))?
            .as_ref()
            .cloned()
            .unwrap_or_else(|| Err(ApiError::internal("backend state unavailable")));
        outcome
    }
}

impl Default for AppStateGate {
    fn default() -> Self {
        Self::new()
    }
}

/// A variable's trimmed value; unset or blank is `None`.
pub fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// The first of `keys` that holds a non-blank value.
pub fn first_env_non_empty(keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| env_non_empty(k))
}

/// The library folder: `DIDACTUM_DATA_DIR`, else `didactum` in the platform data directory.
/// The app, the headless server and the MCP sidecar all open the library through this.
pub fn resolve_data_dir() -> PathBuf {
    std::env::var_os(protocol::brand_env!("DATA_DIR"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            protocol::control::default_data_dir()
                .unwrap_or_else(|| PathBuf::from(".").join(protocol::control::DATA_DIR_NAME))
        })
}

impl AppStateConfig {
    pub fn from_env() -> Self {
        let data_dir = resolve_data_dir();
        let external_server_url =
            first_env_non_empty(&local_engine::SERVER_URL_VARS.map(|(var, _)| var));
        let external_server_api_key = first_env_non_empty(&local_engine::SERVER_KEY_VARS);

        Self {
            data_dir,
            extra_app_origins: Vec::new(),
            external_server_url,
            external_server_api_key,
            local_engine_binary_override: None,
        }
    }
}

/// Core shared application state for Tauri desktop commands, `TutorHost`, and headless HTTP E2E server.
pub struct AppState {
    pub data_dir: PathBuf,
    pub local_engine_dir: PathBuf,
    pub models_dir: PathBuf,
    /// Machine-wide settings, Kiosk Mode included. Never swapped.
    pub machine_db: DidactumDb,
    /// Who is studying; their database and files are swapped on a switch.
    pub profiles: ProfileManager,
    /// What the content server serves: always the active learner's files.
    store_slot: Arc<StoreSlot>,
    /// Serializes profile switches and deletes.
    profile_switch: Mutex<()>,
    pub content_origin: String,
    pub app_origins: Vec<String>,
    pub showings: Arc<ShowingRegistry>,
    runtime_override: RuntimeAssetsSlot,
    content_server: tokio::sync::Mutex<Option<ContentServerHandle>>,
    pub local_engine: LocalEngineSupervisor,
    pub agy: AgyManager,
    pub claude: ClaudeCliManager,
    pub kiosk: KioskManager,
    pub control: Arc<crate::control::ControlHub>,
    pub hot_updates: Arc<HotBundleManager>,
    pub updater: Updater,
    pub telemetry: Telemetry,
    /// The loopback address coding agents are pointed at; listens once one is connected.
    pub gateway: crate::gateway::Gateway,
    /// Held while a coding agent is connected, updated or restored.
    pub agents_lock: tokio::sync::Mutex<()>,
    pub bench: crate::hardware_bench::Bench,
    pub tasks: crate::tasks::Tasks,
    /// Keeps the Mac from sleeping under a download, a reply or a task.
    pub power: Arc<crate::power::KeepAwake>,
    pub event_tx: broadcast::Sender<AppEvent>,
    pub active_turns: Mutex<HashMap<String, CancelToken>>,
    pub active_continuation_turns: Mutex<HashMap<String, CancelToken>>,
    /// Ticks as each tutor turn starts, so background model work yields at once.
    pub(crate) turn_started: tokio::sync::watch::Sender<u64>,
    pub vision_cache: Mutex<VisionCache>,
    /// One gate per attachment id so concurrent turns share a single OCR/PDF extraction.
    pub attachment_gates: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Blob IDs currently in-flight inside `store_attachment_record`, protected from orphan sweeps.
    in_flight_attachments: Arc<Mutex<HashMap<String, usize>>>,
    /// Shared gate serializing orphan sweeps (`write`) against attachment blob-write + DB-save (`read`).
    pub(crate) attachment_sweep_lock: Arc<std::sync::RwLock<()>>,
    /// Cache directory holding `Didactum-<version>.dmg` share images when configured.
    share_cache_dir: Mutex<Option<PathBuf>>,
    showing_tokens: Mutex<HashMap<String, Vec<String>>>,
    /// Files announced to the UI; touched only by the AirDrop watcher and `ingest_airdrop_file`.
    pub airdrop: Arc<AirDropInbox>,
    airdrop_watcher: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Opt-in LAN screencast / AirPlay / DIAL receiver + periodic Teacher-Sight snapshots.
    pub cast: Arc<CastReceiver>,
    /// Opt-in LAN Cast sender for streaming this Mac's screen to another Didactum Mac.
    pub cast_sender: Arc<CastSender>,
    /// Single-flight latest-frame-wins Proactive Teacher Sight engine.
    pub cast_sight: Arc<CastSightEngine>,
    /// Idle library steward: rescue cards, links and hints, written silently.
    pub steward: StewardEngine,
    /// Lessons being written behind the chat.
    pub builds: crate::lesson_builds::LessonBuilds,
    /// One lesson version at a time: a build and a chat turn must not take the same number.
    lesson_write: Mutex<()>,
    /// On-demand ephemeral LAN file drop ("Attach → From phone").
    pub phone_drop: PhoneDropServer,
    /// When a learner last did something in Didactum (ms since the epoch).
    last_activity_ms: AtomicI64,
    /// Seconds since anyone touched the keyboard or mouse, from the OS (the macOS shim).
    system_idle_probe: OnceLock<SystemIdleProbe>,
    /// Woken when macOS announces it is about to sleep.
    pub sleep_notify: tokio::sync::Notify,
    /// Set only when the updater itself is exiting to relaunch a new build: the one
    /// exit Kiosk Mode lets through.
    pub updater_relaunching: AtomicBool,
    /// The conversation the learner last opened or wrote in.
    open_conversation: Mutex<Option<String>>,
    /// The conversation to reopen after an update relaunch, handed to the UI once.
    resume_conversation: Mutex<Option<String>>,
    /// Live Stage sessions driven by attached `didactum-mcp` (`control.sock` / `/mcp/cmd/stage_rpc`).
    pub stages: Mutex<stage::Stages>,
}

pub type SystemIdleProbe = Box<dyn Fn() -> Option<Duration> + Send + Sync>;

struct ProfileSwitchCleanup {
    leaving_db: DidactumDb,
    leaving_blobs: Arc<BlobStore>,
    recap_work: Option<crate::cast_sight::PreparedRecap>,
    old_snapshot_paths: Vec<PathBuf>,
}

impl ProfileSwitchCleanup {
    /// Persists any leaving learner's cast recap (reading its snapshot files first) and then
    /// deletes the old snapshot files from disk, all outside `profile_switch` and `CastInner`.
    fn run(self) {
        if let Some(recap) = self.recap_work {
            recap.persist_to_profile(&self.leaving_db, &self.leaving_blobs);
        }
        for path in self.old_snapshot_paths {
            let _ = std::fs::remove_file(path);
        }
    }

    fn spawn_or_run(self) {
        if self.recap_work.is_none() && self.old_snapshot_paths.is_empty() {
            return;
        }
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn_blocking(move || self.run());
        } else {
            self.run();
        }
    }
}

impl AppState {
    pub async fn init(config: AppStateConfig) -> Result<Self, ApiError> {
        std::fs::create_dir_all(&config.data_dir).map_err(|e| {
            ApiError::internal(format!(
                "failed to create data directory {}: {e}",
                config.data_dir.display()
            ))
        })?;

        let machine_db = crate::profiles::open_machine_db(&config.data_dir)?;
        let profiles = ProfileManager::load(&config.data_dir)?;
        let store_slot = Arc::new(StoreSlot::new(profiles.active().blobs));

        let mut app_origins: Vec<String> = DEFAULT_APP_ORIGINS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        for origin in config.extra_app_origins {
            let trimmed = origin.trim().trim_end_matches('/').to_string();
            if !trimmed.is_empty() && !app_origins.contains(&trimmed) {
                app_origins.push(trimmed);
            }
        }

        let content_server =
            ContentServerHandle::spawn_with_slot(Arc::clone(&store_slot), app_origins.clone())
                .await
                .map_err(content_error_to_api)?;
        let content_origin = content_server.origin.clone();
        let showings = Arc::clone(&content_server.registry);
        let runtime_override = content_server.runtime_override_slot();

        let offline_mode = machine_db
            .get_setting("offline_mode")?
            .and_then(|v| v.as_bool())
            .unwrap_or(true);

        let local_engine_dir = engine_dir(&config.data_dir);
        let models_dir = config.data_dir.join("models");
        let mut local_engine_cfg = LocalEngineConfig::new(&local_engine_dir, &models_dir);
        local_engine_cfg.offline_mode = offline_mode;
        // Without an explicit override, `refresh_health` may find a server that was started
        // after Didactum launched.
        local_engine_cfg.auto_discover =
            config.external_server_url.is_none() && config.local_engine_binary_override.is_none();
        local_engine_cfg.external_base_url = config.external_server_url;
        local_engine_cfg.external_api_key = config.external_server_api_key;
        local_engine_cfg.binary_override = config.local_engine_binary_override;

        // `sw_vers`, `uname` and `sysctl` block, so they run beside the port probe and hot-bundle sync.
        let hot_updates = Arc::new(HotBundleManager::new(&config.data_dir));
        let startup = {
            let (hot_updates, slot) = (Arc::clone(&hot_updates), runtime_override.clone());
            tokio::task::spawn_blocking(move || {
                hot_updates.startup_sync(crate::updater::current_version(), &slot)
            })
        };
        let hardware_dir = local_engine_cfg.models_dir.clone();
        let hardware = tokio::task::spawn_blocking(move || local_engine::probe_hardware(&hardware_dir));
        let discover =
            local_engine_cfg.external_base_url.is_none() && local_engine_cfg.binary_override.is_none();
        let (hardware, discovered_local, startup_outcome) = tokio::join!(
            hardware,
            async {
                if discover {
                    local_engine::discover_external_server().await
                } else {
                    None
                }
            },
            startup
        );
        let hardware =
            hardware.map_err(|e| ApiError::internal(format!("hardware probe failed: {e}")))?;
        let auto_discovered = discovered_local.is_some();
        let mut local_engine = LocalEngineSupervisor::with_hardware(local_engine_cfg, hardware);
        // `ioreg` blocks.
        if let Ok((chip, gpu_cores)) = tokio::task::spawn_blocking(crate::telemetry::chip_and_cores).await {
            local_engine.update_pace(|pace| {
                pace.gpu.chip = chip.clone().unwrap_or_default();
                pace.gpu.gpu_cores = *gpu_cores;
            });
        }
        if let Some(found) = discovered_local {
            tracing::info!(
                base_url = %found.base_url,
                source = %found.source,
                "discovered a running local model server"
            );
            local_engine = local_engine.with_discovered_server(found);
        }
        if discover {
            local_engine.note_startup_probe();
        }
        local_engine.set_external_api_key(
            stored_server_key(&machine_db)?
                .and_then(|v| v.as_str().map(str::to_string)),
        );
        // Machine-wide like Kiosk and the local engine: the install id, the outbox and consent survive a
        // learner switch.
        let telemetry = Telemetry::new(machine_db.clone());
        telemetry.set_host_facts(&local_engine.status().hardware);
        {
            let (observer, local_engine_log) = (telemetry.clone(), local_engine.log_ring());
            let hardware = local_engine.status().hardware;
            local_engine.set_fault_observer(Arc::new(move |fault| {
                observer.record_local_engine_fault(fault);
                // One report for each crash.
                if !observer.send_engine_crash(fault, &hardware) {
                    observer.record_local_engine_crash_report(fault, &local_engine_log.snapshot());
                }
            }));
        }
        local_engine.restore_active_model(
            machine_db
                .get_setting("active_model")?
                .and_then(|v| v.as_str().map(str::to_string)),
        );
        // Discovery has already proven the server is there: its model list loads behind the
        // window, and the first status request joins this probe.
        if auto_discovered {
            let local_engine = local_engine.clone();
            tokio::spawn(async move {
                local_engine.refresh_health().await;
            });
        }
        let (event_tx, _) = broadcast::channel(512);
        let kiosk = KioskManager::new();
        kiosk.set_allow_airdrop(
            machine_db
                .get_setting("kiosk_allow_airdrop")?
                .and_then(|v| v.as_bool())
                .unwrap_or(AppSettings::default().kiosk_allow_airdrop),
        );
        {
            let status_tx = event_tx.clone();
            kiosk.set_status_observer(Arc::new(move |status| {
                let _ = status_tx.send(AppEvent::KioskStatus(status));
            }));
        }

        // Everything that can fail has started: tell a pending update relaunch this build works.
        crate::updater::write_boot_ok(&config.data_dir);

        match startup_outcome
            .map_err(|e| ApiError::internal(format!("hot update startup failed: {e}")))?
        {
            HotStartupOutcome::None => {}
            HotStartupOutcome::Loaded {
                version,
                runtime_version,
            } => {
                tracing::info!(
                    version = %version,
                    runtime_version = %runtime_version,
                    "loaded active live hot-update bundle"
                );
            }
            HotStartupOutcome::SupersededByNative {
                pruned_version,
                native_version,
            } => {
                tracing::info!(
                    pruned_version = %pruned_version,
                    native_version = %native_version,
                    "pruned older hot-update bundle superseded by newer native binary"
                );
            }
            HotStartupOutcome::RolledBack { version, reason } => {
                tracing::warn!(
                    version = %version,
                    reason = %reason,
                    "rolled back unhealthy hot-update bundle to compiled-in assets"
                );
                let mut extra = serde_json::Map::new();
                extra.insert("kind".into(), json!(reason));
                telemetry.record_error("hot_update_rollback", extra);
            }
        }
        let updater = Updater::with_hot_manager(UpdaterTools::default(), Arc::clone(&hot_updates))
            .with_machine_db(machine_db.clone());

        showings
            .set_locale(&crate::tutor_host::load_learner_profile(&profiles.active().db).language);

        let cast_dir = profiles
            .profile_dir(&profiles.active().id)
            .join("cast_snapshots");
        let cast_tls_dir = config.data_dir.join("cast_tls");
        let cast = Arc::new(CastReceiver::with_tls_dir(
            cast_dir,
            cast_tls_dir,
            event_tx.clone(),
        ));
        cast.set_hot_updates(Arc::clone(&hot_updates));
        let cast_sender = Arc::new(CastSender::new(event_tx.clone()));
        let cast_sight = Arc::new(CastSightEngine::new(Arc::clone(&cast), event_tx.clone()));
        let control = Arc::new(crate::control::ControlHub::new(
            &config.data_dir,
            event_tx.clone(),
        ));

        let keep_awake = machine_db.get_setting(SETTING_KEEP_AWAKE)?.and_then(|v| v.as_bool());
        let power = crate::power::KeepAwake::new(keep_awake.unwrap_or(true));

        Ok(Self {
            data_dir: config.data_dir,
            local_engine_dir,
            models_dir,
            machine_db,
            profiles,
            store_slot,
            profile_switch: Mutex::new(()),
            content_origin,
            app_origins,
            showings,
            runtime_override,
            content_server: tokio::sync::Mutex::new(Some(content_server)),
            local_engine,
            agy: AgyManager::new(),
            claude: ClaudeCliManager::new(),
            kiosk,
            control,
            hot_updates,
            updater,
            telemetry,
            agents_lock: tokio::sync::Mutex::new(()),
            bench: crate::hardware_bench::Bench::default(),
            tasks: crate::tasks::Tasks::default(),
            gateway: crate::gateway::Gateway::new(protocol::product::GATEWAY_PORT).keeping_awake(Arc::clone(&power)),
            power,
            event_tx,
            active_turns: Mutex::new(HashMap::new()),
            active_continuation_turns: Mutex::new(HashMap::new()),
            turn_started: tokio::sync::watch::Sender::new(0),
            builds: Default::default(),
            lesson_write: Mutex::new(()),
            vision_cache: Mutex::new(VisionCache::default()),
            attachment_gates: Mutex::new(HashMap::new()),
            in_flight_attachments: Arc::new(Mutex::new(HashMap::new())),
            attachment_sweep_lock: Arc::new(std::sync::RwLock::new(())),
            share_cache_dir: Mutex::new(None),
            showing_tokens: Mutex::new(HashMap::new()),
            airdrop: Arc::new(AirDropInbox::default()),
            airdrop_watcher: Mutex::new(None),
            cast,
            cast_sender,
            cast_sight,
            steward: StewardEngine::new(),
            phone_drop: PhoneDropServer::new(),
            last_activity_ms: AtomicI64::new(now_millis()),
            system_idle_probe: OnceLock::new(),
            sleep_notify: tokio::sync::Notify::new(),
            updater_relaunching: AtomicBool::new(false),
            open_conversation: Mutex::new(None),
            resume_conversation: Mutex::new(None),
            stages: Mutex::new(stage::Stages::default()),
        })
    }

    /// A learner did something: a silent update waits another full idle period.
    pub fn touch_activity(&self) {
        self.last_activity_ms.fetch_max(now_millis(), Ordering::SeqCst);
    }

    /// How long nobody has used Didactum — nor, where the OS says, the Mac at all: a
    /// learner reading a lesson moves the mouse, one in another app is not idle either.
    pub fn idle_duration(&self) -> Duration {
        let since = now_millis().saturating_sub(self.last_activity_ms.load(Ordering::SeqCst));
        let in_app = Duration::from_millis(u64::try_from(since).unwrap_or(0));
        match self.system_idle_probe.get().and_then(|probe| probe()) {
            Some(system) => in_app.min(system),
            None => in_app,
        }
    }

    /// Registers the OS idle clock (once; the macOS shim in `lib.rs`).
    pub fn set_system_idle_probe(&self, probe: SystemIdleProbe) {
        let _ = self.system_idle_probe.set(probe);
    }

    /// Whether the app may exit now: Kiosk Mode holds every exit but the updater's own
    /// relaunch, so a learner's Cmd+Q or window close stays locked.
    pub fn may_exit(&self) -> bool {
        !self.kiosk.is_active() || self.updater_relaunching.load(Ordering::SeqCst)
    }

    /// Whether a tutor turn is streaming: a silent update never interrupts one.
    pub fn is_generating(&self) -> bool {
        !self
            .active_turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
    }

    /// Whether a reply, a folder task or a background build is running: nothing that restarts the model or
    /// the app should start now.
    pub fn is_busy(&self) -> bool {
        self.is_generating() || self.tasks.is_running() || self.builds.running_count() > 0
    }

    pub fn has_active_turn(&self, conversation_id: &str) -> bool {
        self.active_turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(conversation_id)
    }

    /// The model a turn or Teacher Sight pass runs on: what the local engine serves right now, then the stored
    /// choice. Never a made-up id: a model name the local engine does not serve fails every request with a
    /// confusing 404.
    pub fn resolve_active_model(&self) -> Option<String> {
        let non_empty = |s: &String| !s.trim().is_empty();
        let status = self.local_engine.status();
        let loaded_first = status.loaded_models.iter().find(|m| non_empty(m)).cloned();
        if let Some(model) = status.active_model.clone().filter(non_empty) {
            // An external server's `active_model` can be stale (not among `loaded_models`): prefer
            // what it actually serves so turns never HTTP 404.
            let stale = status.running
                && status.binary_path.is_none()
                && !status.loaded_models.is_empty()
                && !status
                    .loaded_models
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case(&model));
            return Some(if stale {
                loaded_first.unwrap_or(model)
            } else {
                model
            });
        }
        loaded_first.or_else(|| {
            self.get_settings()
                .ok()
                .and_then(|settings| settings.active_model)
                .filter(non_empty)
        })
    }

    /// Registers `cancel` as the conversation's live turn, cancelling any turn it replaces.
    pub fn register_turn(&self, conversation_id: &str, cancel: &CancelToken) {
        self.active_continuation_turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(conversation_id);
        let prev = self
            .active_turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(conversation_id.to_string(), cancel.clone());
        if let Some(prev) = prev {
            prev.cancel();
        }
        self.turn_started.send_modify(|n| *n += 1);
    }

    /// Registers `cancel` as an automatic arc-continuation turn for `conversation_id`.
    pub fn register_continuation_turn(&self, conversation_id: &str, cancel: &CancelToken) {
        self.register_turn(conversation_id, cancel);
        self.active_continuation_turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(conversation_id.to_string(), cancel.clone());
    }

    /// Drops the conversation's entry only while it is still `cancel`'s own: a finishing older
    /// turn must never evict a newer turn's token (which would make it uncancellable).
    pub fn finish_turn(&self, conversation_id: &str, cancel: &CancelToken) {
        let mut turns = self
            .active_turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if turns
            .get(conversation_id)
            .is_some_and(|cur| cur.same_as(cancel))
        {
            turns.remove(conversation_id);
            let mut cont_turns = self
                .active_continuation_turns
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if cont_turns
                .get(conversation_id)
                .is_some_and(|cur| cur.same_as(cancel))
            {
                cont_turns.remove(conversation_id);
            }
            self.steward.note_turn_finished();
        }
    }

    pub fn active_profile_id(&self) -> String {
        self.profiles.list().active_profile_id
    }

    /// Remembers the conversation on screen, for a seamless resume after an update.
    pub fn note_conversation(&self, id: &str) {
        *self
            .open_conversation
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(id.to_string());
    }

    pub fn open_conversation(&self) -> Option<String> {
        self.open_conversation
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn set_resume_conversation(&self, id: Option<String>) {
        *self
            .resume_conversation
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = id;
    }

    /// The conversation to reopen after an update relaunch; `None` after the first ask.
    pub fn take_resume_conversation(&self) -> Option<String> {
        self.resume_conversation
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// Starts the AirDrop watcher on its own task (replacing any running one). It shares no
    /// lock with tutor turns: only the event sender and the inbox.
    pub fn start_airdrop_watcher(&self, config: AirDropConfig) {
        let handle =
            crate::airdrop::spawn_watcher(config, Arc::clone(&self.airdrop), self.event_tx.clone());
        let previous = self
            .airdrop_watcher
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(handle);
        if let Some(old) = previous {
            old.abort();
        }
    }

    pub fn emit(&self, event: AppEvent) {
        let _ = self.event_tx.send(event);
    }

    pub fn runtime_override_slot(&self) -> RuntimeAssetsSlot {
        Arc::clone(&self.runtime_override)
    }

    pub fn runtime_override(&self) -> Option<RuntimeAssetsOverride> {
        content::read_runtime_override(&self.runtime_override)
    }

    pub fn set_runtime_override(&self, override_assets: Option<RuntimeAssetsOverride>) {
        content::write_runtime_override(&self.runtime_override, override_assets);
    }

    /// Rolls back any active live hot bundle, restores compiled-in runtime assets, and
    /// records a zero-PII `hot_update_rollback` telemetry event.
    pub fn rollback_hot_update(&self, reason: Option<&str>) -> Option<String> {
        let rolled = self.hot_updates.rollback_active(&self.runtime_override);
        if rolled.is_some() {
            let mut extra = serde_json::Map::new();
            if let Some(kind) = reason.filter(|r| !r.is_empty()) {
                extra.insert("kind".into(), json!(kind));
            }
            self.telemetry.record_error("hot_update_rollback", extra);
        }
        rolled
    }

    /// Serves a `didactum-hot://` URI path from the active verified hot bundle, recording
    /// a zero-PII `hot_update_rollback` telemetry event if the boot guard triggers rollback.
    pub fn serve_hot_protocol(&self, uri_path: &str) -> HotProtocolResponse {
        let resp = self
            .hot_updates
            .serve_request(uri_path, &self.runtime_override);
        if let Some(version) = &resp.rolled_back_version {
            tracing::warn!(
                version = %version,
                "rolled back unconfirmed hot-update bundle during protocol boot"
            );
            let mut extra = serde_json::Map::new();
            extra.insert("kind".into(), json!("unconfirmed_boot"));
            self.telemetry.record_error("hot_update_rollback", extra);
        }
        resp
    }

    /// The active learner's knowledge base. A long task should take it once and keep it, so it
    /// never writes into a learner who was switched to midway.
    pub fn db(&self) -> DidactumDb {
        self.profiles.active().db
    }

    /// The active learner's explainers and attachments.
    pub fn blobs(&self) -> Arc<BlobStore> {
        self.profiles.active().blobs
    }

    /// Configures the cache directory holding `Didactum-<version>.dmg` share images.
    pub fn set_share_cache_dir(&self, dir: PathBuf) {
        *self
            .share_cache_dir
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(dir);
    }

    pub fn share_cache_dir(&self) -> Option<PathBuf> {
        self.share_cache_dir
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Marks `blob_id` as currently ingesting so concurrent orphan sweeps do not prune it.
    pub(crate) fn mark_attachment_in_flight(&self, blob_id: &str) -> InFlightAttachmentGuard<'_> {
        let mut guard = self
            .in_flight_attachments
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *guard.entry(blob_id.to_string()).or_insert(0) += 1;
        InFlightAttachmentGuard {
            state: self,
            blob_id: blob_id.to_string(),
        }
    }

    /// Runs a bounded orphan sweep for the currently active profile, pruning unreferenced
    /// attachment directories, `.tmp-*`/`.trash-*` leftovers, and superseded share DMGs.
    pub async fn sweep_active_profile_orphans(&self) -> Result<content::PruneReport, ApiError> {
        const ORPHAN_SWEEP_MAX_ENTRIES: usize = 256;
        let profile = self.profiles.active();
        let sweep_lock = Arc::clone(&self.attachment_sweep_lock);
        let in_flight_map = Arc::clone(&self.in_flight_attachments);
        let share_cache = self.share_cache_dir();
        let version = crate::updater::current_version().to_string();

        tokio::task::spawn_blocking(move || {
            let sweep_guard = sweep_lock.write().unwrap_or_else(PoisonError::into_inner);
            let in_flight: HashSet<String> = in_flight_map
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .keys()
                .cloned()
                .collect();
            let paths = profile.db.list_attachment_storage_paths()?;
            let referenced: HashSet<String> = paths
                .iter()
                .filter_map(|p| attachment_blob_id(p).map(str::to_string))
                .collect();
            let report = profile
                .blobs
                .prune_orphans(&referenced, &in_flight, ORPHAN_SWEEP_MAX_ENTRIES)
                .map_err(content_error_to_api)?;
            drop(sweep_guard);
            if let Some(cache_dir) = share_cache {
                crate::airdrop::prune_share_dmg_cache(&cache_dir, &version);
            }
            Ok(report)
        })
        .await
        .map_err(|e| ApiError::internal(format!("orphan sweep task failed: {e}")))?
    }

    /// Schedules a non-blocking bounded orphan sweep on the active Tokio runtime.
    pub fn schedule_orphan_sweep(self: &Arc<Self>) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let state = Arc::clone(self);
        handle.spawn(async move {
            if let Err(err) = state.sweep_active_profile_orphans().await {
                tracing::warn!(error = %err, "orphan sweep failed");
            }
        });
    }

    /// Settings are machine-wide except the learner's own (`theme`, `skin`, `learner_profile`).
    fn settings_db(&self, key: &str) -> DidactumDb {
        if crate::profiles::is_profile_setting(key) {
            self.db()
        } else {
            self.machine_db.clone()
        }
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<Value>, ApiError> {
        Ok(self.settings_db(key).get_setting(key)?)
    }

    pub fn set_setting(&self, key: &str, value: &Value) -> Result<(), ApiError> {
        let turning_online = key == "offline_mode"
            && value.as_bool() == Some(false)
            && self
                .machine_db
                .get_setting("offline_mode")?
                .and_then(|v| v.as_bool())
                .unwrap_or(AppSettings::default().offline_mode);
        self.settings_db(key).set_setting(key, value)?;
        if turning_online {
            self.telemetry.wake();
        }
        Ok(())
    }

    /// Updates Strict Offline Mode across the engine, persisted settings, events, and telemetry wakeup.
    pub async fn set_offline_mode(&self, offline: bool) -> Result<LocalEngineStatus, ApiError> {
        let status = self.local_engine.set_offline_mode(offline).await?;
        self.set_setting("offline_mode", &Value::Bool(offline))?;
        self.emit(AppEvent::LocalEngineStatus(status.clone()));
        Ok(status)
    }

    pub fn list_profiles(&self) -> ProfilesState {
        self.profiles.list()
    }

    /// Makes another learner active. Kiosk Mode and the local engine are machine-wide and untouched:
    /// only the learner's database and files change, and what was showing of the last one.
    pub fn switch_profile(&self, id: &str) -> Result<ProfileSummary, ApiError> {
        let (summary, cleanup) = self.switch_profile_locked(id)?;
        self.emit(AppEvent::ProfileSwitched(summary.clone()));
        cleanup.spawn_or_run();
        Ok(summary)
    }

    /// Async counterpart to [`Self::switch_profile`] that runs profile activation and leaving-profile
    /// recap/snapshot cleanup on `tokio::task::spawn_blocking` outside `profile_switch`.
    pub async fn switch_profile_async(self: &Arc<Self>, id: &str) -> Result<ProfileSummary, ApiError> {
        let state = Arc::clone(self);
        let id = id.to_string();
        tokio::task::spawn_blocking(move || {
            let (summary, cleanup) = state.switch_profile_locked(&id)?;
            state.emit(AppEvent::ProfileSwitched(summary.clone()));
            cleanup.run();
            Ok(summary)
        })
        .await
        .map_err(|e| ApiError::internal(format!("profile switch task failed: {e}")))?
    }

    fn switch_profile_locked(&self, id: &str) -> Result<(ProfileSummary, ProfileSwitchCleanup), ApiError> {
        let _serial = self
            .profile_switch
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let next = self.profiles.open(id)?;
        self.activate_locked(next)
    }

    /// Deletes a learner and their data, switching away first if they are the active one.
    pub fn delete_profile(&self, id: &str) -> Result<ProfilesState, ApiError> {
        let (listing, switched, cleanup) = self.delete_profile_locked(id)?;
        if let Some(summary) = switched {
            self.emit(AppEvent::ProfileSwitched(summary));
        }
        if let Some(cleanup) = cleanup {
            cleanup.spawn_or_run();
        }
        Ok(listing)
    }

    /// Async counterpart to [`Self::delete_profile`] that runs profile deletion and leaving-profile
    /// recap/snapshot cleanup on `tokio::task::spawn_blocking` outside `profile_switch`.
    pub async fn delete_profile_async(self: &Arc<Self>, id: &str) -> Result<ProfilesState, ApiError> {
        let state = Arc::clone(self);
        let id = id.to_string();
        tokio::task::spawn_blocking(move || {
            let (listing, switched, cleanup) = state.delete_profile_locked(&id)?;
            if let Some(summary) = switched {
                state.emit(AppEvent::ProfileSwitched(summary));
            }
            if let Some(cleanup) = cleanup {
                cleanup.run();
            }
            Ok(listing)
        })
        .await
        .map_err(|e| ApiError::internal(format!("profile delete task failed: {e}")))?
    }

    fn delete_profile_locked(
        &self,
        id: &str,
    ) -> Result<(ProfilesState, Option<ProfileSummary>, Option<ProfileSwitchCleanup>), ApiError> {
        let _serial = self
            .profile_switch
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let listing = self.profiles.list();
        if listing.profiles.len() <= 1 {
            return Err(ApiError::bad_request("The last learner cannot be deleted."));
        }
        if !listing.profiles.iter().any(|p| p.id == id) {
            return Err(ApiError::not_found("That learner no longer exists."));
        }
        let mut switched = None;
        let mut cleanup = None;
        if listing.active_profile_id == id {
            let fallback = listing
                .profiles
                .iter()
                .filter(|p| p.id != id)
                .max_by_key(|p| p.last_used_at)
                .map(|p| p.id.clone())
                .ok_or_else(|| ApiError::bad_request("The last learner cannot be deleted."))?;
            let next = self.profiles.open(&fallback)?;
            let (summary, c) = self.activate_locked(next)?;
            switched = Some(summary);
            cleanup = Some(c);
        }
        self.profiles.remove(id)?;
        Ok((self.profiles.list(), switched, cleanup))
    }

    fn activate_locked(
        &self,
        next: ActiveProfile,
    ) -> Result<(ProfileSummary, ProfileSwitchCleanup), ApiError> {
        // Switch, create, delete and restore all pass here.
        self.control.end_for_profile_switch();
        // The folder was opened by the one who leaves.
        self.tasks.close();
        self.active_continuation_turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let tokens: Vec<CancelToken> = self
            .active_turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain()
            .map(|(_, token)| token)
            .collect();
        for token in tokens {
            token.cancel();
        }
        // A cast still running belongs to the learner being left; capture their handles before
        // activating `next` so disk persistence runs outside `profile_switch` afterwards.
        let leaving_db = self.db();
        let leaving_blobs = self.blobs();
        let recap_work = self.cast_sight.take_recap_for_persist();
        let blobs = Arc::clone(&next.blobs);
        // Builds stop before the library under them changes and recover when their learner returns.
        self.builds.pause_all();
        let activated = self.profiles.activate(next);
        self.builds.resume();
        let summary = activated?;
        self.store_slot.replace(blobs);
        self.showings.revoke_all();
        self.showing_tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.vision_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let old_snapshot_paths = self.cast.take_snapshots_for_dir_switch(
            self.profiles
                .profile_dir(&summary.id)
                .join("cast_snapshots"),
        );
        self.cast_sight.clear();
        // The language is the learner's own: pages, the menu bar and the UI follow the new one.
        self.set_learner_language(&crate::tutor_host::load_learner_profile(&self.db()).language);
        Ok((
            summary,
            ProfileSwitchCleanup {
                leaving_db,
                leaving_blobs,
                recap_work,
                old_snapshot_paths,
            },
        ))
    }

    /// Makes `language` the one explainer pages boot with and tells the shell, which
    /// relabels the menu bar and the UI. Emits only on an actual change.
    pub fn set_learner_language(&self, language: &str) {
        let locale = protocol::locale::resolve_locale(language);
        if self.showings.locale() != locale {
            self.showings.set_locale(locale.code);
            self.emit(AppEvent::LanguageChanged(locale));
        }
    }

    pub fn get_settings(&self) -> Result<AppSettings, ApiError> {
        let defaults = AppSettings::default();
        let theme = self
            .get_setting("theme")?
            .and_then(|v| v.as_str().and_then(protocol::markup::validate_theme))
            .map(str::to_string)
            .unwrap_or(defaults.theme);

        let skin = self
            .get_setting("skin")?
            .and_then(|v| v.as_str().and_then(protocol::markup::validate_skin))
            .map(str::to_string)
            .unwrap_or(defaults.skin);

        let offline_mode = self
            .get_setting("offline_mode")?
            .and_then(|v| v.as_bool())
            .unwrap_or(defaults.offline_mode);

        let stored_model = self
            .get_setting("active_model")?
            .and_then(|v| v.as_str().map(str::to_string))
            .filter(|s| !s.trim().is_empty());
        // A stored choice that the running server no longer serves is stale: the live model wins.
        let live = self.local_engine.status();
        let live_model = live.running.then_some(live.active_model.clone()).flatten();
        let active_model = match (stored_model, live_model) {
            (Some(stored), Some(live_id)) => {
                if live
                    .loaded_models
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case(&stored))
                {
                    Some(stored)
                } else {
                    Some(live_id)
                }
            }
            (Some(stored), None) => Some(stored),
            (None, _) => live.active_model,
        };

        let onboarding_completed = self
            .get_setting("onboarding_completed")?
            .and_then(|v| v.as_bool())
            .unwrap_or(defaults.onboarding_completed);

        let get_bool = |key: &str, default: bool| -> Result<bool, ApiError> {
            Ok(self
                .get_setting(key)?
                .and_then(|v| v.as_bool())
                .unwrap_or(default))
        };
        let update_url = self
            .get_setting("update_url")?
            .and_then(|v| v.as_str().map(str::trim).map(str::to_string))
            .filter(|s| !s.is_empty());

        let engine_provider = self
            .get_setting("engine_provider")?
            .and_then(|v| v.as_str().map(|p| canonical_provider(p.trim()).to_string()))
            .filter(|p| matches!(p.as_str(), PROVIDER_LOCAL_ENGINE | PROVIDER_AGY | PROVIDER_CLAUDE | PROVIDER_CUSTOM))
            .unwrap_or(defaults.engine_provider);

        let agy_model = self
            .get_setting("agy_model")?
            .and_then(|v| v.as_str().map(str::trim).map(str::to_string))
            .filter(|s| !s.is_empty() && crate::agy::is_valid_model_id(s));

        let agy_effort = self
            .get_setting("agy_effort")?
            .and_then(|v| v.as_str().map(str::trim).map(str::to_string))
            .filter(|e| crate::agy::is_valid_effort(e))
            .unwrap_or(defaults.agy_effort);

        let claude_model = self
            .get_setting("claude_model")?
            .and_then(|v| v.as_str().map(str::trim).map(str::to_string))
            .filter(|s| !s.is_empty() && crate::agy::is_valid_model_id(s))
            .or(defaults.claude_model);

        let claude_effort = self
            .get_setting("claude_effort")?
            .and_then(|v| v.as_str().map(str::trim).map(str::to_string))
            .filter(|e| crate::agy::is_valid_effort(e))
            .unwrap_or(defaults.claude_effort);

        Ok(AppSettings {
            theme,
            skin,
            offline_mode,
            active_model,
            onboarding_completed,
            update_url,
            telemetry_enabled: get_bool("telemetry_enabled", defaults.telemetry_enabled)?,
            kiosk_allow_airdrop: get_bool("kiosk_allow_airdrop", defaults.kiosk_allow_airdrop)?,
            thinking_enabled: get_bool("thinking_enabled", defaults.thinking_enabled)?,
            engine_provider,
            agy_model,
            agy_effort,
            claude_model,
            claude_effort,
            local_engine_api_key_set: self.local_engine.has_user_api_key(),
            custom_endpoint_url: self
                .get_setting(SETTING_CUSTOM_URL)?
                .and_then(|v| v.as_str().map(str::trim).map(str::to_string))
                .filter(|s| !s.is_empty()),
            custom_model: self
                .get_setting(SETTING_CUSTOM_MODEL)?
                .and_then(|v| v.as_str().map(str::trim).map(str::to_string))
                .filter(|s| !s.is_empty()),
            custom_api_key_set: self
                .get_setting(SETTING_CUSTOM_API_KEY)?
                .and_then(|v| v.as_str().map(|k| !k.trim().is_empty()))
                .unwrap_or(false),
            custom_instructions: self.custom_instructions()?,
            keep_awake: get_bool(SETTING_KEEP_AWAKE, defaults.keep_awake)?,
            walkthrough_completed: get_bool(SETTING_WALKTHROUGH_COMPLETED, defaults.walkthrough_completed)?,
        })
    }

    pub fn custom_instructions(&self) -> Result<Option<String>, ApiError> {
        let stored = self.get_setting(SETTING_CUSTOM_INSTRUCTIONS)?;
        Ok(stored.as_ref().and_then(Value::as_str).and_then(tutor::clean_custom_instructions))
    }

    pub fn register_showing_token(&self, explainer_id: &str, token: String) {
        let mut map = self
            .showing_tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = map.entry(explainer_id.to_string()).or_default();
        if !entry.contains(&token) {
            entry.push(token);
        }
        // The registry evicts its oldest showings; drop the tokens it no longer holds.
        map.retain(|_, tokens| {
            tokens.retain(|t| self.showings.is_live(t));
            !tokens.is_empty()
        });
    }

    /// The one write path for a new lesson: SQLite row, then its `index.html` blob. A blob failure
    /// deletes the row again, so a lesson is never left without its page. `what` names the page in
    /// the error. Callers announce the finished write with [`Self::announce_lesson`].
    pub fn persist_new_lesson(
        &self,
        db: &DidactumDb,
        blobs: &BlobStore,
        input: CreateExplainerInput,
        what: &str,
    ) -> Result<ExplainerDetail, String> {
        let html = input.html_body.clone();
        let detail = db.create_explainer(input).map_err(|e| e.to_string())?;
        if let Err(err) = write_lesson_page(blobs, &detail.summary.id, detail.summary.current_version, html) {
            let _ = db.purge_explainer(&detail.summary.id);
            return Err(format!("failed to persist {what}: {err}"));
        }
        Ok(detail)
    }

    /// Hard-purges expired soft-deleted lessons, chats, and their trashed blobs (30+ days old).
    pub fn purge_expired_deleted(&self) -> Result<db::PurgeReport, ApiError> {
        self.purge_expired_deleted_at(protocol::clock::now_secs())
    }

    /// Hard-purges soft-deleted lessons and chats expired as of `now` (Unix seconds).
    pub fn purge_expired_deleted_at(&self, now: i64) -> Result<db::PurgeReport, ApiError> {
        let profile = self.profiles.active();
        let report = profile.db.purge_expired_deleted_at(now)?;
        for id in &report.explainer_ids {
            self.revoke_showings(id);
            self.cast.unpublish_study(id);
            let _ = profile.blobs.purge_explainer(id);
        }
        for att_id in &report.attachment_ids {
            let _ = profile.blobs.purge_attachment(att_id);
        }
        if !report.explainer_ids.is_empty() || !report.conversation_ids.is_empty() {
            self.emit(AppEvent::library_changed(None, None, None));
        }
        Ok(report)
    }

    /// The one write path for a new version of an existing lesson: bytes first, so a blob failure
    /// leaves `current_version` on a page that exists, then the version row, then open Stage views
    /// of the lesson refresh to it.
    pub fn persist_lesson_version(
        &self,
        db: &DidactumDb,
        blobs: &BlobStore,
        id: &str,
        html: &str,
        meta: LessonVersionMeta<'_>,
    ) -> Result<ExplainerDetail, String> {
        let LessonVersionMeta {
            note,
            title,
            summary,
            what,
        } = meta;
        let _one_at_a_time = self
            .lesson_write
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let current = db.get_explainer(id).map_err(|e| e.to_string())?;
        let next = db.next_explainer_version(&current.summary.id).map_err(|e| e.to_string())?;
        write_lesson_page(blobs, &current.summary.id, next, html.to_string())
            .map_err(|e| format!("failed to persist {what}: {e}"))?;
        let detail = db
            .record_explainer_version(id, html, note, title, summary)
            .map_err(|e| e.to_string())?;
        debug_assert_eq!(detail.summary.current_version, next);
        self.refresh_showings_for_explainer(&detail);
        Ok(detail)
    }

    /// Brings back an earlier version by appending its stored HTML as the newest version.
    /// State and store are left untouched; earlier versions remain intact.
    pub fn bring_back_version(
        &self,
        db: &DidactumDb,
        blobs: &BlobStore,
        id: &str,
        version: i64,
        note: &str,
    ) -> Result<ExplainerDetail, String> {
        let current = db.get_explainer(id).map_err(|e| e.to_string())?;
        if version == current.summary.current_version {
            return Ok(current);
        }
        let blob = blobs
            .read_explainer_file(&current.summary.id, version, "index.html")
            .map_err(|e| e.to_string())?;
        let html = String::from_utf8(blob.bytes)
            .map_err(|e| format!("failed to read earlier page: {e}"))?;
        let title = current
            .versions
            .iter()
            .find(|v| v.version == version)
            .and_then(|v| v.title.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        self.persist_lesson_version(
            db,
            blobs,
            id,
            &html,
            LessonVersionMeta {
                note,
                title,
                summary: None,
                what: "earlier page",
            },
        )
    }

    /// Tells open Library views a lesson was written.
    pub fn announce_lesson(&self, detail: &ExplainerDetail) {
        self.emit(AppEvent::arrived(detail));
    }

    /// Updates bootstrap state/store/version for all active showings of an explainer.
    pub fn refresh_showings_for_explainer(&self, detail: &ExplainerDetail) {
        let settings = self.get_settings().ok();
        let theme = settings
            .as_ref()
            .map(|s| s.theme.clone())
            .unwrap_or_else(|| protocol::markup::DEFAULT_THEME.to_string());
        let skin = settings
            .map(|s| s.skin)
            .unwrap_or_else(protocol::markup::default_skin);
        let mut map = self
            .showing_tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(tokens) = map.get_mut(&detail.summary.id) else {
            return;
        };
        tokens.retain(|token| {
            self.showings.update_bootstrap(
                token,
                detail.summary.current_version,
                &theme,
                &skin,
                detail.state.clone(),
                detail.store.clone(),
            )
        });
    }

    pub fn revoke_showings(&self, explainer_id: &str) {
        self.showings.revoke_explainer(explainer_id);
        self.cast.unpublish_study(explainer_id);
        let mut map = self
            .showing_tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        map.remove(explainer_id);
    }

    /// Cancels active tutor turns, stops the local engine, and shuts down the loopback content server.
    pub async fn shutdown(&self) {
        if let Some(watcher) = self
            .airdrop_watcher
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            watcher.abort();
        }
        self.control.stop();
        self.gateway.stop().await;
        self.phone_drop.stop();
        self.cast_sender.stop().await;
        self.cast_sight.stop().await;
        self.steward.stop().await;
        self.cast.stop().await;
        self.active_continuation_turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let tokens: Vec<CancelToken> = {
            let mut turns = self
                .active_turns
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            turns.drain().map(|(_, token)| token).collect()
        };
        for token in tokens {
            token.cancel();
        }

        self.builds.pause_all();
        if let Err(err) = self.local_engine.stop().await {
            tracing::warn!(error = %err, "error stopping the engine during shutdown");
        }
        for db in [self.machine_db.clone(), self.db()] {
            if let Err(err) = db.checkpoint() {
                tracing::warn!(error = %err, "could not checkpoint the database during shutdown");
            }
        }

        let server = {
            let mut guard = self.content_server.lock().await;
            guard.take()
        };
        if let Some(mut handle) = server {
            handle.shutdown().await;
        }
    }
}

pub(crate) struct InFlightAttachmentGuard<'a> {
    state: &'a AppState,
    blob_id: String,
}

impl Drop for InFlightAttachmentGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self
            .state
            .in_flight_attachments
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = guard.get_mut(&self.blob_id) {
            if *count <= 1 {
                guard.remove(&self.blob_id);
            } else {
                *count -= 1;
            }
        }
    }
}

/// Extracts `<blob_id>` from `"attachments/<blob_id>/<filename>"`.
pub(crate) fn attachment_blob_id(storage_path: &str) -> Option<&str> {
    storage_path
        .strip_prefix("attachments/")
        .and_then(|rest| rest.split('/').next())
        .filter(|id| !id.is_empty())
}

pub fn content_error_to_api(err: ContentError) -> ApiError {
    match err {
        ContentError::BadPath(msg) => ApiError::bad_request(msg),
        ContentError::NotFound(msg) => ApiError::not_found(msg),
        ContentError::Forbidden(msg) => ApiError::new(ErrorCode::Forbidden, msg),
        ContentError::TooLarge(msg) => ApiError::new(ErrorCode::PayloadTooLarge, msg),
        ContentError::StorageUnavailable(msg) => ApiError::unavailable(msg),
        ContentError::Io(e) => ApiError::internal(format!("storage io error: {e}")),
    }
}

/// What a new lesson version is recorded as; `what` names the page in a blob-failure error.
#[derive(Clone, Copy)]
pub struct LessonVersionMeta<'a> {
    pub note: &'a str,
    pub title: Option<&'a str>,
    pub summary: Option<&'a str>,
    pub what: &'a str,
}

fn write_lesson_page(
    blobs: &BlobStore,
    id: &str,
    version: i64,
    html: String,
) -> Result<(), String> {
    blobs
        .write_explainer_files(
            id,
            version,
            &[("index.html".to_string(), html.into_bytes())],
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod settings_tests {
    use super::{validate_custom_endpoint, AppSettings};

    /// The window listens under the brand's prefix, so an event named otherwise is never heard.
    #[test]
    fn every_event_carries_the_brands_prefix() {
        for name in [
            super::EVENT_RESYNC,
            super::EVENT_TUTOR,
            super::EVENT_INSTALL_PROGRESS,
            super::EVENT_LIBRARY_CHANGED,
            super::EVENT_LESSON_BUILD,
            super::EVENT_LICENSE_INVITE,
            super::EVENT_TASK,
            super::EVENT_LOCAL_ENGINE_STATUS,
            super::EVENT_AIRDROP_RECEIVED,
            super::EVENT_AIRDROP_WARNING,
            super::EVENT_APP_UPDATE_READY,
            super::EVENT_HOT_UPDATE_APPLIED,
            super::EVENT_PROFILE_SWITCHED,
            super::EVENT_LANGUAGE_CHANGED,
            super::EVENT_STAGE_PULSE,
            super::EVENT_STAGE_RPC_OPS,
            super::EVENT_CONTROL,
            super::EVENT_MENU,
            crate::kiosk::EVENT_KIOSK_STATUS,
            crate::kiosk::EVENT_KIOSK_UNLOCK_REQUESTED,
            crate::cast::EVENT_CAST_STATUS,
            crate::cast::EVENT_CAST_FRAME,
            crate::cast::EVENT_DECK_COMMAND,
            crate::cast_sender::EVENT_CAST_SEND_STATUS,
            crate::cast_sight::EVENT_CAST_SIGHT_UPDATE,
            crate::phone_drop::EVENT_PHONE_DROP_ATTACHED,
        ] {
            assert!(name.starts_with(protocol::brand::MSG_PREFIX), "{name}");
        }
    }

    #[test]
    fn strict_offline_mode_allows_only_loopback_custom_endpoints() {
        assert_eq!(
            validate_custom_endpoint(" http://127.0.0.1:11434/v1/ ", true).unwrap(),
            "http://127.0.0.1:11434"
        );
        assert!(validate_custom_endpoint("http://192.0.2.20:1234", true).is_err());
        assert!(validate_custom_endpoint("http://localhost@192.0.2.5:80", true).is_err());
        assert_eq!(
            validate_custom_endpoint("http://192.0.2.20:1234", false).unwrap(),
            "http://192.0.2.20:1234"
        );
        assert!(validate_custom_endpoint("llama.local", false).is_err());
    }

    #[test]
    fn telemetry_never_leaves_in_offline_mode_and_old_settings_still_load() {
        // Settings saved before the spine fields existed must still deserialize.
        let old: AppSettings = serde_json::from_value(serde_json::json!({
            "theme": "dark", "offlineMode": true, "activeModel": null, "onboardingCompleted": true
        }))
        .expect("pre-spine settings deserialize");
        assert!(old.telemetry_enabled && old.kiosk_allow_airdrop && !old.thinking_enabled);
        assert_eq!(old.skin, "classic");
        assert_eq!(old.update_url, None);
        assert_eq!(old.engine_provider, "local_engine");
        assert_eq!(old.agy_model, None);
        assert_eq!(old.agy_effort, "medium");

        assert!(
            !old.telemetry_allowed(),
            "consent alone must not send telemetry offline"
        );
        let online = AppSettings {
            offline_mode: false,
            ..old.clone()
        };
        assert!(online.telemetry_allowed());
        let refused = AppSettings {
            telemetry_enabled: false,
            ..online
        };
        assert!(!refused.telemetry_allowed());
    }

    #[tokio::test]
    async fn app_state_gate_waits_for_resolution_without_blocking() {
        let gate = super::AppStateGate::new();
        assert!(gate.get_ready().is_none());

        let waiter = gate.clone();
        let task = tokio::spawn(async move { waiter.wait().await });
        tokio::task::yield_now().await;
        assert!(!task.is_finished());

        gate.resolve(Err(protocol::ApiError::unavailable("init failed")));
        let res = task.await.unwrap();
        assert!(matches!(res, Err(err) if err.message == "init failed"));
    }

    #[tokio::test]
    async fn app_state_gate_resolve_before_wait_does_not_hang() {
        // Scar: AppStateGate::new drops the initial watch::Receiver, so resolving before any
        // WebView IPC command subscribes must still store the outcome via send_replace().
        let gate = super::AppStateGate::new();
        gate.resolve(Err(protocol::ApiError::unavailable("ready before wait")));

        let res = tokio::time::timeout(std::time::Duration::from_millis(200), gate.wait())
            .await
            .expect("wait() after resolve() with zero receivers must not hang");
        assert!(matches!(res, Err(err) if err.message == "ready before wait"));
    }
}
