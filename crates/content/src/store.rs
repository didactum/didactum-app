//! Anti-symlink blob store for explainer versions and student attachments.
//!
//! Layout:
//! - `<root>/explainers/<explainer_id>/v<version>/<rel_path>`
//! - `<root>/attachments/<attachment_id>/<filename>`
//!
//! The root is opened once and every later access walks down from that descriptor one
//! component at a time with `O_NOFOLLOW`, so no symlink inside the store is ever followed.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};

use protocol::constants::limits;
use protocol::sha256::sha256_hex;
use protocol::validation::is_safe_path;
use serde::Serialize;

use crate::error::ContentError;
use crate::fsat::{self, Kind};

/// Free space that must remain after a write.
pub const DEFAULT_KEEP_FREE_BYTES: u64 = 256 * 1024 * 1024;

const ID_MAX: usize = 128;
const NAME_MAX: usize = 255;
const STAGING_PREFIX: &str = ".tmp-";
const TRASH_PREFIX: &str = ".trash-";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredFile {
    pub path: String,
    pub byte_size: u64,
    pub sha256: String,
    pub content_type: String,
}

/// File metadata returned by [`BlobStore::list_explainer_files`] without reading payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListedFile {
    pub path: String,
    pub byte_size: u64,
    pub content_type: String,
}

/// Summary of a bounded [`BlobStore::prune_orphans`] pass.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PruneReport {
    pub inspected: usize,
    pub removed_attachments: usize,
    pub removed_leftovers: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredBlob {
    pub bytes: Vec<u8>,
    pub content_type: String,
    pub sha256: String,
    pub byte_size: u64,
}

#[derive(Debug)]
pub struct BlobStore {
    root_path: PathBuf,
    root: OwnedFd,
    /// Readers share it; swapping or removing a directory takes it exclusively.
    swap: RwLock<()>,
    keep_free: u64,
    /// Staging/trash names, attachment IDs held by an in-progress write, and where the previous
    /// bounded sweep stopped. Shared by every handle on the same root, so a sweep through a fresh
    /// handle (profile switch) sees the writes and resumes the rotation instead of restarting it.
    active: Arc<ActiveSets>,
}

#[derive(Debug, Default)]
struct ActiveSets {
    staging: Mutex<HashMap<String, usize>>,
    attachments: Mutex<HashMap<String, usize>>,
    /// Persisted in `<root>/.sweep-cursor` so a restart resumes too.
    cursors: Mutex<SweepCursors>,
}

const CURSOR_FILE: &str = ".sweep-cursor";
const CURSOR_TEMP: &str = ".sweep-cursor.new";

/// Line 1 attachments cursor, line 2 explainers cursor; an empty line is no cursor.
fn load_cursors(root: &Path) -> SweepCursors {
    let Ok(text) = std::fs::read_to_string(root.join(CURSOR_FILE)) else {
        return SweepCursors::default();
    };
    let mut lines = text.lines();
    let mut next = || {
        lines
            .next()
            .filter(|l| !l.is_empty())
            .and_then(|l| CString::new(l).ok())
    };
    let attachments = next();
    let explainers = next();
    SweepCursors {
        attachments,
        explainers,
    }
}

fn store_cursors(root: &Path, cursors: &SweepCursors) {
    let line = |c: &Option<CString>| c.as_ref().map(|c| c.to_string_lossy().into_owned());
    let text = format!(
        "{}\n{}\n",
        line(&cursors.attachments).unwrap_or_default(),
        line(&cursors.explainers).unwrap_or_default()
    );
    let temp = root.join(CURSOR_TEMP);
    // Best effort: a lost cursor only costs a rescan from the start.
    if std::fs::write(&temp, text).is_ok()
        && std::fs::rename(&temp, root.join(CURSOR_FILE)).is_err()
    {
        let _ = std::fs::remove_file(&temp);
    }
}

#[derive(Debug, Default)]
struct SweepCursors {
    attachments: Option<CString>,
    explainers: Option<CString>,
}

fn active_sets_for(root: &Path) -> Arc<ActiveSets> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Arc<ActiveSets>>>> = OnceLock::new();
    let key = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let loaded = load_cursors(root);
    let mut map = REGISTRY
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    map.entry(key)
        .or_insert_with(|| {
            Arc::new(ActiveSets {
                cursors: Mutex::new(loaded),
                ..ActiveSets::default()
            })
        })
        .clone()
}

impl BlobStore {
    /// Opens (creating if needed) a store. The root itself must not be a symlink.
    pub fn open(root: PathBuf) -> Result<Self, ContentError> {
        match std::fs::symlink_metadata(&root) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(ContentError::Forbidden("store root is a symlink".into()));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(ContentError::BadPath(
                    "store root is not a directory".into(),
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => std::fs::create_dir_all(&root)?,
            Err(e) => return Err(e.into()),
        }
        let fd = fsat::open_root(&root).map_err(|e| map_io(e, "store root"))?;
        let active = active_sets_for(&root);
        Ok(Self {
            root_path: root,
            root: fd,
            swap: RwLock::new(()),
            keep_free: DEFAULT_KEEP_FREE_BYTES,
            active,
        })
    }

    /// Overrides how many bytes must stay free after a write.
    pub fn with_keep_free(mut self, bytes: u64) -> Self {
        self.keep_free = bytes;
        self
    }

    pub fn root(&self) -> &Path {
        &self.root_path
    }

    pub fn content_type_for_path(path: &str) -> &'static str {
        content_type_for_path(path)
    }

    /// Writes a whole explainer version, all or nothing. An existing copy of the same
    /// version is replaced, so a retry after a crash cannot wedge on its own leftovers.
    pub fn write_explainer_files(
        &self,
        explainer_id: &str,
        version: i64,
        files: &[(String, Vec<u8>)],
    ) -> Result<Vec<StoredFile>, ContentError> {
        check_id(explainer_id)?;
        let version_name = version_dir(version)?;
        let total = check_file_set(files)?;
        self.ensure_free(total)?;

        let parent = self.descend(&["explainers", explainer_id], true)?;
        reject_symlink(parent.as_fd(), &version_name)?;

        let staging = temp_name(STAGING_PREFIX)?;
        let _staging_guard =
            ActiveKeyGuard::acquire(&self.active.staging, staging.to_string_lossy().into_owned());
        fsat::mkdir_at(parent.as_fd(), &staging).map_err(|e| map_io(e, "staging dir"))?;
        let written = self
            .fill_staging(parent.as_fd(), &staging, files)
            .and_then(|stored| {
                self.swap_in(parent.as_fd(), &staging, &version_name)?;
                Ok(stored)
            });
        if written.is_err() {
            let _ = remove_tree(parent.as_fd(), &staging);
        }
        written
    }

    pub fn read_explainer_file(
        &self,
        explainer_id: &str,
        version: i64,
        rel_path: &str,
    ) -> Result<StoredBlob, ContentError> {
        check_id(explainer_id)?;
        version_dir(version)?;
        check_rel(rel_path)?;

        let version_name = format!("v{version}");
        let mut parts = vec!["explainers", explainer_id, version_name.as_str()];
        parts.extend(rel_path.split('/'));
        self.read_blob(&parts, rel_path, limits::FILE_BYTES)
    }

    /// Every file of a version, sorted by path, read from directory/stat metadata only.
    pub fn list_explainer_files(
        &self,
        explainer_id: &str,
        version: i64,
    ) -> Result<Vec<ListedFile>, ContentError> {
        check_id(explainer_id)?;
        version_dir(version)?;
        let _guard = self.swap.read().unwrap_or_else(PoisonError::into_inner);
        let dir = self.descend(&["explainers", explainer_id, &format!("v{version}")], false)?;
        let mut out = Vec::new();
        list_into(dir.as_fd(), "", &mut out)?;
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    /// Moves every version of an explainer into `<root>/trash/explainers/<id>` so it can be restored.
    /// Moving an unknown one is not an error.
    pub fn trash_explainer(&self, explainer_id: &str) -> Result<(), ContentError> {
        self.move_entry(&["explainers"], &["trash", "explainers"], explainer_id)
    }

    /// Restores a trashed explainer from `<root>/trash/explainers/<id>` back to `<root>/explainers/<id>`.
    pub fn restore_explainer(&self, explainer_id: &str) -> Result<(), ContentError> {
        self.move_entry(&["trash", "explainers"], &["explainers"], explainer_id)
    }

    /// Permanently removes an explainer from both active storage and trash. Removing an unknown one is not an error.
    pub fn purge_explainer(&self, explainer_id: &str) -> Result<(), ContentError> {
        self.purge_entry(&[&["explainers"], &["trash", "explainers"]], explainer_id)
    }

    /// Permanently removes every version of an explainer. Removing an unknown one is not an error.
    pub fn delete_explainer(&self, explainer_id: &str) -> Result<(), ContentError> {
        self.purge_explainer(explainer_id)
    }

    /// Removes an attachment directory and all files inside it. Removing an unknown one is not an error.
    pub fn delete_attachment(&self, attachment_id: &str) -> Result<(), ContentError> {
        self.delete_bucket_entry("attachments", attachment_id)
    }

    fn delete_bucket_entry(&self, bucket: &str, id: &str) -> Result<(), ContentError> {
        check_id(id)?;
        let _guard = self.swap.write().unwrap_or_else(PoisonError::into_inner);
        let parent = match self.descend(&[bucket], false) {
            Ok(fd) => fd,
            Err(ContentError::NotFound(_)) => return Ok(()),
            Err(e) => return Err(e),
        };
        let name = fsat::cstring(id)?;
        match fsat::kind_at(parent.as_fd(), &name) {
            Ok(Kind::Symlink) => Err(ContentError::Forbidden(format!("symlink in store: {id}"))),
            Ok(_) => remove_tree(parent.as_fd(), &name).map_err(|e| map_io(e, id)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(map_io(e, id)),
        }
    }

    /// Prunes unreferenced attachment directories and `.tmp-*` / `.trash-*` leftovers, skipping
    /// in-flight operations. `attachments/` and `explainers/` each inspect at most `max_entries`
    /// top-level entries per pass and resume after where the previous pass stopped, so repeated
    /// passes cover every entry however large the library is. Leftovers inside an entry are
    /// checked as part of inspecting that entry and are not charged.
    pub fn prune_orphans(
        &self,
        referenced_attachment_ids: &HashSet<String>,
        in_flight_attachment_ids: &HashSet<String>,
        max_entries: usize,
    ) -> Result<PruneReport, ContentError> {
        let mut report = PruneReport::default();
        if max_entries == 0 {
            return Ok(report);
        }
        self.prune_leftover_temps_in_dir(self.root.as_fd(), &mut report);
        self.prune_attachments(
            referenced_attachment_ids,
            in_flight_attachment_ids,
            max_entries,
            &mut report,
        )?;
        self.prune_explainer_temps(max_entries, &mut report)?;
        Ok(report)
    }

    /// Entry names after `cursor` in sorted order, wrapping around, at most `max` of them.
    fn window(mut names: Vec<CString>, cursor: Option<&CString>, max: usize) -> Vec<CString> {
        names.sort();
        let start = cursor.map_or(0, |c| names.partition_point(|n| n <= c));
        names.rotate_left(start);
        names.truncate(max);
        names
    }

    fn prune_attachments(
        &self,
        referenced_attachment_ids: &HashSet<String>,
        in_flight_attachment_ids: &HashSet<String>,
        max_entries: usize,
        report: &mut PruneReport,
    ) -> Result<(), ContentError> {
        let parent = match self.descend(&["attachments"], false) {
            Ok(fd) => fd,
            Err(ContentError::NotFound(_)) => return Ok(()),
            Err(e) => return Err(e),
        };
        let entries = match fsat::read_dir(parent.as_fd()) {
            Ok(entries) => entries,
            Err(e) => return Err(map_io(e, "attachments")),
        };
        let mut cursors = self
            .active
            .cursors
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let window = Self::window(entries, cursors.attachments.as_ref(), max_entries);
        if let Some(last) = window.last() {
            cursors.attachments = Some(last.clone());
            store_cursors(&self.root_path, &cursors);
        }
        drop(cursors);
        for name in window {
            report.inspected += 1;
            let Ok(text) = name.to_str() else {
                continue;
            };
            if text == ".DS_Store" {
                continue;
            }
            if is_temp_name(text) {
                if !self.is_staging_active(text) && remove_tree(parent.as_fd(), &name).is_ok() {
                    report.removed_leftovers += 1;
                }
                continue;
            }
            if fsat::kind_at(parent.as_fd(), &name).ok() != Some(Kind::Dir) {
                continue;
            }
            if referenced_attachment_ids.contains(text)
                || in_flight_attachment_ids.contains(text)
                || self.is_attachment_active(text)
            {
                if let Ok(dir) = fsat::open_dir_at(parent.as_fd(), &name) {
                    self.prune_leftover_temps_in_dir(dir.as_fd(), report);
                }
            } else if remove_tree(parent.as_fd(), &name).is_ok() {
                report.removed_attachments += 1;
            }
        }
        Ok(())
    }

    fn prune_explainer_temps(
        &self,
        max_entries: usize,
        report: &mut PruneReport,
    ) -> Result<(), ContentError> {
        let parent = match self.descend(&["explainers"], false) {
            Ok(fd) => fd,
            Err(ContentError::NotFound(_)) => return Ok(()),
            Err(e) => return Err(e),
        };
        let entries = match fsat::read_dir(parent.as_fd()) {
            Ok(entries) => entries,
            Err(e) => return Err(map_io(e, "explainers")),
        };
        let mut cursors = self
            .active
            .cursors
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let window = Self::window(entries, cursors.explainers.as_ref(), max_entries);
        if let Some(last) = window.last() {
            cursors.explainers = Some(last.clone());
            store_cursors(&self.root_path, &cursors);
        }
        drop(cursors);
        for name in window {
            report.inspected += 1;
            let Ok(text) = name.to_str() else {
                continue;
            };
            if text == ".DS_Store" {
                continue;
            }
            if is_temp_name(text) {
                if !self.is_staging_active(text) && remove_tree(parent.as_fd(), &name).is_ok() {
                    report.removed_leftovers += 1;
                }
                continue;
            }
            let _guard = self.swap.read().unwrap_or_else(PoisonError::into_inner);
            if fsat::kind_at(parent.as_fd(), &name).ok() == Some(Kind::Dir) {
                if let Ok(dir) = fsat::open_dir_at(parent.as_fd(), &name) {
                    self.prune_leftover_temps_in_dir(dir.as_fd(), report);
                }
            }
        }
        Ok(())
    }

    fn prune_leftover_temps_in_dir(&self, dir: BorrowedFd<'_>, report: &mut PruneReport) {
        let Ok(entries) = fsat::read_dir(dir) else {
            return;
        };
        for name in entries {
            let Ok(text) = name.to_str() else {
                continue;
            };
            if is_temp_name(text)
                && !self.is_staging_active(text)
                && remove_tree(dir, &name).is_ok()
            {
                report.removed_leftovers += 1;
            }
        }
    }

    fn is_staging_active(&self, name: &str) -> bool {
        self.active
            .staging
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(name)
    }

    fn is_attachment_active(&self, id: &str) -> bool {
        self.active
            .attachments
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(id)
    }

    /// Moves an attachment into `<root>/trash/attachments/<id>` so it can be restored with its chat.
    pub fn trash_attachment(&self, attachment_id: &str) -> Result<(), ContentError> {
        self.move_entry(&["attachments"], &["trash", "attachments"], attachment_id)
    }

    /// Restores a trashed attachment back to `<root>/attachments/<id>`.
    pub fn restore_attachment(&self, attachment_id: &str) -> Result<(), ContentError> {
        self.move_entry(&["trash", "attachments"], &["attachments"], attachment_id)
    }

    /// Permanently removes an attachment from both active storage and trash.
    pub fn purge_attachment(&self, attachment_id: &str) -> Result<(), ContentError> {
        self.purge_entry(
            &[&["attachments"], &["trash", "attachments"]],
            attachment_id,
        )
    }

    pub fn write_attachment(
        &self,
        attachment_id: &str,
        filename: &str,
        bytes: &[u8],
    ) -> Result<StoredFile, ContentError> {
        check_id(attachment_id)?;
        check_filename(filename)?;
        let size = bytes.len() as u64;
        if size > limits::ATTACHMENT_BYTES {
            return Err(ContentError::TooLarge(format!(
                "attachment is {size} bytes (limit {})",
                limits::ATTACHMENT_BYTES
            )));
        }
        self.ensure_free(size)?;

        let _att_guard = ActiveKeyGuard::acquire(&self.active.attachments, attachment_id);
        let dir = self.descend(&["attachments", attachment_id], true)?;
        let target = fsat::cstring(filename)?;
        reject_symlink(dir.as_fd(), &target)?;

        let temp = temp_name(STAGING_PREFIX)?;
        let _temp_guard =
            ActiveKeyGuard::acquire(&self.active.staging, temp.to_string_lossy().into_owned());
        let result = write_new(dir.as_fd(), &temp, bytes)
            .and_then(|()| fsat::rename_at(dir.as_fd(), &temp, &target))
            .map_err(|e| map_io(e, filename));
        if let Err(e) = result {
            let _ = fsat::unlink_at(dir.as_fd(), &temp, false);
            return Err(e);
        }
        sync_dir(dir)?;
        Ok(stored_file(filename, bytes))
    }

    pub fn read_attachment(
        &self,
        attachment_id: &str,
        filename: &str,
    ) -> Result<StoredBlob, ContentError> {
        check_id(attachment_id)?;
        check_filename(filename)?;
        self.read_blob(
            &["attachments", attachment_id, filename],
            filename,
            limits::ATTACHMENT_BYTES,
        )
    }

    fn ensure_free(&self, incoming: u64) -> Result<(), ContentError> {
        let free = fsat::free_bytes(self.root.as_fd())?;
        if free < incoming.saturating_add(self.keep_free) {
            return Err(ContentError::StorageUnavailable(format!(
                "disk is nearly full: {free} bytes free"
            )));
        }
        Ok(())
    }

    fn descend(&self, parts: &[&str], create: bool) -> Result<OwnedFd, ContentError> {
        descend_from(self.root.as_fd(), parts, create)
    }

    fn move_entry(
        &self,
        from_parts: &[&str],
        to_parts: &[&str],
        id: &str,
    ) -> Result<(), ContentError> {
        check_id(id)?;
        let _guard = self.swap.write().unwrap_or_else(PoisonError::into_inner);
        let src_parent = match self.descend(from_parts, false) {
            Ok(fd) => fd,
            Err(ContentError::NotFound(_)) => return Ok(()),
            Err(e) => return Err(e),
        };
        let name = fsat::cstring(id)?;
        match fsat::kind_at(src_parent.as_fd(), &name) {
            Ok(Kind::Symlink) => {
                return Err(ContentError::Forbidden(format!("symlink in store: {id}")));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(map_io(e, id)),
        }
        let dst_parent = self.descend(to_parts, true)?;
        match fsat::kind_at(dst_parent.as_fd(), &name) {
            Ok(Kind::Symlink) => {
                return Err(ContentError::Forbidden(format!("symlink in store: {id}")));
            }
            Ok(_) => remove_tree(dst_parent.as_fd(), &name).map_err(|e| map_io(e, id))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(map_io(e, id)),
        }
        fsat::rename_between(src_parent.as_fd(), &name, dst_parent.as_fd(), &name)
            .map_err(|e| map_io(e, id))?;
        sync_dir(dst_parent)?;
        sync_dir(src_parent)?;
        Ok(())
    }

    fn purge_entry(&self, roots: &[&[&str]], id: &str) -> Result<(), ContentError> {
        check_id(id)?;
        let _guard = self.swap.write().unwrap_or_else(PoisonError::into_inner);
        let name = fsat::cstring(id)?;
        for parts in roots {
            let parent = match self.descend(parts, false) {
                Ok(fd) => fd,
                Err(ContentError::NotFound(_)) => continue,
                Err(e) => return Err(e),
            };
            match fsat::kind_at(parent.as_fd(), &name) {
                Ok(Kind::Symlink) => {
                    return Err(ContentError::Forbidden(format!("symlink in store: {id}")));
                }
                Ok(_) => remove_tree(parent.as_fd(), &name).map_err(|e| map_io(e, id))?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(map_io(e, id)),
            }
        }
        Ok(())
    }

    fn read_blob(
        &self,
        parts: &[&str],
        label: &str,
        limit: u64,
    ) -> Result<StoredBlob, ContentError> {
        let (file_name, dirs) = parts
            .split_last()
            .ok_or_else(|| ContentError::BadPath(label.into()))?;
        // The lock covers only the open: an open descriptor survives a later swap.
        let file = {
            let _guard = self.swap.read().unwrap_or_else(PoisonError::into_inner);
            let dir = self.descend(dirs, false)?;
            open_regular(dir.as_fd(), &fsat::cstring(file_name)?, label)?
        };
        let bytes = read_limited(file, label, limit)?;
        Ok(StoredBlob {
            content_type: content_type_for_path(label).to_string(),
            sha256: sha256_hex(&bytes),
            byte_size: bytes.len() as u64,
            bytes,
        })
    }

    fn fill_staging(
        &self,
        parent: BorrowedFd<'_>,
        staging: &CStr,
        files: &[(String, Vec<u8>)],
    ) -> Result<Vec<StoredFile>, ContentError> {
        let root = fsat::open_dir_at(parent, staging).map_err(|e| map_io(e, "staging dir"))?;
        let mut stored = Vec::with_capacity(files.len());
        for (path, bytes) in files {
            let mut parts: Vec<&str> = path.split('/').collect();
            let name = parts
                .pop()
                .ok_or_else(|| ContentError::BadPath(path.clone()))?;
            let dir = descend_from(root.as_fd(), &parts, true)?;
            write_new(dir.as_fd(), &fsat::cstring(name)?, bytes).map_err(|e| map_io(e, path))?;
            stored.push(stored_file(path, bytes));
        }
        sync_dir(root)?;
        Ok(stored)
    }

    fn swap_in(
        &self,
        parent: BorrowedFd<'_>,
        staging: &CStr,
        target: &CStr,
    ) -> Result<(), ContentError> {
        let _guard = self.swap.write().unwrap_or_else(PoisonError::into_inner);
        let trash = temp_name(TRASH_PREFIX)?;
        let _trash_guard =
            ActiveKeyGuard::acquire(&self.active.staging, trash.to_string_lossy().into_owned());
        let had_previous = match fsat::kind_at(parent, target) {
            Ok(Kind::Symlink) => {
                return Err(ContentError::Forbidden("symlink in store".into()));
            }
            Ok(_) => {
                fsat::rename_at(parent, target, &trash).map_err(|e| map_io(e, "old version"))?;
                true
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(map_io(e, "old version")),
        };
        if let Err(e) = fsat::rename_at(parent, staging, target) {
            if had_previous {
                let _ = fsat::rename_at(parent, &trash, target);
            }
            return Err(map_io(e, "publish version"));
        }
        if had_previous {
            if let Err(e) = remove_tree(parent, &trash) {
                tracing::warn!(error = %e, "could not remove a replaced explainer version");
            }
        }
        Ok(())
    }
}

pub fn content_type_for_path(path: &str) -> &'static str {
    protocol::constants::files::content_type(path)
}

fn check_id(id: &str) -> Result<(), ContentError> {
    if id.len() > ID_MAX || id.contains('/') || id.starts_with('.') || !is_safe_path(id) {
        return Err(ContentError::BadPath(format!("invalid id: {id:?}")));
    }
    Ok(())
}

fn check_rel(path: &str) -> Result<(), ContentError> {
    let reserved = |seg: &str| {
        seg.len() > NAME_MAX || seg.starts_with(STAGING_PREFIX) || seg.starts_with(TRASH_PREFIX)
    };
    if !is_safe_path(path) || path.split('/').any(reserved) {
        return Err(ContentError::BadPath(format!("invalid path: {path:?}")));
    }
    Ok(())
}

fn check_filename(name: &str) -> Result<(), ContentError> {
    if name.contains('/') {
        return Err(ContentError::BadPath(format!("invalid filename: {name:?}")));
    }
    check_rel(name)
}

fn version_dir(version: i64) -> Result<CString, ContentError> {
    if version < 1 {
        return Err(ContentError::BadPath(format!("invalid version: {version}")));
    }
    Ok(fsat::cstring(&format!("v{version}"))?)
}

fn check_file_set(files: &[(String, Vec<u8>)]) -> Result<u64, ContentError> {
    if files.is_empty() {
        return Err(ContentError::BadPath(
            "a version needs at least one file".into(),
        ));
    }
    if files.len() > limits::FILES_PER_EXPLAINER {
        return Err(ContentError::TooLarge(format!(
            "{} files (limit {})",
            files.len(),
            limits::FILES_PER_EXPLAINER
        )));
    }
    let mut total = 0u64;
    // Case-folded because the default macOS filesystem treats `A.html` and `a.html` as one.
    let mut seen = BTreeSet::new();
    for (path, bytes) in files {
        check_rel(path)?;
        let size = bytes.len() as u64;
        if size > limits::FILE_BYTES {
            return Err(ContentError::TooLarge(format!("{path} is {size} bytes")));
        }
        total = total.saturating_add(size);
        if !seen.insert(path.to_lowercase()) {
            return Err(ContentError::BadPath(format!("duplicate path: {path}")));
        }
    }
    for (path, _) in files {
        let folded = path.to_lowercase();
        if folded
            .match_indices('/')
            .any(|(i, _)| seen.contains(&folded[..i]))
        {
            return Err(ContentError::BadPath(format!(
                "{path} is inside another file"
            )));
        }
    }
    if total > limits::VERSION_BYTES {
        return Err(ContentError::TooLarge(format!(
            "version is {total} bytes (limit {})",
            limits::VERSION_BYTES
        )));
    }
    Ok(total)
}

fn map_io(err: io::Error, what: &str) -> ContentError {
    match err.raw_os_error() {
        Some(libc::ENOENT) => ContentError::NotFound(what.to_string()),
        Some(libc::ELOOP) => ContentError::Forbidden(format!("symlink in store: {what}")),
        Some(libc::ENOTDIR | libc::EISDIR | libc::EEXIST | libc::ENAMETOOLONG) => {
            ContentError::BadPath(what.to_string())
        }
        Some(libc::ENOSPC | libc::EDQUOT) => {
            ContentError::StorageUnavailable("disk is full".into())
        }
        _ => ContentError::Io(err),
    }
}

fn descend_from(
    start: BorrowedFd<'_>,
    parts: &[&str],
    create: bool,
) -> Result<OwnedFd, ContentError> {
    let mut current = start.try_clone_to_owned()?;
    for part in parts {
        let name = fsat::cstring(part)?;
        if create {
            match fsat::mkdir_at(current.as_fd(), &name) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(map_io(e, part)),
            }
        }
        match fsat::kind_at(current.as_fd(), &name).map_err(|e| map_io(e, part))? {
            Kind::Dir => {}
            Kind::Symlink => {
                return Err(ContentError::Forbidden(format!("symlink in store: {part}")));
            }
            Kind::File | Kind::Other => return Err(ContentError::NotFound(part.to_string())),
        }
        current = fsat::open_dir_at(current.as_fd(), &name).map_err(|e| map_io(e, part))?;
    }
    Ok(current)
}

fn reject_symlink(dir: BorrowedFd<'_>, name: &CStr) -> Result<(), ContentError> {
    match fsat::kind_at(dir, name) {
        Ok(Kind::Symlink) => Err(ContentError::Forbidden(format!(
            "symlink in store: {}",
            name.to_string_lossy()
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(map_io(e, &name.to_string_lossy())),
    }
}

fn open_regular(dir: BorrowedFd<'_>, name: &CStr, label: &str) -> Result<File, ContentError> {
    match fsat::kind_at(dir, name).map_err(|e| map_io(e, label))? {
        Kind::File => {}
        Kind::Symlink => {
            return Err(ContentError::Forbidden(format!(
                "symlink in store: {label}"
            )));
        }
        Kind::Dir | Kind::Other => return Err(ContentError::NotFound(label.to_string())),
    }
    let file = fsat::open_read_at(dir, name).map_err(|e| map_io(e, label))?;
    if !file.metadata()?.is_file() {
        return Err(ContentError::NotFound(label.to_string()));
    }
    Ok(file)
}

fn read_limited(file: File, label: &str, limit: u64) -> Result<Vec<u8>, ContentError> {
    let size = file.metadata()?.len();
    let too_large = || ContentError::TooLarge(format!("{label} exceeds {limit} bytes"));
    if size > limit {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(too_large());
    }
    Ok(bytes)
}

fn write_new(dir: BorrowedFd<'_>, name: &CStr, bytes: &[u8]) -> io::Result<()> {
    let mut file = fsat::create_new_at(dir, name)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn sync_dir(dir: OwnedFd) -> Result<(), ContentError> {
    File::from(dir).sync_all()?;
    Ok(())
}

fn temp_name(prefix: &str) -> Result<CString, ContentError> {
    Ok(fsat::cstring(&format!(
        "{prefix}{}",
        uuid::Uuid::new_v4().simple()
    ))?)
}

/// Depth-first removal. Symlinks are unlinked, never followed.
fn remove_tree(parent: BorrowedFd<'_>, name: &CStr) -> io::Result<()> {
    if fsat::kind_at(parent, name)? != Kind::Dir {
        return fsat::unlink_at(parent, name, false);
    }
    let dir = fsat::open_dir_at(parent, name)?;
    for child in fsat::read_dir(dir.as_fd())? {
        remove_tree(dir.as_fd(), &child)?;
    }
    fsat::unlink_at(parent, name, true)
}

struct ActiveKeyGuard<'a> {
    map: &'a Mutex<HashMap<String, usize>>,
    key: String,
}

impl<'a> ActiveKeyGuard<'a> {
    fn acquire(map: &'a Mutex<HashMap<String, usize>>, key: impl Into<String>) -> Self {
        let key = key.into();
        let mut guard = map.lock().unwrap_or_else(PoisonError::into_inner);
        *guard.entry(key.clone()).or_insert(0) += 1;
        Self { map, key }
    }
}

impl Drop for ActiveKeyGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = guard.get_mut(&self.key) {
            if *count <= 1 {
                guard.remove(&self.key);
            } else {
                *count -= 1;
            }
        }
    }
}

fn is_temp_name(name: &str) -> bool {
    name.starts_with(STAGING_PREFIX) || name.starts_with(TRASH_PREFIX)
}

fn list_into(
    dir: BorrowedFd<'_>,
    prefix: &str,
    out: &mut Vec<ListedFile>,
) -> Result<(), ContentError> {
    for name in fsat::read_dir(dir)? {
        let text = name
            .to_str()
            .map_err(|_| ContentError::BadPath("non-UTF-8 name in store".into()))?;
        if prefix.is_empty() && (text == CURSOR_FILE || text == CURSOR_TEMP) {
            continue;
        }
        let path = format!("{prefix}{text}");
        let stat = fsat::stat_at(dir, &name).map_err(|e| map_io(e, &path))?;
        match stat.kind {
            Kind::Dir => {
                let child = fsat::open_dir_at(dir, &name).map_err(|e| map_io(e, &path))?;
                list_into(child.as_fd(), &format!("{path}/"), out)?;
            }
            Kind::Symlink => {
                return Err(ContentError::Forbidden(format!("symlink in store: {path}")));
            }
            // Finder drops these into any folder the user browses.
            Kind::File if text == ".DS_Store" => {}
            Kind::File => {
                out.push(ListedFile {
                    content_type: content_type_for_path(&path).to_string(),
                    path,
                    byte_size: stat.size,
                });
            }
            Kind::Other => {}
        }
    }
    Ok(())
}

fn stored_file(path: &str, bytes: &[u8]) -> StoredFile {
    StoredFile {
        path: path.to_string(),
        byte_size: bytes.len() as u64,
        sha256: sha256_hex(bytes),
        content_type: content_type_for_path(path).to_string(),
    }
}

/// The store the content server reads from, swappable while it runs.
#[derive(Debug)]
pub struct StoreSlot {
    current: RwLock<Arc<BlobStore>>,
}

impl StoreSlot {
    pub fn new(store: Arc<BlobStore>) -> Self {
        Self {
            current: RwLock::new(store),
        }
    }

    pub fn get(&self) -> Arc<BlobStore> {
        Arc::clone(&self.current.read().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn replace(&self, store: Arc<BlobStore>) {
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = store;
    }
}
