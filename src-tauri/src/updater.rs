//! Didactum's own updates, from a build & distribution folder or a release feed.
//!
//! The flow never interrupts a learner: a new build is found, downloaded, verified
//! and unpacked beside the running app while they study, and swapped in only when
//! nobody is using it — on quit, when the Mac goes to sleep, or after ten idle
//! minutes with no lesson being generated (Kiosk Mode included, which is re-entered
//! after the relaunch). A bundle that cannot boot is swapped back out.
//!
//! Where updates come from, in order: `DIDACTUM_UPDATE_URL`, the `update_url`
//! setting, then the public release feed of `didactum/didactum-app` (another
//! `<owner>/<repo>` can be baked in with `DIDACTUM_UPDATE_REPO`, and `none` turns the
//! built-in feed off). A source is a `latest.json` manifest (or a folder holding one)
//! on disk, on a mounted volume, or at an `http(s)` URL.
//!
//! Strict Offline Mode allows a folder on disk and loopback servers, and nothing that
//! would leave the machine.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use protocol::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::process::Command;

use crate::hot_update::{HotBundleManager, StagedHotBundle};

pub const MANIFEST_NAME: &str = "latest.json";
/// Written by every healthy start; the relaunch helper waits for a fresh one.
pub const BOOT_OK_STAMP: &str = "update_boot_ok";
/// How long a new build has to start before it is rolled back.
pub const ROLLBACK_WINDOW_SECS: u32 = 10;
/// The public repository whose GitHub releases are the built-in feed.
pub const PUBLIC_REPO: &str = "didactum/didactum-app";
/// A different `<owner>/<repo>` baked in at build time; `none` or empty disables the feed.
const BAKED_REPO: Option<&str> = option_env!("DIDACTUM_UPDATE_REPO");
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

/// The built-in feed's repository: `didactum/didactum-app` unless the build said otherwise.
pub fn default_repo() -> Option<&'static str> {
    baked_repo(BAKED_REPO)
}

fn baked_repo(raw: Option<&'static str>) -> Option<&'static str> {
    match raw.map(str::trim) {
        None => Some(PUBLIC_REPO),
        Some(off) if off.is_empty() || off.eq_ignore_ascii_case("none") => None,
        Some(repo) => Some(repo),
    }
}

/// The source this app would use now.
pub fn configured_source(setting: Option<&str>) -> Result<Option<UpdateSource>, ApiError> {
    let env = std::env::var("DIDACTUM_UPDATE_URL").ok();
    resolve_source(env.as_deref(), setting, default_repo())
}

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
    let secs = std::env::var("DIDACTUM_UPDATE_IDLE_SECS")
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
        if manifest.url.trim().is_empty() {
            return Err(ApiError::bad_request("update manifest has no archive url"));
        }
        Ok(manifest)
    }

    pub fn is_newer_than(&self, current: &str) -> bool {
        omlx::compare_versions(&self.version, current) == std::cmp::Ordering::Greater
    }

    /// True when this release carries a valid `hotUrl` + `hotSha256` AND `minNativeVersion`
    /// is semver `<= current_native_version`.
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
        has_url
            && has_sha
            && omlx::compare_versions(min_native, current_native_version)
                != std::cmp::Ordering::Greater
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

/// `1.2.3`, `v1.2`, `1.2.3-rc1`: two or more numeric parts, optionally a suffix.
fn is_version(raw: &str) -> bool {
    let core = raw.trim().trim_start_matches(['v', 'V']);
    let core = core.split(['-', '+']).next().unwrap_or_default();
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() >= 2 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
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

/// Read the manifest the source names. The default feed falls back to the GitHub
/// Releases API when the `latest/download` redirect is not served.
pub async fn read_manifest(source: &UpdateSource, offline: bool) -> Result<Manifest, ApiError> {
    network_gate(&source.manifest, offline)?;
    let value = match &source.manifest {
        Location::Path(path) => {
            let bytes = tokio::fs::read(path).await.map_err(|e| {
                ApiError::not_found(format!("no update manifest at {}: {e}", path.display()))
            })?;
            serde_json::from_slice(&bytes)
                .map_err(|e| ApiError::bad_request(format!("unreadable update manifest: {e}")))?
        }
        Location::Url(url) => match omlx::remote::fetch_json(url, source.allows_lan_http()).await {
            Ok(value) => value,
            Err(error) => match &source.github_repo {
                Some(repo) => return releases_api_manifest(repo).await,
                None => return Err(error.into()),
            },
        },
    };
    Manifest::parse(value)
}

async fn releases_api_manifest(repo: &str) -> Result<Manifest, ApiError> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let release = omlx::remote::fetch_json(&url, false).await?;
    manifest_from_release(&release, |manifest_url| async move {
        omlx::remote::fetch_json(&manifest_url, false)
            .await
            .map_err(ApiError::from)
    })
    .await
}

/// A release's `latest.json` asset, or one assembled from its tag and archive asset.
pub async fn manifest_from_release<F, Fut>(
    release: &serde_json::Value,
    fetch: F,
) -> Result<Manifest, ApiError>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<serde_json::Value, ApiError>>,
{
    let assets = release["assets"].as_array().cloned().unwrap_or_default();
    let named = |name: &str| {
        assets
            .iter()
            .find(|a| a["name"].as_str() == Some(name))
            .cloned()
    };
    if let Some(asset) = named(MANIFEST_NAME) {
        let url = asset["browser_download_url"]
            .as_str()
            .ok_or_else(|| ApiError::unavailable("latest.json asset has no download URL"))?;
        let mut manifest = Manifest::parse(fetch(url.to_string()).await?)?;
        // Relative archive names in a release manifest are siblings of the asset.
        let base_url = Location::Url(url.to_string());
        if let Location::Url(archive) = manifest.archive(&base_url)? {
            manifest.url = archive;
        }
        if let Some(Location::Url(hot_archive)) = manifest.hot_archive(&base_url)? {
            manifest.hot_url = Some(hot_archive);
        }
        return Ok(manifest);
    }
    let archive = named("Didactum.app.tar.gz")
        .ok_or_else(|| ApiError::not_found("the latest release has no Didactum.app.tar.gz"))?;
    let tag = release["tag_name"].as_str().unwrap_or_default();
    Manifest::parse(serde_json::json!({
        "version": tag.trim_start_matches(['v', 'V']),
        "sha256": archive["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).unwrap_or_default(),
        "size": archive["size"],
        "url": archive["browser_download_url"],
        "notes": release["body"].as_str().unwrap_or_default(),
        "publishedAt": release["published_at"],
    }))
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
            "macOS is running a quarantined copy of Didactum. Move Didactum.app into Applications \
             (or ~/Applications) and open it from there to receive updates."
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
            "Didactum is running from a disk image or external volume. Drag it into Applications \
             first, then updates install in place."
                .into(),
        );
    }
    let parent = app.parent().unwrap_or(Path::new("/"));
    if !writable(parent) {
        return refuse(
            Blocked::NeedsUserApplicationsFallback,
            format!(
                "Didactum cannot write to {}. Move Didactum.app to ~/Applications to update it \
                 without an administrator.",
                parent.display()
            ),
        );
    }
    Ok(app.to_path_buf())
}

/// Whether this user can create entries in `dir`: tried, not guessed from mode bits.
fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".didactum-write-probe-{}", uuid::Uuid::new_v4().simple()));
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
}

fn integrity(message: String) -> ApiError {
    ApiError::new(ErrorCode::Conflict, message)
}

/// Fetch, verify and unpack `manifest` beside `app`. Nothing outside the staging
/// folder changes, and a failure removes the staging folder.
pub async fn stage(
    source: &UpdateSource,
    manifest: &Manifest,
    offline: bool,
    app: &Path,
    tools: &Tools,
) -> Result<StagedUpdate, ApiError> {
    let parent = app
        .parent()
        .ok_or_else(|| ApiError::internal("the app has no parent folder"))?;
    let app_name = app
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("Didactum.app");
    let version = manifest.version.trim();
    if version.contains(['/', '\0']) || version.starts_with('.') {
        return Err(ApiError::bad_request("invalid version in update manifest"));
    }
    let staging = parent.join(format!(".{app_name}.new-{version}"));
    remove_dir(&staging).await?;
    tokio::fs::create_dir_all(&staging)
        .await
        .map_err(|e| ApiError::internal(format!("cannot create {}: {e}", staging.display())))?;
    let result = stage_into(source, manifest, offline, &staging, tools).await;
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
) -> Result<StagedUpdate, ApiError> {
    let archive = staging.join("Didactum.app.tar.gz");
    match manifest.archive(&source.manifest)? {
        Location::Path(path) => {
            tokio::fs::copy(&path, &archive).await.map_err(|e| {
                ApiError::not_found(format!("cannot read {}: {e}", path.display()))
            })?;
        }
        Location::Url(url) => {
            network_gate(&Location::Url(url.clone()), offline)?;
            omlx::remote::download_verified(
                &url,
                &archive,
                manifest.size,
                &manifest.sha256,
                source.allows_lan_http(),
                &|_| {},
            )
            .await?;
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
    run(
        &tools.tar,
        &["-xzf".as_ref(), archive.as_os_str(), "-C".as_ref(), unpacked.as_os_str()],
    )
    .await?;
    let _ = tokio::fs::remove_file(&archive).await;
    let staged_app = single_app(&unpacked)?;

    if let Err(error) = run(
        &tools.xattr,
        &["-dr".as_ref(), "com.apple.quarantine".as_ref(), staged_app.as_os_str()],
    )
    .await
    {
        tracing::debug!(%error, "no quarantine attribute to clear");
    }
    run(
        &tools.codesign,
        &[
            "--verify".as_ref(),
            "--deep".as_ref(),
            "--strict".as_ref(),
            staged_app.as_os_str(),
        ],
    )
    .await
    .map_err(|e| integrity(format!("the update's code signature does not verify: {}", e.message)))?;

    let plist = read_info_plist(&staged_app.join("Contents/Info.plist"), tools).await?;
    let bundle_version = plist_string(&plist, "CFBundleShortVersionString")
        .ok_or_else(|| integrity("the update's Info.plist has no version".into()))?;
    if omlx::compare_versions(&bundle_version, &manifest.version) != std::cmp::Ordering::Equal {
        return Err(integrity(format!(
            "the archive holds Didactum {bundle_version}, not the {} its manifest promises",
            manifest.version
        )));
    }
    let executable = plist_string(&plist, "CFBundleExecutable")
        .map(|name| PathBuf::from("Contents/MacOS").join(name))
        .filter(|rel| staged_app.join(rel).is_file())
        .ok_or_else(|| integrity("the update has no launchable executable".into()))?;

    Ok(StagedUpdate {
        version: manifest.version.clone(),
        notes: manifest.notes.clone(),
        staging_dir: staging.to_path_buf(),
        staged_app,
        executable,
    })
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
    use tokio::io::AsyncReadExt;
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|e| ApiError::internal(format!("cannot read the update archive: {e}")))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    let mut size = 0u64;
    loop {
        let read = file
            .read(&mut buffer)
            .await
            .map_err(|e| ApiError::internal(format!("cannot read the update archive: {e}")))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size += read as u64;
    }
    Ok((hex::encode(hasher.finalize()), size))
}

async fn read_info_plist(path: &Path, tools: &Tools) -> Result<String, ApiError> {
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|_| integrity("the update has no Contents/Info.plist".into()))?;
    if bytes.starts_with(b"bplist") {
        return run(
            &tools.plutil,
            &["-convert".as_ref(), "xml1".as_ref(), "-o".as_ref(), "-".as_ref(), path.as_os_str()],
        )
        .await;
    }
    String::from_utf8(bytes).map_err(|_| integrity("the update's Info.plist is unreadable".into()))
}

fn plist_string(plist: &str, key: &str) -> Option<String> {
    let (_, after) = plist.split_once(&format!("<key>{key}</key>"))?;
    let value = after.trim_start().strip_prefix("<string>")?.split_once("</string>")?.0;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

async fn remove_dir(path: &Path) -> Result<(), ApiError> {
    match tokio::fs::remove_dir_all(path).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(ApiError::internal(format!("cannot clear {}: {e}", path.display()))),
    }
}

async fn run(program: &Path, args: &[&OsStr]) -> Result<String, ApiError> {
    let name = program.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let output = tokio::time::timeout(
        Duration::from_secs(600),
        Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| ApiError::unavailable(format!("{name} timed out")))?
    .map_err(|e| ApiError::internal(format!("cannot run {name}: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(ApiError::unavailable(format!(
            "{name} failed ({}): {}",
            output.status,
            stderr.trim().lines().last().unwrap_or("")
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/* ---------------- apply ---------------- */

/// `.Didactum.app.prev` beside the app: the build a failed boot rolls back to.
pub fn previous_path(app: &Path) -> PathBuf {
    let name = app.file_name().and_then(OsStr::to_str).unwrap_or("Didactum.app");
    app.with_file_name(format!(".{name}.prev"))
}

/// `.Didactum.app.failed` beside the app: a build the relaunch helper rolled back.
/// Hidden, so Finder never offers a broken copy to open; the next start reports and removes it.
pub fn failed_path(app: &Path) -> PathBuf {
    let name = app.file_name().and_then(OsStr::to_str).unwrap_or("Didactum.app");
    app.with_file_name(format!(".{name}.failed"))
}

/// Move `app` aside to `prev` and `staged` into its place. Both renames stay on one
/// volume, so each is atomic; if the second fails the first is undone.
pub fn swap_in(staged: &Path, app: &Path, prev: &Path) -> std::io::Result<()> {
    if let Some(stale) = swap_in_fast(staged, app, prev)? {
        remove_stale(&stale)?;
    }
    Ok(())
}

/// [`swap_in`] with nothing but renames on the critical path: an older `prev` is
/// renamed aside rather than deleted, and returned for the caller to remove when
/// it has time (on quit, a detached `rm`).
pub fn swap_in_fast(staged: &Path, app: &Path, prev: &Path) -> std::io::Result<Option<PathBuf>> {
    let stale = prev.with_file_name(format!(
        "{}.stale-{}",
        prev.file_name().and_then(OsStr::to_str).unwrap_or(".Didactum.app.prev"),
        uuid::Uuid::new_v4().simple()
    ));
    let stale = match std::fs::rename(prev, &stale) {
        Ok(()) => Some(stale),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    std::fs::rename(app, prev)?;
    if let Err(error) = std::fs::rename(staged, app) {
        std::fs::rename(prev, app)?;
        if let Some(stale) = &stale {
            let _ = std::fs::rename(stale, prev);
        }
        return Err(error);
    }
    Ok(stale)
}

fn remove_stale(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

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
        let _ = remove_stale(path);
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
    Failed(String),
}

/// The updater's state, held by `AppState`.
pub struct Updater {
    phase: Mutex<(Phase, Option<UpdateSource>)>,
    /// One check or stage at a time.
    work: tokio::sync::Mutex<()>,
    tools: Mutex<Tools>,
    hot_manager: Option<Arc<HotBundleManager>>,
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
            hot_manager: None,
        }
    }

    /// Creates an updater wired with a [`HotBundleManager`] for two-tier live/native staging.
    pub fn with_hot_manager(tools: Tools, hot_manager: Arc<HotBundleManager>) -> Self {
        Self {
            phase: Mutex::new((Phase::Idle, None)),
            work: tokio::sync::Mutex::new(()),
            tools: Mutex::new(tools),
            hot_manager: Some(hot_manager),
        }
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
        if let Some(active) = self.hot_manager.as_ref().and_then(|h| h.active_version()) {
            if omlx::compare_versions(&active, native_version) == std::cmp::Ordering::Greater {
                return active;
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
        match read_manifest(&source, offline).await {
            Ok(manifest) if manifest.is_newer_than(&effective) => {
                self.set(Phase::Available(manifest.clone()), Some(source.clone()));
                Ok(Some((source, manifest)))
            }
            Ok(_) => {
                self.set(Phase::UpToDate, Some(source));
                Ok(None)
            }
            Err(error) => {
                self.set(Phase::Failed(error.message.clone()), Some(source));
                Err(error)
            }
        }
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
            return Ok(None);
        };

        if let Some(hot_manager) = &self.hot_manager {
            if manifest.supports_live_hot_update(current_native_version) {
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

        let app = match locate_app(exe) {
            Ok(app) => app,
            Err(refusal) => {
                self.set(Phase::Blocked(refusal.clone()), Some(source));
                return Err(refusal.into());
            }
        };
        self.set(Phase::Staging(manifest.clone()), Some(source.clone()));
        match stage(&source, &manifest, offline, &app, &self.tools()).await {
            Ok(staged) => {
                self.set(Phase::Ready(staged.clone()), Some(source));
                Ok(Some(StagedOutcome::Native(staged)))
            }
            Err(error) => {
                self.set(Phase::Failed(error.message.clone()), Some(source));
                Err(error)
            }
        }
    }

    /// Forget a staged build that was swapped in, or whose folder vanished.
    pub fn clear(&self) {
        self.set(Phase::Idle, None);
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
        let sha = hex::encode(Sha256::digest(&bytes));
        let manifest = serde_json::json!({
            "version": version, "buildSha": "abc1234", "sha256": sha, "size": bytes.len(),
            "url": "Didactum.app.tar.gz", "dmgUrl": "Didactum-Installer.dmg",
            "dmgSha256": "0".repeat(64), "minMacos": "14.0", "notes": "Faster quizzes",
            "publishedAt": "2026-12-05T00:00:00Z",
        });
        std::fs::write(dist.join(MANIFEST_NAME), manifest.to_string()).unwrap();
        (dist, sha)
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
        let manifest = read_manifest(&folder_source(&dist), true).await.unwrap();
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
        assert_eq!(read_manifest(&remote, true).await.unwrap_err().code, ErrorCode::Forbidden);

        let updater = Updater::new(stub_tools(&root.0, true));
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

        let updater = Updater::new(stub_tools(&root.0, true));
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
        let manifest = read_manifest(&source, true).await.unwrap();

        let tampered = Manifest { sha256: sha.chars().rev().collect(), ..manifest.clone() };
        let error = stage(&source, &tampered, true, &app, &stub_tools(&root.0, true)).await.unwrap_err();
        assert!(error.message.contains("SHA-256"), "{}", error.message);
        assert!(!staging.exists());

        let error = stage(&source, &manifest, true, &app, &stub_tools(&root.0, false)).await.unwrap_err();
        assert!(error.message.contains("signature"), "{}", error.message);
        assert!(!staging.exists());

        let mislabelled = Manifest { version: "98.0.0".into(), ..manifest };
        let error = stage(&source, &mislabelled, true, &app, &stub_tools(&root.0, true)).await.unwrap_err();
        assert!(error.message.contains("99.0.0"), "{}", error.message);
    }

    #[tokio::test]
    async fn a_release_without_latest_json_is_read_from_its_archive_asset() {
        let release = serde_json::json!({
            "tag_name": "v2.0.0", "body": "notes",
            "assets": [{ "name": "Didactum.app.tar.gz", "size": 10,
                         "digest": format!("sha256:{}", "a".repeat(64)),
                         "browser_download_url": "https://example.org/d/Didactum.app.tar.gz" }]
        });
        let manifest = manifest_from_release(&release, |_| async { unreachable!() }).await.unwrap();
        assert_eq!((manifest.version.as_str(), manifest.size), ("2.0.0", Some(10)));
        assert_eq!(manifest.url, "https://example.org/d/Didactum.app.tar.gz");

        let with_manifest = serde_json::json!({ "assets": [{ "name": "latest.json",
            "browser_download_url": "https://example.org/d/latest.json" }] });
        let manifest = manifest_from_release(&with_manifest, |url| async move {
            assert_eq!(url, "https://example.org/d/latest.json");
            Ok(serde_json::json!({ "version": "2.0.1", "sha256": "b".repeat(64), "url": "Didactum.app.tar.gz" }))
        })
        .await
        .unwrap();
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
}
