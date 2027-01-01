//! The one folder a task may touch.
//!
//! Every path is relative to the folder and is checked twice: by its words (no `..`, nothing
//! absolute, nothing hidden) and by where it really leads once links are followed. Opening then
//! refuses any link on the way, so a folder that changes between the check and the open still
//! cannot lead outside.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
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

    /// Where a file or folder that exists really is.
    fn existing(&self, relative: &str) -> Result<PathBuf, Refused> {
        let real = self.root.join(Self::spelled(relative)?).canonicalize().map_err(|_| Refused::Missing)?;
        if real.starts_with(&self.root) && real != self.root {
            Ok(real)
        } else {
            Err(Refused::Outside)
        }
    }

    /// Where something may be written: what exists of the way there is inside, and no link.
    fn target(&self, relative: &str) -> Result<PathBuf, Refused> {
        let target = self.root.join(Self::spelled(relative)?);
        let mut at = target.as_path();
        loop {
            match at.symlink_metadata() {
                Ok(meta) if meta.is_symlink() => return Err(Refused::Outside),
                Ok(meta) if at != target && !meta.is_dir() => return Err(Refused::Exists),
                Ok(_) => break,
                Err(_) => at = at.parent().filter(|p| p.starts_with(&self.root)).ok_or(Refused::Outside)?,
            }
        }
        let real = at.canonicalize().map_err(|_| Refused::Outside)?;
        // Case aside, a path that leads elsewhere spells differently once resolved.
        if real.starts_with(&self.root) {
            Ok(target)
        } else {
            Err(Refused::Outside)
        }
    }

    /// Whether a change may name this path at all.
    pub fn may_write(&self, relative: &str) -> Result<(), Refused> {
        self.target(relative).map(drop)
    }

    pub fn exists(&self, relative: &str) -> bool {
        Self::spelled(relative).is_ok_and(|path| self.root.join(path).symlink_metadata().is_ok())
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
        let path = self.existing(relative)?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(NO_LINKS | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| Refused::Missing)?;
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

    /// The digest of a file's bytes, whatever its size.
    pub fn digest_of(&self, relative: &str) -> Result<Digest32, Refused> {
        let (mut file, _) = self.open_file(relative)?;
        let mut hash = Sha256::new();
        std::io::copy(&mut file, &mut hash).map_err(|_| Refused::Unreadable)?;
        Ok(hash.finalize().into())
    }

    /// Make the folders on the way to `target`; returns the ones that were not there, outermost
    /// first.
    fn make_parents(&self, target: &Path) -> Result<Vec<PathBuf>, Refused> {
        let parent = target.parent().ok_or(Refused::Outside)?;
        let mut missing: Vec<PathBuf> =
            parent.ancestors().take_while(|dir| !dir.exists()).map(Path::to_path_buf).collect();
        missing.reverse();
        for dir in &missing {
            std::fs::create_dir(dir).map_err(|_| Refused::Failed)?;
        }
        // Made or found, the way must still be inside.
        let real = parent.canonicalize().map_err(|_| Refused::Failed)?;
        if real.starts_with(&self.root) {
            Ok(missing)
        } else {
            Err(Refused::Outside)
        }
    }

    /// Write a file in one step: whole or not at all. `replaces` is the digest of what may be
    /// replaced; `None` only creates.
    pub fn write(&self, relative: &str, text: &[u8], replaces: Option<Digest32>) -> Result<Vec<PathBuf>, Refused> {
        let target = self.target(relative)?;
        let mode = match (target.symlink_metadata(), replaces) {
            (Ok(_), None) => return Err(Refused::Exists),
            (Err(_), Some(_)) => return Err(Refused::Changed),
            (Ok(_), Some(expected)) if self.digest_of(relative)? != expected => return Err(Refused::Changed),
            (Ok(meta), Some(_)) => Some(meta.permissions().mode()),
            (Err(_), None) => None,
        };
        let made = self.make_parents(&target)?;
        let parent = target.parent().ok_or(Refused::Outside)?;
        let part = parent.join(format!(".{}.part", uuid::Uuid::new_v4().simple()));
        let written = (|| {
            let mut file =
                OpenOptions::new().write(true).create_new(true).custom_flags(NO_LINKS).mode(0o644).open(&part)?;
            file.write_all(text)?;
            if let Some(mode) = mode {
                file.set_permissions(std::fs::Permissions::from_mode(mode))?;
            }
            file.sync_all()?;
            if replaces.is_some() {
                std::fs::rename(&part, &target)
            } else {
                // Unlike a rename, a link never replaces a file that appeared meanwhile.
                std::fs::hard_link(&part, &target)?;
                std::fs::remove_file(&part)
            }
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&part);
            remove_empty(&made);
            return Err(Refused::Failed);
        }
        Ok(made)
    }

    /// Move a file or folder to a place where nothing is.
    pub fn rename(&self, from: &str, to: &str) -> Result<Vec<PathBuf>, Refused> {
        // The entry itself moves, so its own last part must not be a link either.
        let source = self.target(from)?;
        if source.symlink_metadata().is_err() {
            return Err(Refused::Missing);
        }
        let target = self.target(to)?;
        if target.starts_with(&source) {
            return Err(Refused::Exists);
        }
        // Changing only the case of a name finds the file itself.
        let same = |a: &Path, b: &Path| matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b);
        if target.symlink_metadata().is_ok() && !same(&source, &target) {
            return Err(Refused::Exists);
        }
        let made = self.make_parents(&target)?;
        if std::fs::rename(&source, &target).is_err() {
            remove_empty(&made);
            return Err(Refused::Failed);
        }
        Ok(made)
    }

    /// Take back a file this task created, if it is still what the task wrote.
    pub fn remove_own(&self, relative: &str, written: Digest32) -> Result<(), Refused> {
        if self.digest_of(relative)? != written {
            return Err(Refused::Changed);
        }
        std::fs::remove_file(self.target(relative)?).map_err(|_| Refused::Failed)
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
}
