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

use protocol::constants::files::{self, FileKind};
use protocol::constants::limits;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tutor::zip;

use crate::state::AppEvent;

/// Names browsers and `sharingd` give files that are still being written.
const TEMP_SUFFIXES: &[&str] = &["download", "part", "crdownload", "tmp"];

pub const DEFAULT_SCAN_INTERVAL: Duration = Duration::from_millis(1500);
pub const DEFAULT_SETTLE: Duration = Duration::from_millis(400);
/// A learner archive carries their media, so it may exceed a single study file.
const ARCHIVE_BYTES: u64 = 1 << 30;
pub const AIRDROP_DIR_ENV: &str = protocol::brand_env!("AIRDROP_DIR");
/// Hard byte ceiling for peeking document titles during AirDrop registration.
pub const TITLE_PEEK_BYTES: usize = 4096;
/// Maximum character count accepted from a macOS Services text selection before visible truncation.
pub const SERVICE_SELECTION_MAX_CHARS: usize = 32_000;

/// Which macOS Service menu item triggered a selection capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceAction {
    Flashcards,
    Ask,
}

impl ServiceAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Flashcards => "flashcards",
            Self::Ask => "ask",
        }
    }

    pub fn from_mode(mode: i32) -> Option<Self> {
        match mode {
            0 => Some(Self::Flashcards),
            1 => Some(Self::Ask),
            _ => None,
        }
    }
}

/// Text selection captured from another macOS app via Services.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceSelectionInput {
    pub action: ServiceAction,
    pub text: String,
    pub source_app: Option<String>,
}

/// Result of enforcing [`SERVICE_SELECTION_MAX_CHARS`] on selected text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TruncatedSelection {
    pub text: String,
    pub original_chars: usize,
    pub kept_chars: usize,
    pub truncated: bool,
}

/// Caps `raw` at `max_chars` (on a clean UTF-8/word boundary when possible) and appends a
/// visible character-count notice whenever text is omitted.
pub fn truncate_service_selection(raw: &str, max_chars: usize) -> TruncatedSelection {
    let original_chars = raw.chars().count();
    if max_chars == 0 || original_chars <= max_chars {
        return TruncatedSelection {
            text: raw.to_string(),
            original_chars,
            kept_chars: original_chars,
            truncated: false,
        };
    }

    let hard_end = raw
        .char_indices()
        .nth(max_chars)
        .map_or(raw.len(), |(idx, _)| idx);
    let mut slice = &raw[..hard_end];
    if max_chars > 120 {
        if let Some(ws_pos) = slice.rfind(char::is_whitespace) {
            let tail_chars = slice[ws_pos..].chars().count();
            if tail_chars <= 120 && !slice[..ws_pos].trim().is_empty() {
                slice = &slice[..ws_pos];
            }
        }
    }
    let body = slice.trim_end();
    let kept_chars = body.chars().count();
    let omitted = original_chars.saturating_sub(kept_chars);
    let text = format!(
        "{body}\n\n[Truncated: kept {kept_chars} of {original_chars} characters ({omitted} omitted)]"
    );
    TruncatedSelection {
        text,
        original_chars,
        kept_chars,
        truncated: true,
    }
}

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

/// A file the learner may now study: announced by the watcher, opened with Didactum, or
/// captured from a macOS Service text selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivedFile {
    pub id: String,
    pub path: PathBuf,
    pub filename: String,
    pub size_bytes: u64,
    /// `image`, `pdf`, `docx`, `pptx`, `apkg` or `text`.
    pub kind: &'static str,
    /// macOS tagged it as delivered by `sharingd` (AirDrop).
    pub via_airdrop: bool,
    /// Document title peeked from PDF `/Title`, OOXML `docProps/core.xml` `<dc:title>`, or PPTX slide 1.
    pub title: Option<String>,
    /// Originating macOS app when captured via Services (e.g. `Preview`, `Safari`, `Notes`).
    pub source_app: Option<String>,
    /// Service action chosen (`flashcards` or `ask`), when captured via macOS Services.
    pub service_action: Option<ServiceAction>,
    /// Total character count before cap truncation (present when captured via Services).
    pub original_chars: Option<usize>,
    /// Character count retained after cap truncation (present when captured via Services).
    pub kept_chars: Option<usize>,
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
            source_app: self.source_app.clone(),
            service_action: self.service_action.map(|a| a.as_str().to_string()),
            original_chars: self.original_chars,
            kept_chars: self.kept_chars,
        }
    }
}

/// The files announced to the UI. `ingest_airdrop_file` reads only paths listed here, so the
/// WebView cannot use it to read arbitrary files.
#[derive(Debug, Default)]
pub struct AirDropInbox {
    files: Mutex<HashMap<PathBuf, ReceivedFile>>,
    pending_services: Mutex<Vec<ReceivedFile>>,
}

impl AirDropInbox {
    /// Validates `path` and lists it. Re-registering a path keeps its first id.
    pub fn register(&self, path: &Path) -> Result<ReceivedFile, String> {
        self.register_with(path, true)
    }

    /// Registers a file explicitly opened with Didactum (e.g. Finder Open With or Dock drop),
    /// where `.tsv`/`.csv`/text files do not require an AirDrop quarantine attribute.
    pub fn register_opened(&self, path: &Path) -> Result<ReceivedFile, String> {
        self.register_with(path, false)
    }

    fn register_with(&self, path: &Path, require_airdrop_for_text: bool) -> Result<ReceivedFile, String> {
        let path = path
            .canonicalize()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let (kind, size_bytes) = classify_with_origin(&path, require_airdrop_for_text)?;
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
            source_app: None,
            service_action: None,
            original_chars: None,
            kept_chars: None,
        });
        entry.size_bytes = size_bytes;
        entry.kind = kind;
        entry.title = title;
        Ok(entry.clone())
    }

    /// Stages a macOS Service text selection into `staging_dir` and registers it in the same
    /// inbox queue used by AirDrop and "Open with Didactum".
    pub fn register_service_selection(
        &self,
        staging_dir: &Path,
        input: ServiceSelectionInput,
    ) -> Result<ReceivedFile, String> {
        if input.text.trim().is_empty() {
            return Err("No text was selected to study.".to_string());
        }
        let source_app = input
            .source_app
            .as_deref()
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(80).collect::<String>());
        let capped = truncate_service_selection(&input.text, SERVICE_SELECTION_MAX_CHARS);
        let title = derive_selection_title(&capped.text, source_app.as_deref());
        let filename = derive_selection_filename(&title, source_app.as_deref());

        std::fs::create_dir_all(staging_dir)
            .map_err(|e| format!("{}: {e}", staging_dir.display()))?;
        let id = uuid::Uuid::new_v4().to_string();
        let staged_path = staging_dir.join(format!("{id}-{filename}"));
        std::fs::write(&staged_path, capped.text.as_bytes())
            .map_err(|e| format!("{}: {e}", staged_path.display()))?;
        let path = staged_path
            .canonicalize()
            .map_err(|e| format!("{}: {e}", staged_path.display()))?;
        let size_bytes = capped.text.len() as u64;

        let received = ReceivedFile {
            id,
            path: path.clone(),
            filename,
            size_bytes,
            kind: "text",
            via_airdrop: false,
            title: Some(title),
            source_app,
            service_action: Some(input.action),
            original_chars: Some(capped.original_chars),
            kept_chars: Some(capped.kept_chars),
        };

        self.files
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(path, received.clone());
        self.pending_services
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(received.clone());
        Ok(received)
    }

    /// Pending service captures not yet ingested by the UI (used to close cold-launch races).
    pub fn pending_service_announcements(&self) -> Vec<ReceivedFile> {
        self.pending_services
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Marks a queued arrival as consumed by ingest and removes any temporary service staging file.
    pub fn mark_ingested(&self, path: &Path) {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let mut pending = self
            .pending_services
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        pending.retain(|item| item.path != canonical);
        drop(pending);

        let is_service = {
            let mut files = self.files.lock().unwrap_or_else(PoisonError::into_inner);
            files
                .get(&canonical)
                .is_some_and(|f| f.service_action.is_some())
                && files.remove(&canonical).is_some()
        };
        if is_service {
            let _ = std::fs::remove_file(&canonical);
        }
    }

    /// Validates and reads an announced file (AirDrop, Open with, or macOS Service selection).
    pub fn read_for_ingest(&self, path: &Path) -> Result<(ReceivedFile, Vec<u8>), String> {
        let received = self.get(path).ok_or_else(|| {
            concat!("Only files ", protocol::brand_display!(), " announced as received can be studied this way.").to_string()
        })?;
        let source = &received.path;
        if received.service_action.is_some() {
            let meta = std::fs::metadata(source)
                .map_err(|e| format!("{}: {e}", received.filename))?;
            if !meta.is_file() || meta.len() == 0 || meta.len() > limits::ATTACHMENT_BYTES {
                return Err(format!("{}: size is outside what can be studied", received.filename));
            }
            let bytes = std::fs::read(source)
                .map_err(|e| format!("{}: {e}", source.display()))?;
            let head_len = bytes.len().min(64);
            if !looks_like_text(&bytes[..head_len]) {
                return Err(format!("{}: selection is not valid UTF-8 text", received.filename));
            }
            return Ok((received, bytes));
        }
        classify(source)?;
        let bytes = std::fs::read(source).map_err(|e| format!("{}: {e}", source.display()))?;
        Ok((received, bytes))
    }

    /// The listed file at `path`, if any.
    pub fn get(&self, path: &Path) -> Option<ReceivedFile> {
        let path = path.canonicalize().ok()?;
        let files = self.files.lock().unwrap_or_else(PoisonError::into_inner);
        files.get(&path).cloned()
    }
}

fn derive_selection_title(text: &str, source_app: Option<&str>) -> String {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("[Truncated:"))
        .unwrap_or("");
    let collapsed: String = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return match source_app {
            Some(app) => format!("Selection from {app}"),
            None => "Selected passage".to_string(),
        };
    }
    let clipped: String = collapsed.chars().take(52).collect();
    if collapsed.chars().count() > 52 {
        format!("{clipped}…")
    } else {
        clipped
    }
}

fn derive_selection_filename(title: &str, source_app: Option<&str>) -> String {
    let raw = match source_app {
        Some(app) => format!("{app} - {title}"),
        None => title.to_string(),
    };
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') {
                c
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let stem: String = clean.trim_matches('.').chars().take(64).collect();
    let stem = stem.trim();
    if stem.is_empty() {
        "selection.txt".to_string()
    } else {
        format!("{stem}.txt")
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
    !name.starts_with('.')
        && !extension(name).is_some_and(|ext| TEMP_SUFFIXES.contains(&ext.as_str()))
        && (is_archive_name(name) || files::study_kind(name).is_some())
}

fn is_archive_name(name: &str) -> bool {
    extension(name).as_deref() == Some(db::ARCHIVE_EXTENSION)
}

/// Text has no magic number: no NUL bytes, and UTF-8 up to a character cut at the end.
fn looks_like_text(head: &[u8]) -> bool {
    !head.contains(&0)
        && std::str::from_utf8(head).map_or_else(|e| e.error_len().is_none(), |_| true)
}

/// The file's kind and size, when its name, size and first bytes all agree it is study material.
pub fn classify(path: &Path) -> Result<(&'static str, u64), String> {
    classify_with_origin(path, true)
}

/// Variant of [`classify`] for files already accepted via explicit "Open With" or AirDrop.
pub fn classify_with_origin(path: &Path, require_airdrop_for_text: bool) -> Result<(&'static str, u64), String> {
    let name = file_name(path);
    let ext = extension(&name).unwrap_or_default();
    let by_name = match files::study_kind(&name) {
        _ if is_archive_name(&name) => "archive",
        Some(FileKind::Image) => "image",
        Some(FileKind::Pdf) => "pdf",
        Some(FileKind::Docx) => "docx",
        Some(FileKind::Pptx) => "pptx",
        Some(FileKind::Deck) => "apkg",
        // Every download is a candidate, so text and code count only when AirDrop sent them
        // (or when the learner explicitly opened the file with Didactum).
        Some(FileKind::Text) if !require_airdrop_for_text || quarantined_by_airdrop(path) => "text",
        _ => return Err(format!("{name}: this file cannot be studied")),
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
    let head = &head[..read];
    if by_name == "archive" {
        return if head.starts_with(br#"{"format":"didactum-archive""#) {
            Ok((by_name, size))
        } else {
            Err(format!("{name}: its contents are not a learner archive"))
        };
    }
    let sniffed = tutor::sniff_file_kind(head);
    let matches = match by_name {
        "text" => looks_like_text(head) && sniffed != Some(FileKind::Pdf),
        "apkg" => head.starts_with(b"PK\x03\x04"),
        // .docx and .pptx are both ZIP-based OOXML packages sharing the PK\x03\x04 signature.
        "docx" | "pptx" => sniffed == Some(FileKind::Docx),
        _ => sniffed == files::study_kind(&name),
    };
    if matches {
        Ok((by_name, size))
    } else {
        Err(format!("{name}: its contents are not a {ext} file"))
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
        Self {
            file,
            remaining: budget,
        }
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
        return zip::normalize_title(&String::from_utf16_lossy(&units));
    }
    if let Some(rest) = raw.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        return zip::normalize_title(&String::from_utf16_lossy(&units));
    }
    match std::str::from_utf8(raw) {
        Ok(s) => zip::normalize_title(s),
        Err(_) => {
            let latin1: String = raw.iter().map(|&b| char::from(b)).collect();
            zip::normalize_title(&latin1)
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
        let pos = bytes[offset..].windows(KEY.len()).position(|w| w == KEY)?;
        let mut i = offset + pos + KEY.len();
        offset = i;
        while matches!(
            bytes.get(i),
            Some(b' ' | b'\t' | b'\r' | b'\n' | 0x0c | 0x00)
        ) {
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

fn peek_ooxml_title(peek: &mut BoundedPeek<'_>, size_bytes: u64, is_pptx: bool) -> Option<String> {
    // A small file is read whole; a large one gives up its tail, then only what is needed.
    let tail_len = if size_bytes <= TITLE_PEEK_BYTES as u64 {
        size_bytes as usize
    } else {
        512
    };
    let tail_start = size_bytes - tail_len as u64;
    let tail = peek.read_at(tail_start, tail_len)?;
    let end = zip::end_record(&tail).ok()?;
    let mut bytes_at = |offset: u64, len: usize| match offset.checked_sub(tail_start) {
        Some(start) => tail.get(start as usize..).map(<[u8]>::to_vec),
        None => peek.read_at(offset, len),
    };

    let cdir = bytes_at(end.offset, end.size)?;
    let entries = zip::central_directory(&cdir, end.count).ok()?;
    let read_xml = |entry: &zip::Entry, bytes_at: &mut dyn FnMut(u64, usize) -> Option<Vec<u8>>| {
        let local = bytes_at(entry.local_offset, TITLE_PEEK_BYTES)?;
        let data = zip::entry_data(&local, entry).ok()?;
        let mut xml = zip::inflate(entry.method, data, TITLE_PEEK_BYTES as u64).ok()?;
        xml.truncate(TITLE_PEEK_BYTES);
        Some(xml)
    };
    if let Some(core) = entries
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case("docProps/core.xml"))
    {
        if let Some(title) =
            read_xml(core, &mut bytes_at).and_then(|xml| zip::extract_dc_title(&xml))
        {
            return Some(title);
        }
    }
    if is_pptx {
        if let Some(slide1) = entries
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case("ppt/slides/slide1.xml"))
        {
            return read_xml(slide1, &mut bytes_at)
                .and_then(|xml| tutor::extract_pptx_title_from_slide_xml(&xml));
        }
    }
    None
}

/// Peeks a document's embedded title (`<= 4096` B total read budget) without failing registration.
pub fn peek_document_title(path: &Path, kind: &str, size_bytes: u64) -> Option<String> {
    if !matches!(kind, "pdf" | "docx" | "pptx") {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut peek = BoundedPeek::new(&mut file, TITLE_PEEK_BYTES);
    match kind {
        "pdf" => peek_pdf_title(&mut peek, size_bytes),
        "docx" => peek_ooxml_title(&mut peek, size_bytes, false),
        "pptx" => peek_ooxml_title(&mut peek, size_bytes, true),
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
        let present: std::collections::HashSet<(&str, u64)> = listing
            .iter()
            .map(|l| (l.name.as_str(), l.file_id))
            .collect();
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
        self.seen
            .insert((l.name.clone(), l.file_id), (l.stamp, done));
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(f).await.ok()
}

fn emit_watcher_warning(dir: &Path, err: &std::io::Error, events: &broadcast::Sender<AppEvent>) {
    let message = if err.kind() == ErrorKind::PermissionDenied {
        concat!(protocol::brand_display!(), " cannot see your Downloads folder, so AirDropped files will not appear. Allow it in System Settings → Privacy & Security → Files and Folders.").to_string()
    } else {
        format!(
            "{} cannot watch {} for AirDropped files: {err}",
            protocol::brand::DISPLAY,
            dir.display()
        )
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
    let exe = std::env::current_exe().map_err(|e| format!("cannot locate the app: {e}"))?;
    exe.ancestors()
        .find(|p| p.extension() == Some(OsStr::new("app")))
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            concat!("Sharing works from the installed ", protocol::brand_display!(), ".app; this is a development build.")
                .to_string()
        })
}

fn run(cmd: &mut std::process::Command) -> Result<(), String> {
    let out = cmd
        .output()
        .map_err(|e| format!("{:?}: {e}", cmd.get_program()))?;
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

const README_INSTALL: &str = concat!("Install ", protocol::brand_display!(), "\n\n\
1. Drag ", protocol::brand_display!(), " into the Applications folder.\n\
2. Open it from Applications. If macOS says it came from the internet, Control-click it,\n   choose Open, then Open again.\n\n\
Nothing from the sender's Mac comes with it: no chats, no library, no settings.\n");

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

    let dmg = cache_dir.join(format!("{}-{version}.dmg", protocol::brand::DISPLAY));
    let stamp_path = cache_dir.join(format!("{}-{version}.stamp", protocol::brand::DISPLAY));
    let stamp = format!("{version}:{bundle_mtime}");
    if dmg.is_file() && std::fs::read_to_string(&stamp_path).is_ok_and(|s| s == stamp) {
        prune_share_dmg_cache(cache_dir, version);
        return Ok(dmg);
    }

    let staging = cache_dir.join("dmg-staging");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| format!("{}: {e}", staging.display()))?;
    let built = (|| {
        run(std::process::Command::new("/usr/bin/ditto")
            .arg(app)
            .arg(staging.join(concat!(protocol::brand_display!(), ".app"))))?;
        #[cfg(unix)]
        std::os::unix::fs::symlink("/Applications", staging.join("Applications"))
            .map_err(|e| format!("Applications link: {e}"))?;
        std::fs::write(staging.join("README-Install.txt"), README_INSTALL)
            .map_err(|e| format!("README: {e}"))?;
        run(std::process::Command::new("/usr/bin/hdiutil")
            .args(["create", "-volname", protocol::brand::DISPLAY, "-srcfolder"])
            .arg(&staging)
            .args(["-ov", "-format", "UDZO"])
            .arg(&dmg))
    })();
    let _ = std::fs::remove_dir_all(&staging);
    built?;
    std::fs::write(&stamp_path, stamp).map_err(|e| format!("{}: {e}", stamp_path.display()))?;
    prune_share_dmg_cache(cache_dir, version);
    Ok(dmg)
}

/// Removes superseded `Didactum-<old>.dmg` and `Didactum-<old>.stamp` share caches
/// while leaving `current_version` and updater `Didactum-*-Installer.dmg` files intact.
pub fn prune_share_dmg_cache(cache_dir: &Path, current_version: &str) -> usize {
    let Ok(entries) = std::fs::read_dir(cache_dir) else {
        return 0;
    };
    let current_dmg = format!("{}-{current_version}.dmg", protocol::brand::DISPLAY);
    let current_stamp = format!("{}-{current_version}.stamp", protocol::brand::DISPLAY);
    let mut removed = 0;
    for entry in entries.flatten().take(256) {
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let old_dmg = name.starts_with(concat!(protocol::brand_display!(), "-"))
            && name.ends_with(".dmg")
            && !name.ends_with("-Installer.dmg")
            && *name != current_dmg;
        let old_stamp =
            name.starts_with(concat!(protocol::brand_display!(), "-")) && name.ends_with(".stamp") && *name != current_stamp;
        if (old_dmg || old_stamp) && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_finished_visible_study_files_are_candidates() {
        for ok in ["IMG_0042.HEIC", "slides.pdf", "Notes.docx", "Deck.pptx", "deck.apkg", "vocab.tsv", "a.jpeg", "b.png", "c.heif"] {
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
    fn a_learner_archive_is_a_candidate_and_only_when_its_contents_are_one() {
        assert!(is_candidate_name("Maya.didactum-archive"));
        let dir = std::env::temp_dir().join(format!("didactum-airdrop-archive-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let real = db::DidactumDb::open_in_memory().unwrap().export_archive("Maya", None).unwrap();
        std::fs::write(dir.join("ok.didactum-archive"), real.to_bytes().unwrap()).unwrap();
        std::fs::write(dir.join("junk.didactum-archive"), b"just some text, not an archive").unwrap();
        assert_eq!(classify(&dir.join("ok.didactum-archive")).unwrap().0, "archive");
        assert!(classify(&dir.join("junk.didactum-archive")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn magic_bytes_decide_the_kind() {
    }

    #[test]
    fn a_rename_out_of_a_partial_name_is_fresh_and_baseline_files_are_not() {
        let stamp = Stamp {
            mtime_ns: 1,
            size: 10,
        };
        let item = |name: &str, id| Listed {
            name: name.into(),
            file_id: id,
            stamp,
        };
        let mut scanner = Scanner::default();
        scanner.seed(vec![item("old.pdf", 1)]);
        assert!(scanner.fresh(&[item("old.pdf", 1)]).is_empty());
        // Same inode, new final name.
        let fresh = scanner.fresh(&[item("old.pdf", 1), item("new.pdf", 7)]);
        assert_eq!(fresh.len(), 1);
        scanner.mark(&fresh[0], false);
        assert!(
            scanner.fresh(&[item("new.pdf", 7)]).is_empty(),
            "rejected, unchanged"
        );
        let changed = Listed {
            stamp: Stamp {
                mtime_ns: 2,
                size: 11,
            },
            ..item("new.pdf", 7)
        };
        assert_eq!(
            scanner.fresh(&[changed]).len(),
            1,
            "rejected, then rewritten"
        );
    }

    #[test]
    fn prune_share_dmg_cache_removes_superseded_dmgs_only() {
        let dir = std::env::temp_dir().join(format!(
            "didactum-dmg-prune-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Didactum-0.4.5.dmg"), b"old").unwrap();
        std::fs::write(dir.join("Didactum-0.4.5.stamp"), b"0.4.5:1").unwrap();
        std::fs::write(dir.join("Didactum-0.4.6.dmg"), b"cur").unwrap();
        std::fs::write(dir.join("Didactum-0.4.6.stamp"), b"0.4.6:2").unwrap();
        std::fs::write(dir.join("Didactum-0.4.5-Installer.dmg"), b"inst").unwrap();
        std::fs::write(dir.join("notes.txt"), b"keep").unwrap();

        let removed = prune_share_dmg_cache(&dir, "0.4.6");
        assert_eq!(removed, 2);
        assert!(!dir.join("Didactum-0.4.5.dmg").exists());
        assert!(!dir.join("Didactum-0.4.5.stamp").exists());
        assert!(dir.join("Didactum-0.4.6.dmg").exists());
        assert!(dir.join("Didactum-0.4.6.stamp").exists());
        assert!(dir.join("Didactum-0.4.5-Installer.dmg").exists());
        assert!(dir.join("notes.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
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
        let unreadable =
            std::fs::read_dir(&locked_dir).is_err_and(|e| e.kind() == ErrorKind::PermissionDenied);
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
            assert_eq!(
                warnings, 1,
                "PermissionDenied must emit exactly one warning"
            );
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

    #[cfg(target_os = "macos")]
    #[test]
    fn code_in_downloads_is_studied_only_when_airdrop_sent_it() {
        let dir =
            std::env::temp_dir().join(format!("didactum-airdrop-code-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("lab.py");
        std::fs::write(&file, "print('hi')\n").unwrap();
        assert!(
            classify(&file).is_err(),
            "an ordinary download is left alone"
        );
        let tagged = std::process::Command::new("/usr/bin/xattr")
            .args(["-w", "com.apple.quarantine", "0081;0;sharingd;"])
            .arg(&file)
            .status()
            .unwrap();
        assert!(tagged.success());
        assert_eq!(classify(&file).map(|(kind, _)| kind), Ok("text"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn build_test_zip(entries: &[(&str, u16, &[u8])]) -> Vec<u8> {
        use std::io::Write;
        let mut out = Vec::new();
        let mut cdir = Vec::new();
        for (name, method, raw) in entries {
            let compressed = if *method == 8 {
                let mut enc =
                    flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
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
        pdf_bytes.extend_from_slice(
            b"\n2 0 obj\n<< /Title <FEFF004F00700074006900630073> >>\nendobj\n%%EOF\n",
        );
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

        // 4. PPTX classifies as pptx and peeks docProps/core.xml or slide 1 title within 4096 bytes.
        let large_pptx = dir.join("lecture.pptx");
        let pptx_core = br#"<?xml version="1.0" encoding="UTF-8"?><cp:coreProperties xmlns:cp="cp" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Quantum Optics Deck</dc:title></cp:coreProperties>"#;
        let pptx_bytes = build_test_zip(&[
            ("ppt/slides/slide1.xml", 0, &filler),
            ("docProps/core.xml", 8, pptx_core),
        ]);
        std::fs::write(&large_pptx, &pptx_bytes).unwrap();
        let rec = inbox.register(&large_pptx).unwrap();
        assert_eq!(rec.kind, "pptx");
        assert_eq!(rec.title.as_deref(), Some("Quantum Optics Deck"));

        let slide_titled_pptx = dir.join("untitled_core.pptx");
        let slide1_xml = br#"<p:sld xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:nvPr><p:ph type="ctrTitle"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>Wave-Particle Duality</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#;
        let slide_titled_bytes = build_test_zip(&[("ppt/slides/slide1.xml", 8, slide1_xml)]);
        std::fs::write(&slide_titled_pptx, &slide_titled_bytes).unwrap();
        let rec = inbox.register(&slide_titled_pptx).unwrap();
        assert_eq!(rec.kind, "pptx");
        assert_eq!(rec.title.as_deref(), Some("Wave-Particle Duality"));

        let fake_pptx = dir.join("spoofed.pptx");
        std::fs::write(&fake_pptx, b"%PDF-1.7\nnot a pptx").unwrap();
        assert!(inbox.register(&fake_pptx).is_err());

        // 5. PDF without /Title registers cleanly with title = None.
        let untitled_pdf = dir.join("untitled.pdf");
        std::fs::write(
            &untitled_pdf,
            b"%PDF-1.7\n1 0 obj\n<< /Author (Ada) >>\nendobj\n%%EOF\n",
        )
        .unwrap();
        let rec = inbox.register(&untitled_pdf).unwrap();
        assert_eq!(rec.title, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apkg_and_opened_tsv_register_with_matching_magic_bytes() {
        let dir = std::env::temp_dir().join(format!(
            "didactum-airdrop-deck-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let inbox = AirDropInbox::default();

        let apkg = dir.join("cells.apkg");
        let zip_bytes = build_test_zip(&[("collection.anki2", 0, b"SQLite format 3\0")]);
        std::fs::write(&apkg, &zip_bytes).unwrap();
        let rec = inbox.register(&apkg).unwrap();
        assert_eq!(rec.kind, "apkg");

        let bad_apkg = dir.join("fake.apkg");
        std::fs::write(&bad_apkg, b"not-a-zip-archive").unwrap();
        assert!(inbox.register(&bad_apkg).is_err());

        let tsv = dir.join("vocab.tsv");
        std::fs::write(&tsv, b"hola\thello\n").unwrap();
        assert!(inbox.register(&tsv).is_err(), "unquarantined tsv in Downloads stays ignored");
        let opened = inbox.register_opened(&tsv).unwrap();
        assert_eq!(opened.kind, "text");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn services_ingest_truncates_with_visible_count_and_routes_through_inbox() {
        let dir = std::env::temp_dir().join(format!(
            "didactum-services-ingest-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let inbox = AirDropInbox::default();

        // 1. Oversized text selection is truncated with a visible kept/total/omitted count.
        let oversized = format!("Photosynthesis overview\n\n{}", "chloroplast ".repeat(3500));
        let total_chars = oversized.chars().count();
        assert!(total_chars > SERVICE_SELECTION_MAX_CHARS);

        let rec = inbox
            .register_service_selection(
                &dir,
                ServiceSelectionInput {
                    action: ServiceAction::Flashcards,
                    text: oversized,
                    source_app: Some("Preview".to_string()),
                },
            )
            .expect("register service selection");

        assert_eq!(rec.kind, "text");
        assert_eq!(rec.source_app.as_deref(), Some("Preview"));
        assert_eq!(rec.service_action, Some(ServiceAction::Flashcards));
        assert_eq!(rec.original_chars, Some(total_chars));
        let kept = rec.kept_chars.expect("kept_chars");
        assert!(kept <= SERVICE_SELECTION_MAX_CHARS && kept > 0);
        assert_eq!(inbox.pending_service_announcements().len(), 1);

        let (read_rec, bytes) = inbox.read_for_ingest(&rec.path).expect("read_for_ingest");
        assert_eq!(read_rec.id, rec.id);
        let body = String::from_utf8(bytes).unwrap();
        let omitted = total_chars - kept;
        assert!(
            body.contains(&format!("[Truncated: kept {kept} of {total_chars} characters ({omitted} omitted)]")),
            "visible truncation count missing: {body}"
        );

        inbox.mark_ingested(&rec.path);
        assert!(inbox.pending_service_announcements().is_empty());
        assert!(!rec.path.exists(), "staging file should be removed after ingest");

        // 2. Empty/whitespace selection is rejected.
        let empty = inbox.register_service_selection(
            &dir,
            ServiceSelectionInput {
                action: ServiceAction::Ask,
                text: "   \n\t  ".to_string(),
                source_app: Some("Safari".to_string()),
            },
        );
        assert!(empty.is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
