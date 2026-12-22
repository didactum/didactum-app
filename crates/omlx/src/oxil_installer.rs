//! Install `oxil-server` from the `masterfasa/oxil` macOS arm64 release tarball: the binary
//! and, in a self-contained build, the `lib/` it loads MLX from (`@executable_path/lib`).

use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use protocol::OmlxUpdateInfo;

use crate::bundle::{clear_quarantine, run_bounded, swap_bundle_fast, DEFAULT_XATTR_CMD};
use crate::engine::{write_oxil_version, DetectedBinary, OXIL_RELEASES_URL, OXIL_VERSION_FILE};
use crate::error::{OmlxError, Result};
use crate::http::{self, Request};
use crate::installer::{
    byte_progress, compare_versions, emit, emit_error, executable, ProgressSink,
};
use crate::remote::{download_verified, fetch_json};

use crate::engine::OXIL_SERVER as SERVER;
const SUFFIX: &str = "-macos-arm64.tar.gz";
const LIB: &str = "lib";

#[derive(Debug, Clone)]
pub struct OxilInstaller {
    /// Receives `bin/oxil-server` and `bin/lib/`.
    pub base_dir: PathBuf,
    /// A GitHub "release" API URL.
    pub release_url: String,
    pub tar_cmd: PathBuf,
    pub xattr_cmd: PathBuf,
}

struct Tarball {
    name: String,
    url: String,
    size: u64,
    sha256: String,
    version: String,
}

/// A download that is verified, unpacked and known to load MLX here, but not yet active.
/// Its staging folder is removed when this is dropped.
#[derive(Debug)]
pub struct StagedOxil {
    staging: Staging,
    folder: PathBuf,
    version: String,
}

#[derive(Debug)]
struct Staging(PathBuf);

impl Drop for Staging {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(%error, "could not remove the OXIL staging folder");
            }
        }
    }
}

impl OxilInstaller {
    pub fn new(base_dir: impl Into<PathBuf>) -> Self {
        Self {
            base_dir: base_dir.into(),
            release_url: OXIL_RELEASES_URL.to_string(),
            tar_cmd: "/usr/bin/tar".into(),
            xattr_cmd: DEFAULT_XATTR_CMD.into(),
        }
    }

    /// Download, verify, unpack and activate the latest `oxil-server`. A build that cannot
    /// load its MLX library here is not activated.
    pub async fn install(&self, progress: ProgressSink) -> Result<DetectedBinary> {
        let result = match self.stage(&progress).await {
            Ok(staged) => self.activate(staged),
            Err(error) => Err(error),
        };
        match &result {
            Ok(_) => emit(&progress, "done", "OXIL is installed", None),
            Err(error) => emit_error(&progress, error),
        }
        result
    }

    /// Everything short of touching the installed server, so it can keep running meanwhile.
    pub async fn stage(&self, progress: &ProgressSink) -> Result<StagedOxil> {
        let staging = Staging(
            self.base_dir
                .join(format!(".oxil.new-{:08x}", rand::random::<u32>())),
        );
        emit(
            progress,
            "resolving",
            "Finding the latest OXIL release",
            None,
        );
        let tarball = self.tarball().await?;
        let unpacked = staging.0.join("unpacked");
        std::fs::create_dir_all(&unpacked).map_err(OmlxError::io("create staging folder"))?;

        let archive = staging.0.join(&tarball.name);
        let message = format!("Downloading {}", tarball.name);
        let on_bytes = byte_progress(progress.clone(), "downloading", message, tarball.size);
        download_verified(
            &tarball.url,
            &archive,
            Some(tarball.size),
            &tarball.sha256,
            false,
            &on_bytes,
        )
        .await?;

        emit(progress, "copying", "Unpacking OXIL", None);
        self.inspect(&archive).await?;
        run_bounded(
            &self.tar_cmd,
            &[
                "-xzf".as_ref(),
                archive.as_os_str(),
                "-C".as_ref(),
                unpacked.as_os_str(),
            ],
            Duration::from_secs(300),
        )
        .await?;
        let folder = tarball.name.trim_end_matches(".tar.gz");
        let refused = |what: &str| OmlxError::Unavailable(format!("the release has {what}"));
        let missing = || refused(&format!("no {folder}/{SERVER}"));
        let folder_path = unpacked.join(folder);
        let server = folder_path.join(SERVER);
        if !contained(&unpacked, &server) || executable(server.clone()).is_none() {
            return Err(missing());
        }
        let libs = library_files(&unpacked, &folder_path.join(LIB)).ok_or_else(|| {
            refused(&format!(
                "something other than plain files in {folder}/{LIB}"
            ))
        })?;
        for file in std::iter::once(&server).chain(&libs) {
            if let Err(error) = clear_quarantine(&self.xattr_cmd, file).await {
                tracing::warn!(%error, "could not clear the quarantine attribute");
            }
        }
        run_bounded(&server, &["--check-mlx".as_ref()], Duration::from_secs(30)).await?;
        Ok(StagedOxil {
            folder: folder_path,
            version: tarball.version,
            staging,
        })
    }

    /// Swap the staged binary and libraries in together: if either cannot move, both stay
    /// as they were. The replaced pair is kept as `.oxil-server.prev` and `.lib.prev`.
    pub fn activate(&self, staged: StagedOxil) -> Result<DetectedBinary> {
        let io = || OmlxError::io("install oxil-server");
        let bin = self.base_dir.join("bin");
        std::fs::create_dir_all(&bin).map_err(OmlxError::io("create install folder"))?;
        let path = bin.join(SERVER);
        let (lib, lib_backup) = (bin.join(LIB), bin.join(".lib.prev"));
        // Older libraries never belong beside the binary backup made below.
        let retired = staged.staging.0.join("retired-lib");
        ignore_missing(std::fs::rename(&lib_backup, &retired)).map_err(io())?;

        let new_lib = staged.folder.join(LIB);
        let had_lib = lib.symlink_metadata().is_ok();
        if had_lib {
            if let Err(error) = std::fs::rename(&lib, &lib_backup) {
                // The staging folder is about to be deleted with `retired` in it.
                let _ = std::fs::rename(&retired, &lib_backup);
                return Err(io()(error));
            }
        }
        let restore_lib = || {
            let _ = std::fs::rename(&lib, &new_lib);
            if had_lib {
                if let Err(error) = std::fs::rename(&lib_backup, &lib) {
                    tracing::error!(%error, "could not restore the previous OXIL libraries");
                }
            }
            // The older backup pair stays a pair too.
            let _ = std::fs::rename(&retired, &lib_backup);
        };
        if new_lib.is_dir() {
            if let Err(error) = std::fs::rename(&new_lib, &lib) {
                restore_lib();
                return Err(io()(error));
            }
        }
        let stale = swap_bundle_fast(
            &staged.folder.join(SERVER),
            &path,
            &bin.join(".oxil-server.prev"),
        )
        .map_err(|error| {
            restore_lib();
            io()(error)
        })?;
        if let Some(stale) = stale {
            if let Err(error) = std::fs::remove_file(&stale) {
                tracing::warn!(%error, "could not remove the previous OXIL backup");
            }
        }
        // `--version` does not tell two builds of one version apart; the release tag does.
        if let Err(error) = write_oxil_version(&path, &staged.version) {
            tracing::warn!(%error, "could not record the OXIL version");
            let _ = std::fs::remove_file(bin.join(OXIL_VERSION_FILE));
        }
        Ok(DetectedBinary {
            path,
            source: "oxil-managed",
        })
    }

    /// Manual-only check for a newer OXIL release.
    pub async fn check_update(
        &self,
        current_version: Option<&str>,
        managed_by_didactum: bool,
    ) -> Result<OmlxUpdateInfo> {
        let release = fetch_json(&self.release_url, false).await?;
        let text = |key: &str| {
            release[key]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let installed_version = current_version.map(bare_version).filter(|s| !s.is_empty());
        let latest_version = text("tag_name").map(|tag| bare_version(&tag));
        let update_available = matches!(
            (&installed_version, &latest_version),
            (Some(current), Some(latest))
                if compare_versions(latest, current) == std::cmp::Ordering::Greater
        );
        Ok(OmlxUpdateInfo {
            installed_version,
            latest_version,
            update_available,
            release_url: text("html_url"),
            release_notes: text("body"),
            managed_by_didactum,
        })
    }

    /// Refuse, before unpacking, any member that could write or point outside the folder:
    /// absolute paths, `..`, and anything but plain files and folders (so no links).
    async fn inspect(&self, archive: &Path) -> Result<()> {
        let list = |flags: &'static str| async move {
            let args = [flags.as_ref(), archive.as_os_str()];
            run_bounded(&self.tar_cmd, &args, Duration::from_secs(300)).await
        };
        let escapes = |name: &str| {
            Path::new(name)
                .components()
                .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
        };
        let outside = list("-tzf").await?.lines().any(escapes);
        let special = list("-tvzf")
            .await?
            .lines()
            .any(|line| !line.starts_with(['-', 'd']));
        if outside || special {
            return Err(OmlxError::Integrity(
                "the release archive holds a link or a path outside its folder".into(),
            ));
        }
        Ok(())
    }

    /// The arm64 tarball and its digest, from GitHub or the `.sha256` file beside it.
    /// An asset with neither is refused.
    async fn tarball(&self) -> Result<Tarball> {
        let release = fetch_json(&self.release_url, false).await?;
        let assets = release["assets"].as_array().cloned().unwrap_or_default();
        let asset = assets
            .iter()
            .find(|a| {
                a["name"].as_str().is_some_and(|n| {
                    n.starts_with("oxil-") && n.ends_with(SUFFIX) && !n.contains('/')
                })
            })
            .ok_or_else(|| {
                OmlxError::NotFound("the OXIL release has no macOS arm64 tarball".into())
            })?;
        let text = |key: &str| asset[key].as_str().unwrap_or_default().to_string();
        let name = text("name");
        let size = asset["size"]
            .as_u64()
            .ok_or_else(|| OmlxError::Integrity(format!("{name} has no published size")))?;
        let sha256 = match asset["digest"]
            .as_str()
            .and_then(|d| d.strip_prefix("sha256:"))
        {
            Some(digest) => digest.to_string(),
            None => sidecar_digest(&assets, &name).await?,
        };
        let version = release["tag_name"]
            .as_str()
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .unwrap_or_else(|| name.trim_start_matches("oxil-").trim_end_matches(SUFFIX));
        Ok(Tarball {
            version: bare_version(version),
            url: text("browser_download_url"),
            name,
            size,
            sha256,
        })
    }
}

/// A version without its `v`, keeping any build suffix (`0.2.3-build.1`).
fn bare_version(tag: &str) -> String {
    tag.trim().trim_start_matches(['v', 'V']).to_string()
}

fn ignore_missing(result: std::io::Result<()>) -> std::io::Result<()> {
    match result {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Whether `file` is a real file in a real folder inside `unpacked`, with no link on the way.
fn contained(unpacked: &Path, file: &Path) -> bool {
    let inside = || {
        Some(
            file.canonicalize()
                .ok()?
                .starts_with(unpacked.canonicalize().ok()?),
        )
    };
    file.parent()
        .is_some_and(|dir| std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()))
        && std::fs::symlink_metadata(file).is_ok_and(|m| m.is_file())
        && inside() == Some(true)
}

/// The files of the release's `lib/`, empty when it has none. `None` when `lib` is not a
/// real folder or holds anything but contained plain files.
fn library_files(unpacked: &Path, lib: &Path) -> Option<Vec<PathBuf>> {
    match std::fs::symlink_metadata(lib) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(Vec::new()),
        Ok(m) if m.is_dir() => {}
        _ => return None,
    }
    std::fs::read_dir(lib)
        .ok()?
        .map(|entry| {
            let file = entry.ok()?.path();
            contained(unpacked, &file).then_some(file)
        })
        .collect()
}

/// The digest in the `<name>.sha256` asset (`shasum` format).
async fn sidecar_digest(assets: &[serde_json::Value], name: &str) -> Result<String> {
    let missing = || OmlxError::Integrity(format!("{name} has no published SHA-256"));
    let wanted = format!("{name}.sha256");
    let url = assets
        .iter()
        .find(|a| a["name"] == wanted.as_str())
        .and_then(|a| a["browser_download_url"].as_str())
        .ok_or_else(missing)?;
    let mut response = http::send(Request::get(url)).await?;
    if !response.status.is_success() {
        return Err(OmlxError::Unavailable(format!(
            "checksum download failed with HTTP {}",
            response.status.as_u16()
        )));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        body.extend_from_slice(&chunk);
        if body.len() > 4096 {
            return Err(missing());
        }
    }
    String::from_utf8_lossy(&body)
        .split_whitespace()
        .next()
        .filter(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
        .ok_or_else(missing)
}
