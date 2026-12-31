//! Live, zero-restart hot-bundle staging, atomic activation, protocol serving, and rollback.
//!
//! When a release is ABI-compatible with the running native binary (`minNativeVersion <= current`),
//! Didactum downloads ONLY the tiny `hot-bundle.tar.gz` (~180 KB), verifies its SHA-256 and
//! archive contents safely, stages it under `<data_dir>/hot-bundles/staged/<version>-<sha>/`,
//! and activates it in-place with zero further downloads, zero app restart, zero Kiosk unlock,
//! and zero engine restart.

use protocol::clock::now_secs;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::sync::{Mutex, PoisonError};

use content::{RuntimeAssetsOverride, RuntimeAssetsSlot};
use protocol::fs::{write_json_atomic, JsonFileMode};
use protocol::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};

use crate::updater::{self, Channel, Location, Manifest, ReleaseMark, UpdateSource};

/// Maximum compressed `hot-bundle.tar.gz` archive size (32 MiB; typical bundle is ~180 KB).
pub const MAX_HOT_ARCHIVE_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum total uncompressed size when extracting a hot bundle (64 MiB).
pub const MAX_HOT_UNPACKED_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum number of entries allowed inside a hot bundle tar archive.
pub const MAX_HOT_ENTRIES: usize = 1024;
/// Unconfirmed boot attempts tolerated before automatic rollback purges a live hot bundle.
/// Requiring `>= 2` prevents a single slow wake or duplicate `manifest.json` fetch from
/// falsely rolling back a healthy live update.
pub const MAX_UNCONFIRMED_BOOT_ATTEMPTS: u32 = 2;

const HOT_BUNDLES_DIR: &str = "hot-bundles";
const STAGED_DIR: &str = "staged";
const ACTIVE_POINTER_FILE: &str = "active.json";
const PENDING_BOOT_FILE: &str = "pending_boot.json";
const HEALTH_FILE: &str = "health.json";
const MAX_REMEMBERED_FAILURES: usize = 16;

/// What the publisher has withdrawn, and what this Mac could not boot.
#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
struct Health {
    min_healthy_version: Option<String>,
    rollback_to: Option<String>,
    /// Bundle folders that failed to boot here.
    failed: Vec<String>,
}

impl Health {
    fn withdraws(&self, version: &str) -> bool {
        use std::cmp::Ordering::{Greater, Less};
        let below = |min: &String| updater::compare_versions(version, min) == Less;
        let above = |to: &String| updater::compare_versions(version, to) == Greater;
        self.min_healthy_version.as_ref().is_some_and(below) || self.rollback_to.as_ref().is_some_and(above)
    }
}

/// The staged folder a release unpacks into.
fn bundle_folder(version: &str, sha256: &str) -> Option<String> {
    let version = sanitize_dir_token(version.trim());
    let sha = sha256.trim().to_ascii_lowercase();
    (!version.is_empty()).then(|| format!("{version}-{}", &sha[..12.min(sha.len())]))
}

/// `manifest.json` packaged inside `hot-bundle.tar.gz`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HotBundleManifest {
    pub version: String,
    #[serde(default)]
    pub build_sha: Option<String>,
    pub min_native_version: String,
    pub entry_js: String,
    #[serde(default)]
    pub entry_css: Option<String>,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub cast_web_html: Option<String>,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
}

/// Verified, extracted hot bundle sitting in `<data_dir>/hot-bundles/staged/<dir>/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedHotBundle {
    pub version: String,
    pub build_sha: Option<String>,
    pub min_native_version: String,
    pub notes: String,
    pub bundle_dir_name: String,
    pub bundle_dir: PathBuf,
    pub entry_js: String,
    pub entry_css: Option<String>,
    pub release: Option<ReleaseMark>,
    /// The release is the running binary itself: activating drops the live bundle.
    pub reset_to_native: bool,
}

impl StagedHotBundle {
    /// Back to the compiled-in assets, with nothing to download.
    pub fn native_reset(version: &str, notes: &str, release: Option<ReleaseMark>) -> Self {
        Self {
            version: version.to_string(),
            build_sha: None,
            min_native_version: version.to_string(),
            notes: notes.to_string(),
            bundle_dir_name: String::new(),
            bundle_dir: PathBuf::new(),
            entry_js: String::new(),
            entry_css: None,
            release,
            reset_to_native: true,
        }
    }
}

/// Persisted pointer in `<data_dir>/hot-bundles/active.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ActiveHotPointer {
    pub version: String,
    #[serde(default)]
    pub build_sha: Option<String>,
    pub min_native_version: String,
    pub bundle_dir: String,
    pub entry_js: String,
    #[serde(default)]
    pub entry_css: Option<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub activated_at: i64,
    /// The channel the bundle came from; pointers written before channels have none.
    #[serde(default)]
    pub channel: Option<String>,
}

impl ActiveHotPointer {
    /// Whether this bundle belongs to a different train than the compiled binary.
    pub fn is_from_another_channel(&self) -> bool {
        self.channel
            .as_deref()
            .is_some_and(|c| c != updater::compiled_channel().as_str())
    }
}

/// Persisted boot-verification guard in `<data_dir>/hot-bundles/pending_boot.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct PendingBootMarker {
    version: String,
    bundle_dir: String,
    attempts: u32,
}

/// Result of activating a staged hot bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivatedHotBundle {
    pub version: String,
    pub build_sha: Option<String>,
    pub notes: String,
    pub runtime_version: String,
}

/// Outcome of the startup / reload rollback and native-wins guards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotStartupOutcome {
    /// No active hot bundle; compiled-in assets remain in effect.
    None,
    /// Active hot bundle loaded cleanly and runtime override applied.
    Loaded { version: String, runtime_version: String },
    /// Running native binary is strictly newer than the active hot bundle; pruned automatically.
    SupersededByNative {
        pruned_version: String,
        native_version: String,
    },
    /// Active hot bundle failed to confirm `boot_ok` on a prior attempt and was rolled back.
    RolledBack { version: String, reason: String },
}

/// HTTP-like response produced for `didactum-hot://` requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotProtocolResponse {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
    /// Populated when a `/manifest.json` request triggered automatic boot-failure rollback.
    pub rolled_back_version: Option<String>,
}

/// Manages staging, atomic activation, rollback, native-wins pruning, and protocol serving
/// of live hot bundles under `<data_dir>/hot-bundles/`.
pub struct HotBundleManager {
    root: PathBuf,
    lock: Mutex<()>,
}

impl HotBundleManager {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join(HOT_BUNDLES_DIR),
            lock: Mutex::new(()),
        }
    }

    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    pub fn staged_root(&self) -> PathBuf {
        self.root.join(STAGED_DIR)
    }

    pub fn active_pointer_path(&self) -> PathBuf {
        self.root.join(ACTIVE_POINTER_FILE)
    }

    pub fn pending_boot_path(&self) -> PathBuf {
        self.root.join(PENDING_BOOT_FILE)
    }

    /// Reads the currently active hot pointer, if valid and present on disk.
    pub fn active_pointer(&self) -> Option<ActiveHotPointer> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.read_active_pointer_locked()
    }

    /// The version of the currently active hot bundle, if any.
    pub fn active_version(&self) -> Option<String> {
        self.active_pointer().map(|p| p.version)
    }

    /// Returns the canonical `skills/` directory inside the currently active verified hot bundle,
    /// if present and containing at least one Markdown (`*.md`) skill file.
    pub fn active_skills_dir(&self) -> Option<PathBuf> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let pointer = self.read_active_pointer_locked()?;
        let bundle_root = self.bundle_dir_for(&pointer.bundle_dir).canonicalize().ok()?;
        let skills_dir = bundle_root.join("skills");
        let meta = std::fs::symlink_metadata(&skills_dir).ok()?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return None;
        }
        let canonical_skills = skills_dir.canonicalize().ok()?;
        if !canonical_skills.starts_with(&bundle_root) {
            return None;
        }
        let has_md = std::fs::read_dir(&canonical_skills)
            .ok()?
            .filter_map(Result::ok)
            .any(|entry| {
                let path = entry.path();
                let Ok(m) = std::fs::symlink_metadata(&path) else {
                    return false;
                };
                !m.file_type().is_symlink()
                    && m.is_file()
                    && path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("md"))
            });
        has_md.then_some(canonical_skills)
    }

    /// Returns the hot-swapped `cast/cast_web.html` sender page from the currently active verified
    /// hot bundle, if present and non-empty.
    pub fn active_cast_web_html(&self) -> Option<String> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let pointer = self.read_active_pointer_locked()?;
        let bundle_root = self.bundle_dir_for(&pointer.bundle_dir).canonicalize().ok()?;
        let cast_path = bundle_root.join("cast").join("cast_web.html");
        let meta = std::fs::symlink_metadata(&cast_path).ok()?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return None;
        }
        let canonical_cast = cast_path.canonicalize().ok()?;
        if !canonical_cast.starts_with(&bundle_root) {
            return None;
        }
        let html = std::fs::read_to_string(&canonical_cast).ok()?;
        (!html.trim().is_empty()).then_some(html)
    }

    /// Runs both startup guards (Native-Wins Guard and Automatic Rollback Guard) and, if an
    /// active verified hot bundle survives, loads its Study Kit runtime override immediately.
    pub fn startup_sync(
        &self,
        current_native_version: &str,
        runtime_slot: &RuntimeAssetsSlot,
    ) -> HotStartupOutcome {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        // Nothing is staging this early, so half-written folders are leftovers too.
        self.prune_staged_locked(None, true);
        let Some(pointer) = self.read_active_pointer_locked() else {
            content::write_runtime_override(runtime_slot, None);
            let _ = std::fs::remove_file(self.pending_boot_path());
            return HotStartupOutcome::None;
        };

        if self.read_health_locked().withdraws(&pointer.version) {
            self.drop_active_locked(&pointer, runtime_slot, false);
            return HotStartupOutcome::RolledBack {
                version: pointer.version,
                reason: "withdrawn".into(),
            };
        }

        // Native-Wins Guard: a strictly newer native binary supersedes older hot bundles of its
        // own channel. Another channel's bundle was chosen on purpose and stays.
        if !pointer.is_from_another_channel()
            && updater::compare_versions(current_native_version, &pointer.version)
                == std::cmp::Ordering::Greater
        {
            let pruned_dir = self.bundle_dir_for(&pointer.bundle_dir);
            self.clear_active_locked();
            let _ = std::fs::remove_dir_all(&pruned_dir);
            content::write_runtime_override(runtime_slot, None);
            return HotStartupOutcome::SupersededByNative {
                pruned_version: pointer.version,
                native_version: current_native_version.to_string(),
            };
        }

        // Compatibility guard, for every channel: a bundle this binary cannot serve is deactivated,
        // as when a manual install crosses `updater::IPC_FLOOR` under a Nightly bundle.
        if !updater::is_ipc_compatible(&pointer.min_native_version, current_native_version) {
            self.clear_active_locked();
            content::write_runtime_override(runtime_slot, None);
            return HotStartupOutcome::RolledBack {
                version: pointer.version,
                reason: "incompatible_min_native_version".into(),
            };
        }

        // Automatic Rollback Guard: if `pending_boot` reached `MAX_UNCONFIRMED_BOOT_ATTEMPTS`
        // without confirmation via `app_hot_boot_ok`, deactivate and roll back to compiled-in assets.
        if let Some(mut pending) = self.read_pending_boot_locked() {
            if pending.bundle_dir == pointer.bundle_dir {
                if pending.attempts >= MAX_UNCONFIRMED_BOOT_ATTEMPTS {
                    let version = pointer.version.clone();
                    self.drop_active_locked(&pointer, runtime_slot, true);
                    return HotStartupOutcome::RolledBack {
                        version,
                        reason: "unconfirmed_boot".into(),
                    };
                }
                pending.attempts += 1;
                let _ = write_json_atomic(&self.pending_boot_path(), &pending, JsonFileMode::Standard);
            }
        }

        let bundle_dir = self.bundle_dir_for(&pointer.bundle_dir);
        match load_runtime_override(&bundle_dir, &pointer.version) {
            Ok(override_assets) => {
                let runtime_version = override_assets.version.clone();
                content::write_runtime_override(runtime_slot, Some(override_assets));
                HotStartupOutcome::Loaded {
                    version: pointer.version,
                    runtime_version,
                }
            }
            Err(_) => {
                let version = pointer.version.clone();
                self.clear_active_locked();
                content::write_runtime_override(runtime_slot, None);
                HotStartupOutcome::RolledBack {
                    version,
                    reason: "corrupt_bundle".into(),
                }
            }
        }
    }

    /// Keep the active bundle and one other (`previous` when named, else the newest).
    fn prune_staged_locked(&self, previous: Option<&str>, temporary: bool) {
        let active = self.read_active_pointer_locked().map(|p| p.bundle_dir);
        let mut spare = Vec::new();
        for entry in std::fs::read_dir(self.staged_root()).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(".tmp-") {
                if temporary {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            } else if active.as_deref() != Some(name.as_str()) {
                let modified = entry.metadata().and_then(|m| m.modified()).ok();
                spare.push((previous == Some(name.as_str()), modified, entry.path()));
            }
        }
        spare.sort();
        spare.pop();
        for (_, _, path) in spare {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    /// Downloads (or copies from a local folder), verifies SHA-256, safely extracts, and validates
    /// a `hot-bundle.tar.gz` into `<data_dir>/hot-bundles/staged/<version>-<sha>/`.
    pub async fn stage(
        &self,
        source: &UpdateSource,
        manifest: &Manifest,
        offline: bool,
    ) -> Result<StagedHotBundle, ApiError> {
        let expected_sha = manifest
            .hot_sha256
            .as_deref()
            .map(str::trim)
            .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| ApiError::bad_request("update manifest has no valid hotSha256"))?;
        let hot_location = manifest
            .hot_archive(&source.manifest)?
            .ok_or_else(|| ApiError::bad_request("update manifest has no hotUrl"))?;
        if let Some(size) = manifest.hot_size {
            if size > MAX_HOT_ARCHIVE_BYTES {
                return Err(integrity(format!(
                    "hot bundle exceeds maximum allowed size ({size} bytes)"
                )));
            }
        }

        let version = manifest.version.trim();
        let release = manifest
            .channel
            .as_deref()
            .and_then(Channel::parse)
            .map(|channel| ReleaseMark {
                channel,
                seq: manifest.seq,
                complete: true,
            });
        let bundle_dir_name = bundle_folder(version, expected_sha)
            .ok_or_else(|| ApiError::bad_request("invalid version in update manifest"))?;

        let staged_root = self.staged_root();
        tokio::fs::create_dir_all(&staged_root)
            .await
            .map_err(|e| ApiError::internal(format!("cannot create {}: {e}", staged_root.display())))?;

        let temp_dir = staged_root.join(format!(".tmp-{}", uuid::Uuid::new_v4().simple()));
        tokio::fs::create_dir_all(&temp_dir)
            .await
            .map_err(|e| ApiError::internal(format!("cannot create {}: {e}", temp_dir.display())))?;

        let result = self
            .stage_into(
                source,
                manifest,
                &hot_location,
                expected_sha,
                offline,
                &temp_dir,
                &bundle_dir_name,
            )
            .await;
        if result.is_err() {
            let _ = tokio::fs::remove_dir_all(&temp_dir).await;
        }
        result.map(|staged| StagedHotBundle { release, ..staged })
    }

    #[allow(clippy::too_many_arguments)]
    async fn stage_into(
        &self,
        source: &UpdateSource,
        manifest: &Manifest,
        hot_location: &Location,
        expected_sha: &str,
        offline: bool,
        temp_dir: &Path,
        bundle_dir_name: &str,
    ) -> Result<StagedHotBundle, ApiError> {
        let archive_path = temp_dir.join("hot-bundle.tar.gz");
        match hot_location {
            Location::Path(path) => {
                let meta = tokio::fs::metadata(path).await.map_err(|e| {
                    ApiError::not_found(format!("cannot read {}: {e}", path.display()))
                })?;
                if meta.len() > MAX_HOT_ARCHIVE_BYTES {
                    return Err(integrity(format!(
                        "hot bundle exceeds maximum allowed size ({} bytes)",
                        meta.len()
                    )));
                }
                tokio::fs::copy(path, &archive_path).await.map_err(|e| {
                    ApiError::not_found(format!("cannot read {}: {e}", path.display()))
                })?;
            }
            Location::Url(url) => {
                updater::network_gate(&Location::Url(url.clone()), offline)?;
                let allow_lan_http = source.origin != updater::SourceOrigin::Default;
                local_engine::remote::download_verified(
                    url,
                    &archive_path,
                    manifest.hot_size,
                    expected_sha,
                    allow_lan_http,
                    &|_| {},
                )
                .await?;
            }
        }

        let expected_sha_owned = expected_sha.to_string();
        let expected_size = manifest.hot_size;
        let expected_version = manifest.version.clone();
        let expected_notes = manifest.notes.clone();
        let archive_for_blocking = archive_path.clone();
        let extract_dir = temp_dir.join("extracted");
        let final_dir = self.staged_root().join(bundle_dir_name);
        let dir_name = bundle_dir_name.to_string();

        let staged = tokio::task::spawn_blocking(move || -> Result<StagedHotBundle, ApiError> {
            let (digest, size) = sha256_file_sync(&archive_for_blocking)?;
            if size > MAX_HOT_ARCHIVE_BYTES {
                return Err(integrity(format!(
                    "hot bundle exceeds maximum allowed size ({size} bytes)"
                )));
            }
            if !digest.eq_ignore_ascii_case(&expected_sha_owned)
                || expected_size.is_some_and(|s| s != size)
            {
                return Err(integrity(format!(
                    "hot bundle does not match its published SHA-256 ({digest}); nothing was installed"
                )));
            }

            extract_tar_gz_safely(&archive_for_blocking, &extract_dir)?;
            let bundle_manifest = validate_extracted_bundle(&extract_dir, &expected_version)?;

            if final_dir.exists() {
                std::fs::remove_dir_all(&final_dir).map_err(|e| {
                    ApiError::internal(format!("cannot clear {}: {e}", final_dir.display()))
                })?;
            }
            std::fs::rename(&extract_dir, &final_dir).map_err(|e| {
                ApiError::internal(format!("cannot move staged hot bundle: {e}"))
            })?;

            Ok(StagedHotBundle {
                version: bundle_manifest.version,
                build_sha: bundle_manifest.build_sha,
                min_native_version: bundle_manifest.min_native_version,
                notes: expected_notes,
                bundle_dir_name: dir_name,
                bundle_dir: final_dir,
                entry_js: bundle_manifest.entry_js,
                entry_css: bundle_manifest.entry_css,
                release: None,
                reset_to_native: false,
            })
        })
        .await
        .map_err(|e| ApiError::internal(format!("hot bundle staging task failed: {e}")))??;

        let _ = tokio::fs::remove_dir_all(temp_dir).await;
        Ok(staged)
    }

    /// Atomically activates a previously staged hot bundle with ZERO network calls:
    /// 1. Validates staged runtime files exist on disk.
    /// 2. Writes `pending_boot.json` (attempts = 0) for the automatic rollback guard.
    /// 3. Atomically flips `active.json` (temp file + rename).
    /// 4. Installs the new `runtime.js`, `kit.js`, and `kit.css` into `runtime_slot` immediately.
    pub fn activate_staged(
        &self,
        staged: &StagedHotBundle,
        runtime_slot: &RuntimeAssetsSlot,
    ) -> Result<ActivatedHotBundle, ApiError> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        if staged.reset_to_native {
            self.clear_active_locked();
            content::write_runtime_override(runtime_slot, None);
            return Ok(ActivatedHotBundle {
                version: staged.version.clone(),
                build_sha: None,
                notes: staged.notes.clone(),
                runtime_version: content::runtime_version().to_string(),
            });
        }
        if !staged.bundle_dir.is_dir() {
            return Err(ApiError::conflict(
                "the staged live update is gone; check for updates again",
            ));
        }

        let override_assets = load_runtime_override(&staged.bundle_dir, &staged.version)?;
        let runtime_version = override_assets.version.clone();

        std::fs::create_dir_all(&self.root).map_err(|e| {
            ApiError::internal(format!("cannot create {}: {e}", self.root.display()))
        })?;

        let pending = PendingBootMarker {
            version: staged.version.clone(),
            bundle_dir: staged.bundle_dir_name.clone(),
            attempts: 0,
        };
        write_json_atomic(&self.pending_boot_path(), &pending, JsonFileMode::Standard)?;
        let previous = self.read_active_pointer_locked().map(|p| p.bundle_dir);

        let pointer = ActiveHotPointer {
            version: staged.version.clone(),
            build_sha: staged.build_sha.clone(),
            min_native_version: staged.min_native_version.clone(),
            bundle_dir: staged.bundle_dir_name.clone(),
            entry_js: staged.entry_js.clone(),
            entry_css: staged.entry_css.clone(),
            notes: staged.notes.clone(),
            activated_at: now_secs(),
            channel: staged.release.map(|r| r.channel.as_str().to_string()),
        };
        write_json_atomic(&self.active_pointer_path(), &pointer, JsonFileMode::Standard)?;

        content::write_runtime_override(runtime_slot, Some(override_assets));
        self.prune_staged_locked(previous.as_deref(), false);

        Ok(ActivatedHotBundle {
            version: staged.version.clone(),
            build_sha: staged.build_sha.clone(),
            notes: staged.notes.clone(),
            runtime_version,
        })
    }

    /// Confirms that the newly activated hot bundle booted cleanly in the WebView, clearing
    /// `pending_boot.json` so subsequent reloads/launches stay on the hot bundle.
    pub fn confirm_boot_ok(&self) -> Result<bool, ApiError> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let path = self.pending_boot_path();
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(ApiError::internal(format!(
                "cannot clear pending hot boot marker: {e}"
            ))),
        }
    }

    /// Immediately deactivates the current hot bundle (e.g. bootloader reported a fatal error),
    /// clears `active.json` and `pending_boot.json`, and restores compiled-in runtime assets.
    pub fn rollback_active(&self, runtime_slot: &RuntimeAssetsSlot) -> Option<String> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(pointer) = self.read_active_pointer_locked() else {
            self.clear_active_locked();
            content::write_runtime_override(runtime_slot, None);
            return None;
        };
        self.drop_active_locked(&pointer, runtime_slot, true);
        Some(pointer.version)
    }

    /// Deactivate and delete the active bundle; `failed` remembers it so it is not fetched again.
    fn drop_active_locked(&self, pointer: &ActiveHotPointer, runtime_slot: &RuntimeAssetsSlot, failed: bool) {
        if failed {
            let mut health = self.read_health_locked();
            health.failed.retain(|name| *name != pointer.bundle_dir);
            health.failed.push(pointer.bundle_dir.clone());
            let excess = health.failed.len().saturating_sub(MAX_REMEMBERED_FAILURES);
            health.failed.drain(..excess);
            if let Err(error) = write_json_atomic(&self.health_path(), &health, JsonFileMode::Standard) {
                tracing::warn!(%error, "could not remember the failed live update");
            }
        }
        self.clear_active_locked();
        content::write_runtime_override(runtime_slot, None);
        let _ = std::fs::remove_dir_all(self.bundle_dir_for(&pointer.bundle_dir));
    }

    fn health_path(&self) -> PathBuf {
        self.root.join(HEALTH_FILE)
    }

    fn read_health_locked(&self) -> Health {
        std::fs::read(self.health_path())
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    }

    /// The channel's current word on which versions are healthy. The active bundle is checked
    /// against it at the next launch or reload, or replaced by the next activation.
    pub fn record_policy(&self, min_healthy: Option<&str>, rollback_to: Option<&str>) -> Result<(), ApiError> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut health = self.read_health_locked();
        let (min_healthy, rollback_to) = (min_healthy.map(str::to_string), rollback_to.map(str::to_string));
        if health.min_healthy_version == min_healthy && health.rollback_to == rollback_to {
            return Ok(());
        }
        health.min_healthy_version = min_healthy;
        health.rollback_to = rollback_to;
        std::fs::create_dir_all(&self.root)
            .map_err(|e| ApiError::internal(format!("cannot create {}: {e}", self.root.display())))?;
        write_json_atomic(&self.health_path(), &health, JsonFileMode::Standard)
    }

    /// Whether this exact bundle already failed to start here.
    pub fn failed_before(&self, manifest: &Manifest) -> bool {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let folder = manifest
            .hot_sha256
            .as_deref()
            .and_then(|sha| bundle_folder(&manifest.version, sha));
        folder.is_some_and(|folder| self.read_health_locked().failed.contains(&folder))
    }

    /// Drop the pointer without touching what is serving now: a native build was just
    /// swapped in and starts from its own compiled-in assets.
    pub fn forget_active(&self) {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.clear_active_locked();
    }

    /// Serves a hot-bundle asset request (`/manifest.json` or `/web/<path>`) strictly from the
    /// active verified hot bundle. Shared by both Tauri's `didactum-hot://` custom protocol and
    /// `didactum_headless`'s `/__hot/*` mirror.
    ///
    /// Enforces:
    /// - Automatic rollback guard on `/manifest.json` after `MAX_UNCONFIRMED_BOOT_ATTEMPTS`
    ///   unconfirmed fetches.
    /// - Canonical path containment under `<active_dir>/web` with zero traversal or symlinks.
    /// - 404 whenever no active hot bundle exists.
    pub fn serve_request(
        &self,
        uri_path: &str,
        runtime_slot: &RuntimeAssetsSlot,
    ) -> HotProtocolResponse {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let path_only = uri_path.split(['?', '#']).next().unwrap_or(uri_path);

        if path_only == "/manifest.json" {
            let Some(pointer) = self.read_active_pointer_locked() else {
                return not_found(None);
            };
            if self.read_health_locked().withdraws(&pointer.version) {
                self.drop_active_locked(&pointer, runtime_slot, false);
                return not_found(Some(pointer.version));
            }
            // Automatic rollback guard on repeated unconfirmed WebView boot/reload.
            if let Some(mut pending) = self.read_pending_boot_locked() {
                if pending.bundle_dir == pointer.bundle_dir {
                    if pending.attempts >= MAX_UNCONFIRMED_BOOT_ATTEMPTS {
                        self.drop_active_locked(&pointer, runtime_slot, true);
                        return not_found(Some(pointer.version));
                    }
                    pending.attempts += 1;
                    let _ = write_json_atomic(&self.pending_boot_path(), &pending, JsonFileMode::Standard);
                }
            }

            let manifest_path = self.bundle_dir_for(&pointer.bundle_dir).join("manifest.json");
            return match std::fs::read(&manifest_path) {
                Ok(bytes) => HotProtocolResponse {
                    status: 200,
                    content_type: "application/json; charset=utf-8",
                    body: bytes,
                    rolled_back_version: None,
                },
                Err(_) => not_found(None),
            };
        }

        if let Some(raw_rel) = path_only.strip_prefix("/web/") {
            let Some(pointer) = self.read_active_pointer_locked() else {
                return not_found(None);
            };
            let Some(safe_rel) = validate_relative_subpath(raw_rel) else {
                return HotProtocolResponse {
                    status: 400,
                    content_type: "text/plain; charset=utf-8",
                    body: b"400 Bad Request\n".to_vec(),
                    rolled_back_version: None,
                };
            };
            let web_root = self.bundle_dir_for(&pointer.bundle_dir).join("web");
            let Ok(canonical_root) = web_root.canonicalize() else {
                return not_found(None);
            };
            let candidate = web_root.join(&safe_rel);
            let Ok(meta) = std::fs::symlink_metadata(&candidate) else {
                return not_found(None);
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                return not_found(None);
            }
            let Ok(canonical_target) = candidate.canonicalize() else {
                return not_found(None);
            };
            if !canonical_target.starts_with(&canonical_root) {
                return not_found(None);
            }
            return match std::fs::read(&canonical_target) {
                Ok(bytes) => HotProtocolResponse {
                    status: 200,
                    content_type: content_type_for_hot_asset(&safe_rel),
                    body: bytes,
                    rolled_back_version: None,
                },
                Err(_) => not_found(None),
            };
        }

        not_found(None)
    }

    /// Alias for [`Self::serve_request`] used by Tauri's `didactum-hot://` URI scheme handler.
    pub fn serve_protocol_request(
        &self,
        uri_path: &str,
        runtime_slot: &RuntimeAssetsSlot,
    ) -> HotProtocolResponse {
        self.serve_request(uri_path, runtime_slot)
    }

    fn bundle_dir_for(&self, dir_name: &str) -> PathBuf {
        self.staged_root().join(dir_name)
    }

    fn read_active_pointer_locked(&self) -> Option<ActiveHotPointer> {
        let raw = std::fs::read(self.active_pointer_path()).ok()?;
        let pointer: ActiveHotPointer = serde_json::from_slice(&raw).ok()?;
        if !is_safe_dir_name(&pointer.bundle_dir) {
            return None;
        }
        let dir = self.bundle_dir_for(&pointer.bundle_dir);
        if !dir.is_dir() {
            return None;
        }
        Some(pointer)
    }

    fn read_pending_boot_locked(&self) -> Option<PendingBootMarker> {
        let raw = std::fs::read(self.pending_boot_path()).ok()?;
        serde_json::from_slice(&raw).ok()
    }

    fn clear_active_locked(&self) {
        let _ = std::fs::remove_file(self.active_pointer_path());
        let _ = std::fs::remove_file(self.pending_boot_path());
    }
}

fn not_found(rolled_back_version: Option<String>) -> HotProtocolResponse {
    HotProtocolResponse {
        status: 404,
        content_type: "text/plain; charset=utf-8",
        body: b"404 Not Found\n".to_vec(),
        rolled_back_version,
    }
}

fn integrity(message: String) -> ApiError {
    ApiError::new(ErrorCode::Conflict, message)
}

fn sanitize_dir_token(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect()
}

fn is_safe_dir_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0'])
}

fn load_runtime_override(bundle_dir: &Path, bundle_version: &str) -> Result<RuntimeAssetsOverride, ApiError> {
    let runtime_dir = bundle_dir.join("runtime");
    let runtime_js = std::fs::read(runtime_dir.join("runtime.js"))
        .map_err(|_| integrity("hot bundle is missing runtime/runtime.js".into()))?;
    let kit_js = std::fs::read(runtime_dir.join("kit.js"))
        .map_err(|_| integrity("hot bundle is missing runtime/kit.js".into()))?;
    let kit_css = std::fs::read(runtime_dir.join("kit.css"))
        .map_err(|_| integrity("hot bundle is missing runtime/kit.css".into()))?;
    if runtime_js.is_empty() || kit_js.is_empty() || kit_css.is_empty() {
        return Err(integrity("hot bundle contains an empty runtime asset".into()));
    }
    // Older bundles carry no lazy siblings, and the embedded copies keep serving.
    let mut siblings = content::Siblings::new();
    for name in content::LAZY_SIBLINGS {
        match std::fs::read(runtime_dir.join(name)) {
            Ok(bytes) if !bytes.is_empty() => {
                siblings.insert(name, std::sync::Arc::new(bytes));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(integrity(format!("hot bundle has an empty or unreadable runtime/{name}"))),
        }
    }
    let hash = RuntimeAssetsOverride::content_version(&runtime_js, &kit_js, &kit_css, &siblings);
    let safe_ver = sanitize_dir_token(bundle_version);
    let version = format!("hot-{safe_ver}-{hash}");
    Ok(RuntimeAssetsOverride::new(runtime_js, kit_js, kit_css, version).with_siblings(siblings))
}

fn sha256_file_sync(path: &Path) -> Result<(String, u64), ApiError> {
    protocol::sha256::sha256_file(path)
        .map_err(|e| ApiError::internal(format!("cannot read hot bundle: {e}")))
}

fn validate_relative_subpath(raw: &str) -> Option<PathBuf> {
    if raw.is_empty() || raw.contains(['\\', '\0']) {
        return None;
    }
    let decoded = updater::percent_decode(raw)?;
    if decoded.is_empty() || decoded.starts_with('/') || decoded.contains(['\\', '\0']) {
        return None;
    }
    let mut out = PathBuf::new();
    for part in decoded.split('/') {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.chars().any(|c| c.is_control())
        {
            return None;
        }
        out.push(part);
    }
    if out.as_os_str().is_empty() {
        return None;
    }
    Some(out)
}

/// Validates a tar entry path strictly: relative, no `..`, no symlinks, no control characters.
fn sanitize_tar_entry_path(raw: &str) -> Result<Option<PathBuf>, ApiError> {
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "." {
        return Ok(None);
    }
    if raw.starts_with('/')
        || raw.starts_with('\\')
        || raw.contains(['\\', '\0'])
        || raw.chars().any(|c| c.is_control())
    {
        return Err(integrity(format!(
            "hot bundle contains unsafe archive path '{raw}'"
        )));
    }
    let mut out = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(part) => {
                let s = part.to_string_lossy();
                if s == ".." || s.contains(['/', '\\', '\0']) {
                    return Err(integrity(format!(
                        "hot bundle contains path traversal entry '{raw}'"
                    )));
                }
                out.push(part);
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(integrity(format!(
                    "hot bundle contains path traversal entry '{raw}'"
                )));
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Ok(None);
    }
    Ok(Some(out))
}

/// Decompresses a `.tar.gz` archive through `/usr/bin/gzip -dc` with a hard uncompressed byte cap,
/// and parses the POSIX/ustar/PAX tar stream directly in Rust — rejecting symlinks, hardlinks,
/// path traversal, special files, and oversized archives before touching disk.
fn extract_tar_gz_safely(archive: &Path, dest: &Path) -> Result<(), ApiError> {
    std::fs::create_dir_all(dest)
        .map_err(|e| ApiError::internal(format!("cannot create {}: {e}", dest.display())))?;
    let canonical_dest = dest
        .canonicalize()
        .map_err(|e| ApiError::internal(format!("cannot canonicalize {}: {e}", dest.display())))?;

    let mut child = StdCommand::new("/usr/bin/gzip")
        .args(["-dc"])
        .arg(archive)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| ApiError::internal(format!("cannot run gzip: {e}")))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ApiError::internal("gzip stdout unavailable"))?;
    let mut reader = stdout.take(MAX_HOT_UNPACKED_BYTES + 1);
    let parse_res = extract_tar_stream(&mut reader, &canonical_dest);

    if parse_res.is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return parse_res;
    }

    // Drain any remaining tar padding / verify gzip succeeded cleanly.
    let mut sink = [0u8; 4096];
    let mut extra = 0u64;
    loop {
        match reader.read(&mut sink) {
            Ok(0) => break,
            Ok(n) => {
                extra += n as u64;
                if extra > 1024 * 1024 {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(integrity("hot bundle exceeds maximum unpacked size".into()));
                }
            }
            Err(_) => break,
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|e| ApiError::internal(format!("gzip wait failed: {e}")))?;
    if !output.status.success() {
        return Err(integrity("hot bundle is not a valid gzip archive".into()));
    }
    Ok(())
}

fn extract_tar_stream<R: Read>(reader: &mut R, canonical_dest: &Path) -> Result<(), ApiError> {
    let mut header = [0u8; 512];
    let mut total_bytes: u64 = 0;
    let mut entry_count: usize = 0;
    let mut pax_path: Option<String> = None;
    let mut pax_size: Option<u64> = None;
    let mut gnu_long_name: Option<String> = None;

    loop {
        if !read_exact_or_eof(reader, &mut header)? {
            break;
        }
        if header.iter().all(|&b| b == 0) {
            break;
        }
        verify_tar_checksum(&header)?;

        let typeflag = header[156];
        let raw_size = parse_tar_octal(&header[124..136])?;
        let size = pax_size.take().unwrap_or(raw_size);
        let padded_len = size
            .checked_add((512 - (size % 512)) % 512)
            .ok_or_else(|| integrity("hot bundle entry size overflow".into()))?;

        // Handle PAX extended headers (`x` = per-entry, `g` = global) and GNU longname (`L`).
        if matches!(typeflag, b'x' | b'g' | b'L') {
            if size > 64 * 1024 {
                return Err(integrity("hot bundle metadata header too large".into()));
            }
            let mut meta_buf = vec![0u8; size as usize];
            reader
                .read_exact(&mut meta_buf)
                .map_err(|_| integrity("truncated hot bundle metadata header".into()))?;
            discard_exact(reader, padded_len - size)?;

            if typeflag == b'L' {
                let s = String::from_utf8_lossy(&meta_buf)
                    .trim_end_matches('\0')
                    .to_string();
                gnu_long_name = Some(s);
            } else if typeflag == b'x' {
                parse_pax_records(&meta_buf, &mut pax_path, &mut pax_size);
            }
            continue;
        }

        entry_count += 1;
        if entry_count > MAX_HOT_ENTRIES {
            return Err(integrity(format!(
                "hot bundle exceeds maximum entry count ({MAX_HOT_ENTRIES})"
            )));
        }

        let name = if let Some(p) = pax_path.take() {
            p
        } else if let Some(p) = gnu_long_name.take() {
            p
        } else {
            tar_header_name(&header)
        };

        // Explicitly reject symlinks, hardlinks, FIFOs, devices, and unknown entry types.
        match typeflag {
            b'0' | 0 => {
                // Regular file
                total_bytes = total_bytes
                    .checked_add(size)
                    .ok_or_else(|| integrity("hot bundle size overflow".into()))?;
                if total_bytes > MAX_HOT_UNPACKED_BYTES {
                    return Err(integrity(format!(
                        "hot bundle exceeds maximum unpacked size ({MAX_HOT_UNPACKED_BYTES} bytes)"
                    )));
                }
                let Some(rel_path) = sanitize_tar_entry_path(&name)? else {
                    return Err(integrity("hot bundle contains regular file with empty path".into()));
                };
                // Skip macOS AppleDouble resource fork entries if present.
                if rel_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("._"))
                {
                    discard_exact(reader, padded_len)?;
                    continue;
                }
                let target = canonical_dest.join(&rel_path);
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| {
                        ApiError::internal(format!("cannot create {}: {e}", parent.display()))
                    })?;
                    let canon_parent = parent.canonicalize().map_err(|e| {
                        ApiError::internal(format!("cannot verify {}: {e}", parent.display()))
                    })?;
                    if !canon_parent.starts_with(canonical_dest) {
                        return Err(integrity(format!(
                            "hot bundle entry escapes target directory: '{name}'"
                        )));
                    }
                }
                let mut out_file = std::fs::File::create(&target).map_err(|e| {
                    ApiError::internal(format!("cannot create {}: {e}", target.display()))
                })?;
                let mut remaining = size;
                let mut chunk = [0u8; 16 * 1024];
                while remaining > 0 {
                    let to_read = (remaining as usize).min(chunk.len());
                    reader
                        .read_exact(&mut chunk[..to_read])
                        .map_err(|_| integrity("truncated hot bundle entry".into()))?;
                    std::io::Write::write_all(&mut out_file, &chunk[..to_read]).map_err(|e| {
                        ApiError::internal(format!("cannot write {}: {e}", target.display()))
                    })?;
                    remaining -= to_read as u64;
                }
                discard_exact(reader, padded_len - size)?;
            }
            b'5' => {
                // Directory
                if let Some(rel_path) = sanitize_tar_entry_path(&name)? {
                    let target = canonical_dest.join(&rel_path);
                    std::fs::create_dir_all(&target).map_err(|e| {
                        ApiError::internal(format!("cannot create {}: {e}", target.display()))
                    })?;
                    let canon = target.canonicalize().map_err(|e| {
                        ApiError::internal(format!("cannot verify {}: {e}", target.display()))
                    })?;
                    if !canon.starts_with(canonical_dest) {
                        return Err(integrity(format!(
                            "hot bundle directory escapes target directory: '{name}'"
                        )));
                    }
                }
                discard_exact(reader, padded_len)?;
            }
            b'1' | b'2' => {
                return Err(integrity(format!(
                    "hot bundle contains forbidden link entry '{name}'"
                )));
            }
            other => {
                return Err(integrity(format!(
                    "hot bundle contains unsupported entry type 0x{other:02x} for '{name}'"
                )));
            }
        }
    }
    Ok(())
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> Result<bool, ApiError> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = reader
            .read(&mut buf[filled..])
            .map_err(|e| integrity(format!("failed reading hot bundle archive: {e}")))?;
        if n == 0 {
            if filled == 0 {
                return Ok(false);
            }
            return Err(integrity("truncated tar header in hot bundle".into()));
        }
        filled += n;
    }
    Ok(true)
}

fn discard_exact<R: Read>(reader: &mut R, mut len: u64) -> Result<(), ApiError> {
    let mut buf = [0u8; 4096];
    while len > 0 {
        let n = (len as usize).min(buf.len());
        reader
            .read_exact(&mut buf[..n])
            .map_err(|_| integrity("truncated tar padding in hot bundle".into()))?;
        len -= n as u64;
    }
    Ok(())
}

fn verify_tar_checksum(header: &[u8; 512]) -> Result<(), ApiError> {
    let stored = parse_tar_octal(&header[148..156])?;
    let mut unsigned_sum: u64 = 0;
    for (i, &b) in header.iter().enumerate() {
        let val = if (148..156).contains(&i) { b' ' } else { b };
        unsigned_sum += u64::from(val);
    }
    if unsigned_sum != stored {
        return Err(integrity("corrupt tar header checksum in hot bundle".into()));
    }
    Ok(())
}

fn parse_tar_octal(field: &[u8]) -> Result<u64, ApiError> {
    if field.first() == Some(&0x80) {
        // GNU base-256 positive integer encoding.
        let mut val = 0u64;
        for &b in &field[1..] {
            val = (val << 8) | u64::from(b);
        }
        return Ok(val);
    }
    let text = std::str::from_utf8(field)
        .map_err(|_| integrity("invalid numeric field in hot bundle tar header".into()))?
        .trim_matches(|c: char| c == '\0' || c == ' ');
    if text.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(text, 8)
        .map_err(|_| integrity(format!("invalid octal field '{text}' in hot bundle tar header")))
}

fn tar_header_name(header: &[u8; 512]) -> String {
    let name_bytes = &header[0..100];
    let name_end = name_bytes.iter().position(|&b| b == 0).unwrap_or(100);
    let name = String::from_utf8_lossy(&name_bytes[..name_end]).into_owned();

    let prefix_bytes = &header[345..500];
    let prefix_end = prefix_bytes.iter().position(|&b| b == 0).unwrap_or(155);
    let prefix = String::from_utf8_lossy(&prefix_bytes[..prefix_end]).into_owned();

    if prefix.is_empty() {
        name
    } else {
        format!("{prefix}/{name}")
    }
}

fn parse_pax_records(data: &[u8], pax_path: &mut Option<String>, pax_size: &mut Option<u64>) {
    let mut offset = 0;
    while offset < data.len() {
        let rest = &data[offset..];
        let Some(space_idx) = rest.iter().position(|&b| b == b' ') else {
            break;
        };
        let Ok(len_str) = std::str::from_utf8(&rest[..space_idx]) else {
            break;
        };
        let Ok(rec_len) = len_str.parse::<usize>() else {
            break;
        };
        if rec_len == 0 || offset + rec_len > data.len() {
            break;
        }
        let record = &data[offset + space_idx + 1..offset + rec_len];
        let trimmed = record.strip_suffix(b"\n").unwrap_or(record);
        if let Ok(kv) = std::str::from_utf8(trimmed) {
            if let Some(val) = kv.strip_prefix("path=") {
                *pax_path = Some(val.to_string());
            } else if let Some(val) = kv.strip_prefix("size=") {
                if let Ok(sz) = val.parse::<u64>() {
                    *pax_size = Some(sz);
                }
            }
        }
        offset += rec_len;
    }
}

fn validate_extracted_bundle(
    dir: &Path,
    expected_version: &str,
) -> Result<HotBundleManifest, ApiError> {
    let manifest_bytes = std::fs::read(dir.join("manifest.json"))
        .map_err(|_| integrity("hot bundle is missing manifest.json".into()))?;
    let manifest: HotBundleManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| integrity(format!("hot bundle manifest.json is unreadable: {e}")))?;

    if updater::compare_versions(&manifest.version, expected_version) != std::cmp::Ordering::Equal {
        return Err(integrity(format!(
            "hot bundle holds version {}, not the {} its release manifest promises",
            manifest.version, expected_version
        )));
    }

    let entry_js_rel = validate_relative_subpath(&manifest.entry_js)
        .ok_or_else(|| integrity("hot bundle manifest has invalid entryJs path".into()))?;
    let web_dir = dir.join("web");
    if !web_dir.join(&entry_js_rel).is_file() {
        return Err(integrity(format!(
            "hot bundle is missing web/{}",
            manifest.entry_js
        )));
    }
    if let Some(css) = manifest.entry_css.as_deref().filter(|s| !s.trim().is_empty()) {
        let entry_css_rel = validate_relative_subpath(css)
            .ok_or_else(|| integrity("hot bundle manifest has invalid entryCss path".into()))?;
        if !web_dir.join(&entry_css_rel).is_file() {
            return Err(integrity(format!("hot bundle is missing web/{css}")));
        }
    }

    for required in ["runtime/runtime.js", "runtime/kit.js", "runtime/kit.css"] {
        let path = dir.join(required);
        let meta = std::fs::metadata(&path)
            .map_err(|_| integrity(format!("hot bundle is missing {required}")))?;
        if !meta.is_file() || meta.len() == 0 {
            return Err(integrity(format!("hot bundle has empty or invalid {required}")));
        }
    }

    // Validate optional hot-swappable skills (`skills/*.md`).
    for skill in &manifest.skills {
        let safe_rel = validate_relative_subpath(skill).ok_or_else(|| {
            integrity(format!("hot bundle manifest has unsafe skill path '{skill}'"))
        })?;
        let mut comps = safe_rel.components();
        let is_skill_md = matches!(comps.next(), Some(Component::Normal(p)) if p == "skills")
            && comps.next().is_some()
            && comps.next().is_none()
            && safe_rel
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("md"));
        if !is_skill_md {
            return Err(integrity(format!(
                "hot bundle skill '{skill}' must be a Markdown file under skills/"
            )));
        }
        let full = dir.join(&safe_rel);
        let meta = std::fs::symlink_metadata(&full)
            .map_err(|_| integrity(format!("hot bundle is missing skill '{skill}'")))?;
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() == 0 {
            return Err(integrity(format!(
                "hot bundle skill '{skill}' is empty or invalid"
            )));
        }
        if !manifest.files.contains_key(skill) {
            return Err(integrity(format!(
                "hot bundle skill '{skill}' is missing from manifest.files SHA-256 map"
            )));
        }
    }

    // Validate optional hot-swappable Cast web sender (`cast/cast_web.html`).
    if let Some(cast_rel) = manifest
        .cast_web_html
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let safe_rel = validate_relative_subpath(cast_rel).ok_or_else(|| {
            integrity(format!(
                "hot bundle manifest has unsafe castWebHtml path '{cast_rel}'"
            ))
        })?;
        if safe_rel != Path::new("cast/cast_web.html") {
            return Err(integrity(format!(
                "hot bundle castWebHtml must be 'cast/cast_web.html', got '{cast_rel}'"
            )));
        }
        let full = dir.join(&safe_rel);
        let meta = std::fs::symlink_metadata(&full)
            .map_err(|_| integrity(format!("hot bundle is missing '{cast_rel}'")))?;
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() == 0 {
            return Err(integrity(format!(
                "hot bundle '{cast_rel}' is empty or invalid"
            )));
        }
        std::fs::read_to_string(&full)
            .map_err(|_| integrity(format!("hot bundle '{cast_rel}' is not valid UTF-8")))?;
        if !manifest.files.contains_key(cast_rel) {
            return Err(integrity(format!(
                "hot bundle '{cast_rel}' is missing from manifest.files SHA-256 map"
            )));
        }
    }

    // Ensure any extracted `skills/*.md` or `cast/cast_web.html` on disk is SHA-256 verified.
    let skills_dir = dir.join("skills");
    if skills_dir.is_dir() {
        let entries = std::fs::read_dir(&skills_dir).map_err(|e| {
            ApiError::internal(format!("cannot inspect {}: {e}", skills_dir.display()))
        })?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("md"))
            {
                let key = format!("skills/{}", entry.file_name().to_string_lossy());
                if !manifest.files.contains_key(&key) {
                    return Err(integrity(format!(
                        "hot bundle skill '{key}' must be SHA-256 verified in manifest.files"
                    )));
                }
            }
        }
    }
    let cast_file = dir.join("cast").join("cast_web.html");
    if cast_file.exists() && !manifest.files.contains_key("cast/cast_web.html") {
        return Err(integrity(
            "hot bundle 'cast/cast_web.html' must be SHA-256 verified in manifest.files".into(),
        ));
    }

    // Verify per-file checksums if declared in `manifest.files`.
    for (rel, expected_hash) in &manifest.files {
        let safe_rel = validate_relative_subpath(rel).ok_or_else(|| {
            integrity(format!("hot bundle manifest lists unsafe file path '{rel}'"))
        })?;
        let full = dir.join(&safe_rel);
        if !full.is_file() {
            return Err(integrity(format!("hot bundle is missing listed file '{rel}'")));
        }
        let (actual, _) = sha256_file_sync(&full)?;
        if !actual.eq_ignore_ascii_case(expected_hash) {
            return Err(integrity(format!(
                "hot bundle file '{rel}' failed SHA-256 verification"
            )));
        }
    }

    Ok(manifest)
}

pub fn content_type_for_hot_asset(path: &Path) -> &'static str {
    protocol::constants::files::content_type(&path.to_string_lossy())
}
