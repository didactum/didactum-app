//! Frees the disk space of engine installs Didactum no longer runs.
//!
//! Only the exact names below are touched, only inside Didactum's own engine folder, and a
//! symlink is unlinked, never followed. Models, the panel, logs and anything unknown stay.

use std::fs;
use std::io;
use std::path::{Component, Path};

use crate::catalog;
use crate::error::{LocalEngineError, Result};

/// Entries of the engine folder.
const LEGACY_ENTRIES: [&str; 4] = ["oMLX.app", "venv", "downloads", "cache"];
/// Interrupted installs and updates of the app above.
const LEGACY_PREFIXES: [&str; 2] = [".oMLX.app.new", ".oMLX.app.old"];
/// Entries of its `bin/`, which also holds the current engine.
const LEGACY_BINARIES: [&str; 3] = ["oxil-server", "oxil", "oxil-bench"];
const LEGACY_BINARY_PREFIX: &str = ".oxil";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LegacyCleanupReport {
    pub removed_entries: usize,
    /// File bytes removed, by length.
    pub reclaimed_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCleanupReport {
    pub removed_count: usize,
    pub reclaimed_bytes: u64,
}

/// Remove the legacy installs under `base_dir`. A missing or busy entry is skipped.
pub fn reclaim_legacy_engines(base_dir: &Path) -> LegacyCleanupReport {
    let mut report = LegacyCleanupReport::default();
    // Never traverse a linked engine folder: its contents live outside Didactum's own directory.
    if !fs::symlink_metadata(base_dir).is_ok_and(|m| m.is_dir()) {
        return report;
    }
    sweep(base_dir, &mut report, |name| {
        LEGACY_ENTRIES.contains(&name) || LEGACY_PREFIXES.iter().any(|p| name.starts_with(p))
    });
    let bin = base_dir.join("bin");
    // A linked `bin` leads outside the engine folder.
    if fs::symlink_metadata(&bin).is_ok_and(|m| m.is_dir()) {
        sweep(&bin, &mut report, |name| {
            LEGACY_BINARIES.contains(&name) || name.starts_with(LEGACY_BINARY_PREFIX)
        });
    }
    report
}

fn sweep(dir: &Path, report: &mut LegacyCleanupReport, legacy: impl Fn(&str) -> bool) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_str().is_some_and(&legacy) {
            remove(&entry.path(), report);
        }
    }
}

fn remove(path: &Path, report: &mut LegacyCleanupReport) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    let bytes = size_of(path);
    // `remove_dir_all` unlinks the symlinks it meets rather than following them.
    let removed = if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    match removed {
        Ok(()) => {
            report.removed_entries += 1;
            report.reclaimed_bytes += bytes;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(%error, path = %path.display(), "could not remove legacy files")
        }
    }
}

/// The bytes of the files at `path`; links count nothing.
fn size_of(path: &Path) -> u64 {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => meta.len(),
        Ok(meta) if meta.is_dir() => fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| size_of(&entry.path()))
            .sum(),
        _ => 0,
    }
}

/// Remove one locally installed model inside `models_dir`, pruning its empty `owner/` parent
/// folder if applicable. Never traverses outside `models_dir` and never follows symlinks.
pub fn delete_local_model(models_dir: &Path, model_id: &str) -> Result<ModelCleanupReport> {
    let trimmed = model_id.trim();
    validate_model_id_for_delete(trimmed)?;
    // Never follow a symlinked models directory.
    if !fs::symlink_metadata(models_dir).is_ok_and(|m| m.is_dir()) {
        return Err(LocalEngineError::NotFound(format!(
            "model '{trimmed}' is not installed locally"
        )));
    }
    let installed = catalog::scan_models_dir(models_dir);
    let matched = installed
        .iter()
        .find(|m| m.relative.eq_ignore_ascii_case(trimmed))
        .or_else(|| installed.iter().find(|m| m.id.eq_ignore_ascii_case(trimmed)))
        .ok_or_else(|| {
            LocalEngineError::NotFound(format!("model '{trimmed}' is not installed locally"))
        })?;

    if !has_real_ancestors_within(models_dir, &matched.path) {
        return Err(LocalEngineError::NotFound(format!(
            "model '{trimmed}' is not installed locally"
        )));
    }

    let reclaimed_bytes = remove_model_entry(models_dir, &matched.path)?;
    Ok(ModelCleanupReport {
        removed_count: 1,
        reclaimed_bytes,
    })
}

/// Remove every locally installed model inside `models_dir`, prune empty `owner/` subfolders,
/// and remove any leftover partial `.downloads` directory.
pub fn delete_all_local_models(models_dir: &Path) -> Result<ModelCleanupReport> {
    let mut report = ModelCleanupReport::default();
    if !fs::symlink_metadata(models_dir).is_ok_and(|m| m.is_dir()) {
        return Ok(report);
    }
    for model in catalog::scan_models_dir(models_dir) {
        if !has_real_ancestors_within(models_dir, &model.path) {
            continue;
        }
        match remove_model_entry(models_dir, &model.path) {
            Ok(bytes) => {
                report.removed_count += 1;
                report.reclaimed_bytes += bytes;
            }
            Err(LocalEngineError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
    }

    let downloads = models_dir.join(".downloads");
    if let Ok(meta) = fs::symlink_metadata(&downloads) {
        let bytes = size_of(&downloads);
        let res = if meta.is_dir() {
            fs::remove_dir_all(&downloads)
        } else {
            fs::remove_file(&downloads)
        };
        match res {
            Ok(()) => report.reclaimed_bytes += bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(LocalEngineError::io("remove partial downloads")(error)),
        }
    }

    Ok(report)
}

fn validate_model_id_for_delete(model_id: &str) -> Result<()> {
    if model_id.is_empty()
        || model_id.contains('\\')
        || model_id.contains('\0')
        || model_id.starts_with('/')
        || model_id.ends_with('/')
    {
        return Err(LocalEngineError::InvalidInput(format!(
            "invalid model id '{model_id}'"
        )));
    }
    let parts: Vec<&str> = model_id.split('/').collect();
    if parts.len() > 2
        || parts.iter().any(|p| p.is_empty() || p.starts_with('.'))
        || !Path::new(model_id)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(LocalEngineError::InvalidInput(format!(
            "invalid model id '{model_id}'"
        )));
    }
    Ok(())
}

/// Ensures `target` sits 1 or 2 levels under `models_dir` with no symlinked intermediate folder.
fn has_real_ancestors_within(models_dir: &Path, target: &Path) -> bool {
    let Ok(rel) = target.strip_prefix(models_dir) else {
        return false;
    };
    let comps: Vec<_> = rel.components().collect();
    if comps.is_empty()
        || comps.len() > 2
        || !comps.iter().all(|c| matches!(c, Component::Normal(_)))
    {
        return false;
    }
    if comps.len() == 2 {
        let Some(parent) = target.parent() else {
            return false;
        };
        if !fs::symlink_metadata(parent).is_ok_and(|m| m.is_dir()) {
            return false;
        }
    }
    true
}

/// Unlinks a symlinked model entry or removes a real model directory, then prunes an empty
/// `owner/` parent inside `models_dir`.
fn remove_model_entry(models_dir: &Path, target: &Path) -> Result<u64> {
    let meta = match fs::symlink_metadata(target) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(LocalEngineError::NotFound(format!(
                "model path '{}' no longer exists",
                target.display()
            )));
        }
        Err(error) => return Err(LocalEngineError::io("inspect model folder")(error)),
    };
    let bytes = if meta.file_type().is_symlink() {
        0
    } else {
        size_of(target)
    };
    let removed = if meta.file_type().is_symlink() || !meta.is_dir() {
        fs::remove_file(target)
    } else {
        fs::remove_dir_all(target)
    };
    removed.map_err(LocalEngineError::io("remove model folder"))?;

    if let Some(parent) = target.parent() {
        if parent != models_dir
            && parent.parent() == Some(models_dir)
            && fs::symlink_metadata(parent).is_ok_and(|m| m.is_dir())
        {
            let _ = fs::remove_dir(parent);
        }
    }
    Ok(bytes)
}

#[cfg(test)]
#[path = "cleanup_tests.rs"]
mod tests;
