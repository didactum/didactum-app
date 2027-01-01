//! Didactum's own updates, from a build & distribution folder or a release feed.
//!
//! The flow never interrupts a learner: a new build is found, downloaded, verified
//! and unpacked beside the running app while they study, and swapped in only when
//! nobody is using it — on quit, when the Mac goes to sleep, or after ten idle
//! minutes with no lesson being generated (Kiosk Mode included, which is re-entered
//! after the relaunch). A bundle that cannot boot is swapped back out.
//!
//! Releases are signed: an Ed25519 signature over the manifest is checked before any hash
//! in it is believed, and each channel (stable, beta, nightly) has a sequence highwater so
//! an old manifest cannot be replayed.
//!
//! Where updates come from, in order: `DIDACTUM_UPDATE_URL`, the `update_url`
//! setting, then the public release feed of `didactum/didactum-app` (another
//! `<owner>/<repo>` can be baked in with `DIDACTUM_UPDATE_REPO`, and `none` turns the
//! built-in feed off). A source is a `latest.json` manifest (or a folder holding one)
//! on disk, on a mounted volume, or at an `http(s)` URL.
//!
//! Strict Offline Mode allows a folder on disk and loopback servers, and nothing that
//! would leave the machine.

use protocol::version::plist_string;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use local_engine::bundle::CodeSign;
use local_engine::{EngineRelease, LocalEngineError, LocalEngineSupervisor, MAX_ENGINE_ARCHIVE_BYTES};
use protocol::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};

use crate::hot_update::{HotBundleManager, StagedHotBundle};
use crate::license::Gate;

pub const MANIFEST_NAME: &str = "latest.json";
/// Written by every healthy start; the relaunch helper waits for a fresh one.
pub const BOOT_OK_STAMP: &str = "update_boot_ok";
/// How long a new build has to start before it is rolled back.
pub const ROLLBACK_WINDOW_SECS: u32 = 10;
/// The public repository whose GitHub releases are the built-in feed.
pub const PUBLIC_REPO: &str = protocol::brand::UPDATE_REPO;
/// A different `<owner>/<repo>` baked in at build time; `none` or empty disables the feed.
const BAKED_REPO: Option<&str> = option_env!(protocol::brand_env!("UPDATE_REPO"));
/// How long nobody may have touched the Mac before a staged build is swapped in.
pub const DEFAULT_IDLE_APPLY_SECS: u64 = 600;

/* ---------------- machine settings the swap leaves for the next start ---------------- */

/// One-shot: the relaunched build re-enters Kiosk Mode (only if a password is still set).
pub const RESUME_KIOSK: &str = "update_resume_kiosk";
/// One-shot: the learner who was active when the build was swapped.
pub const RESUME_PROFILE: &str = "update_resume_profile_id";
/// One-shot: the conversation that was open, handed to the UI once.
pub const RESUME_CONVERSATION: &str = "update_resume_conversation_id";
pub const PENDING_FROM: &str = "update_pending_from_version";
pub const PENDING_TO: &str = "update_pending_to_version";
pub const PENDING_TRIGGER: &str = "update_pending_trigger";
pub const PENDING_IN_KIOSK: &str = "update_pending_in_kiosk";
pub const PENDING_KEYS: &[&str] = &[PENDING_FROM, PENDING_TO, PENDING_TRIGGER, PENDING_IN_KIOSK];
const LSREGISTER: &str = "/System/Library/Frameworks/CoreServices.framework/Versions/A/Frameworks/LaunchServices.framework/Versions/A/Support/lsregister";

/// The first version, prereleases included, whose web UI and binary call the engine commands
/// `local_engine_*`. `IPC_FLOOR` in `scripts/distribute-local.mjs` keeps newer web UIs off older
/// binaries; this keeps older web UIs off newer ones, as when returning to Stable from Nightly.
pub const IPC_FLOOR: &str = "1.6.1-0";

/// Whether a web UI that needs `min_native_version` can call the binary at `current_native_version`:
/// the binary is new enough, and both are on the same side of [`IPC_FLOOR`].
pub fn is_ipc_compatible(min_native_version: &str, current_native_version: &str) -> bool {
    let past_floor = |version| compare_versions(version, IPC_FLOOR) != Ordering::Less;
    compare_versions(min_native_version, current_native_version) != Ordering::Greater
        && past_floor(min_native_version) == past_floor(current_native_version)
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/* ---------------- sources ---------------- */

/// A manifest or artifact, on disk or on the network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    Path(PathBuf),
    Url(String),
}

impl std::fmt::Display for Location {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Path(path) => write!(f, "{}", path.display()),
            Self::Url(url) => f.write_str(url),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceOrigin {
    Env,
    Settings,
    Default,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateSource {
    pub manifest: Location,
    pub origin: SourceOrigin,
    /// The GitHub repository behind the default feed, for the Releases API fallback.
    pub github_repo: Option<String>,
}

impl UpdateSource {
    /// Plain `http://` to a LAN host only for a source a person typed in; the default
    /// feed is HTTPS and stays that way.
    fn allows_lan_http(&self) -> bool {
        self.origin != SourceOrigin::Default
    }

    /// The release server the brand runs itself, and not GitHub or a place a person typed in.
    fn is_own_feed(&self) -> bool {
        self.origin == SourceOrigin::Default && self.github_repo.is_none()
    }

    /// A folder or plain-HTTP server a person typed in: the only place an unsigned
    /// override applies. The built-in feed and anything over HTTPS must be signed.
    fn is_local(&self) -> bool {
        let https = matches!(&self.manifest, Location::Url(url) if url.starts_with("https://"));
        self.origin != SourceOrigin::Default && !https
    }
}

/// Parse a source as a person types it: a folder, a `latest.json` path, a
/// `file://` URL, or an `http(s)://` URL. A folder means the `latest.json` inside it.
pub fn parse_location(raw: &str) -> Result<Location, ApiError> {
    Ok(match parse_exact(raw)? {
        Location::Path(path)
            if !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json")) =>
        {
            Location::Path(path.join(MANIFEST_NAME))
        }
        other => other,
    })
}

/// A path or URL naming exactly one file or folder.
fn parse_exact(raw: &str) -> Result<Location, ApiError> {
    let raw = raw.trim();
    let bad = || {
        ApiError::bad_request(format!(
            "'{raw}' is not an update source: use a folder, a latest.json file, file://, or http(s)://"
        ))
    };
    if raw.starts_with("http://") || raw.starts_with("https://") {
        let uri: http::Uri = raw.parse().map_err(|_| bad())?;
        if uri.host().is_none_or(str::is_empty) || raw.contains('@') {
            return Err(bad());
        }
        return Ok(Location::Url(raw.to_string()));
    }
    let path = if let Some(rest) = raw.strip_prefix("file://") {
        // `file:///Volumes/Dist` and `file://localhost/Volumes/Dist` both name a local path.
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        PathBuf::from(percent_decode(rest).ok_or_else(bad)?)
    } else if let Some(rest) = raw.strip_prefix("~/") {
        dirs::home_dir().ok_or_else(bad)?.join(rest)
    } else {
        PathBuf::from(raw)
    };
    if !path.is_absolute() {
        return Err(bad());
    }
    Ok(Location::Path(path))
}

pub(crate) fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The first configured source: environment, then settings, then the built-in feed.
pub fn resolve_source(
    env: Option<&str>,
    setting: Option<&str>,
    default_repo: Option<&str>,
) -> Result<Option<UpdateSource>, ApiError> {
    fn given(raw: Option<&str>) -> Option<&str> {
        raw.map(str::trim).filter(|s| !s.is_empty())
    }
    if let Some(raw) = given(env) {
        return parse_location(raw).map(|manifest| {
            Some(UpdateSource {
                manifest,
                origin: SourceOrigin::Env,
                github_repo: None,
            })
        });
    }
    if let Some(raw) = given(setting) {
        return parse_location(raw).map(|manifest| {
            Some(UpdateSource {
                manifest,
                origin: SourceOrigin::Settings,
                github_repo: None,
            })
        });
    }
    let Some(repo) = given(default_repo).filter(|r| r.split('/').count() == 2) else {
        return Ok(None);
    };
    Ok(Some(UpdateSource {
        manifest: Location::Url(format!(
            "https://github.com/{repo}/releases/latest/download/{MANIFEST_NAME}"
        )),
        origin: SourceOrigin::Default,
        github_repo: Some(repo.to_string()),
    }))
}

/// The built-in feed's repository: the brand's, unless the build said otherwise.
pub fn default_repo() -> Option<&'static str> {
    baked_repo(BAKED_REPO)
}

fn baked_repo(raw: Option<&'static str>) -> Option<&'static str> {
    match raw.map(str::trim) {
        None => (!PUBLIC_REPO.is_empty()).then_some(PUBLIC_REPO),
        Some(off) if off.is_empty() || off.eq_ignore_ascii_case("none") => None,
        Some(repo) => Some(repo),
    }
}

/// The source this app would use now.
pub fn configured_source(setting: Option<&str>) -> Result<Option<UpdateSource>, ApiError> {
    let env = std::env::var(protocol::brand_env!("UPDATE_URL")).ok();
    let chosen = [env.as_deref(), setting].iter().flatten().any(|s| !s.trim().is_empty());
    let feed = protocol::product::RELEASE_CHANNEL_BASE.trim_end_matches('/');
    if !chosen && !feed.is_empty() {
        return Ok(Some(UpdateSource {
            manifest: Location::Url(format!("{feed}/{MANIFEST_NAME}")),
            origin: SourceOrigin::Default,
            github_repo: None,
        }));
    }
    resolve_source(env.as_deref(), setting, default_repo())
}

/* ---------------- channels ---------------- */

/// A release train. A build only ever follows the one the educator picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Stable,
    Beta,
    Nightly,
}

impl Channel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
            Self::Nightly => "nightly",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        [Self::Stable, Self::Beta, Self::Nightly]
            .into_iter()
            .find(|c| c.as_str() == raw)
    }
}

/// The train this binary was built for (`DIDACTUM_CHANNEL` at build time).
pub fn compiled_channel() -> Channel {
    option_env!(protocol::brand_env!("CHANNEL"))
        .and_then(Channel::parse)
        .unwrap_or(Channel::Stable)
}

/// The signed release a staged build came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReleaseMark {
    pub channel: Channel,
    /// `None` for an unsigned local build, which never moves a highwater.
    pub seq: Option<u64>,
    /// False when this is only the native half of a release whose live bundle is newer.
    pub complete: bool,
}

/// The highest sequence numbers one channel has shown (`seen`) and installed (`applied`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeqMark {
    #[serde(default)]
    pub seen: u64,
    #[serde(default)]
    pub applied: u64,
}

/// What a check has to respect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelPolicy {
    pub channel: Channel,
    pub mark: SeqMark,
    /// An educator picked this channel and nothing from it is installed yet: an older
    /// version is a legitimate target (Nightly back to Stable).
    pub switching: bool,
}

pub const CHANNEL_KEY: &str = "update_channel";
pub const SEQ_HIGHWATER_KEY: &str = "update_seq_highwater";
const BUCKET_KEY: &str = "update_bucket";
const BUCKETS: u16 = 10_000;
pub const CHANNEL_SWITCHING_KEY: &str = "update_channel_switching";
/// The last native build that was put back because it did not start here.
pub const UNBOOTABLE_KEY: &str = "update_unbootable_version";

/// Where the chosen channel and the highwaters live: `machine.db` in the app.
pub enum ChannelStore {
    Memory(Mutex<BTreeMap<&'static str, serde_json::Value>>),
    Machine(db::DidactumDb),
}

impl ChannelStore {
    fn get(&self, key: &'static str) -> Result<Option<serde_json::Value>, ApiError> {
        match self {
            Self::Memory(map) => Ok(map.lock().unwrap_or_else(PoisonError::into_inner).get(key).cloned()),
            Self::Machine(db) => Ok(db.get_setting(key)?),
        }
    }

    fn put(&self, key: &'static str, value: serde_json::Value) -> Result<(), ApiError> {
        match self {
            Self::Memory(map) => {
                map.lock().unwrap_or_else(PoisonError::into_inner).insert(key, value);
                Ok(())
            }
            Self::Machine(db) => Ok(db.set_setting(key, &value)?),
        }
    }

    fn marks(&self) -> Result<BTreeMap<String, SeqMark>, ApiError> {
        Ok(self
            .get(SEQ_HIGHWATER_KEY)?
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default())
    }

    /// Which part of a staged rollout this Mac is in, `0..10000`: drawn once, and tied to nothing.
    pub fn bucket(&self) -> Result<u16, ApiError> {
        let kept = self.get(BUCKET_KEY)?.and_then(|v| u16::try_from(v.as_u64()?).ok());
        if let Some(bucket) = kept.filter(|b| *b < BUCKETS) {
            return Ok(bucket);
        }
        let bucket = rand::random::<u16>() % BUCKETS;
        self.put(BUCKET_KEY, serde_json::json!(bucket))?;
        Ok(bucket)
    }

    /// The key this Mac holds, in a build that sells licences.
    fn licence_key(&self, gate: Gate) -> Option<String> {
        match self {
            Self::Machine(db) if gate.enabled => crate::license::stored(db).ok().flatten(),
            _ => None,
        }
    }

    pub fn policy(&self) -> Result<ChannelPolicy, ApiError> {
        let channel = self
            .get(CHANNEL_KEY)?
            .and_then(|v| v.as_str().and_then(Channel::parse))
            .unwrap_or_else(compiled_channel);
        Ok(ChannelPolicy {
            channel,
            mark: self.marks()?.get(channel.as_str()).copied().unwrap_or_default(),
            switching: self.get(CHANNEL_SWITCHING_KEY)?.and_then(|v| v.as_bool()) == Some(true),
        })
    }

    /// An educator picked `channel`.
    pub fn select(&self, channel: Channel) -> Result<(), ApiError> {
        self.put(CHANNEL_KEY, serde_json::json!(channel.as_str()))?;
        self.put(CHANNEL_SWITCHING_KEY, serde_json::json!(true))
    }

    fn raise(&self, channel: Channel, raise: impl FnOnce(&mut SeqMark)) -> Result<(), ApiError> {
        let mut marks = self.marks()?;
        raise(marks.entry(channel.as_str().to_string()).or_default());
        self.put(SEQ_HIGHWATER_KEY, serde_json::json!(marks))
    }

    /// A verified manifest was read: anything older on this channel is a replay from now on.
    fn saw(&self, channel: Channel, seq: u64) -> Result<(), ApiError> {
        self.raise(channel, |mark| mark.seen = mark.seen.max(seq))
    }

    /// `version` was swapped in, did not start, and was rolled back.
    pub fn did_not_boot(&self, version: &str) -> Result<(), ApiError> {
        self.put(UNBOOTABLE_KEY, serde_json::json!(version))
    }

    fn is_unbootable(&self, version: &str) -> Result<bool, ApiError> {
        Ok(self.get(UNBOOTABLE_KEY)?.is_some_and(|v| v.as_str() == Some(version)))
    }

    /// The release is what runs now.
    pub fn installed(&self, release: ReleaseMark) -> Result<(), ApiError> {
        if !release.complete {
            return Ok(());
        }
        if let Some(seq) = release.seq {
            self.raise(release.channel, |mark| mark.applied = mark.applied.max(seq))?;
        }
        if self.policy()?.channel == release.channel {
            self.put(CHANNEL_SWITCHING_KEY, serde_json::json!(false))?;
        }
        Ok(())
    }
}

/* ---------------- trust ---------------- */

/// Release verification keys, raw 32-byte Ed25519 in base64, by `keyId`. Two so that one can
/// be rotated out. Owner gate: empty until the keys are minted, and an empty slot trusts nothing.
const BAKED_KEYS: [(&str, &str); 2] = [(protocol::brand::RELEASE_KEY_1, ""), (protocol::brand::RELEASE_KEY_2, "")];

/// What a manifest and a native build must prove before they are installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trust {
    pub keys: Vec<(String, Vec<u8>)>,
    /// `DIDACTUM_ALLOW_UNSIGNED_LOCAL=1`: a folder or LAN source a person typed may be unsigned.
    pub allow_unsigned_local: bool,
    /// The Developer ID team a native build must be signed by (`DIDACTUM_TEAM_ID` at build time).
    pub team_id: Option<String>,
}

impl Default for Trust {
    fn default() -> Self {
        Self {
            keys: release_keys(option_env!(protocol::brand_env!("RELEASE_PUBKEY"))),
            allow_unsigned_local: std::env::var(protocol::brand_env!("ALLOW_UNSIGNED_LOCAL")).as_deref() == Ok("1"),
            team_id: option_env!(protocol::brand_env!("TEAM_ID"))
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string),
        }
    }
}

/// The baked keys, or the build override `keyId=base64[,keyId=base64]` (a bare key takes the first id).
fn release_keys(overridden: Option<&str>) -> Vec<(String, Vec<u8>)> {
    let pairs: Vec<(&str, &str)> = match overridden.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => raw
            .split(',')
            .map(|entry| match entry.split_once('=') {
                // Base64 padding is also `=`: an id is never empty after its separator.
                Some((id, key)) if !key.trim_matches('=').is_empty() => (id.trim(), key.trim()),
                _ => (BAKED_KEYS[0].0, entry.trim()),
            })
            .collect(),
        None => BAKED_KEYS.to_vec(),
    };
    pairs
        .into_iter()
        .filter_map(|(id, key)| {
            let bytes = base64::engine::general_purpose::STANDARD.decode(key).ok()?;
            (bytes.len() == 32).then(|| (id.to_string(), bytes))
        })
        .collect()
}

/// The bytes a release signature covers: the manifest without `sig`, keys sorted, no spaces.
/// `scripts/distribute-local.mjs` produces the same bytes.
pub fn canonical_manifest(manifest: &serde_json::Value) -> Result<Vec<u8>, ApiError> {
    fn write(value: &serde_json::Value, out: &mut String) -> Result<(), ApiError> {
        use serde_json::Value;
        match value {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                out.push('{');
                for (i, key) in keys.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write(&Value::String(key.clone()), out)?;
                    out.push(':');
                    write(&map[key], out)?;
                }
                out.push('}');
            }
            Value::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write(item, out)?;
                }
                out.push(']');
            }
            // Floats print differently across languages; a manifest has none.
            Value::Number(n) if !n.is_u64() && !n.is_i64() => {
                return Err(integrity("the update manifest holds a non-integer number".into()));
            }
            other => out.push_str(&other.to_string()),
        }
        Ok(())
    }
    let mut unsigned = manifest.clone();
    if let Some(map) = unsigned.as_object_mut() {
        map.remove("sig");
    }
    let mut out = String::new();
    write(&unsigned, &mut out)?;
    Ok(out.into_bytes())
}

fn verify_signature(manifest: &serde_json::Value, trust: &Trust) -> Result<(), ApiError> {
    let refuse = |why: &str| integrity(format!("the update manifest {why}; nothing was installed"));
    let key_id = manifest["keyId"].as_str().ok_or_else(|| refuse("names no signing key"))?;
    let key = trust
        .keys
        .iter()
        .find(|(id, _)| id == key_id)
        .ok_or_else(|| refuse("is signed with a key this build does not trust"))?;
    let sig = manifest["sig"]
        .as_str()
        .and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok())
        .ok_or_else(|| refuse("has an unreadable signature"))?;
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, &key.1)
        .verify(&canonical_manifest(manifest)?, &sig)
        .map_err(|_| refuse("signature does not verify"))
}

/// Authenticate a manifest read for `channel`, before anything in it (a hash, a URL) is used.
pub fn verify_manifest(
    value: serde_json::Value,
    source: &UpdateSource,
    trust: &Trust,
    channel: Channel,
) -> Result<Manifest, ApiError> {
    let signed = value.get("sig").is_some();
    if signed {
        verify_signature(&value, trust)?;
        if value["schemaVersion"] != 2 || !value["seq"].is_u64() || !value["channel"].is_string() {
            return Err(integrity("the signed update manifest is not schemaVersion 2".into()));
        }
    } else if !(source.is_local() && trust.allow_unsigned_local) {
        return Err(integrity(
            concat!("the update manifest is not signed; nothing was installed. For your own folder or LAN \
             server, sign it or start ", protocol::brand_display!(), " with DIDACTUM_ALLOW_UNSIGNED_LOCAL=1.")
                .into(),
        ));
    }
    let mut manifest = Manifest::parse(value)?;
    if !signed {
        manifest.seq = None;
    }
    if let Some(offered) = manifest.channel.as_deref() {
        if offered != channel.as_str() {
            return Err(integrity(format!(
                "the update manifest is for the {offered} channel, not {}; nothing was installed",
                channel.as_str()
            )));
        }
    }
    Ok(manifest)
}

/* ---------------- versions ---------------- */

use protocol::version::is_version;
pub use protocol::version::compare_versions;

/* ---------------- when to swap ---------------- */

/// What swapped a staged build in, as `app.update` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    /// The learner quit: swap, do not relaunch.
    Quit,
    /// The Mac is going to sleep: swap and relaunch.
    Sleep,
    /// Nobody has touched the Mac for the idle threshold: swap and relaunch.
    Idle,
    /// An educator pressed "Restart now".
    Manual,
}

impl Trigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Quit => "quit",
            Self::Sleep => "sleep",
            Self::Idle => "idle",
            Self::Manual => "manual",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        [Self::Quit, Self::Sleep, Self::Idle, Self::Manual]
            .into_iter()
            .find(|t| t.as_str() == raw)
    }

    /// Whether the app starts again by itself after the swap.
    pub fn relaunches(self) -> bool {
        self != Self::Quit
    }
}

/// The idle threshold: `DIDACTUM_UPDATE_IDLE_SECS`, else ten minutes.
pub fn idle_threshold() -> Duration {
    let secs = std::env::var(protocol::brand_env!("UPDATE_IDLE_SECS"))
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_IDLE_APPLY_SECS);
    Duration::from_secs(secs)
}

/// Whether a staged build may be swapped in unasked: never under a lesson being
/// generated, always as the Mac sleeps, and after `threshold` of nobody touching it.
pub fn silent_trigger(
    staged_ready: bool,
    generating: bool,
    going_to_sleep: bool,
    idle: Duration,
    threshold: Duration,
) -> Option<Trigger> {
    if !staged_ready || generating {
        return None;
    }
    if going_to_sleep {
        return Some(Trigger::Sleep);
    }
    (idle >= threshold).then_some(Trigger::Idle)
}

fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']);
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Strict Offline Mode lets a folder on disk or a loopback server through, and
/// nothing else.
pub fn network_gate(location: &Location, offline: bool) -> Result<(), ApiError> {
    let Location::Url(url) = location else {
        return Ok(());
    };
    let host = url
        .parse::<http::Uri>()
        .ok()
        .and_then(|uri| uri.host().map(str::to_string))
        .unwrap_or_default();
    if offline && !is_loopback_host(&host) {
        return Err(ApiError::new(
            ErrorCode::Forbidden,
            format!(
                "Strict Offline Mode blocks update checks over the network ({host}). \
                 Point updates at a local or mounted distribution folder, or turn offline mode off."
            ),
        ));
    }
    Ok(())
}

/* ---------------- manifest ---------------- */

/// An engine a verified manifest names.
#[derive(Debug, Clone)]
struct EngineOffer {
    release: EngineRelease,
    archive: Location,
    size: u64,
    /// Whether a person named the source, which may then be on their own network.
    allow_lan_http: bool,
}

/// `latest.json`, as `scripts/distribute-local.mjs --dist` writes it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub version: String,
    #[serde(default)]
    pub build_sha: Option<String>,
    /// Of the `url` archive.
    pub sha256: String,
    #[serde(default)]
    pub size: Option<u64>,
    /// The `Didactum.app.tar.gz` archive, relative to the manifest or absolute.
    pub url: String,
    #[serde(default)]
    pub dmg_url: Option<String>,
    #[serde(default)]
    pub dmg_sha256: Option<String>,
    #[serde(default)]
    pub min_macos: Option<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub published_at: Option<String>,
    /// Optional live hot-update archive (`hot-bundle.tar.gz`), relative to the manifest or absolute.
    #[serde(default)]
    pub hot_url: Option<String>,
    /// SHA-256 of the `hot_url` archive.
    #[serde(default)]
    pub hot_sha256: Option<String>,
    /// Size in bytes of the `hot_url` archive.
    #[serde(default)]
    pub hot_size: Option<u64>,
    /// Minimum native binary version ABI-compatible with the live hot bundle.
    #[serde(default)]
    pub min_native_version: Option<String>,
    /// The `dade-server` in the `engine_url` archive, for apps from `min_native_version` on.
    #[serde(default)]
    pub engine_version: Option<String>,
    #[serde(default)]
    pub engine_url: Option<String>,
    #[serde(default)]
    pub engine_sha256: Option<String>,
    #[serde(default)]
    pub engine_size: Option<u64>,
    #[serde(default)]
    pub schema_version: Option<u32>,
    #[serde(default)]
    pub channel: Option<String>,
    /// Rises with every publish on a channel.
    #[serde(default)]
    pub seq: Option<u64>,
    #[serde(default)]
    pub key_id: Option<String>,
    #[serde(default)]
    pub sig: Option<String>,
    /// The version inside the `url` archive, when a live-only release reuses an older one.
    #[serde(default)]
    pub native_version: Option<String>,
    /// Installed live bundles older than this are dropped.
    #[serde(default, alias = "min_healthy_version")]
    pub min_healthy_version: Option<String>,
    /// The release to go back to: newer live bundles are dropped, and this one is offered.
    #[serde(default, alias = "rollback_to")]
    pub rollback_to: Option<String>,
}

impl Manifest {
    pub fn parse(value: serde_json::Value) -> Result<Self, ApiError> {
        let manifest: Self = serde_json::from_value(value)
            .map_err(|e| ApiError::bad_request(format!("unreadable update manifest: {e}")))?;
        let hex = manifest.sha256.len() == 64 && manifest.sha256.bytes().all(|b| b.is_ascii_hexdigit());
        if !hex {
            return Err(ApiError::bad_request("update manifest has no valid sha256"));
        }
        if !is_version(&manifest.version) {
            return Err(ApiError::bad_request(format!(
                "update manifest version '{}' is not a version number",
                manifest.version
            )));
        }
        if manifest.native_version.as_deref().is_some_and(|v| !is_version(v)) {
            return Err(ApiError::bad_request("update manifest nativeVersion is not a version number"));
        }
        for policy in [&manifest.min_healthy_version, &manifest.rollback_to] {
            if policy.as_deref().is_some_and(|v| !is_version(v)) {
                return Err(ApiError::bad_request("update manifest health policy is not a version number"));
            }
        }
        if manifest.url.trim().is_empty() {
            return Err(ApiError::bad_request("update manifest has no archive url"));
        }
        Ok(manifest)
    }

    pub fn is_newer_than(&self, current: &str) -> bool {
        compare_versions(&self.version, current) == Ordering::Greater
    }

    /// The version of the `.app` inside the archive.
    pub fn native_version(&self) -> &str {
        self.native_version.as_deref().unwrap_or(&self.version).trim()
    }

    fn release(&self, channel: Channel, native: bool) -> ReleaseMark {
        ReleaseMark {
            channel,
            seq: self.seq,
            complete: !native || compare_versions(self.native_version(), &self.version) == Ordering::Equal,
        }
    }

    /// Relative names in a downloaded manifest are siblings of where it was found.
    fn absolutize(&mut self, base: &Location) -> Result<(), ApiError> {
        if !matches!(base, Location::Url(_)) {
            return Ok(());
        }
        self.url = resolve_relative(base, self.url.trim())?.to_string();
        for url in [&mut self.hot_url, &mut self.dmg_url, &mut self.engine_url] {
            if let Some(raw) = url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
                *url = Some(resolve_relative(base, raw)?.to_string());
            }
        }
        Ok(())
    }

    /// The engine this release brings, where it is and its size, if an app at `native` can run it.
    fn engine(&self, source: &UpdateSource, native: &str) -> Result<Option<EngineOffer>, ApiError> {
        let (Some(version), Some(url), Some(sha256)) = (&self.engine_version, &self.engine_url, &self.engine_sha256) else {
            return Ok(None);
        };
        let hex = sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit());
        if !is_version(version) || !hex {
            return Err(ApiError::bad_request("the update manifest names an engine without a version or a digest"));
        }
        let Some(size) = self.engine_size.filter(|size| (1..=MAX_ENGINE_ARCHIVE_BYTES).contains(size)) else {
            return Err(ApiError::bad_request("the update manifest names an engine without a size, or one too large to fetch"));
        };
        if self.min_native_version.as_deref().is_some_and(|least| compare_versions(least, native).is_gt()) {
            return Ok(None);
        }
        Ok(Some(EngineOffer {
            release: EngineRelease { version: version.clone(), sha256: sha256.clone() },
            archive: resolve_relative(&source.manifest, url)?,
            size,
            allow_lan_http: source.allows_lan_http(),
        }))
    }

    /// True when this release carries a valid `hotUrl` + `hotSha256` AND its `minNativeVersion`
    /// passes [`is_ipc_compatible`].
    pub fn supports_live_hot_update(&self, current_native_version: &str) -> bool {
        let has_url = self
            .hot_url
            .as_deref()
            .map(str::trim)
            .is_some_and(|u| !u.is_empty());
        let has_sha = self
            .hot_sha256
            .as_deref()
            .map(str::trim)
            .is_some_and(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()));
        let Some(min_native) = self
            .min_native_version
            .as_deref()
            .map(str::trim)
            .filter(|v| is_version(v))
        else {
            return false;
        };
        has_url && has_sha && is_ipc_compatible(min_native, current_native_version)
    }

    /// Where the archive is, resolved against the manifest's own location.
    pub fn archive(&self, manifest: &Location) -> Result<Location, ApiError> {
        resolve_relative(manifest, self.url.trim())
    }

    /// Where the optional live hot-update archive is, resolved against the manifest's location.
    pub fn hot_archive(&self, manifest: &Location) -> Result<Option<Location>, ApiError> {
        let Some(url) = self
            .hot_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
        else {
            return Ok(None);
        };
        resolve_relative(manifest, url).map(Some)
    }
}

fn resolve_relative(base: &Location, target: &str) -> Result<Location, ApiError> {
    if target.starts_with("http://") || target.starts_with("https://") || target.starts_with("file://") {
        return parse_exact(target);
    }
    let relative = Path::new(target);
    if relative.is_absolute()
        || relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(ApiError::bad_request(format!(
            "update archive '{target}' must sit beside latest.json"
        )));
    }
    match base {
        Location::Path(manifest) => Ok(Location::Path(
            manifest.parent().unwrap_or(Path::new("/")).join(relative),
        )),
        Location::Url(url) => {
            let without_query = url.split(['?', '#']).next().unwrap_or(url);
            let directory = without_query.rsplit_once('/').map_or(without_query, |(d, _)| d);
            let normalized: Vec<&str> = relative
                .components()
                .filter_map(|c| match c {
                    Component::Normal(part) => part.to_str(),
                    _ => None,
                })
                .collect();
            if normalized.is_empty() {
                return Err(ApiError::bad_request(format!(
                    "update archive '{target}' must name a file beside latest.json"
                )));
            }
            Ok(Location::Url(format!("{directory}/{}", normalized.join("/"))))
        }
    }
}

/// Where a channel's manifest may be, best first.
fn manifest_candidates(source: &UpdateSource, channel: Channel) -> Vec<Location> {
    let name = format!("{}.json", channel.as_str());
    // The brand's own feed keeps each channel in a folder.
    let folder = match &source.manifest {
        Location::Url(url) if source.is_own_feed() => url
            .strip_suffix(MANIFEST_NAME)
            .map(|dir| Location::Url(format!("{dir}{}/{MANIFEST_NAME}", channel.as_str()))),
        _ => None,
    };
    if let Some(repo) = &source.github_repo {
        let mut found = vec![Location::Url(format!(
            "https://github.com/{repo}/releases/download/channel-{}/{name}",
            channel.as_str()
        ))];
        // `latest.json` of the latest release mirrors `stable.json` byte for byte.
        if channel == Channel::Stable {
            found.push(source.manifest.clone());
        }
        return found;
    }
    // A folder or server that publishes channels has `<channel>.json` beside `latest.json`.
    let sibling = match &source.manifest {
        Location::Path(path) if path.file_name() == Some(OsStr::new(MANIFEST_NAME)) => {
            Some(Location::Path(path.with_file_name(&name)))
        }
        Location::Url(url) => url
            .strip_suffix(MANIFEST_NAME)
            .filter(|dir| dir.ends_with('/'))
            .map(|dir| Location::Url(format!("{dir}{name}"))),
        Location::Path(_) => None,
    };
    // There `latest.json` is Stable's, and no answer for another channel.
    let latest = (channel == Channel::Stable || !source.is_own_feed()).then(|| source.manifest.clone());
    folder.into_iter().chain(sibling).chain(latest).collect()
}

async fn fetch_manifest(location: &Location, key: Option<&str>, allow_lan_http: bool) -> Result<serde_json::Value, ApiError> {
    match location {
        Location::Path(path) => {
            let bytes = tokio::fs::read(path).await.map_err(|e| {
                ApiError::not_found(format!("no update manifest at {}: {e}", path.display()))
            })?;
            serde_json::from_slice(&bytes)
                .map_err(|e| ApiError::bad_request(format!("unreadable update manifest: {e}")))
        }
        Location::Url(url) => Ok(local_engine::remote::fetch_json_as(url, key, allow_lan_http).await?),
    }
}

/// A 403 for a file a manifest names, or from GitHub, is an update that failed and is reported as
/// one. [`ErrorCode::Forbidden`] is for a refusal the person can act on.
pub(crate) fn not_fetched(error: LocalEngineError) -> ApiError {
    match error {
        LocalEngineError::Forbidden(why) => ApiError::new(ErrorCode::Unavailable, why),
        error => error.into(),
    }
}

/// What the brand's own release server is told, and nobody else.
#[derive(Default)]
pub struct Asker {
    /// By which it decides which release of a staged rollout this Mac is offered.
    pub bucket: u16,
    /// The licence key here, for a channel that takes one.
    pub key: Option<String>,
}

impl Asker {
    fn ask(&self, source: &UpdateSource, location: &Location) -> (Location, Option<&str>) {
        match location {
            Location::Url(url) if source.is_own_feed() => {
                (Location::Url(format!("{url}?bucket={}", self.bucket)), self.key.as_deref())
            }
            other => (other.clone(), None),
        }
    }
}

/// Read and authenticate the manifest `source` publishes for `channel`. The default feed
/// falls back to the GitHub Releases API when the download redirect is not served.
pub async fn read_manifest(
    source: &UpdateSource,
    offline: bool,
    channel: Channel,
    asker: &Asker,
    trust: &Trust,
) -> Result<Manifest, ApiError> {
    network_gate(&source.manifest, offline)?;
    let mut last = ApiError::not_found("no update manifest");
    let mut found = None;
    for location in manifest_candidates(source, channel) {
        let (asked, key) = asker.ask(source, &location);
        match fetch_manifest(&asked, key, source.allows_lan_http()).await {
            Ok(value) => {
                found = Some((value, location));
                break;
            }
            // A file that is there and broken is not skipped in favour of another one.
            Err(error) if matches!(location, Location::Path(_)) && error.code == ErrorCode::BadRequest => {
                return Err(error);
            }
            // The brand's server says why this Mac may not have the channel. Elsewhere a 403 can
            // mean no such file, as it does on S3.
            Err(error) if source.is_own_feed() && error.code == ErrorCode::Forbidden => return Err(error),
            Err(error) => last = error,
        }
    }
    let (value, base) = match (found, &source.github_repo) {
        (Some(found), _) => found,
        (None, Some(repo)) => releases_api_manifest(repo, channel).await?,
        (None, None) => return Err(last),
    };
    let mut manifest = verify_manifest(value, source, trust, channel)?;
    manifest.absolutize(&base)?;
    Ok(manifest)
}

/// The rolling release that carries one channel's files.
pub fn channel_release_api(repo: &str, channel: Channel) -> String {
    format!("https://api.github.com/repos/{repo}/releases/tags/channel-{}", channel.as_str())
}

async fn releases_api_manifest(repo: &str, channel: Channel) -> Result<(serde_json::Value, Location), ApiError> {
    let release = local_engine::remote::fetch_json(&channel_release_api(repo, channel), false)
        .await
        .map_err(not_fetched)?;
    manifest_from_release(&release, channel, |manifest_url| async move {
        local_engine::remote::fetch_json(&manifest_url, false)
            .await
            .map_err(not_fetched)
    })
    .await
}

/// A channel release's `<channel>.json` asset, and the URL its relative names resolve against.
pub async fn manifest_from_release<F, Fut>(
    release: &serde_json::Value,
    channel: Channel,
    fetch: F,
) -> Result<(serde_json::Value, Location), ApiError>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<serde_json::Value, ApiError>>,
{
    let name = format!("{}.json", channel.as_str());
    let url = release["assets"]
        .as_array()
        .and_then(|assets| assets.iter().find(|a| a["name"].as_str() == Some(name.as_str())))
        .and_then(|asset| asset["browser_download_url"].as_str())
        .ok_or_else(|| ApiError::not_found(format!("the {} release has no {name}", channel.as_str())))?
        .to_string();
    Ok((fetch(url.clone()).await?, Location::Url(url)))
}

/* ---------------- pre-flight ---------------- */

/// Why an update cannot be installed here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Blocked {
    NoSource,
    OfflineMode,
    DevBuild,
    ReadOnlyVolume,
    NeedsUserApplicationsFallback,
    KioskActive,
    /// A build with neither a Developer ID team nor a pinned Ed25519 release key cannot prove
    /// who signed the next native build, so it does not swap itself.
    UnsignedBuild,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub reason: Blocked,
    pub message: String,
}

impl From<Refusal> for ApiError {
    fn from(refusal: Refusal) -> Self {
        let code = match refusal.reason {
            Blocked::NoSource => ErrorCode::NotFound,
            Blocked::OfflineMode | Blocked::KioskActive => ErrorCode::Forbidden,
            _ => ErrorCode::Conflict,
        };
        ApiError::new(code, refusal.message)
    }
}

/// The `.app` bundle running `exe`, if Didactum may replace it in place.
pub fn locate_app(exe: &Path) -> Result<PathBuf, Refusal> {
    let refuse = |reason, message: String| Err(Refusal { reason, message });
    let text = exe.to_string_lossy();
    if text.contains("/AppTranslocation/") {
        return refuse(
            Blocked::NeedsUserApplicationsFallback,
            concat!("macOS is running a quarantined copy of ", protocol::brand_display!(), ". Move ", protocol::brand_display!(), ".app into Applications \
             (or ~/Applications) and open it from there to receive updates.")
                .into(),
        );
    }
    let in_cargo_target = exe
        .components()
        .collect::<Vec<_>>()
        .windows(2)
        .any(|w| w[0].as_os_str() == "target" && matches!(w[1].as_os_str().to_str(), Some("debug" | "release")));
    let app = exe
        .ancestors()
        .find(|p| p.extension() == Some(OsStr::new("app")));
    let Some(app) = app.filter(|_| !in_cargo_target) else {
        return refuse(
            Blocked::DevBuild,
            "This is a development build; it updates by rebuilding, not from a release.".into(),
        );
    };
    if app.starts_with("/Volumes") {
        return refuse(
            Blocked::ReadOnlyVolume,
            concat!(protocol::brand_display!(), " is running from a disk image or external volume. Drag it into Applications \
             first, then updates install in place.")
                .into(),
        );
    }
    let parent = app.parent().unwrap_or(Path::new("/"));
    if !writable(parent) {
        return refuse(
            Blocked::NeedsUserApplicationsFallback,
            format!(
                concat!(protocol::brand_display!(), " cannot write to {}. Move ", protocol::brand_display!(), ".app to ~/Applications to update it \
                 without an administrator."),
                parent.display()
            ),
        );
    }
    Ok(app.to_path_buf())
}

/// Whether this user can create entries in `dir`: tried, not guessed from mode bits.
fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".{}-write-probe-{}", protocol::brand::SLUG, uuid::Uuid::new_v4().simple()));
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(_) => std::fs::remove_file(&probe).is_ok(),
        Err(_) => false,
    }
}

/* ---------------- staging ---------------- */

/// System tools the updater runs; tests swap in stubs.
#[derive(Debug, Clone)]
pub struct Tools {
    pub tar: PathBuf,
    pub xattr: PathBuf,
    pub codesign: PathBuf,
    pub plutil: PathBuf,
    pub lsregister: PathBuf,
}

impl Default for Tools {
    fn default() -> Self {
        Self {
            tar: "/usr/bin/tar".into(),
            xattr: "/usr/bin/xattr".into(),
            codesign: "/usr/bin/codesign".into(),
            plutil: "/usr/bin/plutil".into(),
            lsregister: LSREGISTER.into(),
        }
    }
}

/// A verified build waiting beside the running app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedUpdate {
    pub version: String,
    pub notes: String,
    /// `.Didactum.app.new-<version>`, on the same volume as the app.
    pub staging_dir: PathBuf,
    pub staged_app: PathBuf,
    /// `Contents/MacOS/<CFBundleExecutable>` of the staged app.
    pub executable: PathBuf,
    pub release: Option<ReleaseMark>,
}

fn integrity(message: String) -> ApiError {
    ApiError::new(ErrorCode::Conflict, message)
}

/// Remove the staging folders beside `app` that earlier updates left behind.
fn prune_staging(app: &Path) {
    let Some((parent, name)) = app.parent().zip(app.file_name().and_then(OsStr::to_str)) else {
        return;
    };
    let prefix = format!(".{name}.new-");
    for entry in std::fs::read_dir(parent).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            if let Err(error) = std::fs::remove_dir_all(entry.path()) {
                tracing::warn!(%error, "could not clear an old staged build");
            }
        }
    }
}

/// Keep `latest` and remove every other downloaded installer in `folder`.
fn prune_installers(folder: &Path, latest: &Path) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(concat!(protocol::brand_display!(), "-")) && name.ends_with("-Installer.dmg") && entry.path() != latest {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Fetch, verify and unpack `manifest` beside `app`. Nothing outside the staging
/// folder changes, and a failure removes the staging folder.
pub async fn stage(
    source: &UpdateSource,
    manifest: &Manifest,
    offline: bool,
    app: &Path,
    tools: &Tools,
    trust: &Trust,
) -> Result<StagedUpdate, ApiError> {
    check_signing_policy(source, trust)?;
    let parent = app
        .parent()
        .ok_or_else(|| ApiError::internal("the app has no parent folder"))?;
    let app_name = app
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or(concat!(protocol::brand_display!(), ".app"));
    let version = manifest.native_version();
    if version.contains(['/', '\0']) || version.starts_with('.') {
        return Err(ApiError::bad_request("invalid version in update manifest"));
    }
    let staging = parent.join(format!(".{app_name}.new-{version}"));
    prune_staging(app);
    remove_dir(&staging).await?;
    tokio::fs::create_dir_all(&staging)
        .await
        .map_err(|e| ApiError::internal(format!("cannot create {}: {e}", staging.display())))?;
    let result = stage_into(source, manifest, offline, &staging, tools, trust).await;
    if result.is_err() {
        let _ = remove_dir(&staging).await;
    }
    result
}

async fn stage_into(
    source: &UpdateSource,
    manifest: &Manifest,
    offline: bool,
    staging: &Path,
    tools: &Tools,
    trust: &Trust,
) -> Result<StagedUpdate, ApiError> {
    let archive = staging.join(concat!(protocol::brand_display!(), ".app.tar.gz"));
    match manifest.archive(&source.manifest)? {
        Location::Path(path) => {
            tokio::fs::copy(&path, &archive).await.map_err(|e| {
                ApiError::not_found(format!("cannot read {}: {e}", path.display()))
            })?;
        }
        Location::Url(url) => {
            network_gate(&Location::Url(url.clone()), offline)?;
            local_engine::remote::download_verified(
                &url,
                &archive,
                manifest.size,
                &manifest.sha256,
                source.allows_lan_http(),
                &|_| {},
            )
            .await
            .map_err(not_fetched)?;
        }
    }

    // Verified here for both paths: a folder copy has had no check yet.
    let (digest, size) = sha256_file(&archive).await?;
    if !digest.eq_ignore_ascii_case(&manifest.sha256) || manifest.size.is_some_and(|s| s != size) {
        return Err(integrity(format!(
            "the update archive does not match its published SHA-256 ({digest}); nothing was installed"
        )));
    }

    let unpacked = staging.join("unpacked");
    tokio::fs::create_dir_all(&unpacked)
        .await
        .map_err(|e| ApiError::internal(format!("cannot unpack: {e}")))?;
    local_engine::bundle::run_bounded(
        &tools.tar,
        &["-xzf".as_ref(), archive.as_os_str(), "-C".as_ref(), unpacked.as_os_str()],
        TOOL_TIMEOUT,
    )
    .await?;
    let _ = tokio::fs::remove_file(&archive).await;
    let staged_app = single_app(&unpacked)?;

    if let Err(error) = local_engine::bundle::clear_quarantine(&tools.xattr, &staged_app).await {
        tracing::debug!(%error, "no quarantine attribute to clear");
    }
    verify_code_signature(&staged_app, tools, trust).await?;

    let plist = read_info_plist(&staged_app.join("Contents/Info.plist"), tools).await?;
    let bundle_version = plist_string(&plist, "CFBundleShortVersionString")
        .ok_or_else(|| integrity("the update's Info.plist has no version".into()))?;
    if compare_versions(&bundle_version, manifest.native_version()) != Ordering::Equal {
        return Err(integrity(format!(
            "the archive holds version {bundle_version}, not the {} its manifest promises",
            manifest.native_version()
        )));
    }
    let executable = plist_string(&plist, "CFBundleExecutable")
        .map(|name| PathBuf::from("Contents/MacOS").join(name))
        .filter(|rel| staged_app.join(rel).is_file())
        .ok_or_else(|| integrity("the update has no launchable executable".into()))?;

    Ok(StagedUpdate {
        version: manifest.native_version().to_string(),
        notes: manifest.notes.clone(),
        staging_dir: staging.to_path_buf(),
        staged_app,
        executable,
        release: manifest
            .channel
            .as_deref()
            .and_then(Channel::parse)
            .map(|channel| manifest.release(channel, true)),
    })
}

/// Native self-replacement requires a pinned cryptographic trust anchor — either a Developer ID
/// team or a baked Ed25519 release key — unless a person explicitly opts a local source in.
fn check_signing_policy(source: &UpdateSource, trust: &Trust) -> Result<(), Refusal> {
    if trust.team_id.is_some()
        || !trust.keys.is_empty()
        || (source.is_local() && trust.allow_unsigned_local)
    {
        return Ok(());
    }
    Err(Refusal {
        reason: Blocked::UnsignedBuild,
        message: concat!("This copy of ", protocol::brand_display!(), " has no pinned release signing key, so it will not replace \
                  itself. Install the new version from its disk image.")
            .into(),
    })
}

/// `codesign --verify`, pinned to the release team in a Developer ID build.
pub async fn verify_code_signature(app: &Path, tools: &Tools, trust: &Trust) -> Result<(), ApiError> {
    let signed = CodeSign { tool: tools.codesign.clone(), team_id: trust.team_id.clone() };
    signed.verify(&[app], true).await.map_err(|error| match error {
        LocalEngineError::Integrity(why) => integrity(why),
        error => error.into(),
    })
}

/// When the app cannot be swapped in place, fetch the release's disk image instead and
/// check it against the signed `dmgSha256`.
async fn fetch_installer(
    source: &UpdateSource,
    manifest: &Manifest,
    offline: bool,
    folder: &Path,
) -> Result<PathBuf, ApiError> {
    let (Some(url), Some(expected)) = (manifest.dmg_url.as_deref(), manifest.dmg_sha256.as_deref()) else {
        return Err(ApiError::not_found("this release has no disk image"));
    };
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(integrity("the update manifest has no valid dmgSha256".into()));
    }
    tokio::fs::create_dir_all(folder)
        .await
        .map_err(|e| ApiError::internal(format!("cannot create {}: {e}", folder.display())))?;
    let version: String = manifest
        .native_version()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        .collect();
    let installer = folder.join(format!("{}-{version}-Installer.dmg", protocol::brand::DISPLAY));
    let matches = |digest: &str| digest.eq_ignore_ascii_case(expected);
    if sha256_file(&installer).await.is_ok_and(|(digest, _)| matches(&digest)) {
        prune_installers(folder, &installer);
        return Ok(installer);
    }
    match resolve_relative(&source.manifest, url)? {
        Location::Path(path) => {
            tokio::fs::copy(&path, &installer)
                .await
                .map_err(|e| ApiError::not_found(format!("cannot read {}: {e}", path.display())))?;
        }
        Location::Url(url) => {
            network_gate(&Location::Url(url.clone()), offline)?;
            local_engine::remote::download_verified(&url, &installer, None, expected, source.allows_lan_http(), &|_| {})
                .await?;
        }
    }
    if !sha256_file(&installer).await.is_ok_and(|(digest, _)| matches(&digest)) {
        let _ = tokio::fs::remove_file(&installer).await;
        return Err(integrity("the disk image does not match its published SHA-256".into()));
    }
    prune_installers(folder, &installer);
    Ok(installer)
}

fn single_app(dir: &Path) -> Result<PathBuf, ApiError> {
    let apps: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| ApiError::internal(format!("cannot read the unpacked update: {e}")))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.extension() == Some(OsStr::new("app")))
        .collect();
    match apps.as_slice() {
        [app] => Ok(app.clone()),
        _ => Err(integrity(format!(
            "the update archive must hold exactly one .app, found {}",
            apps.len()
        ))),
    }
}

async fn sha256_file(path: &Path) -> Result<(String, u64), ApiError> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || protocol::sha256::sha256_file(&path))
        .await
        .map_err(|e| ApiError::internal(format!("cannot read the update archive: {e}")))?
        .map_err(|e| ApiError::internal(format!("cannot read the update archive: {e}")))
}

const TOOL_TIMEOUT: Duration = Duration::from_secs(600);

async fn read_info_plist(path: &Path, tools: &Tools) -> Result<String, ApiError> {
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|_| integrity("the update has no Contents/Info.plist".into()))?;
    if bytes.starts_with(b"bplist") {
        return Ok(local_engine::bundle::run_bounded(
            &tools.plutil,
            &["-convert".as_ref(), "xml1".as_ref(), "-o".as_ref(), "-".as_ref(), path.as_os_str()],
            TOOL_TIMEOUT,
        )
        .await?);
    }
    String::from_utf8(bytes).map_err(|_| integrity("the update's Info.plist is unreadable".into()))
}

async fn remove_dir(path: &Path) -> Result<(), ApiError> {
    match tokio::fs::remove_dir_all(path).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(ApiError::internal(format!("cannot clear {}: {e}", path.display()))),
    }
}

/* ---------------- apply ---------------- */

/// `.Didactum.app.prev` beside the app: the build a failed boot rolls back to.
pub fn previous_path(app: &Path) -> PathBuf {
    let name = app.file_name().and_then(OsStr::to_str).unwrap_or(concat!(protocol::brand_display!(), ".app"));
    app.with_file_name(format!(".{name}.prev"))
}

/// `.Didactum.app.failed` beside the app: a build the relaunch helper rolled back.
/// Hidden, so Finder never offers a broken copy to open; the next start reports and removes it.
pub fn failed_path(app: &Path) -> PathBuf {
    let name = app.file_name().and_then(OsStr::to_str).unwrap_or(concat!(protocol::brand_display!(), ".app"));
    app.with_file_name(format!(".{name}.failed"))
}

pub use local_engine::bundle::{swap_bundle as swap_in, swap_bundle_fast as swap_in_fast};

/// Remove `path` in a detached process so an exiting app does not wait for it.
pub fn remove_in_background(path: &Path) {
    use std::os::unix::process::CommandExt;
    if let Err(error) = std::process::Command::new("/bin/rm")
        .arg("-rf")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
    {
        tracing::warn!(%error, "could not clear the previous build");
        let _ = std::fs::remove_dir_all(path);
    }
}

/// Waits for the old process to exit, starts the new build, and if it has not
/// written a fresh boot stamp within the window (or dies first), stops it by its
/// own PID, puts the previous build back and starts that instead.
const RELAUNCH_HELPER: &str = r#"
pid=$1; app=$2; prev=$3; stamp=$4; new_exe=$5; old_exe=$6; lsreg=$7; window=$8
failed="$(dirname "$app")/.$(basename "$app").failed"
i=0
while kill -0 "$pid" 2>/dev/null; do
  i=$((i + 1)); [ "$i" -gt 600 ] && break
  sleep 0.1
done
rm -f "$stamp"
"$app/$new_exe" </dev/null >/dev/null 2>&1 &
new=$!
i=0
while [ "$i" -lt $((window * 10)) ]; do
  [ -f "$stamp" ] && exit 0
  kill -0 "$new" 2>/dev/null || break
  sleep 0.1; i=$((i + 1))
done
[ -f "$stamp" ] && exit 0
echo "didactum update: new build did not start; rolling back" >&2
kill "$new" 2>/dev/null; sleep 0.5; kill -9 "$new" 2>/dev/null
rm -rf "$failed"
mv "$app" "$failed" || exit 1
mv "$prev" "$app" || { mv "$failed" "$app"; exit 1; }
"$lsreg" -f "$app" >/dev/null 2>&1
"$app/$old_exe" </dev/null >/dev/null 2>&1 &
exit 0
"#;

#[derive(Debug, Clone)]
pub struct Relaunch {
    pub pid: u32,
    pub app: PathBuf,
    pub prev: PathBuf,
    pub stamp: PathBuf,
    pub new_executable: PathBuf,
    pub old_executable: PathBuf,
    pub lsregister: PathBuf,
    pub window_secs: u32,
}

impl Relaunch {
    /// The detached helper, in its own process group so the app's exit cannot take it.
    pub fn command(&self) -> std::process::Command {
        use std::os::unix::process::CommandExt;
        let mut command = std::process::Command::new("/bin/sh");
        command
            .arg("-c")
            .arg(RELAUNCH_HELPER)
            .arg("didactum-relaunch")
            .arg(self.pid.to_string())
            .arg(&self.app)
            .arg(&self.prev)
            .arg(&self.stamp)
            .arg(&self.new_executable)
            .arg(&self.old_executable)
            .arg(&self.lsregister)
            .arg(self.window_secs.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .process_group(0);
        command
    }
}

/// Record a healthy start so a pending relaunch knows the new build works.
pub fn write_boot_ok(data_dir: &Path) {
    let stamp = data_dir.join(BOOT_OK_STAMP);
    if let Err(error) = std::fs::write(&stamp, current_version()) {
        tracing::warn!(%error, "could not write the boot stamp");
    }
}

/* ---------------- state ---------------- */

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    /// `idle`, `up_to_date`, `available`, `staging`, `ready`, `blocked` or `error`.
    pub state: &'static str,
    pub current_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_origin: Option<SourceOrigin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked: Option<Blocked>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// `"live"` for zero-restart hot bundles, `"native"` for full `.app` replacement.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<&'static str>,
    /// True when a verified live hot bundle is staged and ready to swap with zero downloads.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub live_ready: Option<bool>,
    /// The channel this Mac follows.
    pub channel: Channel,
    /// A verified disk image to install by hand, when the app cannot swap itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dmg_path: Option<String>,
}

/// Either a live hot-update bundle or a native `.app` bundle staged and ready to apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StagedOutcome {
    Live(StagedHotBundle),
    Native(StagedUpdate),
}

impl StagedOutcome {
    pub fn version(&self) -> &str {
        match self {
            Self::Live(hot) => &hot.version,
            Self::Native(native) => &native.version,
        }
    }

    pub fn notes(&self) -> &str {
        match self {
            Self::Live(hot) => &hot.notes,
            Self::Native(native) => &native.notes,
        }
    }

    pub fn is_live(&self) -> bool {
        matches!(self, Self::Live(_))
    }
}

#[derive(Debug, Clone, Default)]
enum Phase {
    #[default]
    Idle,
    UpToDate,
    Available(Manifest),
    Staging(Manifest),
    Ready(StagedUpdate),
    ReadyLive(StagedHotBundle),
    Blocked(Refusal),
    /// Not installable in place; the verified disk image is here.
    Installer(Refusal, PathBuf),
    Failed(String),
}

/// The updater's state, held by `AppState`.
pub struct Updater {
    phase: Mutex<(Phase, Option<UpdateSource>)>,
    /// One check or stage at a time.
    work: tokio::sync::Mutex<()>,
    tools: Mutex<Tools>,
    trust: Mutex<Trust>,
    channels: ChannelStore,
    hot_manager: Option<Arc<HotBundleManager>>,
    /// The engine the newest manifest names, and nobody has fetched yet.
    engine: Mutex<Option<EngineOffer>>,
}

impl Default for Updater {
    fn default() -> Self {
        Self::new(Tools::default())
    }
}

impl Updater {
    pub fn new(tools: Tools) -> Self {
        Self {
            phase: Mutex::new((Phase::Idle, None)),
            work: tokio::sync::Mutex::new(()),
            tools: Mutex::new(tools),
            trust: Mutex::default(),
            channels: ChannelStore::Memory(Mutex::default()),
            hot_manager: None,
            engine: Mutex::default(),
        }
    }

    /// Creates an updater wired with a [`HotBundleManager`] for two-tier live/native staging.
    pub fn with_hot_manager(tools: Tools, hot_manager: Arc<HotBundleManager>) -> Self {
        Self {
            hot_manager: Some(hot_manager),
            ..Self::new(tools)
        }
    }

    /// Keep the channel choice and highwaters in `machine.db`.
    pub fn with_machine_db(mut self, machine: db::DidactumDb) -> Self {
        self.channels = ChannelStore::Machine(machine);
        self
    }

    pub fn channels(&self) -> &ChannelStore {
        &self.channels
    }

    pub fn trust(&self) -> Trust {
        self.trust.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Swap what is trusted (tests sign with their own keys).
    pub fn set_trust(&self, trust: Trust) {
        *self.trust.lock().unwrap_or_else(PoisonError::into_inner) = trust;
    }

    /// Follow `channel` from now on. Waits for a check in flight and drops what it staged.
    pub async fn select_channel(&self, channel: Channel) -> Result<(), ApiError> {
        let _work = self.work.lock().await;
        self.channels.select(channel)?;
        self.clear();
        Ok(())
    }

    /// The system tools staging and applying run.
    pub fn tools(&self) -> Tools {
        self.tools.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Swap the system tools (tests stub `codesign` and `lsregister`).
    pub fn set_tools(&self, tools: Tools) {
        *self.tools.lock().unwrap_or_else(PoisonError::into_inner) = tools;
    }

    fn set(&self, phase: Phase, source: Option<UpdateSource>) {
        *self.phase.lock().unwrap_or_else(PoisonError::into_inner) = (phase, source);
    }

    /// Returns a staged native `.app` bundle, if ready.
    pub fn ready(&self) -> Option<StagedUpdate> {
        match &self.phase.lock().unwrap_or_else(PoisonError::into_inner).0 {
            Phase::Ready(staged) => Some(staged.clone()),
            _ => None,
        }
    }

    /// Returns a staged live hot bundle, if ready.
    pub fn ready_live(&self) -> Option<StagedHotBundle> {
        match &self.phase.lock().unwrap_or_else(PoisonError::into_inner).0 {
            Phase::ReadyLive(staged) => Some(staged.clone()),
            _ => None,
        }
    }

    /// Returns whichever staged update (live or native) is currently ready.
    pub fn ready_any(&self) -> Option<StagedOutcome> {
        match &self.phase.lock().unwrap_or_else(PoisonError::into_inner).0 {
            Phase::ReadyLive(hot) => Some(StagedOutcome::Live(hot.clone())),
            Phase::Ready(native) => Some(StagedOutcome::Native(native.clone())),
            _ => None,
        }
    }

    /// True if either a live hot bundle or a native `.app` update is staged and ready.
    pub fn has_ready(&self) -> bool {
        self.ready_any().is_some()
    }

    fn effective_running_version(&self, native_version: &str) -> String {
        if let Some(active) = self.hot_manager.as_ref().and_then(|h| h.active_pointer()) {
            // A bundle from another channel runs even when it is older than the binary.
            if active.is_from_another_channel()
                || compare_versions(&active.version, native_version) == Ordering::Greater
            {
                return active.version;
            }
        }
        native_version.to_string()
    }

    pub fn status(&self) -> UpdateStatus {
        self.status_for_native_version(current_version())
    }

    /// Computes updater status relative to `native_version`, reporting any strictly newer
    /// active verified hot bundle as `current_version`.
    pub fn status_for_native_version(&self, native_version: &str) -> UpdateStatus {
        let guard = self.phase.lock().unwrap_or_else(PoisonError::into_inner);
        let (phase, source) = &*guard;
        let mut status = UpdateStatus {
            state: "idle",
            current_version: self.effective_running_version(native_version),
            latest_version: None,
            notes: None,
            source: source.as_ref().map(|s| s.manifest.to_string()),
            source_origin: source.as_ref().map(|s| s.origin),
            blocked: None,
            message: None,
            mode: None,
            live_ready: None,
            channel: self.channels.policy().map_or_else(|_| compiled_channel(), |p| p.channel),
            dmg_path: None,
        };
        let with = |status: &mut UpdateStatus, manifest: &Manifest| {
            status.latest_version = Some(manifest.version.clone());
            status.notes = Some(manifest.notes.clone()).filter(|n| !n.is_empty());
            let is_live = self.hot_manager.is_some()
                && manifest.supports_live_hot_update(native_version);
            status.mode = Some(if is_live { "live" } else { "native" });
            status.live_ready = Some(false);
        };
        match phase {
            Phase::Idle => {}
            Phase::UpToDate => status.state = "up_to_date",
            Phase::Available(manifest) => {
                status.state = "available";
                with(&mut status, manifest);
            }
            Phase::Staging(manifest) => {
                status.state = "staging";
                with(&mut status, manifest);
            }
            Phase::Ready(staged) => {
                status.state = "ready";
                status.latest_version = Some(staged.version.clone());
                status.notes = Some(staged.notes.clone()).filter(|n| !n.is_empty());
                status.mode = Some("native");
                status.live_ready = Some(false);
            }
            Phase::ReadyLive(staged) => {
                status.state = "ready";
                status.latest_version = Some(staged.version.clone());
                status.notes = Some(staged.notes.clone()).filter(|n| !n.is_empty());
                status.mode = Some("live");
                status.live_ready = Some(true);
            }
            Phase::Blocked(refusal) => {
                status.state = "blocked";
                status.blocked = Some(refusal.reason);
                status.message = Some(refusal.message.clone());
            }
            Phase::Installer(refusal, installer) => {
                status.state = "blocked";
                status.blocked = Some(refusal.reason);
                status.message = Some(refusal.message.clone());
                status.dmg_path = Some(installer.display().to_string());
            }
            Phase::Failed(message) => {
                status.state = "error";
                status.message = Some(message.clone());
            }
        }
        status
    }

    /// Look for a newer build. A staged one stays staged.
    pub async fn check(&self, setting: Option<&str>, offline: bool) -> Result<UpdateStatus, ApiError> {
        let _work = self.work.lock().await;
        if self.has_ready() {
            return Ok(self.status());
        }
        self.check_locked(setting, offline, current_version())
            .await
            .map(|_| self.status())
    }

    async fn check_locked(
        &self,
        setting: Option<&str>,
        offline: bool,
        current_native_version: &str,
    ) -> Result<Option<(UpdateSource, Manifest)>, ApiError> {
        let source = match configured_source(setting) {
            Ok(Some(source)) => source,
            Ok(None) => {
                let refusal = Refusal {
                    reason: Blocked::NoSource,
                    message: "No update source is set. Choose a distribution folder or URL.".into(),
                };
                self.set(Phase::Blocked(refusal), None);
                return Ok(None);
            }
            Err(error) => {
                self.set(Phase::Failed(error.message.clone()), None);
                return Err(error);
            }
        };
        if let Err(error) = network_gate(&source.manifest, offline) {
            let refusal = Refusal {
                reason: Blocked::OfflineMode,
                message: error.message,
            };
            self.set(Phase::Blocked(refusal), Some(source));
            return Ok(None);
        }
        let effective = self.effective_running_version(current_native_version);
        match self.offered(&source, offline, &effective, current_native_version).await {
            Ok(Some(manifest)) => {
                self.set(Phase::Available(manifest.clone()), Some(source.clone()));
                Ok(Some((source, manifest)))
            }
            Ok(None) => {
                self.set(Phase::UpToDate, Some(source));
                Ok(None)
            }
            Err(error) => {
                self.set(Phase::Failed(error.message.clone()), Some(source));
                Err(error)
            }
        }
    }

    /// The release this Mac should move to, if there is one.
    async fn offered(
        &self,
        source: &UpdateSource,
        offline: bool,
        running: &str,
        native: &str,
    ) -> Result<Option<Manifest>, ApiError> {
        let policy = self.channels.policy()?;
        let older = |seq: u64| {
            integrity(format!(
                "the update manifest is older than one already seen on {} (seq {seq}); nothing was installed",
                policy.channel.as_str()
            ))
        };
        let asker = Asker { bucket: self.channels.bucket()?, key: self.channels.licence_key(Gate::BUILD) };
        let manifest = read_manifest(source, offline, policy.channel, &asker, &self.trust()).await?;
        if let Some(seq) = manifest.seq {
            if seq < policy.mark.seen.max(policy.mark.applied) {
                return Err(older(seq));
            }
        }
        if let Some(seq) = manifest.seq {
            self.channels.saw(policy.channel, seq)?;
            // Another check may have read a newer one since `policy`.
            if seq < self.channels.policy()?.mark.seen {
                return Err(older(seq));
            }
        }
        // From a verified manifest only, and only once its number is the newest seen: a replayed
        // one must not bring back an older rollback policy.
        if let Some(hot_manager) = &self.hot_manager {
            hot_manager.record_policy(
                manifest.min_healthy_version.as_deref(),
                manifest.rollback_to.as_deref(),
            )?;
        }
        let applied = !policy.switching && manifest.seq.is_some_and(|seq| seq <= policy.mark.applied);
        // The publisher's own way back, as far down as the installed app: never an older binary.
        let rolls_back = manifest
            .rollback_to
            .as_deref()
            .is_some_and(|to| compare_versions(&manifest.version, to) == Ordering::Equal)
            && compare_versions(&manifest.version, native) != Ordering::Less;
        let order = compare_versions(&manifest.version, running);
        let skipped = match order {
            Ordering::Equal => false,
            Ordering::Less => !policy.switching && (applied || !rolls_back),
            // One number can carry several releases, a newer one for a Mac with a licence. But a
            // build that already failed to start here waits for the next number.
            Ordering::Greater => {
                applied
                    && (self.channels.is_unbootable(&manifest.version)?
                        || self.hot_manager.as_ref().is_some_and(|hot| hot.failed_before(&manifest)))
            }
        };
        if skipped {
            return Ok(None);
        }
        // Also for the version that runs now: its link may have expired before it was fetched.
        // A malformed engine entry must not hold the app's own update back.
        let engine = manifest.engine(source, native).unwrap_or_else(|error| {
            tracing::warn!(error = %error.message, "ignoring the engine in the update manifest");
            None
        });
        *self.engine.lock().unwrap_or_else(PoisonError::into_inner) = engine;
        if order == Ordering::Equal {
            self.channels.installed(manifest.release(policy.channel, false))?;
            return Ok(None);
        }
        Ok(Some(manifest))
    }

    /// Check, and stage a newer build. Preserves backwards-compatible return type for native callers.
    pub async fn check_and_stage(
        &self,
        setting: Option<&str>,
        offline: bool,
        exe: &Path,
    ) -> Result<Option<StagedUpdate>, ApiError> {
        match self
            .check_and_stage_two_tier(setting, offline, exe, current_version())
            .await?
        {
            Some(StagedOutcome::Native(staged)) => Ok(Some(staged)),
            _ => Ok(None),
        }
    }

    /// Two-tier staging: downloads ONLY `hot-bundle.tar.gz` when the release supports live
    /// hot updates for `current_native_version`, falling back to native `.app.tar.gz` only
    /// when `minNativeVersion > current_native_version` or no hot bundle is published.
    pub async fn check_and_stage_two_tier(
        &self,
        setting: Option<&str>,
        offline: bool,
        exe: &Path,
        current_native_version: &str,
    ) -> Result<Option<StagedOutcome>, ApiError> {
        let _work = self.work.lock().await;
        if let Some(staged) = self.ready_any() {
            return Ok(Some(staged));
        }
        let Some((source, manifest)) = self
            .check_locked(setting, offline, current_native_version)
            .await?
        else {
            // Nothing is staged or on offer: an earlier attempt's folder is dead weight.
            if let Ok(app) = locate_app(exe) {
                prune_staging(&app);
            }
            return Ok(None);
        };

        if let Some(hot_manager) = &self.hot_manager {
            // The release is the binary itself: drop the live bundle, download nothing.
            if compare_versions(&manifest.version, current_native_version) == Ordering::Equal
                && hot_manager.active_pointer().is_some()
            {
                let release = manifest.release(self.channels.policy()?.channel, false);
                let staged = StagedHotBundle::native_reset(current_native_version, &manifest.notes, Some(release));
                self.set(Phase::ReadyLive(staged.clone()), Some(source));
                return Ok(Some(StagedOutcome::Live(staged)));
            }
            if manifest.supports_live_hot_update(current_native_version) {
                // It did not start here before; wait for the next release.
                if hot_manager.failed_before(&manifest) {
                    self.set(Phase::UpToDate, Some(source));
                    return Ok(None);
                }
                self.set(Phase::Staging(manifest.clone()), Some(source.clone()));
                return match hot_manager.stage(&source, &manifest, offline).await {
                    Ok(staged) => {
                        self.set(Phase::ReadyLive(staged.clone()), Some(source));
                        Ok(Some(StagedOutcome::Live(staged)))
                    }
                    Err(error) => {
                        self.set(Phase::Failed(error.message.clone()), Some(source));
                        Err(error)
                    }
                };
            }
        }

        let trust = self.trust();
        let app = match locate_app(exe).and_then(|app| check_signing_policy(&source, &trust).map(|()| app)) {
            Ok(app) => app,
            Err(refusal) => return Err(self.refuse(source, &manifest, offline, refusal).await),
        };
        self.set(Phase::Staging(manifest.clone()), Some(source.clone()));
        match stage(&source, &manifest, offline, &app, &self.tools(), &trust).await {
            Ok(staged) => {
                self.set(Phase::Ready(staged.clone()), Some(source));
                Ok(Some(StagedOutcome::Native(staged)))
            }
            // A build that fails verification is refused outright; one that merely could
            // not be fetched or unpacked here is still offered as a disk image.
            Err(error) if matches!(error.code, ErrorCode::Conflict | ErrorCode::Forbidden) => {
                self.set(Phase::Failed(error.message.clone()), Some(source));
                Err(error)
            }
            Err(error) => {
                let refusal = Refusal {
                    reason: Blocked::NeedsUserApplicationsFallback,
                    message: error.message,
                };
                Err(self.refuse(source, &manifest, offline, refusal).await)
            }
        }
    }

    /// Fetch, verify and unpack the engine the newest manifest names, if `engine` lacks it. It is
    /// swapped in later, between two replies.
    pub async fn stage_engine(&self, engine: &LocalEngineSupervisor, offline: bool) -> Result<(), ApiError> {
        let _work = self.work.lock().await;
        let Some(offer) = self.engine.lock().unwrap_or_else(PoisonError::into_inner).clone() else {
            return Ok(());
        };
        let staged = match engine.wants_engine(&offer.release).await {
            true => {
                network_gate(&offer.archive, offline)?;
                self.fetch_engine(engine, &offer).await
            }
            false => Ok(()),
        };
        // A bad archive stays bad, and a refused link has expired: the next check brings a new one.
        // After anything else, a lost connection above all, the offer stands and the next round
        // tries again.
        if matches!(staged, Ok(()) | Err(LocalEngineError::Integrity(_) | LocalEngineError::Forbidden(_))) {
            *self.engine.lock().unwrap_or_else(PoisonError::into_inner) = None;
        }
        Ok(staged?)
    }

    async fn fetch_engine(&self, engine: &LocalEngineSupervisor, offer: &EngineOffer) -> Result<(), LocalEngineError> {
        let io = |context: &str| {
            let context = context.to_string();
            move |source| LocalEngineError::Io { context, source }
        };
        let folder = engine.engine_staging_dir();
        tokio::fs::create_dir_all(&folder).await.map_err(io("create the engine folder"))?;
        let archive = folder.join("engine.tar.gz");
        let sha256 = &offer.release.sha256;
        match &offer.archive {
            Location::Path(path) => {
                tokio::fs::copy(path, &archive).await.map_err(io("read the engine archive"))?;
            }
            Location::Url(url) => {
                let lan = offer.allow_lan_http;
                local_engine::remote::download_verified(url, &archive, Some(offer.size), sha256, lan, &|_| {}).await?;
            }
        }
        // Verified here for both: a folder copy has had no check yet.
        let hashed = sha256_file(&archive).await.map_err(|e| LocalEngineError::Internal(e.message));
        let staged = match hashed {
            Ok((digest, _)) if digest.eq_ignore_ascii_case(sha256) => {
                let signed = CodeSign { tool: self.tools().codesign, team_id: self.trust().team_id };
                engine.stage_engine(&archive, &offer.release, &signed).await
            }
            Ok(_) => Err(LocalEngineError::Integrity("the engine archive does not match its published SHA-256".into())),
            Err(error) => Err(error),
        };
        let _ = tokio::fs::remove_file(&archive).await;
        staged
    }

    /// The app cannot be swapped here: offer the verified disk image where there is one.
    async fn refuse(
        &self,
        source: UpdateSource,
        manifest: &Manifest,
        offline: bool,
        mut refusal: Refusal,
    ) -> ApiError {
        let folder = self
            .hot_manager
            .as_ref()
            .and_then(|h| h.root_dir().parent())
            .map(|data| data.join("updates"))
            .filter(|_| refusal.reason != Blocked::DevBuild);
        let installer = match folder {
            Some(folder) => fetch_installer(&source, manifest, offline, &folder)
                .await
                .inspect_err(|error| tracing::info!(%error, "no disk image fallback"))
                .ok(),
            None => None,
        };
        let phase = match installer {
            Some(installer) => {
                refusal.message = format!(
                    "{} A verified installer is saved at {}.",
                    refusal.message,
                    installer.display()
                );
                Phase::Installer(refusal.clone(), installer)
            }
            None => Phase::Blocked(refusal.clone()),
        };
        self.set(phase, Some(source));
        refusal.into()
    }

    /// Forget a staged build that was swapped in, or whose folder vanished.
    pub fn clear(&self) {
        self.set(Phase::Idle, None);
    }

    /// Verified fallback disk image path held in `Phase::Installer`, if any.
    pub fn installer_path(&self) -> Option<PathBuf> {
        let guard = self.phase.lock().unwrap_or_else(PoisonError::into_inner);
        match &guard.0 {
            Phase::Installer(_, path) => Some(path.clone()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let dir = std::env::temp_dir()
                .join(format!("didactum-updater-{}", uuid::Uuid::new_v4().simple()));
            std::fs::create_dir_all(&dir).unwrap();
            // Resolve /var -> /private/var so paths compare as the OS reports them.
            Self(dir.canonicalize().unwrap())
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn script(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A bundle whose executable runs `body`.
    fn fake_app(app: &Path, version: &str, body: &str) {
        std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        std::fs::write(
            app.join("Contents/Info.plist"),
            format!(
                "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict>\n\
                 <key>CFBundleExecutable</key>\n<string>didactum-desktop</string>\n\
                 <key>CFBundleShortVersionString</key>\n<string>{version}</string>\n</dict></plist>"
            ),
        )
        .unwrap();
        script(&app.join("Contents/MacOS/didactum-desktop"), body);
    }

    fn stub_tools(dir: &Path, codesign_ok: bool) -> Tools {
        script(&dir.join("codesign"), if codesign_ok { "#!/bin/sh\nexit 0\n" } else { "#!/bin/sh\necho 'invalid signature' >&2\nexit 1\n" });
        Tools {
            tar: "/usr/bin/tar".into(),
            xattr: "/usr/bin/true".into(),
            codesign: dir.join("codesign"),
            plutil: "/usr/bin/plutil".into(),
            lsregister: "/usr/bin/true".into(),
        }
    }

    /// A distribution folder as `distribute-local.mjs --dist` lays it out.
    fn dist_folder(root: &Path, version: &str) -> (PathBuf, String) {
        let build = root.join("build");
        fake_app(&build.join("Didactum.app"), version, "#!/bin/sh\nexit 0\n");
        let dist = root.join("dist");
        std::fs::create_dir_all(&dist).unwrap();
        let archive = dist.join("Didactum.app.tar.gz");
        let status = std::process::Command::new("/usr/bin/tar")
            .env("COPYFILE_DISABLE", "1")
            .args(["-czf"])
            .arg(&archive)
            .arg("-C")
            .arg(&build)
            .arg("Didactum.app")
            .status()
            .unwrap();
        assert!(status.success());
        let bytes = std::fs::read(&archive).unwrap();
        let sha = protocol::sha256::sha256_hex(&bytes);
        let manifest = serde_json::json!({
            "version": version, "buildSha": "abc1234", "sha256": sha, "size": bytes.len(),
            "url": "Didactum.app.tar.gz", "dmgUrl": "Didactum-Installer.dmg",
            "dmgSha256": "0".repeat(64), "minMacos": "14.0", "notes": "Faster quizzes",
            "publishedAt": "2026-12-05T00:00:00Z",
        });
        std::fs::write(dist.join(MANIFEST_NAME), manifest.to_string()).unwrap();
        (dist, sha)
    }

    /// These tests publish unsigned folder builds, which takes the local override.
    fn local_trust() -> Trust {
        Trust {
            keys: Vec::new(),
            allow_unsigned_local: true,
            team_id: None,
        }
    }

    fn local_updater(tools: Tools) -> Updater {
        let updater = Updater::new(tools);
        updater.set_trust(local_trust());
        updater
    }

    // A misread override would trust nothing, and every update would be refused.
    #[test]
    fn the_release_key_override_reads_bare_and_named_keys() {
        let key = base64::engine::general_purpose::STANDARD.encode([1u8; 32]);
        assert_eq!(release_keys(Some(&key)), vec![(BAKED_KEYS[0].0.to_string(), vec![1u8; 32])]);
        let ids: Vec<String> = release_keys(Some(&format!("a={key},b={key}"))).into_iter().map(|k| k.0).collect();
        assert_eq!(ids, ["a", "b"]);
    }

    fn folder_source(dist: &Path) -> UpdateSource {
        resolve_source(None, Some(&format!("file://{}", dist.display())), None)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn sources_resolve_env_then_settings_then_the_built_in_feed() {
        let pick = |env, setting, repo| resolve_source(env, setting, repo).unwrap();
        let env = pick(Some("/Volumes/Dist/didactum"), Some("https://example.org/latest.json"), Some("o/r")).unwrap();
        assert_eq!(env.origin, SourceOrigin::Env);
        assert_eq!(env.manifest, Location::Path("/Volumes/Dist/didactum/latest.json".into()));
        let setting = pick(Some("  "), Some("file:///srv/My%20Dist/latest.json"), Some("o/r")).unwrap();
        assert_eq!(setting.origin, SourceOrigin::Settings);
        assert_eq!(setting.manifest, Location::Path("/srv/My Dist/latest.json".into()));
        let default = pick(None, None, Some("o/r")).unwrap();
        assert_eq!(default.origin, SourceOrigin::Default);
        assert_eq!(default.manifest, Location::Url("https://github.com/o/r/releases/latest/download/latest.json".into()));
        assert!(pick(None, None, None).is_none());
        assert!(resolve_source(None, Some("relative/dist"), None).is_err());
        assert!(resolve_source(None, Some("ftp://example.org/x"), None).is_err());
    }

    #[test]
    fn the_public_release_feed_is_built_in_and_still_overridable() {
        assert_eq!(baked_repo(None), Some(PUBLIC_REPO));
        assert_eq!(baked_repo(Some("none")), None);
        assert_eq!(baked_repo(Some("  ")), None);
        assert_eq!(baked_repo(Some("school/fork")), Some("school/fork"));

        let feed = resolve_source(None, None, baked_repo(None)).unwrap().unwrap();
        assert_eq!(feed.origin, SourceOrigin::Default);
        assert_eq!(
            feed.manifest,
            Location::Url("https://github.com/didactum/didactum-app/releases/latest/download/latest.json".into())
        );
        assert_eq!(feed.github_repo.as_deref(), Some("didactum/didactum-app"), "the Releases API fallback");

        let usb = resolve_source(None, Some("/Volumes/USB/didactum"), baked_repo(None)).unwrap().unwrap();
        assert_eq!(usb.origin, SourceOrigin::Settings);
        let lan = resolve_source(Some("http://lan-host:8765/latest.json"), Some("/Volumes/USB"), baked_repo(None))
            .unwrap()
            .unwrap();
        assert_eq!(lan.origin, SourceOrigin::Env);
    }

    #[test]
    fn a_staged_build_goes_in_on_sleep_or_idle_but_never_under_a_live_lesson() {
        let ten = Duration::from_secs(DEFAULT_IDLE_APPLY_SECS);
        let due = |ready, generating, sleeping, idle_secs| {
            silent_trigger(ready, generating, sleeping, Duration::from_secs(idle_secs), ten)
        };
        assert_eq!(due(true, false, false, 600), Some(Trigger::Idle), "exactly the threshold counts");
        assert_eq!(due(true, false, false, 599), None);
        assert_eq!(due(true, false, true, 0), Some(Trigger::Sleep));
        assert_eq!(due(true, true, true, 9_999), None, "a tutor stream is never cut off");
        assert_eq!(due(true, true, false, 9_999), None);
        assert_eq!(due(false, false, true, 9_999), None, "nothing staged, nothing to do");
        for t in [Trigger::Quit, Trigger::Sleep, Trigger::Idle, Trigger::Manual] {
            assert_eq!(Trigger::parse(t.as_str()), Some(t));
        }
        assert!(!Trigger::Quit.relaunches() && Trigger::Idle.relaunches());
    }

    #[test]
    fn offline_mode_allows_folders_and_loopback_and_blocks_the_network() {
        let folder = parse_location("file:///Volumes/USB/didactum").unwrap();
        assert!(network_gate(&folder, true).is_ok());
        for local in ["http://127.0.0.1:8765/latest.json", "http://localhost:8765/latest.json", "http://[::1]:8765/latest.json"] {
            assert!(network_gate(&parse_location(local).unwrap(), true).is_ok(), "{local}");
        }
        for remote in ["https://github.com/o/r/releases/latest/download/latest.json", "http://lan-host:8765/latest.json"] {
            let error = network_gate(&parse_location(remote).unwrap(), true).unwrap_err();
            assert_eq!(error.code, ErrorCode::Forbidden, "{remote}");
            assert!(network_gate(&parse_location(remote).unwrap(), false).is_ok());
        }
    }

    #[tokio::test]
    async fn offline_check_reads_a_local_folder_and_never_touches_the_network() {
        let root = TestDir::new();
        let (dist, _) = dist_folder(&root.0, "99.0.0");
        let manifest = read_manifest(&folder_source(&dist), true, Channel::Stable, &Asker::default(), &local_trust())
            .await
            .unwrap();
        assert_eq!(manifest.version, "99.0.0");
        assert!(manifest.is_newer_than(current_version()));
        assert_eq!(manifest.archive(&folder_source(&dist).manifest).unwrap(), Location::Path(dist.join("Didactum.app.tar.gz")));

        // A remote manifest is refused before any connection is attempted: `.invalid`
        // never resolves, so a request would fail with a different error.
        let remote = UpdateSource {
            manifest: Location::Url("https://updates.invalid/latest.json".into()),
            origin: SourceOrigin::Settings,
            github_repo: None,
        };
        let refused = read_manifest(&remote, true, Channel::Stable, &Asker::default(), &local_trust()).await;
        assert_eq!(refused.unwrap_err().code, ErrorCode::Forbidden);

        let updater = local_updater(stub_tools(&root.0, true));
        let status = updater.check(Some("https://updates.invalid/latest.json"), true).await.unwrap();
        assert_eq!((status.state, status.blocked), ("blocked", Some(Blocked::OfflineMode)));
    }

    #[test]
    fn preflight_refuses_places_it_cannot_update_in_place() {
        let root = TestDir::new();
        let exe = root.0.join("Applications/Didactum.app/Contents/MacOS/didactum-desktop");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        assert_eq!(locate_app(&exe).unwrap(), root.0.join("Applications/Didactum.app"));

        let refused = |exe: &str| locate_app(Path::new(exe)).unwrap_err().reason;
        assert_eq!(refused("/Volumes/Didactum/Didactum.app/Contents/MacOS/d"), Blocked::ReadOnlyVolume);
        assert_eq!(
            refused("/private/var/folders/x/AppTranslocation/ABC/d/Didactum.app/Contents/MacOS/d"),
            Blocked::NeedsUserApplicationsFallback
        );
        assert_eq!(refused("/src/didactum/target/debug/didactum-desktop"), Blocked::DevBuild);
        assert_eq!(
            refused("/src/didactum/target/release/bundle/macos/Didactum.app/Contents/MacOS/d"),
            Blocked::DevBuild
        );

        let locked = root.0.join("Locked");
        let exe = locked.join("Didactum.app/Contents/MacOS/d");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let reason = locate_app(&exe).unwrap_err().reason;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(reason, Blocked::NeedsUserApplicationsFallback);
    }

    #[tokio::test]
    async fn stages_a_verified_build_beside_the_app_from_a_dist_folder() {
        let root = TestDir::new();
        let (dist, _) = dist_folder(&root.0, "99.0.0");
        let app = root.0.join("Applications/Didactum.app");
        fake_app(&app, current_version(), "#!/bin/sh\nexit 0\n");
        let exe = app.join("Contents/MacOS/didactum-desktop");

        let updater = local_updater(stub_tools(&root.0, true));
        let setting = format!("file://{}", dist.display());
        let staged = updater.check_and_stage(Some(&setting), true, &exe).await.unwrap().unwrap();
        assert_eq!(staged.staging_dir, root.0.join("Applications/.Didactum.app.new-99.0.0"));
        assert!(staged.staged_app.join("Contents/Info.plist").is_file());
        assert_eq!(staged.executable, PathBuf::from("Contents/MacOS/didactum-desktop"));
        assert!(!staged.staging_dir.join("Didactum.app.tar.gz").exists(), "archive is discarded once unpacked");
        let status = updater.status();
        assert_eq!((status.state, status.latest_version.as_deref(), status.notes.as_deref()), ("ready", Some("99.0.0"), Some("Faster quizzes")));
        // The running app is untouched until the learner applies it.
        assert!(app.join("Contents/MacOS/didactum-desktop").is_file());
        assert!(!previous_path(&app).exists());
    }

    #[tokio::test]
    async fn a_mismatched_or_unsigned_build_is_refused_and_leaves_nothing_behind() {
        let root = TestDir::new();
        let (dist, sha) = dist_folder(&root.0, "99.0.0");
        let app = root.0.join("Applications/Didactum.app");
        fake_app(&app, current_version(), "#!/bin/sh\nexit 0\n");
        let staging = root.0.join("Applications/.Didactum.app.new-99.0.0");
        let source = folder_source(&dist);
        let trust = local_trust();
        let manifest = read_manifest(&source, true, Channel::Stable, &Asker::default(), &trust).await.unwrap();

        let tampered = Manifest { sha256: sha.chars().rev().collect(), ..manifest.clone() };
        let error = stage(&source, &tampered, true, &app, &stub_tools(&root.0, true), &trust).await.unwrap_err();
        assert!(error.message.contains("SHA-256"), "{}", error.message);
        assert!(!staging.exists());

        let error = stage(&source, &manifest, true, &app, &stub_tools(&root.0, false), &trust).await.unwrap_err();
        assert!(error.message.contains("signature"), "{}", error.message);
        assert!(!staging.exists());

        let mislabelled = Manifest { version: "98.0.0".into(), ..manifest };
        let error = stage(&source, &mislabelled, true, &app, &stub_tools(&root.0, true), &trust).await.unwrap_err();
        assert!(error.message.contains("99.0.0"), "{}", error.message);
    }

    #[tokio::test]
    async fn older_staged_builds_and_installers_are_pruned() {
        let root = TestDir::new();
        let (dist, _) = dist_folder(&root.0, "99.0.0");
        let app = root.0.join("Applications/Didactum.app");
        fake_app(&app, current_version(), "#!/bin/sh\nexit 0\n");
        let old_staging = root.0.join("Applications/.Didactum.app.new-98.0.0");
        std::fs::create_dir_all(&old_staging).unwrap();
        let source = folder_source(&dist);
        let trust = local_trust();
        let manifest = read_manifest(&source, true, Channel::Stable, &Asker::default(), &trust).await.unwrap();
        stage(&source, &manifest, true, &app, &stub_tools(&root.0, true), &trust).await.unwrap();
        assert!(!old_staging.exists());
        assert!(app.is_dir());

        let folder = root.0.join("updates");
        std::fs::create_dir_all(&folder).unwrap();
        let old_installer = folder.join("Didactum-98.0.0-Installer.dmg");
        std::fs::write(&old_installer, "old").unwrap();
        std::fs::write(folder.join("notes.txt"), "keep").unwrap();
        std::fs::write(dist.join("Didactum-Installer.dmg"), "disk image").unwrap();
        let manifest = Manifest { dmg_sha256: Some(protocol::sha256::sha256_hex(b"disk image")), ..manifest };
        let installer = fetch_installer(&source, &manifest, true, &folder).await.unwrap();
        assert!(installer.is_file() && folder.join("notes.txt").is_file());
        assert!(!old_installer.exists());
    }

    #[test]
    fn only_the_brands_own_feed_hears_the_rollout_number_and_the_licence_key() {
        let store = ChannelStore::Memory(Mutex::default());
        let bucket = store.bucket().unwrap();
        assert!(bucket < BUCKETS && store.bucket().unwrap() == bucket);

        let at = |origin, repo: Option<&str>| UpdateSource {
            manifest: Location::Url("https://updates.example.test/releases/latest.json".into()),
            origin,
            github_repo: repo.map(str::to_string),
        };
        let own = at(SourceOrigin::Default, None);
        let asker = Asker { bucket: 42, key: Some("ACME1.key.sig".into()) };
        let asked: Vec<String> = manifest_candidates(&own, Channel::Beta)
            .into_iter()
            .map(|location| asker.ask(&own, &location).0.to_string())
            .collect();
        assert_eq!(asked[0], "https://updates.example.test/releases/beta/latest.json?bucket=42");
        assert_eq!(asker.ask(&own, &own.manifest).1, Some("ACME1.key.sig"));
        for other in [at(SourceOrigin::Settings, None), at(SourceOrigin::Default, Some("o/r"))] {
            assert_eq!(asker.ask(&other, &other.manifest), (other.manifest.clone(), None));
        }

        // Only a build that sells licences has a key to show.
        let db = db::DidactumDb::open_in_memory().unwrap();
        let (pair, gate) = crate::license::tests::publisher();
        let held = crate::license::tests::key(&pair, r#"{"plan":"pro"}"#);
        crate::license::activate(&db, gate, &held).unwrap();
        let store = ChannelStore::Machine(db);
        assert_eq!(store.licence_key(gate), Some(held));
        assert_eq!(store.licence_key(Gate { enabled: false, ..gate }), None);
    }

    /// Answers every request 403 in the server's words, and lists what was asked for.
    async fn refusing_server() -> (String, Arc<Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&asked);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut head = [0u8; 2048];
                let n = stream.read(&mut head).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&head[..n]).into_owned();
                log.lock().unwrap().push(head.split(' ').nth(1).unwrap_or_default().to_string());
                let body = r#"{"error":{"code":"license_required","message":"Beta needs a licence."}}"#;
                let answer = format!(
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
            }
        });
        (base, asked)
    }

    #[tokio::test]
    async fn a_channel_the_server_refuses_is_never_answered_with_stable() {
        let (base, asked) = refusing_server().await;
        let from = |origin| UpdateSource {
            manifest: Location::Url(format!("{base}/releases/latest.json")),
            origin,
            github_repo: None,
        };
        let read = |origin| async move {
            read_manifest(&from(origin), false, Channel::Beta, &Asker::default(), &local_trust()).await
        };
        let refused = read(SourceOrigin::Default).await.unwrap_err();
        assert_eq!((refused.code, refused.message.as_str()), (ErrorCode::Forbidden, "Beta needs a licence."));
        assert_eq!(*asked.lock().unwrap(), ["/releases/beta/latest.json?bucket=0"]);

        // With no answer at all, what is left to try is still only this channel's.
        let latest = |origin, channel| manifest_candidates(&from(origin), channel).contains(&from(origin).manifest);
        assert!(!latest(SourceOrigin::Default, Channel::Beta) && latest(SourceOrigin::Default, Channel::Stable));

        // A bucket somebody typed in may say 403 for a channel file it does not have.
        asked.lock().unwrap().clear();
        read(SourceOrigin::Settings).await.unwrap_err();
        assert_eq!(*asked.lock().unwrap(), ["/releases/beta.json", "/releases/latest.json"]);
    }

    #[tokio::test]
    async fn a_new_licence_brings_the_newer_release_of_the_same_number() {
        use ring::signature::{Ed25519KeyPair, KeyPair as _};
        let root = TestDir::new();
        let pair = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
        let updater = Updater::new(Tools::default());
        updater.set_trust(Trust {
            keys: vec![("test".into(), pair.public_key().as_ref().to_vec())],
            allow_unsigned_local: false,
            team_id: None,
        });
        let source = folder_source(&root.0);
        let publish = |version: &str, seq: u64| {
            let mut manifest = serde_json::json!({
                "schemaVersion": 2, "channel": compiled_channel().as_str(), "seq": seq, "keyId": "test",
                "version": version, "sha256": "a".repeat(64), "url": "x.tar.gz",
                "engineVersion": version, "engineUrl": "e.tar.gz", "engineSha256": "b".repeat(64), "engineSize": 1,
            });
            let sig = pair.sign(&canonical_manifest(&manifest).unwrap());
            manifest["sig"] = base64::engine::general_purpose::STANDARD.encode(sig.as_ref()).into();
            std::fs::write(root.0.join(MANIFEST_NAME), manifest.to_string()).unwrap();
        };
        let offered = |running: &'static str| {
            let (updater, source) = (&updater, &source);
            async move { updater.offered(source, true, running, running).await.map(|m| m.map(|m| m.version)) }
        };
        let engine = || updater.engine.lock().unwrap().take().map(|offer| offer.release.version);
        let some = |version: &str| Some(version.to_string());

        // Free, on the free release: nothing to install, now or at the next check. Its own engine
        // is on offer each time, or an expired link would never be replaced.
        publish("1.7.0", 5);
        for _ in 0..2 {
            assert_eq!((offered("1.7.0").await.unwrap(), engine()), (None, some("1.7.0")));
        }
        assert_eq!(updater.channels.policy().unwrap().mark.applied, 5);

        // The licence opens the paid release, which the channel publishes under the same number.
        publish("1.7.1", 5);
        assert_eq!((offered("1.7.0").await.unwrap(), engine()), (some("1.7.1"), some("1.7.1")));

        // It did not start and was put back: not again, nor its engine, until the next number.
        updater.channels.did_not_boot("1.7.1").unwrap();
        assert_eq!((offered("1.7.0").await.unwrap(), engine()), (None, None));
        publish("1.7.1", 6);
        assert_eq!(offered("1.7.0").await.unwrap(), some("1.7.1"));

        // Never down within a number, and never back to an older one.
        publish("1.7.0", 6);
        updater.channels.installed(ReleaseMark { channel: compiled_channel(), seq: Some(6), complete: true }).unwrap();
        engine();
        assert_eq!((offered("1.7.1").await.unwrap(), engine()), (None, None));
        publish("1.7.2", 5);
        assert!(offered("1.7.1").await.is_err());
    }

    /// A folder with `dade-server` in it that says it is `version`, packed as a release packs it.
    fn engine_archive(dir: &Path, version: &str) -> PathBuf {
        let server = dir.join("dade-server");
        std::fs::write(&server, format!("#!/bin/sh\necho dade-server {version}\n")).unwrap();
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
        let archive = dir.join("dade-server.tar.gz");
        let packed = std::process::Command::new("/usr/bin/tar")
            .args(["-czf".as_ref(), archive.as_os_str(), "-C".as_ref(), dir.as_os_str(), "dade-server".as_ref()])
            .status();
        assert!(packed.unwrap().success());
        archive
    }

    #[tokio::test]
    async fn an_engine_is_staged_from_its_manifest_only_when_its_digest_and_signature_match() {
        let root = TestDir::new();
        let (dist, _) = dist_folder(&root.0, current_version());
        let archive = engine_archive(&dist, "99.1.0");
        let installed = root.0.join("engine/bin");
        std::fs::create_dir_all(&installed).unwrap();
        engine_archive(&installed, "0.1.0");

        let (good, _) = protocol::sha256::sha256_file(&archive).unwrap();
        let size = std::fs::metadata(&archive).unwrap().len();
        let bad = "0".repeat(64);
        for (digest, native, signed, staged) in [
            (&bad, "9.0.0", true, false),
            (&good, "0.0.1", true, false),
            (&good, "9.0.0", false, false),
            (&good, "9.0.0", true, true),
        ] {
            let engine = LocalEngineSupervisor::with_hardware(
                local_engine::LocalEngineConfig::new(root.0.join("engine"), root.0.join("models")),
                local_engine::classify_hardware("arm64", "27.0", 32 << 30, None, 0),
            );
            let manifest = |size: u64| -> Manifest {
                serde_json::from_value(serde_json::json!({
                    "version": "1.0.0", "sha256": "a".repeat(64), "url": "x.tar.gz", "minNativeVersion": "1.0.0",
                    "engineVersion": "99.1.0", "engineUrl": "dade-server.tar.gz", "engineSha256": digest, "engineSize": size,
                }))
                .unwrap()
            };
            let source = folder_source(&dist);
            let updater = local_updater(stub_tools(&root.0, signed));
            let offer = manifest(size).engine(&source, native).unwrap();
            if let Some(offer) = offer.clone() {
                // Out of reach for now, as after a dropped connection: asked for again next time.
                let gone = EngineOffer { archive: Location::Path(dist.join("gone.tar.gz")), ..offer };
                *updater.engine.lock().unwrap() = Some(gone);
                assert!(updater.stage_engine(&engine, true).await.is_err());
                assert!(updater.engine.lock().unwrap().is_some(), "the offer stands");
            }
            if let Some(offer) = offer.clone() {
                let (base, _) = refusing_server().await;
                let expired = EngineOffer { archive: Location::Url(format!("{base}/engine.tar.gz")), ..offer };
                *updater.engine.lock().unwrap() = Some(expired);
                assert!(updater.stage_engine(&engine, false).await.is_err());
                assert!(updater.engine.lock().unwrap().is_none(), "an expired link is not tried again");
            }
            *updater.engine.lock().unwrap() = offer;
            let outcome = updater.stage_engine(&engine, true).await;
            assert_eq!(engine.engine_staged(), staged, "{digest} on {native}, signed {signed}: {outcome:?}");
            assert!(updater.engine.lock().unwrap().is_none(), "a bad archive is not fetched again");
            assert!(manifest(MAX_ENGINE_ARCHIVE_BYTES + 1).engine(&source, native).is_err() || native == "0.0.1");
        }
    }

    #[tokio::test]
    async fn the_github_fallback_reads_the_channel_release() {
        assert_eq!(
            channel_release_api("o/r", Channel::Beta),
            "https://api.github.com/repos/o/r/releases/tags/channel-beta"
        );
        let release = serde_json::json!({ "assets": [
            { "name": "latest.json", "browser_download_url": "https://example.org/d/latest.json" },
            { "name": "beta.json", "browser_download_url": "https://example.org/d/beta.json" },
        ] });
        let (value, base) = manifest_from_release(&release, Channel::Beta, |url| async move {
            assert_eq!(url, "https://example.org/d/beta.json");
            Ok(serde_json::json!({ "version": "2.0.1", "sha256": "b".repeat(64), "url": "Didactum.app.tar.gz" }))
        })
        .await
        .unwrap();
        let mut manifest = Manifest::parse(value).unwrap();
        manifest.absolutize(&base).unwrap();
        assert_eq!(manifest.url, "https://example.org/d/Didactum.app.tar.gz");
    }

    #[test]
    fn swap_moves_the_running_build_aside_atomically() {
        let root = TestDir::new();
        let (app, staged) = (root.0.join("Didactum.app"), root.0.join(".new/Didactum.app"));
        fake_app(&app, "1.0.0", "old");
        fake_app(&staged, "2.0.0", "new");
        let prev = previous_path(&app);
        std::fs::create_dir_all(prev.join("stale")).unwrap();
        swap_in(&staged, &app, &prev).unwrap();
        assert_eq!(std::fs::read_to_string(app.join("Contents/MacOS/didactum-desktop")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(prev.join("Contents/MacOS/didactum-desktop")).unwrap(), "old");
        assert!(!prev.join("stale").exists());

        // A failed second rename puts the running build back.
        let missing = root.0.join(".gone/Didactum.app");
        assert!(swap_in(&missing, &app, &prev).is_err());
        assert_eq!(std::fs::read_to_string(app.join("Contents/MacOS/didactum-desktop")).unwrap(), "new");
    }

    fn dead_pid() -> u32 {
        let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    /// Swap in a new build whose executable runs `new_body`, then run the helper.
    fn relaunch(root: &Path, new_body: &str, window_secs: u32) -> (PathBuf, PathBuf) {
        let app = root.join("Didactum.app");
        let stamp = root.join(BOOT_OK_STAMP);
        let old_body = format!("#!/bin/sh\necho old > '{}'\n", root.join("launched").display());
        fake_app(&app, "1.0.0", &old_body);
        let staged = root.join(".new/Didactum.app");
        fake_app(&staged, "2.0.0", new_body);
        let prev = previous_path(&app);
        swap_in(&staged, &app, &prev).unwrap();
        std::fs::write(&stamp, "stale from the old build").unwrap();
        let helper = Relaunch {
            pid: dead_pid(),
            app: app.clone(),
            prev,
            stamp,
            new_executable: "Contents/MacOS/didactum-desktop".into(),
            old_executable: "Contents/MacOS/didactum-desktop".into(),
            lsregister: "/usr/bin/true".into(),
            window_secs,
        };
        let status = helper.command().env("STAMP", root.join(BOOT_OK_STAMP)).status().unwrap();
        assert!(status.success());
        (app, root.join("launched"))
    }

    fn wait_for(path: &Path) -> String {
        for _ in 0..100 {
            if let Ok(text) = std::fs::read_to_string(path) {
                return text;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("{} never appeared", path.display());
    }

    #[test]
    fn a_new_build_that_boots_stays() {
        let root = TestDir::new();
        let (app, launched) = relaunch(&root.0, "#!/bin/sh\necho 2.0.0 > \"$STAMP\"\n", 5);
        assert_eq!(std::fs::read_to_string(root.0.join(BOOT_OK_STAMP)).unwrap().trim(), "2.0.0");
        assert!(std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap().contains("2.0.0"));
        assert!(!launched.exists(), "the old build must not be started");
    }

    #[test]
    fn a_new_build_that_crashes_on_boot_is_rolled_back() {
        let root = TestDir::new();
        let (app, launched) = relaunch(&root.0, "#!/bin/sh\nexit 1\n", 5);
        assert!(std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap().contains("1.0.0"));
        assert!(failed_path(&app).join("Contents/Info.plist").is_file(), "kept, hidden, for the next start to report");
        assert!(!root.0.join("Didactum.app.failed").exists(), "Finder never shows a broken copy");
        assert_eq!(wait_for(&launched).trim(), "old");
    }

    #[test]
    fn a_new_build_that_hangs_is_stopped_and_rolled_back() {
        let root = TestDir::new();
        let pid_file = root.0.join("hung.pid");
        let body = format!("#!/bin/sh\necho $$ > '{}'\nexec /bin/sleep 30\n", pid_file.display());
        let (app, launched) = relaunch(&root.0, &body, 1);
        assert!(std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap().contains("1.0.0"));
        assert_eq!(wait_for(&launched).trim(), "old");
        let pid = wait_for(&pid_file).trim().to_string();
        let alive = std::process::Command::new("/bin/kill").args(["-0", &pid]).status().unwrap().success();
        assert!(!alive, "the hung build must be stopped");
    }

    #[test]
    fn status_reports_active_hot_bundle_version_over_older_native_binary() {
        let root = TestDir::new();
        let hot = Arc::new(HotBundleManager::new(&root.0));
        let updater = Updater::with_hot_manager(stub_tools(&root.0, true), Arc::clone(&hot));
        let runtime_slot = content::new_runtime_override_slot();

        // Without an active hot bundle, status reports the native binary version.
        assert_eq!(updater.status_for_native_version("0.3.0").current_version, "0.3.0");
        assert_eq!(updater.status().current_version, current_version());

        let activate_version = |ver: &str| {
            let dir_name = format!("{ver}-deadbeef");
            let bundle_dir = hot.staged_root().join(&dir_name);
            std::fs::create_dir_all(bundle_dir.join("runtime")).unwrap();
            std::fs::write(bundle_dir.join("runtime/runtime.js"), b"// runtime").unwrap();
            std::fs::write(bundle_dir.join("runtime/kit.js"), b"// kit").unwrap();
            std::fs::write(bundle_dir.join("runtime/kit.css"), b"/* kit */").unwrap();
            let staged = StagedHotBundle {
                version: ver.to_string(),
                build_sha: Some("deadbeef".to_string()),
                min_native_version: "0.3.0".to_string(),
                notes: "Hot fix".to_string(),
                bundle_dir_name: dir_name,
                bundle_dir,
                entry_js: "assets/index.js".to_string(),
                entry_css: None,
                release: None,
                reset_to_native: false,
            };
            hot.activate_staged(&staged, &runtime_slot).unwrap();
        };

        // Verified 0.3.1 hot bundle active on a 0.3.0 native binary reports "0.3.1".
        activate_version("0.3.1");
        assert_eq!(updater.status_for_native_version("0.3.0").current_version, "0.3.1");
        // Strictly newer native binary still wins over an older hot bundle.
        assert_eq!(updater.status_for_native_version("0.4.0").current_version, "0.4.0");

        // Verified hot bundle strictly newer than compile-time current_version() surfaces on status().
        activate_version("99.0.0");
        assert_eq!(updater.status().current_version, "99.0.0");
    }

    /// Across [`IPC_FLOOR`] the web UI and the binary call the engine commands by different names.
    #[test]
    fn a_live_bundle_never_crosses_the_ipc_floor() {
        let live = |min_native: &str, native: &str| {
            Manifest::parse(serde_json::json!({
                "version": "1.6.0", "sha256": "f".repeat(64), "url": "Didactum.app.tar.gz",
                "hotUrl": "hot-bundle.tar.gz", "hotSha256": "a".repeat(64), "minNativeVersion": min_native,
            }))
            .unwrap()
            .supports_live_hot_update(native)
        };
        assert!(live("1.6.0", "1.6.0") && live("1.6.1", "1.6.1") && live("1.6.1", "1.7.0"));
        assert!(live("1.6.1-nightly.5", "1.6.1-nightly.5"));
        assert!(!live("1.6.1", "1.6.0"), "a new web UI on an old binary");
        for native in ["1.6.1-nightly.5", "1.6.1", "1.7.0"] {
            assert!(!live("1.6.0", native), "an old web UI on {native}");
        }
    }
}
