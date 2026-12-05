//! Find an oMLX install, or install one.
//!
//! The primary path is the official release disk image, because it ships the
//! precompiled custom Metal kernels that a source build needs full Xcode for.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use protocol::{InstallProgress, OmlxUpdateInfo};
use tokio::process::Command;

use crate::error::{OmlxError, Result};
use crate::hardware::{free_disk_bytes, macos_major, probe_macos_version};
use crate::http;

/// Didactum's own oMLX build: upstream plus the learner patches (prefix cache, ANE compile cache).
pub const OMLX_RELEASES_URL: &str = "https://api.github.com/repos/masterfasa/omlx/releases/latest";
pub const OMLX_RELEASES_LIST_URL: &str =
    "https://api.github.com/repos/masterfasa/omlx/releases?per_page=15";
const APP_NAME: &str = "oMLX.app";
/// Python for a wheel that does not pin one (`py3-none-any`, `abi3`).
const UV_PYTHON: &str = "3.12";
const VERSION_CMD_TIMEOUT: Duration = Duration::from_secs(3);

type VersionCacheKey = (PathBuf, Option<SystemTime>);
static VERSION_CACHE: OnceLock<Mutex<HashMap<VersionCacheKey, Option<String>>>> = OnceLock::new();

/// Receives install and model download progress.
pub type ProgressSink = Arc<dyn Fn(InstallProgress) + Send + Sync>;

pub(crate) fn emit(
    sink: &ProgressSink,
    stage: &str,
    message: impl Into<String>,
    bytes: Option<(u64, u64)>,
) {
    sink(InstallProgress {
        stage: stage.to_string(),
        message: message.into(),
        percent: bytes
            .filter(|(_, total)| *total > 0)
            .map(|(done, total)| (done as f64 / total as f64 * 100.0).min(100.0)),
        bytes_done: bytes.map(|(done, _)| done),
        bytes_total: bytes.map(|(_, total)| total),
        done: stage == "done",
        error: None,
    });
}

pub(crate) fn emit_error(sink: &ProgressSink, error: &OmlxError) {
    sink(InstallProgress {
        stage: "error".to_string(),
        message: error.to_string(),
        percent: None,
        bytes_done: None,
        bytes_total: None,
        done: true,
        error: Some(error.to_string()),
    });
}

/// Byte-progress callback that reports at most once per percent.
pub(crate) fn byte_progress(
    sink: ProgressSink,
    stage: &'static str,
    message: String,
    total: u64,
) -> impl Fn(u64) + Send + Sync {
    let last = AtomicU64::new(u64::MAX);
    move |done| {
        let step = done.saturating_mul(100) / total.max(1);
        if last.swap(step, AtomicOrdering::Relaxed) != step {
            emit(&sink, stage, message.clone(), Some((done, total)));
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedBinary {
    pub path: PathBuf,
    /// `didactum-app`, `applications`, `user-shim`, `didactum-venv` or `path`.
    pub source: &'static str,
}

/// First usable oMLX command line, preferring Didactum's own install.
pub fn detect_omlx_binary(didactum_omlx_dir: &Path) -> Option<DetectedBinary> {
    let mut search: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    // Apps launched from Finder get a minimal PATH without Homebrew.
    search.extend(["/opt/homebrew/bin".into(), "/usr/local/bin".into()]);
    detect_in(
        didactum_omlx_dir,
        Path::new("/Applications"),
        dirs::home_dir().as_deref(),
        &search,
    )
}

fn detect_in(
    didactum_omlx_dir: &Path,
    applications: &Path,
    home: Option<&Path>,
    search: &[PathBuf],
) -> Option<DetectedBinary> {
    let found = |path: Option<PathBuf>, source| {
        Some(DetectedBinary {
            path: path?,
            source,
        })
    };
    found(app_cli(&didactum_omlx_dir.join(APP_NAME)), "didactum-app")
        .or_else(|| found(app_cli(&applications.join(APP_NAME)), "applications"))
        .or_else(|| {
            let shim = home?.join(".omlx/bin/omlx");
            found(executable(shim), "user-shim")
        })
        .or_else(|| {
            let venv = didactum_omlx_dir.join("venv/bin/omlx");
            found(executable(venv), "didactum-venv")
        })
        .or_else(|| {
            let on_path = search.iter().find_map(|dir| executable(dir.join("omlx")));
            found(on_path, "path")
        })
}

/// The command line inside an `oMLX.app`.
///
/// The shipped bundle's wrapper is `Contents/MacOS/omlx-cli`. Its
/// `Contents/MacOS/oMLX` is the menu bar GUI, which a case-insensitive disk also
/// answers to as `omlx`, so names are compared exactly.
fn app_cli(app: &Path) -> Option<PathBuf> {
    [
        "Contents/MacOS/omlx-cli",
        "Contents/MacOS/omlx",
        "Contents/Resources/venv/bin/omlx",
    ]
    .iter()
    .find_map(|relative| executable(app.join(relative)))
}

/// `path` if it is an executable file whose name matches case-sensitively.
fn executable(path: PathBuf) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = std::fs::metadata(&path).ok()?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        return None;
    }
    let name = path.file_name()?;
    std::fs::read_dir(path.parent()?)
        .ok()?
        .flatten()
        .any(|entry| entry.file_name() == name)
        .then_some(path)
}

#[derive(Debug, Clone)]
struct Asset {
    name: String,
    url: String,
    size: Option<u64>,
    sha256: Option<String>,
}

#[derive(Debug, Clone)]
pub struct OmlxInstaller {
    /// Directory that receives `oMLX.app` or `venv`.
    pub omlx_dir: PathBuf,
    /// A GitHub "release" API URL, or a direct `.dmg` URL.
    pub release_url: String,
    /// GitHub Releases list API URL used by `check_update`.
    pub releases_list_url: String,
    pub hdiutil_cmd: PathBuf,
    pub xattr_cmd: PathBuf,
    pub uv_cmd: PathBuf,
    pub ditto_cmd: PathBuf,
    /// Selects the disk image built for this macOS release.
    pub macos_version: String,
}

impl OmlxInstaller {
    pub fn new(omlx_dir: impl Into<PathBuf>) -> Self {
        Self {
            omlx_dir: omlx_dir.into(),
            release_url: OMLX_RELEASES_URL.to_string(),
            releases_list_url: OMLX_RELEASES_LIST_URL.to_string(),
            hdiutil_cmd: "/usr/bin/hdiutil".into(),
            xattr_cmd: "/usr/bin/xattr".into(),
            uv_cmd: find_uv(),
            ditto_cmd: "/usr/bin/ditto".into(),
            macos_version: probe_macos_version(),
        }
    }

    /// Manual-only check for newer stable oMLX releases on GitHub.
    pub async fn check_update(
        &self,
        current_version: Option<&str>,
        managed_by_didactum: bool,
    ) -> Result<OmlxUpdateInfo> {
        if !self.releases_list_url.starts_with("http") {
            return Err(OmlxError::InvalidInput(
                "releases list URL must be http(s)".into(),
            ));
        }
        let response = http::send(http::Request::get(&self.releases_list_url)).await?;
        if !response.status.is_success() {
            return Err(OmlxError::Unavailable(format!(
                "release lookup failed with HTTP {}",
                response.status.as_u16()
            )));
        }
        let releases = response.json().await?;
        let entries = releases.as_array().ok_or_else(|| {
            OmlxError::Unavailable("unexpected GitHub releases response shape".into())
        })?;

        let mut best: Option<(String, &serde_json::Value)> = None;
        for release in entries {
            if release["draft"].as_bool() == Some(true)
                || release["prerelease"].as_bool() == Some(true)
            {
                continue;
            }
            let Some(tag) = release["tag_name"].as_str().map(str::trim) else {
                continue;
            };
            if tag.is_empty() || is_prerelease_tag(tag) {
                continue;
            }
            let Some(ver) = extract_semver(tag) else {
                continue;
            };
            let replace = match &best {
                None => true,
                Some((best_ver, _)) => compare_versions(&ver, best_ver) == Ordering::Greater,
            };
            if replace {
                best = Some((ver, release));
            }
        }

        let installed_version = current_version
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| extract_semver(s).unwrap_or_else(|| s.to_string()));
        let latest_version = best.as_ref().map(|(v, _)| v.clone());
        let update_available = match (&installed_version, &latest_version) {
            (Some(cur), Some(lat)) => compare_versions(lat, cur) == Ordering::Greater,
            _ => false,
        };
        let release_url = best
            .as_ref()
            .and_then(|(_, r)| r["html_url"].as_str())
            .map(str::to_string);
        let release_notes = best
            .as_ref()
            .and_then(|(_, r)| r["body"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        Ok(OmlxUpdateInfo {
            installed_version,
            latest_version,
            update_available,
            release_url,
            release_notes,
            managed_by_didactum,
        })
    }

    /// Install from the release disk image, falling back to `uv` if that fails.
    /// A failed integrity check stops here: nothing else is fetched.
    pub async fn install(&self, progress: ProgressSink) -> Result<DetectedBinary> {
        let result = match self.try_dmg(&progress).await {
            Ok(found) => Ok(found),
            Err(error @ OmlxError::Integrity(_)) => Err(error),
            Err(dmg_error) => {
                emit(
                    &progress,
                    "fallback",
                    format!("Disk image install failed ({dmg_error}); trying uv"),
                    None,
                );
                self.try_uv(&progress).await.map_err(|uv_error| {
                    OmlxError::Unavailable(format!(
                        "could not install oMLX. Disk image: {dmg_error}. uv: {uv_error}"
                    ))
                })
            }
        };
        report(&progress, result)
    }

    pub async fn install_dmg(&self, progress: ProgressSink) -> Result<DetectedBinary> {
        let result = self.try_dmg(&progress).await;
        report(&progress, result)
    }

    pub async fn install_via_uv(&self, progress: ProgressSink) -> Result<DetectedBinary> {
        let result = self.try_uv(&progress).await;
        report(&progress, result)
    }

    async fn try_dmg(&self, progress: &ProgressSink) -> Result<DetectedBinary> {
        let tag = rand::random::<u32>();
        let staging = self.omlx_dir.join(format!(".{APP_NAME}.new-{tag:08x}"));
        let previous = self.omlx_dir.join(format!(".{APP_NAME}.old-{tag:08x}"));
        let installed = self.omlx_dir.join(APP_NAME);

        self.stage_app_dmg(&staging, false, progress).await?;
        let swap = swap_app_bundle(&staging, &installed, &previous);
        cleanup_temp_app(&staging);
        cleanup_temp_app(&previous);
        swap?;
        self.clear_quarantine(&installed, progress).await;

        let path = app_cli(&installed)
            .ok_or_else(|| OmlxError::Internal("installed app has no command line".into()))?;
        Ok(DetectedBinary {
            path,
            source: "didactum-app",
        })
    }

    /// Download the release disk image, mount it, copy `oMLX.app` to `staging_app`,
    /// detach, optionally clear quarantine on `staging_app`, and remove the `.dmg`.
    /// Never modifies an existing `oMLX.app` or stops any running server.
    pub(crate) async fn stage_app_dmg(
        &self,
        staging_app: &Path,
        clear_quarantine_on_stage: bool,
        progress: &ProgressSink,
    ) -> Result<()> {
        emit(
            progress,
            "resolving",
            "Finding the latest oMLX release",
            None,
        );
        let asset = self.dmg_asset().await?;

        let downloads = self.omlx_dir.join("downloads");
        tokio::fs::create_dir_all(&downloads)
            .await
            .map_err(OmlxError::io("create download folder"))?;
        // Room for the image, the mounted copy and the installed app.
        let needed = asset.size.unwrap_or(0).saturating_mul(4);
        if free_disk_bytes(&downloads) < needed {
            return Err(OmlxError::Unavailable(format!(
                "not enough free disk space: about {:.1} GB is needed",
                needed as f64 / 1e9
            )));
        }

        let image = downloads.join(&asset.name);
        let message = format!("Downloading {}", asset.name);
        let on_bytes = byte_progress(
            progress.clone(),
            "downloading",
            message.clone(),
            asset.size.unwrap_or(0),
        );
        emit(progress, "downloading", message, None);
        http::download(
            &asset.url,
            &image,
            asset.size,
            asset.sha256.as_deref(),
            &on_bytes,
        )
        .await?;

        emit(progress, "mounting", "Opening the disk image", None);
        let plist = run(
            &self.hdiutil_cmd,
            &[
                "attach".as_ref(),
                "-nobrowse".as_ref(),
                "-readonly".as_ref(),
                "-plist".as_ref(),
                image.as_os_str(),
            ],
            Duration::from_secs(180),
        )
        .await?;
        let mounts = mount_points(&plist);

        // Detach whether or not the copy worked.
        let copied = self
            .copy_staged_app(&mounts, staging_app, progress)
            .await;
        emit(progress, "detaching", "Closing the disk image", None);
        for mount in &mounts {
            self.detach(mount).await;
        }
        if let Err(err) = copied {
            cleanup_temp_app(staging_app);
            return Err(err);
        }

        if clear_quarantine_on_stage {
            self.clear_quarantine(staging_app, progress).await;
        }
        if let Err(error) = tokio::fs::remove_file(&image).await {
            tracing::warn!(%error, "could not delete the downloaded disk image");
        }
        Ok(())
    }

    async fn clear_quarantine(&self, app: &Path, progress: &ProgressSink) {
        emit(
            progress,
            "clearing_quarantine",
            "Allowing oMLX to launch",
            None,
        );
        let cleared = run(
            &self.xattr_cmd,
            &[
                "-dr".as_ref(),
                "com.apple.quarantine".as_ref(),
                app.as_os_str(),
            ],
            Duration::from_secs(120),
        )
        .await;
        if let Err(error) = cleared {
            tracing::warn!(%error, "could not clear the quarantine attribute");
        }
    }

    async fn copy_staged_app(
        &self,
        mounts: &[PathBuf],
        staging_app: &Path,
        progress: &ProgressSink,
    ) -> Result<()> {
        let source = mounts
            .iter()
            .map(|m| m.join(APP_NAME))
            .find(|app| app.is_dir())
            .ok_or_else(|| OmlxError::Unavailable("the disk image has no oMLX.app".into()))?;
        emit(progress, "copying", "Installing oMLX", None);

        if let Some(parent) = staging_app.parent() {
            std::fs::create_dir_all(parent).map_err(OmlxError::io("create oMLX folder"))?;
        }
        if staging_app.exists() {
            std::fs::remove_dir_all(staging_app)
                .map_err(OmlxError::io("clear previous staged oMLX.app"))?;
        }
        run(
            &self.ditto_cmd,
            &[source.as_os_str(), staging_app.as_os_str()],
            Duration::from_secs(900),
        )
        .await?;
        if app_cli(staging_app).is_none() {
            return Err(OmlxError::Unavailable(
                "the oMLX.app in this image has no command line".into(),
            ));
        }
        Ok(())
    }

    async fn detach(&self, mount: &Path) {
        let timeout = Duration::from_secs(60);
        let polite = ["detach".as_ref(), mount.as_os_str()];
        if run(&self.hdiutil_cmd, &polite, timeout).await.is_ok() {
            return;
        }
        let forced = ["detach".as_ref(), mount.as_os_str(), "-force".as_ref()];
        if let Err(error) = run(&self.hdiutil_cmd, &forced, timeout).await {
            tracing::warn!(%error, "could not detach the disk image");
        }
    }

    async fn release_assets(&self) -> Result<Vec<Asset>> {
        if !self.release_url.starts_with("http") {
            return Err(OmlxError::InvalidInput(
                "release URL must be http(s)".into(),
            ));
        }
        if self.release_url.ends_with(".dmg") {
            return Ok(vec![Asset {
                name: "oMLX.dmg".into(),
                url: self.release_url.clone(),
                size: None,
                sha256: None,
            }]);
        }
        let response = http::send(http::Request::get(&self.release_url)).await?;
        if !response.status.is_success() {
            return Err(OmlxError::Unavailable(format!(
                "release lookup failed with HTTP {}",
                response.status.as_u16()
            )));
        }
        let release = response.json().await?;
        let assets = release["assets"].as_array().cloned().unwrap_or_default();
        Ok(assets
            .iter()
            .filter_map(|asset| {
                let name = asset["name"].as_str()?;
                // The name becomes a file name.
                if name.contains('/') || name.starts_with('.') {
                    return None;
                }
                Some(Asset {
                    name: name.to_string(),
                    url: asset["browser_download_url"].as_str()?.to_string(),
                    size: asset["size"].as_u64(),
                    sha256: asset["digest"]
                        .as_str()
                        .and_then(|d| d.strip_prefix("sha256:"))
                        .map(str::to_string),
                })
            })
            .collect())
    }

    async fn dmg_asset(&self) -> Result<Asset> {
        let assets = self.release_assets().await?;
        if self.release_url.ends_with(".dmg") {
            return assets
                .into_iter()
                .next()
                .ok_or_else(|| OmlxError::NotFound("no disk image".into()));
        }
        let major = macos_major(&self.macos_version).ok_or_else(|| {
            OmlxError::Unavailable("could not determine the macOS version".into())
        })?;
        assets
            .into_iter()
            .filter_map(|asset| Some((dmg_rank(&asset.name, major)?, asset)))
            .max_by_key(|(rank, _)| *rank)
            .map(|(_, asset)| asset)
            .ok_or_else(|| {
                OmlxError::NotFound(format!(
                    "the latest release has no disk image for macOS {major}"
                ))
            })
    }

    async fn try_uv(&self, progress: &ProgressSink) -> Result<DetectedBinary> {
        emit(
            progress,
            "resolving",
            "Finding the oMLX Python package",
            None,
        );
        let (wheel, python) = self
            .release_assets()
            .await?
            .into_iter()
            .filter_map(|asset| {
                let (rank, python) = wheel_rank(&asset.name)?;
                Some((rank, asset, python))
            })
            .max_by_key(|(rank, _, _)| *rank)
            .map(|(_, asset, python)| (asset, python))
            .ok_or_else(|| OmlxError::NotFound("the release has no Python package".into()))?;
        let mut spec = format!("omlx @ {}", wheel.url);
        if let Some(digest) = &wheel.sha256 {
            spec.push_str(&format!("#sha256={digest}"));
        }

        let venv = self.omlx_dir.join("venv");
        if venv.exists() {
            tokio::fs::remove_dir_all(&venv)
                .await
                .map_err(OmlxError::io("remove the old environment"))?;
        }
        tokio::fs::create_dir_all(&self.omlx_dir)
            .await
            .map_err(OmlxError::io("create install folder"))?;

        emit(
            progress,
            "creating_venv",
            "Creating a Python environment",
            None,
        );
        run(
            &self.uv_cmd,
            &[
                "venv".as_ref(),
                "--python".as_ref(),
                python.as_ref(),
                venv.as_os_str(),
            ],
            Duration::from_secs(600),
        )
        .await?;

        emit(progress, "installing", "Installing oMLX with uv", None);
        let python = venv.join("bin/python");
        run(
            &self.uv_cmd,
            &[
                "pip".as_ref(),
                "install".as_ref(),
                "--python".as_ref(),
                python.as_os_str(),
                spec.as_ref(),
            ],
            Duration::from_secs(1800),
        )
        .await?;

        let path = executable(venv.join("bin/omlx"))
            .ok_or_else(|| OmlxError::Internal("uv finished without an omlx command".into()))?;
        Ok(DetectedBinary {
            path,
            source: "didactum-venv",
        })
    }
}

fn report(progress: &ProgressSink, result: Result<DetectedBinary>) -> Result<DetectedBinary> {
    match &result {
        Ok(_) => emit(progress, "done", "oMLX is installed", None),
        Err(error) => emit_error(progress, error),
    }
    result
}

/// Rank release disk images for a macOS major version; `None` means unusable.
/// Names look like `oMLX-0.8.4-macos15-sequoia.dmg` and `...-macos26-27.dmg`.
fn dmg_rank(name: &str, major: u32) -> Option<(bool, u32)> {
    let lower = name.to_ascii_lowercase();
    if !lower.ends_with(".dmg") || lower.contains("x86") || lower.contains("intel") {
        return None;
    }
    let Some((_, tag)) = lower.trim_end_matches(".dmg").split_once("macos") else {
        return Some((false, 0));
    };
    let mut numbers = tag.split('-').map_while(|part| part.parse::<u32>().ok());
    let low = numbers.next()?;
    let high = numbers.next().unwrap_or(low);
    // A newer macOS than any named build takes the newest older one.
    (major >= low).then_some((major <= high, high))
}

/// Rank a release wheel for an Apple Silicon Mac, with the Python it needs; `None`
/// means unusable. Names follow PEP 427: `omlx-0.8.5-cp312-cp312-macosx_15_0_arm64.whl`.
/// A native arm64 build beats universal2, which beats pure Python; among those the
/// default Python (3.12) is preferred, then newer ones.
fn wheel_rank(name: &str) -> Option<((u8, u8), String)> {
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".whl")?;
    let mut tags = stem.rsplitn(4, '-');
    let platform = tags.next()?;
    let _abi = tags.next()?;
    let python = tags.next()?;
    let platform_rank = platform
        .split('.')
        .filter_map(|tag| match tag {
            "any" => Some(1),
            t if t.starts_with("macosx_") && t.ends_with("_universal2") => Some(2),
            t if t.starts_with("macosx_") && t.ends_with("_arm64") => Some(3),
            _ => None,
        })
        .max()?;
    let (python_rank, version) = python
        .split('.')
        .filter_map(|tag| match tag {
            "cp312" => Some((4, "3.12")),
            "cp313" => Some((3, "3.13")),
            "cp311" => Some((2, "3.11")),
            "py3" => Some((1, UV_PYTHON)),
            _ => None,
        })
        .max()?;
    Some(((platform_rank, python_rank), version.to_string()))
}

/// Mount points listed by `hdiutil attach -plist`.
fn mount_points(plist: &str) -> Vec<PathBuf> {
    plist
        .split("<key>mount-point</key>")
        .skip(1)
        .filter_map(|rest| {
            let value = rest.split_once("<string>")?.1.split_once("</string>")?.0;
            Some(PathBuf::from(
                value
                    .replace("&lt;", "<")
                    .replace("&gt;", ">")
                    .replace("&quot;", "\"")
                    .replace("&apos;", "'")
                    .replace("&amp;", "&"),
            ))
        })
        .collect()
}

/// Run a tool with no stdin (so it can never wait on a prompt) and return stdout.
async fn run(program: &Path, args: &[&std::ffi::OsStr], limit: Duration) -> Result<String> {
    let name = program.file_name().unwrap_or_default().to_string_lossy();
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(limit, command.output())
        .await
        .map_err(|_| OmlxError::Unavailable(format!("{name} timed out")))?
        .map_err(OmlxError::io(format!("run {name}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: Vec<&str> = stderr.lines().rev().take(4).collect();
        return Err(OmlxError::Unavailable(format!(
            "{name} failed ({}): {}",
            output.status,
            tail.into_iter().rev().collect::<Vec<_>>().join(" / ")
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn find_uv() -> PathBuf {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".local/bin/uv"));
    }
    candidates.extend(["/opt/homebrew/bin/uv".into(), "/usr/local/bin/uv".into()]);
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .unwrap_or_else(|| "uv".into())
}

/// Atomically swap `staged` into `installed`, moving any existing bundle to `backup`
/// first and rolling back if the replacement rename fails.
pub(crate) fn swap_app_bundle(staged: &Path, installed: &Path, backup: &Path) -> Result<()> {
    if backup.exists() {
        std::fs::remove_dir_all(backup).map_err(OmlxError::io("remove stale oMLX backup"))?;
    }
    let had_previous = installed.exists();
    if had_previous {
        std::fs::rename(installed, backup).map_err(OmlxError::io("set aside the old oMLX"))?;
    }
    if let Err(e) = std::fs::rename(staged, installed) {
        if had_previous {
            std::fs::rename(backup, installed).map_err(OmlxError::io("restore the old oMLX"))?;
        }
        return Err(OmlxError::io("install oMLX.app")(e));
    }
    Ok(())
}

pub(crate) fn cleanup_temp_app(path: &Path) {
    if path.exists() {
        if let Err(error) = std::fs::remove_dir_all(path) {
            tracing::warn!(%error, path = %path.display(), "could not remove temporary app folder");
        }
    }
}

/// Detect the installed oMLX version without blocking on Python startup when possible.
///
/// Fast path (~1 ms):
/// 1. Inside `*.app/Contents/...`, read `Contents/Info.plist` `CFBundleShortVersionString`.
/// 2. Inside a venv (`.../bin/omlx`), read `../lib/python*/site-packages/omlx-*.dist-info/METADATA`
///    or `omlx/_version.py`.
///
/// Slow fallback (cached per binary path + mtime): runs `omlx --version` with a 3s timeout.
pub fn detect_omlx_version(binary_path: &Path) -> Option<String> {
    if let Some(fast) = detect_omlx_version_fast(binary_path) {
        return Some(fast);
    }
    let key = version_cache_key(binary_path);
    let cache = VERSION_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(cached) = guard.get(&key) {
            return cached.clone();
        }
    }
    let probed = probe_version_cli(binary_path);
    if let Ok(mut guard) = cache.lock() {
        guard.insert(key, probed.clone());
    }
    probed
}

/// Non-blocking version lookup for synchronous `status()` calls: uses fast file
/// metadata (`Info.plist` / venv `METADATA`) or an already-cached `--version` result.
pub(crate) fn detect_omlx_version_cached(binary_path: &Path) -> Option<String> {
    if let Some(fast) = detect_omlx_version_fast(binary_path) {
        return Some(fast);
    }
    let key = version_cache_key(binary_path);
    let cache = VERSION_CACHE.get()?;
    cache.lock().ok()?.get(&key).cloned().flatten()
}

fn version_cache_key(binary_path: &Path) -> VersionCacheKey {
    let mtime = std::fs::metadata(binary_path)
        .and_then(|m| m.modified())
        .ok();
    (binary_path.to_path_buf(), mtime)
}

fn detect_omlx_version_fast(binary_path: &Path) -> Option<String> {
    if let Some(app_root) = binary_path
        .ancestors()
        .find(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(".app")))
    {
        let plist_path = app_root.join("Contents/Info.plist");
        if let Ok(plist) = std::fs::read_to_string(plist_path) {
            if let Some(ver) = parse_plist_short_version(&plist) {
                return Some(ver);
            }
        }
    }

    if let Some(venv_root) = binary_path
        .parent()
        .filter(|p| p.file_name().and_then(|n| n.to_str()) == Some("bin"))
        .and_then(|bin| bin.parent())
    {
        if let Some(ver) = detect_venv_version(venv_root) {
            return Some(ver);
        }
    }

    None
}

fn parse_plist_short_version(plist: &str) -> Option<String> {
    let (_, after_key) = plist.split_once("<key>CFBundleShortVersionString</key>")?;
    let (_, after_open) = after_key.split_once("<string>")?;
    let (raw, _) = after_open.split_once("</string>")?;
    extract_semver(raw.trim()).or_else(|| {
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    })
}

fn detect_venv_version(venv_root: &Path) -> Option<String> {
    let lib_dir = venv_root.join("lib");
    let entries = std::fs::read_dir(lib_dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("python") {
            continue;
        }
        let site_packages = entry.path().join("site-packages");
        if !site_packages.is_dir() {
            continue;
        }
        if let Ok(sp_entries) = std::fs::read_dir(&site_packages) {
            for pkg in sp_entries.flatten() {
                let pkg_name = pkg.file_name().to_string_lossy().to_ascii_lowercase();
                if (pkg_name.starts_with("omlx-") || pkg_name.starts_with("omlx_"))
                    && pkg_name.ends_with(".dist-info")
                {
                    if let Ok(metadata) = std::fs::read_to_string(pkg.path().join("METADATA")) {
                        for line in metadata.lines() {
                            if let Some(rest) = line.strip_prefix("Version:") {
                                if let Some(ver) = extract_semver(rest.trim()) {
                                    return Some(ver);
                                }
                            }
                        }
                    }
                }
            }
        }
        let version_py = site_packages.join("omlx/_version.py");
        if let Ok(py) = std::fs::read_to_string(version_py) {
            for line in py.lines() {
                let trimmed = line.trim();
                if trimmed.starts_with("__version__") || trimmed.starts_with("version") {
                    if let Some((_, rhs)) = trimmed.split_once('=') {
                        if let Some(ver) = extract_semver(rhs) {
                            return Some(ver);
                        }
                    }
                }
            }
        }
    }
    None
}

fn probe_version_cli(binary_path: &Path) -> Option<String> {
    let mut child = std::process::Command::new(binary_path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + VERSION_CMD_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(15)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let output = child.wait_with_output().ok()?;
    if !status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    extract_semver(&stdout).or_else(|| extract_semver(&stderr))
}

/// `v0.9.0-rc1`, `0.9.0.dev2`, `0.9.0a1`, `0.9.0b2` and `0.9.0rc1` are previews; a word
/// that merely contains the letters (`source`, `search`) is not.
fn is_prerelease_tag(tag: &str) -> bool {
    let lower = tag.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let marker_at = |at: usize, len: usize| {
        let before = at.checked_sub(1).map(|i| bytes[i]);
        let after = bytes.get(at + len).copied();
        let opens = matches!(before, Some(b'-' | b'.' | b'_')) || before.is_some_and(|b| b.is_ascii_digit());
        opens && after.is_none_or(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-'))
    };
    ["rc", "dev", "alpha", "beta", "a", "b", "pre", "preview"]
        .iter()
        .any(|marker| lower.match_indices(marker).any(|(at, _)| marker_at(at, marker.len())))
}

/// Extract a semver token matching `v?(\d+\.\d+\.\d+...)` (at least `major.minor.patch`
/// or `major.minor`) without pulling in a regex crate.
pub(crate) fn extract_semver(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    for i in 0..bytes.len() {
        if !bytes[i].is_ascii_digit() {
            continue;
        }
        // Only start at a boundary (not mid-word like `py3.12`), or right after 'v'/'V'.
        if i > 0 && bytes[i - 1].is_ascii_alphanumeric() && !matches!(bytes[i - 1], b'v' | b'V') {
            continue;
        }
        let mut end = i;
        let mut dots = 0usize;
        while end < bytes.len() {
            let b = bytes[end];
            if b.is_ascii_digit() {
                end += 1;
            } else if b == b'.' && end + 1 < bytes.len() && bytes[end + 1].is_ascii_digit() {
                dots += 1;
                end += 1;
            } else {
                break;
            }
        }
        if dots >= 2 {
            return Some(input[i..end].to_string());
        }
    }
    None
}

fn parse_version_parts(raw: &str) -> Option<(Vec<u64>, bool)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let (core, has_prerelease) = match trimmed.split_once(['-', '+']) {
        Some((c, suffix)) => (c, !suffix.is_empty() && trimmed.contains('-')),
        None => (trimmed, false),
    };
    let mut parts = Vec::new();
    for seg in core.split('.') {
        if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        parts.push(seg.parse::<u64>().ok()?);
    }
    if parts.is_empty() {
        return None;
    }
    Some((parts, !has_prerelease))
}

/// Compare two numeric semver strings (ignoring a leading `v`).
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let Some((pa, stable_a)) = parse_version_parts(a) else {
        return a.cmp(b);
    };
    let Some((pb, stable_b)) = parse_version_parts(b) else {
        return a.cmp(b);
    };
    let len = pa.len().max(pb.len());
    for idx in 0..len {
        let va = pa.get(idx).copied().unwrap_or(0);
        let vb = pb.get(idx).copied().unwrap_or(0);
        match va.cmp(&vb) {
            Ordering::Equal => continue,
            other => return other,
        }
    }
    stable_a.cmp(&stable_b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // Scar: on a case-insensitive disk `Contents/MacOS/omlx` is the GUI binary.
    #[test]
    fn detection_never_picks_the_menu_bar_app() {
        let root = tempfile::tempdir().unwrap();
        let (own, apps) = (root.path().join("own"), root.path().join("Applications"));
        touch(&own.join("oMLX.app/Contents/MacOS/oMLX"));
        let venv = own.join("venv/bin/omlx");
        touch(&venv);
        let found = detect_in(&own, &apps, None, &[]).unwrap();
        assert_eq!((found.source, found.path), ("didactum-venv", venv));

        let cli = apps.join("oMLX.app/Contents/MacOS/omlx-cli");
        touch(&cli);
        let found = detect_in(&own, &apps, None, &[]).unwrap();
        assert_eq!((found.source, found.path), ("applications", cli));
    }

    #[test]
    fn previews_are_recognised_without_matching_ordinary_words() {
        for tag in ["v0.9.0-rc1", "v0.9.0.rc2", "0.9.0rc1", "v0.9.0-dev", "0.9.0.dev3", "0.9.0a1", "0.9.0b2", "v1.0.0-beta"] {
            assert!(is_prerelease_tag(tag), "{tag}");
        }
        for tag in ["v0.8.5.1", "v0.8.5-source", "search-0.8.5", "v0.8.5-arm64", "v0.8.4"] {
            assert!(!is_prerelease_tag(tag), "{tag}");
        }
    }

    #[test]
    fn picks_a_wheel_this_mac_can_install_and_its_python() {
        fn pick<'a>(names: &[&'a str]) -> Option<(&'a str, String)> {
            names
                .iter()
                .filter_map(|n| Some((wheel_rank(n)?, *n)))
                .max_by_key(|((rank, _), _)| *rank)
                .map(|((_, python), n)| (n, python))
        }
        for (name, python) in [
            ("omlx-0.8.5-cp311-cp311-macosx_14_0_arm64.whl", "3.11"),
            ("omlx-0.8.5-cp312-cp312-macosx_15_0_universal2.whl", "3.12"),
            ("omlx-0.8.5-cp313-cp313-macosx_15_0_arm64.whl", "3.13"),
            ("omlx-0.8.5-py3-none-any.whl", "3.12"),
        ] {
            assert_eq!(pick(&[name]), Some((name, python.to_string())), "{name}");
        }
        assert_eq!(pick(&["omlx-0.8.5-cp312-cp312-macosx_15_0_x86_64.whl", "omlx-0.8.5.tar.gz"]), None);
        let all = [
            "omlx-0.8.5-py3-none-any.whl",
            "omlx-0.8.5-cp311-cp311-macosx_14_0_arm64.whl",
            "omlx-0.8.5-cp312-cp312-macosx_15_0_universal2.whl",
            "omlx-0.8.5-cp312-cp312-macosx_15_0_arm64.whl",
        ];
        assert_eq!(pick(&all).unwrap().0, all[3]);
    }

    #[test]
    fn releases_come_from_didactums_omlx_build() {
        let installer = OmlxInstaller::new("/nonexistent");
        assert!(installer.release_url.starts_with("https://api.github.com/repos/masterfasa/omlx/releases/latest"));
        assert!(installer.releases_list_url.starts_with("https://api.github.com/repos/masterfasa/omlx/releases?"));
    }

    #[test]
    fn picks_the_disk_image_for_this_macos() {
        let names = [
            "oMLX-0.8.4-macos15-sequoia.dmg",
            "oMLX-0.8.4-macos26-27.dmg",
        ];
        let pick = |major| {
            names
                .iter()
                .filter_map(|n| Some((dmg_rank(n, major)?, *n)))
                .max()
                .map(|(_, n)| n)
        };
        assert_eq!(pick(15), Some(names[0]));
        assert_eq!(pick(26), Some(names[1]));
        assert_eq!(pick(27), Some(names[1]));
        assert_eq!(pick(30), Some(names[1]));
        assert_eq!(pick(14), None);
    }
}
