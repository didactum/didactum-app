//! Frees the disk space of engine installs Didactum no longer runs.
//!
//! Only the exact names below are touched, only inside Didactum's own engine folder, and a
//! symlink is unlinked, never followed. Models, the panel, logs and anything unknown stay.

use std::fs;
use std::io;
use std::path::Path;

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

#[cfg(test)]
#[path = "cleanup_tests.rs"]
mod tests;
