//! Install `oxil-server` from the `masterfasa/oxil` macOS arm64 release tarball.

use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use crate::bundle::{clear_quarantine, run_bounded, swap_bundle_fast, DEFAULT_XATTR_CMD};
use crate::engine::{DetectedBinary, OXIL_RELEASES_URL};
use crate::error::{OmlxError, Result};
use crate::http::{self, Request};
use crate::installer::{byte_progress, emit, emit_error, executable, ProgressSink};
use crate::remote::{download_verified, fetch_json};

use crate::engine::OXIL_SERVER as SERVER;
const SUFFIX: &str = "-macos-arm64.tar.gz";

#[derive(Debug, Clone)]
pub struct OxilInstaller {
    /// Receives `bin/oxil-server`.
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

    /// Download, verify, unpack and atomically activate the latest `oxil-server`. A build
    /// that cannot load its MLX library here is not activated.
    pub async fn install(&self, progress: ProgressSink) -> Result<DetectedBinary> {
        let staging = self
            .base_dir
            .join(format!(".oxil.new-{:08x}", rand::random::<u32>()));
        let result = self.install_into(&staging, &progress).await;
        if let Err(error) = std::fs::remove_dir_all(&staging) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(%error, "could not remove the OXIL staging folder");
            }
        }
        match &result {
            Ok(_) => emit(&progress, "done", "OXIL is installed", None),
            Err(error) => emit_error(&progress, error),
        }
        result
    }

    async fn install_into(
        &self,
        staging: &Path,
        progress: &ProgressSink,
    ) -> Result<DetectedBinary> {
        emit(
            progress,
            "resolving",
            "Finding the latest OXIL release",
            None,
        );
        let tarball = self.tarball().await?;
        let unpacked = staging.join("unpacked");
        std::fs::create_dir_all(&unpacked).map_err(OmlxError::io("create staging folder"))?;

        let archive = staging.join(&tarball.name);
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
        let staged = unpacked.join(folder).join(SERVER);
        if !contained(&unpacked, folder) || executable(staged.clone()).is_none() {
            return Err(OmlxError::Unavailable(format!(
                "the release has no {folder}/{SERVER}"
            )));
        }
        if let Err(error) = clear_quarantine(&self.xattr_cmd, &staged).await {
            tracing::warn!(%error, "could not clear the quarantine attribute");
        }
        run_bounded(&staged, &["--check-mlx".as_ref()], Duration::from_secs(30)).await?;

        let bin = self.base_dir.join("bin");
        std::fs::create_dir_all(&bin).map_err(OmlxError::io("create install folder"))?;
        let path = bin.join(SERVER);
        let stale = swap_bundle_fast(&staged, &path, &bin.join(".oxil-server.prev"))
            .map_err(OmlxError::io("install oxil-server"))?;
        if let Some(stale) = stale {
            if let Err(error) = std::fs::remove_file(&stale) {
                tracing::warn!(%error, "could not remove the previous OXIL backup");
            }
        }
        Ok(DetectedBinary {
            path,
            source: "oxil-managed",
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
        Ok(Tarball {
            url: text("browser_download_url"),
            name,
            size,
            sha256,
        })
    }
}

/// Whether `unpacked/folder/oxil-server` is a real file inside a real folder, with no link
/// on the way.
fn contained(unpacked: &Path, folder: &str) -> bool {
    let dir = unpacked.join(folder);
    let staged = dir.join(SERVER);
    let inside = || {
        Some(
            staged
                .canonicalize()
                .ok()?
                .starts_with(unpacked.canonicalize().ok()?),
        )
    };
    std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir())
        && std::fs::symlink_metadata(&staged).is_ok_and(|m| m.is_file())
        && inside() == Some(true)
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
