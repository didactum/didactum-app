//! A newer engine between app releases: unpacked beside the app's own, swapped in while nothing
//! is being answered, and taken out again if it does not hold up.
//!
//! `<base>/engine/` holds `staged-update/`, `current/` and `prev/`, each `dade-server` with its
//! `lib/`. The app bundle is never touched, so its signature stays whole. An engine installed
//! here serves only the app version that fetched it: the next app brings its own.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ::http::Method;
use serde::{Deserialize, Serialize};

use crate::bundle::{clear_quarantine_if_present, run_bounded, swap_bundle, DEFAULT_XATTR_CMD};
use crate::error::{LocalEngineError, Result};
use crate::supervisor::LocalEngineSupervisor;

const ENGINE: &str = "dade-server";
const RELEASE_FILE: &str = "release.json";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
/// How long a new engine has to answer `/health`.
const TRIAL: Duration = Duration::from_secs(15);
const UNPACK_TIMEOUT: Duration = Duration::from_secs(120);
/// Releases remembered as not having worked here.
const FAILED_KEPT: usize = 8;

/// An engine named by a signed release manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineRelease {
    pub version: String,
    /// Of its archive.
    pub sha256: String,
}

#[derive(Serialize, Deserialize)]
struct Installed {
    #[serde(flatten)]
    release: EngineRelease,
    app_version: String,
}

struct Folders {
    root: PathBuf,
}

impl Folders {
    fn new(base_dir: &Path) -> Self {
        Self { root: base_dir.join("engine") }
    }

    fn current(&self) -> PathBuf {
        self.root.join("current")
    }

    fn prev(&self) -> PathBuf {
        self.root.join("prev")
    }

    fn staged(&self) -> PathBuf {
        self.root.join("staged-update/engine")
    }

    /// The release in `dir`, when it is whole and was fetched for this version of the app.
    fn release(dir: &Path) -> Option<EngineRelease> {
        let installed: Installed = serde_json::from_slice(&std::fs::read(dir.join(RELEASE_FILE)).ok()?).ok()?;
        (installed.app_version == APP_VERSION && dir.join(ENGINE).is_file()).then_some(installed.release)
    }

    fn failed(&self) -> Vec<String> {
        let read = std::fs::read(self.root.join("failed.json")).ok();
        read.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }

    fn note_failed(&self, release: &EngineRelease) {
        let mut failed = self.failed();
        failed.push(release.sha256.to_ascii_lowercase());
        let kept = &failed[failed.len().saturating_sub(FAILED_KEPT)..];
        let text = serde_json::to_vec(kept).unwrap_or_default();
        if let Err(error) = std::fs::write(self.root.join("failed.json"), text) {
            tracing::warn!(%error, "could not note the engine that failed");
        }
    }

    /// Put the engine before `current` back: the previous update, else the app's own.
    fn restore(&self) -> std::io::Result<()> {
        std::fs::remove_dir_all(self.current())?;
        match std::fs::rename(self.prev(), self.current()) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// The updated engine to run instead of the app's own, if there is one.
pub(crate) fn updated_engine(base_dir: &Path) -> Option<PathBuf> {
    let current = Folders::new(base_dir).current();
    Folders::release(&current).map(|_| current.join(ENGINE))
}

/// Take out an updated engine that does not hold up, for good. `false` when the app's own runs.
pub(crate) fn roll_back(base_dir: &Path) -> bool {
    let folders = Folders::new(base_dir);
    let Some(release) = Folders::release(&folders.current()) else {
        return false;
    };
    // First, so that an engine which cannot be removed is at least never fetched again.
    folders.note_failed(&release);
    match folders.restore() {
        Ok(()) => {
            tracing::warn!(version = %release.version, "the updated engine did not hold up; the one before it is back");
            true
        }
        Err(error) => {
            tracing::warn!(%error, "could not put the previous engine back");
            false
        }
    }
}

async fn version_of(engine: &Path) -> Option<String> {
    let printed = run_bounded(engine, &["--version".as_ref()], TRIAL).await.ok()?;
    protocol::version::extract_semver(&printed)
}

impl LocalEngineSupervisor {
    /// Where an engine archive is downloaded to.
    pub fn engine_staging_dir(&self) -> PathBuf {
        Folders::new(&self.config().base_dir).root.join("staged-update")
    }

    /// Whether `release` is newer than the engine here, not fetched yet, and never failed here.
    pub async fn wants_engine(&self, release: &EngineRelease) -> bool {
        let folders = Folders::new(&self.config().base_dir);
        let known = [Folders::release(&folders.current()), Folders::release(&folders.staged())];
        if self.config().binary_override.is_some()
            || known.iter().flatten().any(|have| have.sha256.eq_ignore_ascii_case(&release.sha256))
            || folders.failed().contains(&release.sha256.to_ascii_lowercase())
        {
            return false;
        }
        let Some(engine) = self.dade_binary() else {
            return false;
        };
        let have = version_of(&engine.path).await;
        have.is_some_and(|have| protocol::version::compare_versions(&release.version, &have).is_gt())
    }

    /// Unpack `archive`, whose digest the caller has verified, and hold it ready to swap in.
    pub async fn stage_engine(&self, archive: &Path, release: &EngineRelease) -> Result<()> {
        let staged = Folders::new(&self.config().base_dir).staged();
        let result = unpack(archive, &staged, release).await;
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&staged);
        }
        result
    }

    /// Whether an engine is ready to swap in.
    pub fn engine_staged(&self) -> bool {
        Folders::release(&Folders::new(&self.config().base_dir).staged()).is_some()
    }

    /// Whether the engine is answering nobody.
    async fn engine_idle(&self) -> bool {
        let Some(server) = self.server().filter(|_| self.process_ids().is_some()) else {
            return true;
        };
        let health = server.call_within(Method::GET, "/health", None, Duration::from_secs(5)).await;
        let count = |body: &serde_json::Value, key: &str| body[key].as_u64().unwrap_or(0);
        matches!(health, Ok((200, body)) if count(&body, "active_requests") + count(&body, "queued_requests") == 0)
    }

    /// Swap the staged engine in and try it. One that does not answer within 15 s is taken out
    /// again, and never fetched a second time. `false` when it is not the moment.
    pub async fn swap_engine(&self) -> Result<bool> {
        if self.is_external() || !self.engine_staged() || !self.engine_idle().await {
            return Ok(false);
        }
        let folders = Folders::new(&self.config().base_dir);
        let (serving, mark, outcome) = {
            let _starting = self.hold_server().await;
            let serving = self.process_ids().is_some();
            let mark = self.reload_mark();
            self.terminate().await?;
            let swapped = swap_bundle(&folders.staged(), &folders.current(), &folders.prev())
                .map_err(LocalEngineError::io("swap the engine"));
            let tried = match swapped {
                Ok(()) => tokio::time::timeout(TRIAL, self.launch(mark.generation))
                    .await
                    .unwrap_or_else(|_| Err(LocalEngineError::Unavailable("it did not answer in time".into()))),
                Err(error) => Err(error),
            };
            if tried.is_err() || !serving {
                self.terminate().await?;
            }
            if tried.is_err() {
                if self.reload_mark().generation == mark.generation {
                    roll_back(&self.config().base_dir);
                } else if let Err(error) = folders.restore() {
                    // Stopped by the learner halfway: untried, so not held against it.
                    tracing::warn!(%error, "could not put the previous engine back");
                }
                if serving {
                    self.launch(mark.generation).await?;
                }
            }
            (serving, mark, tried)
        };
        if serving {
            self.reload_marked(mark).await;
        }
        outcome.map(|()| true)
    }
}

async fn unpack(archive: &Path, staged: &Path, release: &EngineRelease) -> Result<()> {
    let _ = std::fs::remove_dir_all(staged);
    std::fs::create_dir_all(staged).map_err(LocalEngineError::io("create the engine folder"))?;
    let args = ["-xzf".as_ref(), archive.as_os_str(), "-C".as_ref(), staged.as_os_str()];
    run_bounded(Path::new("/usr/bin/tar"), &args, UNPACK_TIMEOUT).await?;
    let engine = staged.join(ENGINE);
    if let Err(error) = clear_quarantine_if_present(Path::new(DEFAULT_XATTR_CMD), staged, &engine).await {
        tracing::debug!(%error, "no quarantine attribute to clear");
    }
    let found = version_of(&engine).await;
    if found.as_deref() != protocol::version::extract_semver(&release.version).as_deref() {
        return Err(LocalEngineError::Integrity(format!(
            "the engine archive holds version {}, not {}",
            found.as_deref().unwrap_or("unknown"),
            release.version
        )));
    }
    let installed = Installed { release: release.clone(), app_version: APP_VERSION.into() };
    // Last: a folder without it is not an engine.
    let text = serde_json::to_vec(&installed).map_err(|e| LocalEngineError::Internal(e.to_string()))?;
    std::fs::write(staged.join(RELEASE_FILE), text).map_err(LocalEngineError::io("record the engine"))
}
