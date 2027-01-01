//! The one folder a task may touch.
//!
//! Every path is relative to the folder and is checked twice: by its words (no `..`, nothing
//! absolute, nothing hidden) and by where it really leads once links are followed. Opening then
//! refuses any link on the way, so a folder that changes between the check and the open still
//! cannot lead outside.

use std::collections::HashSet;
use std::ffi::{CString, OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Serialize;
use sha2::{Digest, Sha256};

/// Folders of tools, never of the person's own work.
const IGNORED: [&str; 9] =
    ["node_modules", "target", "__pycache__", "venv", "Pods", "DerivedData", "bower_components", "vendor", "dist"];
const MAX_ENTRIES: usize = 2_000;
const MAX_DEPTH: usize = 12;
/// Most of one text file the model is shown.
pub const MAX_TEXT_BYTES: usize = 48 * 1024;
/// A document larger than this is not opened.
const MAX_DOCUMENT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_DOCUMENT_PAGES: u32 = 40;
const DOCUMENTS: [&str; 3] = ["pdf", "docx", "pptx"];

#[cfg(target_os = "macos")]
const NO_LINKS: i32 = libc::O_NOFOLLOW_ANY;
#[cfg(not(target_os = "macos"))]
const NO_LINKS: i32 = libc::O_NOFOLLOW;

#[allow(unsafe_code)]
mod unix_at {
    use super::*;

    fn c_name(name: &OsStr) -> Result<CString, Refused> {
        let bytes = name.as_bytes();
        if bytes.is_empty() || bytes.contains(&b'/') {
            return Err(Refused::Outside);
        }
        CString::new(bytes).map_err(|_| Refused::Outside)
    }

    fn c_path(path: &Path) -> Result<CString, Refused> {
        CString::new(path.as_os_str().as_bytes()).map_err(|_| Refused::Outside)
    }

    fn map_open_err(err: std::io::Error) -> Refused {
        match err.raw_os_error() {
            Some(libc::ENOENT) => Refused::Missing,
            Some(libc::ELOOP) => Refused::Outside,
            Some(libc::ENOTDIR) => Refused::Exists,
            _ => Refused::Failed,
        }
    }

    pub(super) fn open_dir(path: &Path) -> Result<OwnedFd, Refused> {
        let c = c_path(path)?;
        // SAFETY: `c` is a valid NUL-terminated path and `O_RDONLY | O_DIRECTORY` takes no mode arg.
        let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | NO_LINKS | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(map_open_err(std::io::Error::last_os_error()));
        }
        // SAFETY: `fd` was just returned by `open` and is owned exclusively here.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    pub(super) fn open_dir_at(parent: BorrowedFd<'_>, name: &OsStr) -> Result<OwnedFd, Refused> {
        let c = c_name(name)?;
        // SAFETY: `parent` is a live directory fd and `c` is a valid single-component C string.
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | NO_LINKS | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(map_open_err(std::io::Error::last_os_error()));
        }
        // SAFETY: `fd` was just returned by `openat` and is owned exclusively here.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    pub(super) fn open_file_at(
        parent: BorrowedFd<'_>,
        name: &OsStr,
        flags: i32,
        mode: libc::c_uint,
    ) -> std::io::Result<File> {
        let c = c_name(name).map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
        // SAFETY: `parent` is a live directory fd, `c` is a valid C string, and `mode` is promoted to `c_uint`.
        let fd = unsafe { libc::openat(parent.as_raw_fd(), c.as_ptr(), flags | NO_LINKS | libc::O_CLOEXEC, mode) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `fd` was just returned by `openat` and is owned exclusively by the `File`.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub(super) fn mkdir_at(parent: BorrowedFd<'_>, name: &OsStr) -> std::io::Result<()> {
        let c = c_name(name).map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
        // SAFETY: `parent` is a live directory fd and `c` is a valid single-component C string.
        let rc = unsafe { libc::mkdirat(parent.as_raw_fd(), c.as_ptr(), 0o755) };
        if rc == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
    }

    pub(super) fn fstat_at(parent: BorrowedFd<'_>, name: &OsStr) -> std::io::Result<libc::stat> {
        let c = c_name(name).map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
        // SAFETY: `libc::stat` is plain old data and initialized before `fstatat` writes to it.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `parent` is a live directory fd, `c` is NUL-terminated, and `stat` is valid writable memory.
        let rc = unsafe { libc::fstatat(parent.as_raw_fd(), c.as_ptr(), &mut stat, libc::AT_SYMLINK_NOFOLLOW) };
        if rc == 0 { Ok(stat) } else { Err(std::io::Error::last_os_error()) }
    }

    pub(super) fn unlink_at(parent: BorrowedFd<'_>, name: &OsStr, dir: bool) -> std::io::Result<()> {
        let c = c_name(name).map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
        let flags = if dir { libc::AT_REMOVEDIR } else { 0 };
        // SAFETY: `parent` is a live directory fd and `c` is a valid single-component C string.
        let rc = unsafe { libc::unlinkat(parent.as_raw_fd(), c.as_ptr(), flags) };
        if rc == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
    }

    pub(super) fn rename_at(
        from_dir: BorrowedFd<'_>,
        from: &OsStr,
        to_dir: BorrowedFd<'_>,
        to: &OsStr,
        exclusive: bool,
    ) -> std::io::Result<()> {
        let c_from = c_name(from).map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
        let c_to = c_name(to).map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
        #[cfg(target_os = "macos")]
        if exclusive {
            // SAFETY: both fds are live directory fds and both names are valid C strings.
            let rc = unsafe {
                libc::renameatx_np(
                    from_dir.as_raw_fd(),
                    c_from.as_ptr(),
                    to_dir.as_raw_fd(),
                    c_to.as_ptr(),
                    libc::RENAME_EXCL,
                )
            };
            return if rc == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) };
        }
        #[cfg(not(target_os = "macos"))]
        if exclusive {
            // SAFETY: both fds are live directory fds and both names are valid C strings.
            let rc = unsafe {
                libc::linkat(from_dir.as_raw_fd(), c_from.as_ptr(), to_dir.as_raw_fd(), c_to.as_ptr(), 0)
            };
            if rc == 0 {
                let _ = unlink_at(from_dir, from, false);
                return Ok(());
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EPERM) && err.raw_os_error() != Some(libc::EISDIR) {
                return Err(err);
            }
        }
        // SAFETY: both fds are live directory fds and both names are valid C strings.
        let rc = unsafe { libc::renameat(from_dir.as_raw_fd(), c_from.as_ptr(), to_dir.as_raw_fd(), c_to.as_ptr()) };
        if rc == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
    }

    pub(super) fn is_symlink(stat: &libc::stat) -> bool {
        (stat.st_mode & libc::S_IFMT) == libc::S_IFLNK
    }

    pub(super) fn is_file(stat: &libc::stat) -> bool {
        (stat.st_mode & libc::S_IFMT) == libc::S_IFREG
    }
}

#[derive(Default)]
struct MadeDirs {
    /// `(parent_dir_fd, child_name)` for confined `unlinkat(..., AT_REMOVEDIR)` rollback.
    created: Vec<(OwnedFd, OsString)>,
    /// Full paths returned for later `remove_empty(&made)` during undo.
    paths: Vec<PathBuf>,
}

impl MadeDirs {
    fn rollback(&self) {
        for (parent, name) in self.created.iter().rev() {
            let _ = unix_at::unlink_at(parent.as_fd(), name, true);
        }
    }
}

fn digest_reader(file: &mut File) -> Result<Digest32, Refused> {
    let mut hash = Sha256::new();
    std::io::copy(file, &mut hash).map_err(|_| Refused::Unreadable)?;
    Ok(hash.finalize().into())
}

fn split_components(spelled: &Path) -> Result<(Vec<OsString>, OsString), Refused> {
    let mut parts: Vec<OsString> = spelled
        .components()
        .map(|c| match c {
            Component::Normal(name) => Ok(name.to_os_string()),
            _ => Err(Refused::Outside),
        })
        .collect::<Result<_, _>>()?;
    let leaf = parts.pop().ok_or(Refused::Outside)?;
    Ok((parts, leaf))
}

/// Why a path or a file was refused. The screen has the words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Refused {
    /// Not a place inside the folder.
    Outside,
    Missing,
    /// Something is already there.
    Exists,
    /// It is not text, or too much of it to show.
    Unreadable,
    /// It was not read in full, so replacing it would lose what was not seen.
    Unread,
    /// It changed since it was read.
    Changed,
    /// The reply ended before the file did.
    CutOff,
    /// The page could not be laid out.
    Broken,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub path: String,
    pub dir: bool,
    pub size: u64,
    /// Milliseconds since 1970.
    pub modified: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// There is more than is listed.
    pub truncated: bool,
}

pub type Digest32 = [u8; 32];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileText {
    pub text: String,
    /// `Some` when `text` is the whole file as it is on disk, so it can be replaced.
    pub whole: Option<Digest32>,
}

#[derive(Debug, Clone)]
pub struct Folder {
    root: PathBuf,
}

pub fn digest(bytes: &[u8]) -> Digest32 {
    Sha256::digest(bytes).into()
}

fn extension(path: &str) -> String {
    Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase()
}

impl Folder {
    pub fn open(path: &Path) -> Result<Self, Refused> {
        let root = path.canonicalize().map_err(|_| Refused::Missing)?;
        // A whole disk or home is not a folder somebody works in.
        let too_wide = root.parent().is_none() || dirs::home_dir().is_some_and(|home| home.starts_with(&root));
        if too_wide {
            return Err(Refused::Outside);
        }
        if !root.is_dir() {
            return Err(Refused::Missing);
        }
        Ok(Self { root })
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    pub fn name(&self) -> String {
        self.root.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }

    /// `relative` as words alone: plain names, one below the other.
    fn spelled(relative: &str) -> Result<PathBuf, Refused> {
        let mut out = PathBuf::new();
        for part in Path::new(relative.trim()).components() {
            match part {
                Component::Normal(name) if !name.to_string_lossy().starts_with('.') => out.push(name),
                Component::CurDir => {}
                _ => return Err(Refused::Outside),
            }
        }
        if out.as_os_str().is_empty() || relative.contains('\0') {
            return Err(Refused::Outside);
        }
        Ok(out)
    }

    /// Walk every path component top-down from `self.root`, rejecting any symlink at any depth
    /// and any resolved component starting with `.` inside `self.root`.
    fn check_path(&self, spelled: &Path, must_exist: bool) -> Result<PathBuf, Refused> {
        let parts: Vec<_> = spelled.components().collect();
        let mut cur = self.root.clone();
        let mut existing = self.root.clone();
        let mut missing = false;
        for (idx, part) in parts.iter().enumerate() {
            let is_last = idx + 1 == parts.len();
            cur.push(part);
            if missing {
                continue;
            }
            match cur.symlink_metadata() {
                Ok(meta) => {
                    if meta.is_symlink() {
                        return Err(Refused::Outside);
                    }
                    if !is_last && !meta.is_dir() {
                        return Err(if must_exist { Refused::Missing } else { Refused::Exists });
                    }
                    existing = cur.clone();
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    if must_exist {
                        return Err(Refused::Missing);
                    }
                    missing = true;
                }
                Err(_) => return Err(Refused::Outside),
            }
        }
        let real = existing
            .canonicalize()
            .map_err(|_| if must_exist { Refused::Missing } else { Refused::Outside })?;
        let rel = real.strip_prefix(&self.root).map_err(|_| Refused::Outside)?;
        if must_exist && rel.as_os_str().is_empty() {
            return Err(Refused::Outside);
        }
        if rel.components().any(|c| match c {
            Component::Normal(name) => name.to_string_lossy().starts_with('.'),
            _ => true,
        }) {
            return Err(Refused::Outside);
        }
        Ok(self.root.join(spelled))
    }

    /// Where a file or folder that exists is, guaranteed symlink-free and inside `self.root`.
    fn existing(&self, relative: &str) -> Result<PathBuf, Refused> {
        let spelled = Self::spelled(relative)?;
        self.check_path(&spelled, true)
    }

    /// Where something may be written: every existing prefix top-down is inside, not hidden, and no link.
    fn target(&self, relative: &str) -> Result<PathBuf, Refused> {
        let spelled = Self::spelled(relative)?;
        self.check_path(&spelled, false)
    }

    /// Whether a change may name this path at all.
    pub fn may_write(&self, relative: &str) -> Result<(), Refused> {
        self.target(relative).map(drop)
    }

    pub fn exists(&self, relative: &str) -> bool {
        self.existing(relative).is_ok()
    }

    /// Everything in the folder but tools' folders, hidden files and links.
    pub fn list(&self) -> Listing {
        let mut listing = Listing::default();
        self.walk(&self.root, "", 0, &mut listing);
        listing
    }

    fn walk(&self, dir: &Path, prefix: &str, depth: usize, out: &mut Listing) {
        let mut found: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().collect();
        found.sort_by_key(|e| e.file_name().to_string_lossy().to_lowercase());
        let mut below = Vec::new();
        for entry in found {
            // A name that is not Unicode cannot be asked for by the model.
            let Some(name) = entry.file_name().to_str().map(str::to_string) else { continue };
            let Ok(meta) = entry.path().symlink_metadata() else { continue };
            if name.starts_with('.') || meta.is_symlink() || (meta.is_dir() && IGNORED.contains(&name.as_str())) {
                continue;
            }
            if out.entries.len() >= MAX_ENTRIES {
                out.truncated = true;
                return;
            }
            let path = format!("{prefix}{name}");
            let modified = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
            out.entries.push(Entry {
                path: path.clone(),
                dir: meta.is_dir(),
                size: if meta.is_dir() { 0 } else { meta.len() },
                modified: modified.map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
            });
            if meta.is_dir() {
                below.push((entry.path(), path));
            }
        }
        for (dir, path) in below {
            if depth + 1 >= MAX_DEPTH {
                out.truncated = true;
                return;
            }
            self.walk(&dir, &format!("{path}/"), depth + 1, out);
        }
    }

    fn open_file(&self, relative: &str) -> Result<(File, u64), Refused> {
        // Open `self.root.join(spelled)` directly with `O_NOFOLLOW_ANY`, never `canonicalize()`'s output.
        let path = self.existing(relative)?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(NO_LINKS | libc::O_NONBLOCK)
            .open(&path)
            .map_err(|err| match err.raw_os_error() {
                Some(libc::ELOOP) => Refused::Outside,
                _ => Refused::Missing,
            })?;
        let meta = file.metadata().map_err(|_| Refused::Missing)?;
        if !meta.is_file() {
            return Err(Refused::Unreadable);
        }
        Ok((file, meta.len()))
    }

    fn bytes(&self, relative: &str, most: u64) -> Result<Vec<u8>, Refused> {
        let (file, _) = self.open_file(relative)?;
        let mut bytes = Vec::new();
        file.take(most).read_to_end(&mut bytes).map_err(|_| Refused::Unreadable)?;
        Ok(bytes)
    }

    /// The text of a file, or of the start of it. PDF, Word and PowerPoint files give their words.
    pub fn read(&self, relative: &str) -> Result<FileText, Refused> {
        let kind = extension(relative);
        if DOCUMENTS.contains(&kind.as_str()) {
            return self.read_document(relative, &kind);
        }
        let bytes = self.bytes(relative, MAX_TEXT_BYTES as u64 + 1)?;
        if bytes.contains(&0) {
            return Err(Refused::Unreadable);
        }
        if bytes.len() <= MAX_TEXT_BYTES {
            let whole = Some(digest(&bytes));
            return String::from_utf8(bytes).map(|text| FileText { text, whole }).map_err(|_| Refused::Unreadable);
        }
        let text = String::from_utf8_lossy(&bytes[..MAX_TEXT_BYTES]);
        let text = text.trim_end_matches(char::REPLACEMENT_CHARACTER).to_string();
        if text.contains(char::REPLACEMENT_CHARACTER) {
            return Err(Refused::Unreadable);
        }
        Ok(FileText { text, whole: None })
    }

    fn read_document(&self, relative: &str, kind: &str) -> Result<FileText, Refused> {
        let (_, size) = self.open_file(relative)?;
        if size > MAX_DOCUMENT_BYTES {
            return Err(Refused::Unreadable);
        }
        let bytes = self.bytes(relative, MAX_DOCUMENT_BYTES)?;
        let text = match kind {
            "pdf" => tutor::extract_pdf(&bytes, MAX_DOCUMENT_PAGES, 4).ok().map(|pdf| pdf.text),
            "docx" => tutor::extract_docx_text(&bytes).ok(),
            _ => tutor::extract_pptx_deck(&bytes).ok().and_then(|deck| tutor::format_pptx_text(&deck)),
        };
        let text = text.filter(|t| !t.trim().is_empty()).ok_or(Refused::Unreadable)?;
        Ok(FileText { text: protocol::text::truncate_utf8(&text, MAX_TEXT_BYTES).to_string(), whole: None })
    }

    /// Walk existing parent directories using confined `O_DIRECTORY | NO_LINKS` directory fds.
    fn open_parents(&self, spelled: &Path) -> Result<(OwnedFd, OsString), Refused> {
        let (parents, leaf) = split_components(spelled)?;
        let mut dir_fd = unix_at::open_dir(&self.root)?;
        for part in &parents {
            dir_fd = unix_at::open_dir_at(dir_fd.as_fd(), part)?;
        }
        Ok((dir_fd, leaf))
    }

    /// Make missing folders on the way to `spelled` via `mkdirat` on confined parent directory fds;
    /// rolls back every directory created if any step fails.
    fn make_parents(&self, spelled: &Path) -> Result<(OwnedFd, OsString, MadeDirs), Refused> {
        let (parents, leaf) = split_components(spelled)?;
        let mut dir_fd = unix_at::open_dir(&self.root)?;
        let mut cur_path = self.root.clone();
        let mut made = MadeDirs::default();
        for part in &parents {
            cur_path.push(part);
            match unix_at::open_dir_at(dir_fd.as_fd(), part) {
                Ok(next) => dir_fd = next,
                Err(Refused::Missing) => {
                    match unix_at::mkdir_at(dir_fd.as_fd(), part) {
                        Ok(()) => {
                            let parent_dup = match dir_fd.try_clone() {
                                Ok(dup) => dup,
                                Err(_) => {
                                    let _ = unix_at::unlink_at(dir_fd.as_fd(), part, true);
                                    made.rollback();
                                    return Err(Refused::Failed);
                                }
                            };
                            made.created.push((parent_dup, part.clone()));
                            made.paths.push(cur_path.clone());
                            match unix_at::open_dir_at(dir_fd.as_fd(), part) {
                                Ok(next) => dir_fd = next,
                                Err(err) => {
                                    made.rollback();
                                    return Err(err);
                                }
                            }
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                            match unix_at::open_dir_at(dir_fd.as_fd(), part) {
                                Ok(next) => dir_fd = next,
                                Err(err) => {
                                    made.rollback();
                                    return Err(err);
                                }
                            }
                        }
                        Err(_) => {
                            made.rollback();
                            return Err(Refused::Failed);
                        }
                    }
                }
                Err(err) => {
                    made.rollback();
                    return Err(err);
                }
            }
        }
        Ok((dir_fd, leaf, made))
    }

    /// Write a file in one step: whole or not at all. `replaces` is the digest of what may be
    /// replaced; `None` only creates.
    #[allow(clippy::unnecessary_cast)]
    pub fn write(&self, relative: &str, text: &[u8], replaces: Option<Digest32>) -> Result<Vec<PathBuf>, Refused> {
        self.target(relative)?;
        let spelled = Self::spelled(relative)?;
        let (parent_fd, leaf, made) = if replaces.is_some() {
            let (dir_fd, leaf) = self
                .open_parents(&spelled)
                .map_err(|err| if err == Refused::Missing { Refused::Changed } else { err })?;
            (dir_fd, leaf, MadeDirs::default())
        } else {
            self.make_parents(&spelled)?
        };

        let mode = match (unix_at::fstat_at(parent_fd.as_fd(), &leaf), replaces) {
            (Ok(st), _) if unix_at::is_symlink(&st) => {
                made.rollback();
                return Err(Refused::Outside);
            }
            (Ok(_), None) => {
                made.rollback();
                return Err(Refused::Exists);
            }
            (Ok(st), Some(_)) if !unix_at::is_file(&st) => {
                made.rollback();
                return Err(Refused::Unreadable);
            }
            (Ok(st), Some(expected)) => {
                let mut existing = unix_at::open_file_at(
                    parent_fd.as_fd(),
                    &leaf,
                    libc::O_RDONLY | libc::O_NONBLOCK,
                    0,
                )
                .map_err(|err| match err.raw_os_error() {
                    Some(libc::ELOOP) => Refused::Outside,
                    Some(libc::ENOENT) => Refused::Changed,
                    _ => Refused::Failed,
                })?;
                if digest_reader(&mut existing)? != expected {
                    return Err(Refused::Changed);
                }
                Some((st.st_mode as u32) & 0o7777)
            }
            (Err(err), Some(_)) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(Refused::Changed);
            }
            (Err(err), None) if err.kind() == std::io::ErrorKind::NotFound => None,
            (Err(_), _) => {
                made.rollback();
                return Err(Refused::Failed);
            }
        };

        let part = OsString::from(format!(".{}.part", uuid::Uuid::new_v4().simple()));
        let written: std::io::Result<()> = (|| {
            let mut file = unix_at::open_file_at(
                parent_fd.as_fd(),
                &part,
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                0o644,
            )?;
            file.write_all(text)?;
            if let Some(mode) = mode {
                file.set_permissions(std::fs::Permissions::from_mode(mode))?;
            }
            file.sync_all()?;
            unix_at::rename_at(parent_fd.as_fd(), &part, parent_fd.as_fd(), &leaf, replaces.is_none())
        })();
        if let Err(err) = written {
            let _ = unix_at::unlink_at(parent_fd.as_fd(), &part, false);
            made.rollback();
            return Err(if err.kind() == std::io::ErrorKind::AlreadyExists {
                Refused::Exists
            } else {
                Refused::Failed
            });
        }
        Ok(made.paths)
    }

    /// Move a file or folder to a place where nothing is.
    pub fn rename(&self, from: &str, to: &str) -> Result<Vec<PathBuf>, Refused> {
        // The entry itself moves, so neither its ancestors nor its own last part may be a link.
        self.target(from)?;
        self.target(to)?;
        let from_spelled = Self::spelled(from)?;
        let to_spelled = Self::spelled(to)?;
        if to_spelled.starts_with(&from_spelled) {
            return Err(Refused::Exists);
        }
        let (from_dir, from_leaf) = self.open_parents(&from_spelled)?;
        let from_stat = match unix_at::fstat_at(from_dir.as_fd(), &from_leaf) {
            Ok(st) if unix_at::is_symlink(&st) => return Err(Refused::Outside),
            Ok(st) => st,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Err(Refused::Missing),
            Err(_) => return Err(Refused::Failed),
        };
        let (to_dir, to_leaf, made) = self.make_parents(&to_spelled)?;
        let exclusive = match unix_at::fstat_at(to_dir.as_fd(), &to_leaf) {
            Ok(to_stat) if unix_at::is_symlink(&to_stat) => {
                made.rollback();
                return Err(Refused::Outside);
            }
            Ok(to_stat) => {
                // Changing only the case of a name on case-insensitive APFS finds the entry itself.
                let same_entry = to_stat.st_dev == from_stat.st_dev
                    && to_stat.st_ino == from_stat.st_ino
                    && from_spelled
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&to_spelled.to_string_lossy());
                if !same_entry {
                    made.rollback();
                    return Err(Refused::Exists);
                }
                false
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
            Err(_) => {
                made.rollback();
                return Err(Refused::Failed);
            }
        };
        if let Err(err) = unix_at::rename_at(from_dir.as_fd(), &from_leaf, to_dir.as_fd(), &to_leaf, exclusive) {
            made.rollback();
            return Err(if err.kind() == std::io::ErrorKind::AlreadyExists {
                Refused::Exists
            } else {
                Refused::Failed
            });
        }
        Ok(made.paths)
    }

    /// Take back a file this task created, if it is still what the task wrote.
    pub fn remove_own(&self, relative: &str, written: Digest32) -> Result<(), Refused> {
        self.target(relative)?;
        let spelled = Self::spelled(relative)?;
        let (parent_fd, leaf) = self.open_parents(&spelled)?;
        let stat = match unix_at::fstat_at(parent_fd.as_fd(), &leaf) {
            Ok(st) if unix_at::is_symlink(&st) => return Err(Refused::Outside),
            Ok(st) if !unix_at::is_file(&st) => return Err(Refused::Unreadable),
            Ok(st) => st,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Err(Refused::Missing),
            Err(_) => return Err(Refused::Failed),
        };
        let _ = stat;
        let mut file = unix_at::open_file_at(parent_fd.as_fd(), &leaf, libc::O_RDONLY | libc::O_NONBLOCK, 0)
            .map_err(|err| match err.raw_os_error() {
                Some(libc::ELOOP) => Refused::Outside,
                Some(libc::ENOENT) => Refused::Missing,
                _ => Refused::Failed,
            })?;
        if digest_reader(&mut file)? != written {
            return Err(Refused::Changed);
        }
        unix_at::unlink_at(parent_fd.as_fd(), &leaf, false).map_err(|_| Refused::Failed)
    }

    /// Of `paths`, those that are files here, each once.
    pub fn known<'a>(&self, listing: &Listing, paths: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        let files: HashSet<&str> = listing.entries.iter().filter(|e| !e.dir).map(|e| e.path.as_str()).collect();
        let mut seen = HashSet::new();
        paths
            .into_iter()
            .map(|p| p.trim().trim_start_matches("./"))
            .filter(|p| files.contains(p) && seen.insert(*p))
            .map(str::to_string)
            .collect()
    }
}

/// Remove folders a change made, innermost first, as far as they are still empty.
pub fn remove_empty(made: &[PathBuf]) {
    for dir in made.iter().rev() {
        let _ = std::fs::remove_dir(dir);
    }
}

/// Whether a file of this name may hold words.
pub fn may_hold_text(entry: &Entry) -> bool {
    const BINARY: [&str; 44] = [
        "png", "jpg", "jpeg", "gif", "heic", "webp", "tiff", "bmp", "ico", "icns", "psd", "ai", "sketch", "fig",
        "mp3", "m4a", "wav", "aiff", "flac", "mp4", "mov", "avi", "mkv", "webm", "zip", "gz", "tar", "7z", "rar",
        "dmg", "pkg", "iso", "exe", "dll", "dylib", "so", "o", "a", "sqlite", "db", "woff", "woff2", "ttf", "safetensors",
    ];
    !entry.dir && entry.size > 0 && !BINARY.contains(&extension(&entry.path).as_str())
}

pub fn is_document(path: &str) -> bool {
    DOCUMENTS.contains(&extension(path).as_str())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    /// A folder with a neighbour it must never reach.
    fn place() -> (tempfile::TempDir, Folder, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let (inside, outside) = (root.path().join("work"), root.path().join("work-private"));
        std::fs::create_dir_all(inside.join("notes")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(inside.join("notes/a.md"), "alpha\n").unwrap();
        std::fs::write(outside.join("secret.txt"), "secret").unwrap();
        let folder = Folder::open(&inside).unwrap();
        let outside = outside.canonicalize().unwrap();
        (root, folder, outside)
    }

    #[test]
    fn no_spelling_of_a_path_leads_outside() {
        let (_root, folder, outside) = place();
        let absolute = outside.join("secret.txt");
        for path in [
            "../work-private/secret.txt",
            "notes/../../work-private/secret.txt",
            "notes/..",
            "..",
            ".",
            "",
            "  ",
            "/etc/passwd",
            absolute.to_str().unwrap(),
            "~/../x\0",
            ".git/config",
            "notes/.hidden",
        ] {
            assert_eq!(folder.read(path), Err(Refused::Outside), "read {path:?}");
            assert_eq!(folder.write(path, b"x", None), Err(Refused::Outside), "write {path:?}");
            assert_eq!(folder.rename("notes/a.md", path), Err(Refused::Outside), "move to {path:?}");
            assert_eq!(folder.rename(path, "taken.txt"), Err(Refused::Outside), "move from {path:?}");
        }
        assert_eq!(std::fs::read_to_string(outside.join("secret.txt")).unwrap(), "secret");
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
    }

    #[test]
    fn a_link_out_of_the_folder_is_not_followed_listed_or_written_through() {
        let (_root, folder, outside) = place();
        symlink(&outside, folder.path().join("door")).unwrap();
        symlink(outside.join("secret.txt"), folder.path().join("peek.txt")).unwrap();
        symlink(outside.join("new.txt"), folder.path().join("dangling.txt")).unwrap();

        for path in ["door/secret.txt", "peek.txt"] {
            assert_eq!(folder.read(path), Err(Refused::Outside), "{path}");
        }
        let known = digest(b"secret");
        for path in ["door/new.txt", "door/sub/new.txt", "peek.txt", "dangling.txt"] {
            assert_eq!(folder.write(path, b"x", None), Err(Refused::Outside), "{path}");
            assert_eq!(folder.write(path, b"x", Some(known)), Err(Refused::Outside), "{path}");
            assert_eq!(folder.rename("notes/a.md", path), Err(Refused::Outside), "{path}");
        }
        assert_eq!(folder.rename("door", "moved"), Err(Refused::Outside));
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
        assert_eq!(std::fs::read_to_string(outside.join("secret.txt")).unwrap(), "secret");
        let listed: Vec<String> = folder.list().entries.into_iter().map(|e| e.path).collect();
        assert_eq!(listed, ["notes", "notes/a.md"]);
    }

    #[test]
    fn a_folder_reached_by_a_link_is_the_real_one_and_a_whole_disk_is_refused() {
        let (root, folder, _) = place();
        symlink(folder.path(), root.path().join("alias")).unwrap();
        assert_eq!(Folder::open(&root.path().join("alias")).unwrap().path(), folder.path());
        assert!(Folder::open(Path::new("/")).is_err());
        assert!(Folder::open(&dirs::home_dir().unwrap()).is_err());
        assert!(Folder::open(&folder.path().join("notes/a.md")).is_err());
    }

    #[test]
    fn the_listing_leaves_out_what_tools_keep() {
        let (_root, folder, _) = place();
        for dir in [".git", "node_modules/x", "target/debug", "src"] {
            std::fs::create_dir_all(folder.path().join(dir)).unwrap();
            std::fs::write(folder.path().join(dir).join("f.txt"), "x").unwrap();
        }
        let listed: Vec<String> = folder.list().entries.into_iter().map(|e| e.path).collect();
        assert_eq!(listed, ["notes", "src", "notes/a.md", "src/f.txt"]);
    }

    #[test]
    fn reading_is_bounded_and_only_a_whole_text_may_be_replaced() {
        let (_root, folder, _) = place();
        let write = |name: &str, bytes: &[u8]| std::fs::write(folder.path().join(name), bytes).unwrap();
        write("long.txt", "é".repeat(MAX_TEXT_BYTES).as_bytes());
        write("photo.bin", b"ab\0cd");
        write("latin.txt", b"caf\xe9");
        let long = folder.read("long.txt").unwrap();
        assert!(long.whole.is_none() && long.text.len() <= MAX_TEXT_BYTES && long.text.ends_with('é'));
        for name in ["photo.bin", "latin.txt"] {
            assert_eq!(folder.read(name), Err(Refused::Unreadable), "{name}");
        }
        assert_eq!(folder.read("notes"), Err(Refused::Unreadable));
        assert_eq!(folder.read("notes/a.md").unwrap().whole, Some(digest(b"alpha\n")));
    }

    #[test]
    fn nothing_is_overwritten_that_was_not_seen() {
        let (_root, folder, _) = place();
        let on_disk = || std::fs::read_to_string(folder.path().join("notes/a.md")).unwrap();
        assert_eq!(folder.write("notes/a.md", b"new", None), Err(Refused::Exists));
        assert_eq!(folder.write("notes/a.md", b"new", Some(digest(b"older"))), Err(Refused::Changed));
        assert_eq!(on_disk(), "alpha\n");
        folder.write("notes/a.md", b"new", Some(digest(b"alpha\n"))).unwrap();
        assert_eq!(on_disk(), "new");

        folder.write("deep/er/b.md", b"b", None).unwrap();
        assert_eq!(folder.rename("deep/er/b.md", "notes/a.md"), Err(Refused::Exists));
        assert_eq!(folder.rename("deep", "deep/inside"), Err(Refused::Exists));
        folder.rename("deep/er/b.md", "B.md").unwrap();
        assert!(folder.exists("B.md") && !folder.exists("deep/er/b.md"));
        // No half-written file is left behind by any of it.
        assert!(std::fs::read_dir(folder.path().join("notes")).unwrap().count() == 1);
    }

    #[test]
    fn internal_symlinks_to_hidden_files_and_dirs_are_refused_everywhere() {
        let (_root, folder, _) = place();
        std::fs::create_dir_all(folder.path().join(".git/hooks")).unwrap();
        std::fs::write(folder.path().join(".git/config"), "gitcfg").unwrap();
        std::fs::write(folder.path().join(".env"), "API_KEY=secret").unwrap();
        symlink(folder.path().join(".git"), folder.path().join("door")).unwrap();
        symlink(folder.path().join(".env"), folder.path().join("env_link")).unwrap();
        symlink(folder.path().join(".git"), folder.path().join("notes/sub_door")).unwrap();

        let git_digest = digest(b"gitcfg");
        let env_digest = digest(b"API_KEY=secret");

        for path in [
            "door/config",
            "door/hooks/pre-commit",
            "env_link",
            "notes/sub_door/config",
            "notes/sub_door/hooks/pre-commit",
        ] {
            assert_eq!(folder.read(path), Err(Refused::Outside), "read {path}");
            assert_eq!(folder.may_write(path), Err(Refused::Outside), "may_write {path}");
            assert!(!folder.exists(path), "exists {path}");
            assert_eq!(folder.write(path, b"pwn", None), Err(Refused::Outside), "create {path}");
            assert_eq!(folder.write(path, b"pwn", Some(git_digest)), Err(Refused::Outside), "replace {path}");
            assert_eq!(folder.rename("notes/a.md", path), Err(Refused::Outside), "rename to {path}");
            assert_eq!(folder.rename(path, "stolen.txt"), Err(Refused::Outside), "rename from {path}");
            assert_eq!(folder.remove_own(path, git_digest), Err(Refused::Outside), "remove_own {path}");
        }
        assert_eq!(folder.remove_own("env_link", env_digest), Err(Refused::Outside));
        assert_eq!(folder.rename("door", "moved_git"), Err(Refused::Outside));
        assert_eq!(folder.rename("env_link", "moved_env"), Err(Refused::Outside));

        // Hidden targets remain completely untouched.
        assert_eq!(std::fs::read_to_string(folder.path().join(".git/config")).unwrap(), "gitcfg");
        assert_eq!(std::fs::read_to_string(folder.path().join(".env")).unwrap(), "API_KEY=secret");
        assert!(!folder.path().join(".git/hooks/pre-commit").exists());
    }

    #[test]
    fn make_parents_rolls_back_orphaned_directories_on_failure() {
        let (_root, folder, _) = place();
        // Writing through an existing regular file leaves no orphaned parent dirs.
        assert_eq!(folder.write("notes/a.md/child.txt", b"x", None), Err(Refused::Exists));
        // Creating a file whose destination already exists via rename leaves no orphaned dirs.
        assert_eq!(folder.rename("notes/missing.md", "orphan/sub/file.md"), Err(Refused::Missing));
        assert!(!folder.path().join("orphan").exists());
        // Direct make_parents rollback when an existing nested component is not a directory.
        std::fs::create_dir_all(folder.path().join("new_dir")).unwrap();
        std::fs::write(folder.path().join("new_dir/blocker"), "x").unwrap();
        assert_eq!(folder.write("new_dir/blocker/leaf.txt", b"x", None), Err(Refused::Exists));
    }
}
