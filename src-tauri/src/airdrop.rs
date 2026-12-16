//! AirDrop in and out.
//!
//! In: a watcher on its own Tokio task stat-scans the Downloads folder and announces each
//! newly landed study file. It holds nothing but an event sender and the inbox, so a tutor turn
//! that is generating (or wedged) can never delay or drop an arrival.
//!
//! Out: a stateless `.dmg` of the running `Didactum.app`, cached by version and bundle mtime,
//! handed to the native AirDrop sharing service.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

use protocol::constants::limits;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use crate::state::AppEvent;

/// What the watcher and "Open with Didactum" accept.
pub const ALLOWED_EXTENSIONS: &[&str] = &["heic", "heif", "png", "jpg", "jpeg", "pdf", "docx", db::ARCHIVE_EXTENSION];
/// Names browsers and `sharingd` give files that are still being written.
const TEMP_SUFFIXES: &[&str] = &["download", "part", "crdownload", "tmp"];

pub const DEFAULT_SCAN_INTERVAL: Duration = Duration::from_millis(1500);
pub const DEFAULT_SETTLE: Duration = Duration::from_millis(400);
/// A learner archive carries their media, so it may exceed a single study file.
const ARCHIVE_BYTES: u64 = 1 << 30;
pub const AIRDROP_DIR_ENV: &str = "DIDACTUM_AIRDROP_DIR";
/// Hard byte ceiling for peeking document titles during AirDrop registration.
pub const TITLE_PEEK_BYTES: usize = 4096;

#[derive(Debug, Clone)]
pub struct AirDropConfig {
    pub dir: PathBuf,
    pub interval: Duration,
    pub settle: Duration,
}

impl AirDropConfig {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            interval: DEFAULT_SCAN_INTERVAL,
            settle: DEFAULT_SETTLE,
        }
    }

    /// `DIDACTUM_AIRDROP_DIR` when set, else the user's Downloads folder (where AirDrop saves).
    pub fn from_env() -> Option<Self> {
        Self::from_env_override().or_else(|| dirs::download_dir().map(Self::new))
    }

    /// Only an explicit `DIDACTUM_AIRDROP_DIR`: the headless server never watches a real
    /// Downloads folder on its own.
    pub fn from_env_override() -> Option<Self> {
        std::env::var_os(AIRDROP_DIR_ENV)
            .filter(|v| !v.is_empty())
            .map(Self::new)
    }
}

/// A file the learner may now study: announced by the watcher or opened with Didactum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivedFile {
    pub id: String,
    pub path: PathBuf,
    pub filename: String,
    pub size_bytes: u64,
    /// `image`, `pdf` or `docx`.
    pub kind: &'static str,
    /// macOS tagged it as delivered by `sharingd` (AirDrop).
    pub via_airdrop: bool,
    /// Document title peeked from PDF `/Title` or DOCX `docProps/core.xml` `<dc:title>`.
    pub title: Option<String>,
}

impl ReceivedFile {
    pub fn event(&self) -> AppEvent {
        AppEvent::AirDropReceived {
            id: self.id.clone(),
            path: self.path.display().to_string(),
            filename: self.filename.clone(),
            size_bytes: self.size_bytes,
            kind: self.kind.to_string(),
            via_airdrop: self.via_airdrop,
            title: self.title.clone(),
        }
    }
}

/// The files announced to the UI. `ingest_airdrop_file` reads only paths listed here, so the
/// WebView cannot use it to read arbitrary files.
#[derive(Debug, Default)]
pub struct AirDropInbox {
    files: Mutex<HashMap<PathBuf, ReceivedFile>>,
}

impl AirDropInbox {
    /// Validates `path` and lists it. Re-registering a path keeps its first id.
    pub fn register(&self, path: &Path) -> Result<ReceivedFile, String> {
        let path = path
            .canonicalize()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let (kind, size_bytes) = classify(&path)?;
        let title = peek_document_title(&path, kind, size_bytes);
        let mut files = self.files.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = files.entry(path.clone()).or_insert_with(|| ReceivedFile {
            id: uuid::Uuid::new_v4().to_string(),
            filename: file_name(&path),
            via_airdrop: quarantined_by_airdrop(&path),
            path,
            size_bytes,
            kind,
            title: title.clone(),
        });
        entry.size_bytes = size_bytes;
        entry.kind = kind;
        entry.title = title;
        Ok(entry.clone())
    }

    /// The listed file at `path`, if any.
    pub fn get(&self, path: &Path) -> Option<ReceivedFile> {
        let path = path.canonicalize().ok()?;
        let files = self.files.lock().unwrap_or_else(PoisonError::into_inner);
        files.get(&path).cloned()
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn extension(name: &str) -> Option<String> {
    let (_, ext) = name.rsplit_once('.')?;
    Some(ext.to_ascii_lowercase())
}

/// Whether a directory entry's name is worth a stat: visible, finished, and a type we read.
pub fn is_candidate_name(name: &str) -> bool {
    if name.starts_with('.') {
        return false;
    }
    match extension(name) {
        Some(ext) => {
            !TEMP_SUFFIXES.contains(&ext.as_str()) && ALLOWED_EXTENSIONS.contains(&ext.as_str())
        }
        None => false,
    }
}

fn kind_for_extension(ext: &str) -> Option<&'static str> {
    match ext {
        "heic" | "heif" | "png" | "jpg" | "jpeg" => Some("image"),
        "pdf" => Some("pdf"),
        "docx" => Some("docx"),
        db::ARCHIVE_EXTENSION => Some("archive"),
        _ => None,
    }
}

/// What the first bytes say the file is.
pub fn kind_for_magic(head: &[u8]) -> Option<&'static str> {
    const HEIF_BRANDS: &[&[u8]] = &[
        b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs", b"mif1", b"msf1",
    ];
    let heif = head.get(4..8) == Some(b"ftyp")
        && head.get(8..12).is_some_and(|brand| HEIF_BRANDS.contains(&brand));
    if head.starts_with(br#"{"format":"didactum-archive""#) {
        Some("archive")
    } else if head.starts_with(b"%PDF-") {
        Some("pdf")
    } else if head.starts_with(b"PK\x03\x04") {
        Some("docx")
    } else if heif || head.starts_with(b"\x89PNG\r\n\x1a\n") || head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image")
    } else {
        None
    }
}

/// The file's kind and size, when its name, size and first bytes all agree it is study material.
pub fn classify(path: &Path) -> Result<(&'static str, u64), String> {
    let name = file_name(path);
    let ext = extension(&name).unwrap_or_default();
    let Some(by_name) = kind_for_extension(&ext) else {
        return Err(format!("{name}: only photos, PDFs, Word documents and learner archives can be received"));
    };
    let meta = std::fs::metadata(path).map_err(|e| format!("{name}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{name} is not a file"));
    }
    let size = meta.len();
    let ceiling = if by_name == "archive" { ARCHIVE_BYTES } else { limits::ATTACHMENT_BYTES };
    if size == 0 || size > ceiling {
        return Err(format!("{name}: size {size} bytes is outside what can be studied"));
    }
    let mut head = [0u8; 32];
    let read = std::fs::File::open(path)
        .and_then(|mut f| f.read(&mut head))
        .map_err(|e| format!("{name}: {e}"))?;
    match kind_for_magic(&head[..read]) {
        Some(by_bytes) if by_bytes == by_name => Ok((by_name, size)),
        _ => Err(format!("{name}: its contents are not a {ext} file")),
    }
}

/// Reads `com.apple.quarantine`; AirDrop deliveries carry the `sharingd` agent.
fn quarantined_by_airdrop(path: &Path) -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    std::process::Command::new("/usr/bin/xattr")
        .arg("-p")
        .arg("com.apple.quarantine")
        .arg(path)
        .output()
        .ok()
        .filter(|out| out.status.success())
        .is_some_and(|out| {
            let value = String::from_utf8_lossy(&out.stdout);
            value.contains("sharingd") || value.contains("AirDrop")
        })
}

/* ---------------- bounded document title peek (<= 4096 B) ---------------- */

struct BoundedPeek<'a> {
    file: &'a mut std::fs::File,
    remaining: usize,
}

impl<'a> BoundedPeek<'a> {
    fn new(file: &'a mut std::fs::File, budget: usize) -> Self {
        Self { file, remaining: budget }
    }

    fn remaining(&self) -> usize {
        self.remaining
    }

    fn read_at(&mut self, offset: u64, max_len: usize) -> Option<Vec<u8>> {
        let take = max_len.min(self.remaining);
        if take == 0 {
            return None;
        }
        self.file.seek(SeekFrom::Start(offset)).ok()?;
        let mut buf = Vec::with_capacity(take);
        self.file.take(take as u64).read_to_end(&mut buf).ok()?;
        self.remaining = self.remaining.saturating_sub(buf.len());
        Some(buf)
    }
}

fn normalize_title(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let truncated: String = collapsed.chars().take(200).collect();
    Some(truncated.trim().to_string()).filter(|s| !s.is_empty())
}

fn decode_pdf_bytes(raw: &[u8]) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    if let Some(rest) = raw.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        return normalize_title(&String::from_utf16_lossy(&units));
    }
    if let Some(rest) = raw.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        return normalize_title(&String::from_utf16_lossy(&units));
    }
    match std::str::from_utf8(raw) {
        Ok(s) => normalize_title(s),
        Err(_) => {
            let latin1: String = raw.iter().map(|&b| char::from(b)).collect();
            normalize_title(&latin1)
        }
    }
}

fn parse_pdf_literal(bytes: &[u8], start: usize) -> Option<String> {
    let mut i = start;
    let mut depth = 1usize;
    let mut out = Vec::new();
    while i < bytes.len() && out.len() < 1024 {
        let b = bytes[i];
        i += 1;
        if b == b'\\' {
            let Some(&esc) = bytes.get(i) else {
                break;
            };
            i += 1;
            match esc {
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b't' => out.push(b'\t'),
                b'b' => out.push(0x08),
                b'f' => out.push(0x0c),
                b'(' => out.push(b'('),
                b')' => out.push(b')'),
                b'\\' => out.push(b'\\'),
                b'\r' => {
                    if bytes.get(i) == Some(&b'\n') {
                        i += 1;
                    }
                }
                b'\n' => {}
                b'0'..=b'7' => {
                    let mut val = esc - b'0';
                    for _ in 0..2 {
                        if let Some(&d) = bytes.get(i) {
                            if (b'0'..=b'7').contains(&d) {
                                val = val.wrapping_mul(8).wrapping_add(d - b'0');
                                i += 1;
                                continue;
                            }
                        }
                        break;
                    }
                    out.push(val);
                }
                other => out.push(other),
            }
            continue;
        }
        if b == b'(' {
            depth += 1;
            out.push(b);
        } else if b == b')' {
            depth -= 1;
            if depth == 0 {
                return decode_pdf_bytes(&out);
            }
            out.push(b);
        } else {
            out.push(b);
        }
    }
    None
}

fn parse_pdf_hex(bytes: &[u8], start: usize) -> Option<String> {
    if bytes.get(start) == Some(&b'<') {
        return None;
    }
    let mut nibbles = Vec::new();
    let mut i = start;
    while i < bytes.len() && nibbles.len() < 2048 {
        let b = bytes[i];
        i += 1;
        if b == b'>' {
            if nibbles.len() % 2 == 1 {
                nibbles.push(0);
            }
            let raw: Vec<u8> = nibbles
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| (c[0] << 4) | c[1])
                .collect();
            return decode_pdf_bytes(&raw);
        }
        if let Some(v) = match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            b' ' | b'\t' | b'\r' | b'\n' | 0x0c | 0x00 => continue,
            _ => return None,
        } {
            nibbles.push(v);
        }
    }
    None
}

fn parse_pdf_title(bytes: &[u8]) -> Option<String> {
    const KEY: &[u8] = b"/Title";
    let mut offset = 0usize;
    while offset + KEY.len() < bytes.len() {
        let pos = bytes[offset..]
            .windows(KEY.len())
            .position(|w| w == KEY)?;
        let mut i = offset + pos + KEY.len();
        offset = i;
        while matches!(bytes.get(i), Some(b' ' | b'\t' | b'\r' | b'\n' | 0x0c | 0x00)) {
            i += 1;
        }
        let parsed = match bytes.get(i) {
            Some(b'(') => parse_pdf_literal(bytes, i + 1),
            Some(b'<') => parse_pdf_hex(bytes, i + 1),
            _ => None,
        };
        if parsed.is_some() {
            return parsed;
        }
    }
    None
}

fn peek_pdf_title(peek: &mut BoundedPeek<'_>, size_bytes: u64) -> Option<String> {
    if size_bytes <= TITLE_PEEK_BYTES as u64 {
        let buf = peek.read_at(0, TITLE_PEEK_BYTES)?;
        return parse_pdf_title(&buf);
    }
    let half = TITLE_PEEK_BYTES / 2;
    let head = peek.read_at(0, half)?;
    let tail = peek.read_at(size_bytes - half as u64, half)?;
    parse_pdf_title(&tail).or_else(|| parse_pdf_title(&head))
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn extract_dc_title(xml: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(xml).ok()?;
    let mut reader = quick_xml::Reader::from_str(text);
    let mut in_title = false;
    let mut out = String::new();
    loop {
        match reader.read_event().ok()? {
            quick_xml::events::Event::Start(e) if e.local_name().as_ref() == "title" => {
                in_title = true;
                out.clear();
            }
            quick_xml::events::Event::End(e) if in_title && e.local_name().as_ref() == "title" => {
                return normalize_title(&out);
            }
            quick_xml::events::Event::Text(t) if in_title => out.push_str(&t),
            quick_xml::events::Event::CData(c) if in_title => out.push_str(&c),
            quick_xml::events::Event::GeneralRef(r) if in_title => {
                let ch = match r.resolve_char_ref() {
                    Ok(Some(ch)) => Some(ch),
                    _ => match &*r {
                        "amp" => Some('&'),
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "quot" => Some('"'),
                        "apos" => Some('\''),
                        _ => None,
                    },
                };
                out.extend(ch);
            }
            quick_xml::events::Event::Eof => return None,
            _ => {}
        }
    }
}

fn inflate_zip_entry(method: u16, compressed: &[u8]) -> Option<Vec<u8>> {
    match method {
        0 => Some(compressed[..compressed.len().min(TITLE_PEEK_BYTES)].to_vec()),
        8 => {
            let mut out = Vec::new();
            flate2::read::DeflateDecoder::new(compressed)
                .take(TITLE_PEEK_BYTES as u64)
                .read_to_end(&mut out)
                .ok()?;
            Some(out)
        }
        _ => None,
    }
}

fn find_core_in_cdir(cdir: &[u8], count: u16) -> Option<(u16, usize, u64)> {
    const CDIR_SIG: u32 = 0x0201_4b50;
    let mut at = 0usize;
    for _ in 0..count {
        if u32_at(cdir, at) != Some(CDIR_SIG) {
            return None;
        }
        let method = u16_at(cdir, at + 10)?;
        let compressed = u32_at(cdir, at + 20)? as usize;
        let name_len = usize::from(u16_at(cdir, at + 28)?);
        let extra_len = usize::from(u16_at(cdir, at + 30)?);
        let comment_len = usize::from(u16_at(cdir, at + 32)?);
        let local_offset = u32_at(cdir, at + 42)? as u64;
        let name = cdir.get(at + 46..at + 46 + name_len)?;
        if name.eq_ignore_ascii_case(b"docProps/core.xml") {
            return Some((method, compressed, local_offset));
        }
        at += 46 + name_len + extra_len + comment_len;
    }
    None
}

fn title_from_local_header(buf: &[u8], method: u16, compressed: usize) -> Option<String> {
    const LOCAL_SIG: u32 = 0x0403_4b50;
    if u32_at(buf, 0) != Some(LOCAL_SIG) {
        return None;
    }
    let name_len = usize::from(u16_at(buf, 26)?);
    let extra_len = usize::from(u16_at(buf, 28)?);
    let start = 30 + name_len + extra_len;
    let data = buf.get(start..start.checked_add(compressed)?)?;
    let xml = inflate_zip_entry(method, data)?;
    extract_dc_title(&xml)
}

fn peek_docx_title(peek: &mut BoundedPeek<'_>, size_bytes: u64) -> Option<String> {
    const EOCD_SIG: u32 = 0x0605_4b50;
    const LOCAL_SIG: u32 = 0x0403_4b50;

    if size_bytes <= TITLE_PEEK_BYTES as u64 {
        let buf = peek.read_at(0, TITLE_PEEK_BYTES)?;
        if let Some(eocd) = (0..=buf.len().saturating_sub(22))
            .rev()
            .find(|&i| u32_at(&buf, i) == Some(EOCD_SIG))
        {
            let count = u16_at(&buf, eocd + 10)?;
            let cdir_offset = u32_at(&buf, eocd + 16)? as usize;
            if count != u16::MAX && cdir_offset < buf.len() {
                if let Some((method, compressed, local_offset)) =
                    find_core_in_cdir(&buf[cdir_offset..], count)
                {
                    if let Some(slice) = buf.get(local_offset as usize..) {
                        return title_from_local_header(slice, method, compressed);
                    }
                }
            }
        }
        let mut at = 0usize;
        while u32_at(&buf, at) == Some(LOCAL_SIG) {
            let method = u16_at(&buf, at + 8)?;
            let compressed = u32_at(&buf, at + 18)? as usize;
            let name_len = usize::from(u16_at(&buf, at + 26)?);
            let extra_len = usize::from(u16_at(&buf, at + 28)?);
            let name = buf.get(at + 30..at + 30 + name_len)?;
            let next = at + 30 + name_len + extra_len + compressed;
            if name.eq_ignore_ascii_case(b"docProps/core.xml") {
                return title_from_local_header(&buf[at..], method, compressed);
            }
            if next <= at || next >= buf.len() {
                break;
            }
            at = next;
        }
        return None;
    }

    let tail_len = (size_bytes as usize).min(512);
    let tail_start = size_bytes - tail_len as u64;
    let tail = peek.read_at(tail_start, tail_len)?;
    let eocd = (0..=tail.len().saturating_sub(22))
        .rev()
        .find(|&i| u32_at(&tail, i) == Some(EOCD_SIG))?;
    let count = u16_at(&tail, eocd + 10)?;
    let cdir_size = u32_at(&tail, eocd + 12)? as usize;
    let cdir_offset = u32_at(&tail, eocd + 16)? as u64;
    if count == u16::MAX || cdir_offset == u32::MAX as u64 {
        return None;
    }

    let owned_cdir;
    let cdir_slice = if cdir_offset >= tail_start
        && (cdir_offset - tail_start) as usize + cdir_size <= tail.len()
    {
        let start = (cdir_offset - tail_start) as usize;
        &tail[start..start + cdir_size]
    } else if cdir_size <= peek.remaining().saturating_sub(64) {
        owned_cdir = peek.read_at(cdir_offset, cdir_size)?;
        &owned_cdir
    } else {
        return None;
    };

    let (method, compressed, local_offset) = find_core_in_cdir(cdir_slice, count)?;
    if compressed > peek.remaining() {
        return None;
    }
    let local_buf = peek.read_at(local_offset, peek.remaining())?;
    title_from_local_header(&local_buf, method, compressed)
}

/// Peeks a document's embedded title (`<= 4096` B total read budget) without failing registration.
pub fn peek_document_title(path: &Path, kind: &str, size_bytes: u64) -> Option<String> {
    if kind != "pdf" && kind != "docx" {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut peek = BoundedPeek::new(&mut file, TITLE_PEEK_BYTES);
    match kind {
        "pdf" => peek_pdf_title(&mut peek, size_bytes),
        "docx" => peek_docx_title(&mut peek, size_bytes),
        _ => None,
    }
}

/* ---------------- the watcher ---------------- */

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    mtime_ns: u128,
    size: u64,
}

#[derive(Debug, Clone)]
struct Listed {
    name: String,
    file_id: u64,
    stamp: Stamp,
}

fn file_id(meta: &std::fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        0
    }
}

fn stamp_of(meta: &std::fs::Metadata) -> Stamp {
    Stamp {
        mtime_ns: meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos()),
        size: meta.len(),
    }
}

/// One cheap pass over the folder: names first, a stat only for candidate names.
fn list_dir(dir: &Path) -> std::io::Result<Vec<Listed>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_candidate_name(&name) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(entry.path()) else {
            continue;
        };
        if meta.is_file() {
            out.push(Listed {
                name,
                file_id: file_id(&meta),
                stamp: stamp_of(&meta),
            });
        }
    }
    Ok(out)
}

/// Remembers what the folder held, so only new names, new files and renames are announced.
/// Keyed by `(name, file id)`: a rename from `x.pdf.part` to `x.pdf` keeps the inode but gets a
/// new name, so it still counts as new.
#[derive(Debug, Default)]
struct Scanner {
    /// `true` once announced (or present at start); `false` when rejected, so it is looked at
    /// again only if it changes.
    seen: HashMap<(String, u64), (Stamp, bool)>,
}

impl Scanner {
    fn seed(&mut self, listing: Vec<Listed>) {
        for l in listing {
            self.seen.insert((l.name, l.file_id), (l.stamp, true));
        }
    }

    fn fresh(&mut self, listing: &[Listed]) -> Vec<Listed> {
        let present: std::collections::HashSet<(&str, u64)> =
            listing.iter().map(|l| (l.name.as_str(), l.file_id)).collect();
        self.seen
            .retain(|(name, id), _| present.contains(&(name.as_str(), *id)));
        listing
            .iter()
            .filter(|l| match self.seen.get(&(l.name.clone(), l.file_id)) {
                None => true,
                Some((stamp, done)) => !done && *stamp != l.stamp,
            })
            .cloned()
            .collect()
    }

    fn mark(&mut self, l: &Listed, done: bool) {
        self.seen.insert((l.name.clone(), l.file_id), (l.stamp, done));
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(f).await.ok()
}

fn emit_watcher_warning(
    dir: &Path,
    err: &std::io::Error,
    events: &broadcast::Sender<AppEvent>,
) {
    let message = if err.kind() == ErrorKind::PermissionDenied {
        "Didactum cannot see your Downloads folder, so AirDropped files will not appear. Allow it in System Settings → Privacy & Security → Files and Folders.".to_string()
    } else {
        format!("Didactum cannot watch {} for AirDropped files: {err}", dir.display())
    };
    tracing::warn!(dir = %dir.display(), error = %err, "AirDrop watcher cannot read folder");
    let _ = events.send(AppEvent::AirDropWarning { message });
}

/// Starts the watcher on its own task. Files present at start are never announced.
/// Degrades quietly on `PermissionDenied` (emits one warning and stops polling so macOS TCC
/// is never re-hit in a loop) and seeds cleanly if the watched folder appears later.
pub fn spawn_watcher(
    config: AirDropConfig,
    inbox: Arc<AirDropInbox>,
    events: broadcast::Sender<AppEvent>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let dir = config.dir.clone();
        let mut scanner = Scanner::default();
        let mut seeded = false;
        let mut warned = false;

        let baseline_dir = dir.clone();
        match blocking(move || list_dir(&baseline_dir)).await {
            Some(Ok(listing)) => {
                scanner.seed(listing);
                seeded = true;
            }
            Some(Err(err)) if err.kind() == ErrorKind::PermissionDenied => {
                emit_watcher_warning(&dir, &err, &events);
                return;
            }
            Some(Err(err)) => {
                warned = true;
                emit_watcher_warning(&dir, &err, &events);
            }
            None => {}
        }
        tracing::info!(dir = %dir.display(), "AirDrop watcher started");

        let mut ticker = tokio::time::interval_at(
            tokio::time::Instant::now() + config.interval,
            config.interval,
        );
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            let scan_dir = dir.clone();
            let Some(listing) = blocking(move || list_dir(&scan_dir)).await else {
                continue;
            };
            let listing = match listing {
                Ok(listing) => {
                    warned = false;
                    if !seeded {
                        scanner.seed(listing);
                        seeded = true;
                        continue;
                    }
                    listing
                }
                Err(err) => {
                    if err.kind() == ErrorKind::PermissionDenied {
                        if !warned {
                            emit_watcher_warning(&dir, &err, &events);
                        }
                        break;
                    }
                    if !warned {
                        warned = true;
                        emit_watcher_warning(&dir, &err, &events);
                    }
                    continue;
                }
            };

            let fresh = scanner.fresh(&listing);
            if fresh.is_empty() {
                continue;
            }
            // A file still being written changes between two looks; take it on a later pass.
            tokio::time::sleep(config.settle).await;
            for item in fresh {
                let path = dir.join(&item.name);
                let probe = path.clone();
                let Some(Ok(meta)) = blocking(move || std::fs::metadata(probe)).await else {
                    continue;
                };
                if stamp_of(&meta) != item.stamp || file_id(&meta) != item.file_id {
                    continue;
                }
                let reg_inbox = Arc::clone(&inbox);
                match blocking(move || reg_inbox.register(&path)).await {
                    Some(Ok(received)) => {
                        scanner.mark(&item, true);
                        tracing::info!(file = %received.filename, kind = received.kind, via_airdrop = received.via_airdrop, "AirDrop file received");
                        let _ = events.send(received.event());
                    }
                    Some(Err(reason)) => {
                        scanner.mark(&item, false);
                        tracing::info!(%reason, "ignored a new Downloads file");
                    }
                    None => {}
                }
            }
        }
    })
}

/* ---------------- sharing Didactum itself ---------------- */

/// The `.app` bundle this process runs from.
pub fn running_app_bundle() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot locate Didactum: {e}"))?;
    exe.ancestors()
        .find(|p| p.extension() == Some(OsStr::new("app")))
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            "Sharing works from the installed Didactum.app; this is a development build.".to_string()
        })
}

fn run(cmd: &mut std::process::Command) -> Result<(), String> {
    let out = cmd.output().map_err(|e| format!("{:?}: {e}", cmd.get_program()))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{:?} failed: {}",
            cmd.get_program(),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

const README_INSTALL: &str = "Install Didactum\n\n\
1. Drag Didactum into the Applications folder.\n\
2. Open it from Applications. If macOS says it came from the internet, Control-click it,\n   choose Open, then Open again.\n\n\
Nothing from the sender's Mac comes with it: no chats, no library, no settings.\n";

/// Builds `Didactum-<version>.dmg` in `cache_dir`, or reuses it while the bundle is unchanged.
/// The image holds only the app bundle, an Applications link and a README: learner data lives
/// outside the bundle and is never copied.
pub fn build_share_dmg(app: &Path, cache_dir: &Path, version: &str) -> Result<PathBuf, String> {
    let bundle_mtime = std::fs::metadata(app.join("Contents/Info.plist"))
        .or_else(|_| std::fs::metadata(app))
        .and_then(|m| m.modified())
        .map_err(|e| format!("cannot read {}: {e}", app.display()))?
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    std::fs::create_dir_all(cache_dir).map_err(|e| format!("{}: {e}", cache_dir.display()))?;

    let dmg = cache_dir.join(format!("Didactum-{version}.dmg"));
    let stamp_path = cache_dir.join(format!("Didactum-{version}.stamp"));
    let stamp = format!("{version}:{bundle_mtime}");
    if dmg.is_file() && std::fs::read_to_string(&stamp_path).is_ok_and(|s| s == stamp) {
        return Ok(dmg);
    }

    let staging = cache_dir.join("dmg-staging");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| format!("{}: {e}", staging.display()))?;
    let built = (|| {
        run(std::process::Command::new("/usr/bin/ditto")
            .arg(app)
            .arg(staging.join("Didactum.app")))?;
        #[cfg(unix)]
        std::os::unix::fs::symlink("/Applications", staging.join("Applications"))
            .map_err(|e| format!("Applications link: {e}"))?;
        std::fs::write(staging.join("README-Install.txt"), README_INSTALL)
            .map_err(|e| format!("README: {e}"))?;
        run(std::process::Command::new("/usr/bin/hdiutil")
            .args(["create", "-volname", "Didactum", "-srcfolder"])
            .arg(&staging)
            .args(["-ov", "-format", "UDZO"])
            .arg(&dmg))
    })();
    let _ = std::fs::remove_dir_all(&staging);
    built?;
    std::fs::write(&stamp_path, stamp).map_err(|e| format!("{}: {e}", stamp_path.display()))?;
    Ok(dmg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_finished_visible_study_files_are_candidates() {
        for ok in ["IMG_0042.HEIC", "slides.pdf", "Notes.docx", "a.jpeg", "b.png", "c.heif"] {
            assert!(is_candidate_name(ok), "{ok}");
        }
        for skip in [
            ".DS_Store",
            ".hidden.pdf",
            "slides.pdf.download",
            "slides.pdf.part",
            "photo.heic.crdownload",
            "x.tmp",
            "song.mp3",
            "README",
        ] {
            assert!(!is_candidate_name(skip), "{skip}");
        }
    }

    #[test]
    fn magic_bytes_decide_the_kind() {
        assert_eq!(kind_for_magic(b"%PDF-1.7\n"), Some("pdf"));
        assert_eq!(kind_for_magic(b"PK\x03\x04\x14\x00"), Some("docx"));
        assert_eq!(kind_for_magic(b"\x89PNG\r\n\x1a\n...."), Some("image"));
        assert_eq!(kind_for_magic(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image"));
        assert_eq!(kind_for_magic(b"\0\0\0\x18ftypheic\0\0\0\0"), Some("image"));
        assert_eq!(kind_for_magic(b"\0\0\0\x18ftypisom\0\0\0\0"), None, "an mp4 is not a photo");
        assert_eq!(kind_for_magic(b"hello"), None);
    }

    #[test]
    fn a_rename_out_of_a_partial_name_is_fresh_and_baseline_files_are_not() {
        let stamp = Stamp { mtime_ns: 1, size: 10 };
        let item = |name: &str, id| Listed { name: name.into(), file_id: id, stamp };
        let mut scanner = Scanner::default();
        scanner.seed(vec![item("old.pdf", 1)]);
        assert!(scanner.fresh(&[item("old.pdf", 1)]).is_empty());
        // Same inode, new final name.
        let fresh = scanner.fresh(&[item("old.pdf", 1), item("new.pdf", 7)]);
        assert_eq!(fresh.len(), 1);
        scanner.mark(&fresh[0], false);
        assert!(scanner.fresh(&[item("new.pdf", 7)]).is_empty(), "rejected, unchanged");
        let changed = Listed { stamp: Stamp { mtime_ns: 2, size: 11 }, ..item("new.pdf", 7) };
        assert_eq!(scanner.fresh(&[changed]).len(), 1, "rejected, then rewritten");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn permission_denied_exits_quietly_and_delayed_folder_seeds_baseline() {
        use std::os::unix::fs::PermissionsExt;

        // 1. PermissionDenied must warn once and terminate the watcher task cleanly (no spin/re-prompt loop).
        let locked_dir = std::env::temp_dir().join(format!(
            "didactum-airdrop-denied-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&locked_dir).unwrap();
        std::fs::set_permissions(&locked_dir, std::fs::Permissions::from_mode(0o000)).unwrap();

        // Only assert PermissionDenied when OS enforces chmod 000 (non-root).
        let unreadable = std::fs::read_dir(&locked_dir)
            .is_err_and(|e| e.kind() == ErrorKind::PermissionDenied);
        if unreadable {
            let (tx, mut rx) = broadcast::channel(16);
            let inbox = Arc::new(AirDropInbox::default());
            let handle = spawn_watcher(
                AirDropConfig {
                    dir: locked_dir.clone(),
                    interval: Duration::from_millis(20),
                    settle: Duration::from_millis(10),
                },
                inbox,
                tx,
            );
            tokio::time::timeout(Duration::from_secs(2), handle)
                .await
                .expect("watcher must exit cleanly on PermissionDenied instead of looping forever")
                .expect("watcher task must not panic");

            let mut warnings = 0usize;
            while let Ok(ev) = rx.try_recv() {
                if matches!(ev, AppEvent::AirDropWarning { .. }) {
                    warnings += 1;
                }
            }
            assert_eq!(warnings, 1, "PermissionDenied must emit exactly one warning");
        }
        let _ = std::fs::set_permissions(&locked_dir, std::fs::Permissions::from_mode(0o700));
        let _ = std::fs::remove_dir_all(&locked_dir);

        // 2. If watched folder is missing at boot and later appears with existing files, seed
        // them silently instead of flooding AirDropReceived, then announce genuinely new arrivals.
        let delayed_dir = std::env::temp_dir().join(format!(
            "didactum-airdrop-delayed-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let _ = std::fs::remove_dir_all(&delayed_dir);
        let (tx, mut rx) = broadcast::channel(16);
        let inbox = Arc::new(AirDropInbox::default());
        let handle = spawn_watcher(
            AirDropConfig {
                dir: delayed_dir.clone(),
                interval: Duration::from_millis(25),
                settle: Duration::from_millis(15),
            },
            inbox,
            tx,
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
        std::fs::create_dir_all(&delayed_dir).unwrap();
        std::fs::write(delayed_dir.join("preexisting.pdf"), b"%PDF-1.7\nold").unwrap();
        tokio::time::sleep(Duration::from_millis(75)).await;
        std::fs::write(delayed_dir.join("new_arrival.pdf"), b"%PDF-1.7\nnew").unwrap();

        let mut received = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(AppEvent::AirDropReceived { filename, .. })) =
                tokio::time::timeout(Duration::from_millis(50), rx.recv()).await
            {
                received.push(filename);
                break;
            }
        }
        handle.abort();
        let _ = std::fs::remove_dir_all(&delayed_dir);
        assert_eq!(
            received,
            vec!["new_arrival.pdf"],
            "pre-existing files when folder first becomes readable must be seeded, not announced"
        );
    }

    fn build_test_zip(entries: &[(&str, u16, &[u8])]) -> Vec<u8> {
        use std::io::Write;
        let mut out = Vec::new();
        let mut cdir = Vec::new();
        for (name, method, raw) in entries {
            let compressed = if *method == 8 {
                let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                enc.write_all(raw).unwrap();
                enc.finish().unwrap()
            } else {
                raw.to_vec()
            };
            let offset = out.len() as u32;
            let name_bytes = name.as_bytes();
            let crc = 0u32;
            // Local file header
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
            out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(&compressed);

            // Central directory entry
            cdir.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            cdir.extend_from_slice(&20u16.to_le_bytes());
            cdir.extend_from_slice(&20u16.to_le_bytes());
            cdir.extend_from_slice(&0u16.to_le_bytes());
            cdir.extend_from_slice(&method.to_le_bytes());
            cdir.extend_from_slice(&0u16.to_le_bytes());
            cdir.extend_from_slice(&0u16.to_le_bytes());
            cdir.extend_from_slice(&crc.to_le_bytes());
            cdir.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
            cdir.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            cdir.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            cdir.extend_from_slice(&0u16.to_le_bytes());
            cdir.extend_from_slice(&0u16.to_le_bytes());
            cdir.extend_from_slice(&0u16.to_le_bytes());
            cdir.extend_from_slice(&0u16.to_le_bytes());
            cdir.extend_from_slice(&0u32.to_le_bytes());
            cdir.extend_from_slice(&offset.to_le_bytes());
            cdir.extend_from_slice(name_bytes);
        }
        let cdir_offset = out.len() as u32;
        let cdir_size = cdir.len() as u32;
        out.extend_from_slice(&cdir);
        // EOCD
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cdir_size.to_le_bytes());
        out.extend_from_slice(&cdir_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn bounded_title_peek_extracts_pdf_and_docx_titles_within_4096_bytes() {
        let dir = std::env::temp_dir().join(format!(
            "didactum-airdrop-title-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let inbox = AirDropInbox::default();

        // 1. Small PDF with literal /Title (with escaped parens).
        let small_pdf = dir.join("small.pdf");
        std::fs::write(
            &small_pdf,
            b"%PDF-1.7\n1 0 obj\n<< /Title (Calculus \\(Unit 2\\)) >>\nendobj\n%%EOF\n",
        )
        .unwrap();
        let rec = inbox.register(&small_pdf).unwrap();
        assert_eq!(rec.title.as_deref(), Some("Calculus (Unit 2)"));

        // 2. Large (> 8 KB) PDF with UTF-16BE hex /Title near the trailer.
        let large_pdf = dir.join("large.pdf");
        let mut pdf_bytes = b"%PDF-1.7\n".to_vec();
        pdf_bytes.extend(std::iter::repeat_n(b' ', 8192));
        // UTF-16BE "Optics" -> FEFF 004F 0070 0074 0069 0063 0073
        pdf_bytes.extend_from_slice(b"\n2 0 obj\n<< /Title <FEFF004F00700074006900630073> >>\nendobj\n%%EOF\n");
        std::fs::write(&large_pdf, &pdf_bytes).unwrap();
        let rec = inbox.register(&large_pdf).unwrap();
        assert_eq!(rec.title.as_deref(), Some("Optics"));

        // 3. Large (> 8 KB) DOCX with deflated docProps/core.xml <dc:title>.
        let large_docx = dir.join("notes.docx");
        let filler = vec![b'x'; 8192];
        let core_xml = br#"<?xml version="1.0" encoding="UTF-8"?><cp:coreProperties xmlns:cp="cp" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Cell Biology &amp; Mitosis</dc:title></cp:coreProperties>"#;
        let docx_bytes = build_test_zip(&[
            ("word/document.xml", 0, &filler),
            ("docProps/core.xml", 8, core_xml),
        ]);
        std::fs::write(&large_docx, &docx_bytes).unwrap();
        let rec = inbox.register(&large_docx).unwrap();
        assert_eq!(rec.title.as_deref(), Some("Cell Biology & Mitosis"));

        // 4. PDF without /Title registers cleanly with title = None.
        let untitled_pdf = dir.join("untitled.pdf");
        std::fs::write(&untitled_pdf, b"%PDF-1.7\n1 0 obj\n<< /Author (Ada) >>\nendobj\n%%EOF\n").unwrap();
        let rec = inbox.register(&untitled_pdf).unwrap();
        assert_eq!(rec.title, None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
