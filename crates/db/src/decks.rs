use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use protocol::constants::limits;
use protocol::escape::escape_html;
use protocol::quiz::{json_script, Card};
use protocol::types::{Difficulty, ExplainerDetail, ExplainerKind, Flashcard};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};

use crate::db::{new_id, now_secs, DidactumDb};
use crate::error::DbError;
use crate::html_text::extract_plain_text;
use crate::sm2::NewFlashcard;

/// Hard ceiling on compressed `.apkg` archive bytes accepted for import.
pub const MAX_APKG_BYTES: usize = limits::ATTACHMENT_BYTES as usize;
/// Hard ceiling on inflated `collection.anki2`/`collection.anki21` SQLite bytes (zip-bomb guard).
pub const MAX_APKG_INFLATED_BYTES: u64 = limits::ATTACHMENT_BYTES;
/// Maximum flashcards imported from a single deck package or CSV/TSV file.
pub const MAX_IMPORTED_CARDS: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeckImportFormat {
    Apkg,
    Tsv,
    Csv,
}

impl DeckImportFormat {
    pub fn from_filename_and_bytes(filename: &str, bytes: &[u8]) -> Result<Self, DbError> {
        let ext = filename
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "apkg" => Ok(Self::Apkg),
            "tsv" => Ok(Self::Tsv),
            "csv" => Ok(Self::Csv),
            _ if bytes.starts_with(b"PK\x03\x04") => Ok(Self::Apkg),
            _ => Err(DbError::InvalidInput(format!(
                "unsupported flashcard deck format for '{filename}': expected .apkg, .tsv, or .csv"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeckExportFormat {
    Apkg,
    Tsv,
}

impl DeckExportFormat {
    pub fn parse(raw: &str) -> Result<Self, DbError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "apkg" | "anki" => Ok(Self::Apkg),
            "tsv" | "txt" | "quizlet" => Ok(Self::Tsv),
            other => Err(DbError::InvalidInput(format!(
                "unsupported flashcard export format '{other}': expected 'apkg' or 'tsv'"
            ))),
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Apkg => "apkg",
            Self::Tsv => "tsv",
        }
    }

    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Apkg => "application/vnd.anki.apkg",
            Self::Tsv => "text/tab-separated-values; charset=utf-8",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ParsedDeck {
    pub title: String,
    pub cards: Vec<NewFlashcard>,
    pub tags: Vec<String>,
    pub deck_hint: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExportedDeck {
    pub filename: String,
    pub mime_type: &'static str,
    pub bytes: Vec<u8>,
}

struct TempDbFile(PathBuf);

impl TempDbFile {
    fn unique(prefix: &str) -> Self {
        Self(std::env::temp_dir().join(format!("{prefix}-{}.sqlite", new_id())))
    }
}

impl Drop for TempDbFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn clean_title_stem(filename: &str) -> String {
    let base = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    let stem = base.rsplit_once('.').map_or(base, |(s, _)| s);
    let cleaned = stem
        .replace(['_', '-'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.is_empty() {
        "Imported Flashcards".to_string()
    } else {
        cleaned.chars().take(limits::TITLE_MAX).collect()
    }
}

/// Strips HTML markup and Anki `[sound:...]` tags into clean plain text via `protocol::markup`.
pub fn strip_anki_html(raw: &str) -> String {
    let without_sound = strip_sound_markers(raw);
    let (_, without_raw_blocks) = protocol::markup::extract_blocks(&without_sound, &["style", "script"]);
    let plain = extract_plain_text(&without_raw_blocks);
    if plain.is_empty() && !without_raw_blocks.trim().is_empty() {
        protocol::markup::inner_text(&without_raw_blocks)
    } else {
        plain
    }
}

fn strip_sound_markers(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find("[sound:") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 7..];
        if let Some(end) = after.find(']') {
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[at..]);
            return out;
        }
    }
    out.push_str(rest);
    out
}

/* ---------------- .apkg reader ---------------- */

#[derive(Default)]
struct AnkiModel {
    is_cloze: bool,
    reversed_ords: HashSet<i64>,
}

fn parse_anki_models(raw: &str) -> HashMap<i64, AnkiModel> {
    let mut out = HashMap::new();
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) else {
        return out;
    };
    for (id_str, model_val) in map {
        let Ok(mid) = id_str.parse::<i64>() else {
            continue;
        };
        let Some(obj) = model_val.as_object() else {
            continue;
        };
        let is_cloze = obj.get("type").and_then(Value::as_i64) == Some(1);
        let fields: Vec<String> = obj
            .get("flds")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|f| f.get("name").and_then(Value::as_str).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let mut reversed_ords = HashSet::new();
        if fields.len() >= 2 && !is_cloze {
            let f0 = format!("{{{{{}}}}}", fields[0]);
            let f1 = format!("{{{{{}}}}}", fields[1]);
            if let Some(tmpls) = obj.get("tmpls").and_then(Value::as_array) {
                for (idx, tmpl) in tmpls.iter().enumerate() {
                    let ord = tmpl
                        .get("ord")
                        .and_then(Value::as_i64)
                        .unwrap_or(idx as i64);
                    let qfmt = tmpl.get("qfmt").and_then(Value::as_str).unwrap_or("");
                    if qfmt.contains(&f1) && !qfmt.contains(&f0) {
                        reversed_ords.insert(ord);
                    }
                }
            }
        }
        out.insert(mid, AnkiModel { is_cloze, reversed_ords });
    }
    out
}

fn parse_anki_decks(raw: &str) -> HashMap<i64, String> {
    let mut out = HashMap::new();
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) else {
        return out;
    };
    for (id_str, deck_val) in map {
        let Ok(did) = id_str.parse::<i64>() else {
            continue;
        };
        if let Some(name) = deck_val.get("name").and_then(Value::as_str) {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                out.insert(did, trimmed.to_string());
            }
        }
    }
    out
}

/// Renders an Anki cloze note for `target_ord` (`0`-based -> `c1`, `c2`, ...).
fn render_cloze(raw: &str, target_ord: i64) -> (String, String) {
    let target_num = (target_ord.max(0) + 1) as usize;
    let mut front = String::with_capacity(raw.len());
    let mut back = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("{{c") {
        front.push_str(&rest[..start]);
        back.push_str(&rest[..start]);
        let after_c = &rest[start + 3..];
        let digits = after_c.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || !after_c[digits..].starts_with("::") {
            front.push_str("{{c");
            back.push_str("{{c");
            rest = after_c;
            continue;
        }
        let num = after_c[..digits].parse::<usize>().unwrap_or(0);
        let body_start = &after_c[digits + 2..];
        let Some(end) = body_start.find("}}") else {
            front.push_str(&rest[start..]);
            back.push_str(&rest[start..]);
            return (front, back);
        };
        let inner = &body_start[..end];
        let (answer, hint) = match inner.split_once("::") {
            Some((a, h)) => (a, Some(h.trim())),
            None => (inner, None),
        };
        back.push_str(answer);
        if num == target_num {
            if let Some(h) = hint.filter(|h| !h.is_empty()) {
                front.push('[');
                front.push_str(h);
                front.push(']');
            } else {
                front.push_str("[...]");
            }
        } else {
            front.push_str(answer);
        }
        rest = &body_start[end + 2..];
    }
    front.push_str(rest);
    back.push_str(rest);
    (front, back)
}

fn norm_zip_name(name: &str) -> &str {
    name.trim_start_matches("./").trim_start_matches('/')
}

/// Parses a bounded Anki `.apkg` ZIP archive into flashcards using `protocol::zip` and `rusqlite`.
pub fn parse_apkg_deck(bytes: &[u8], fallback_title: &str) -> Result<ParsedDeck, DbError> {
    if bytes.is_empty() {
        return Err(DbError::InvalidInput("flashcard package is empty".to_string()));
    }
    if bytes.len() > MAX_APKG_BYTES {
        return Err(DbError::InvalidInput(format!(
            "flashcard package exceeds {} MiB limit",
            MAX_APKG_BYTES / (1024 * 1024)
        )));
    }
    let entries = protocol::zip::list_entries(bytes)
        .map_err(|e| DbError::InvalidInput(format!("invalid .apkg archive: {e}")))?;

    let db_entry = entries
        .iter()
        .find(|e| norm_zip_name(&e.name).eq_ignore_ascii_case("collection.anki21"))
        .or_else(|| {
            entries
                .iter()
                .find(|e| norm_zip_name(&e.name).eq_ignore_ascii_case("collection.anki2"))
        });

    let Some(db_entry) = db_entry else {
        let has_anki21b = entries
            .iter()
            .any(|e| norm_zip_name(&e.name).eq_ignore_ascii_case("collection.anki21b"));
        return Err(DbError::InvalidInput(if has_anki21b {
            "Anki 23.10+ zstd-compressed .apkg (collection.anki21b) is not supported; export as legacy .apkg or .tsv".to_string()
        } else {
            "invalid .apkg archive: missing collection.anki2 or collection.anki21".to_string()
        }));
    };

    let db_bytes = protocol::zip::read_entry_bounded(
        bytes,
        db_entry,
        MAX_APKG_INFLATED_BYTES,
        MAX_APKG_INFLATED_BYTES,
        "apkg",
    )
    .map_err(|e| DbError::InvalidInput(format!("unreadable .apkg database: {e}")))?;
    if !db_bytes.starts_with(b"SQLite format 3\0") {
        return Err(DbError::InvalidInput(
            "invalid .apkg database: expected SQLite 3 collection".to_string(),
        ));
    }

    let tmp = TempDbFile::unique("didactum-apkg-in");
    std::fs::write(&tmp.0, &db_bytes)?;
    let conn = Connection::open_with_flags(&tmp.0, OpenFlags::SQLITE_OPEN_READ_ONLY)?;

    let (decks, models) = match conn.query_row("SELECT decks, models FROM col LIMIT 1", [], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    }) {
        Ok((decks_json, models_json)) => (parse_anki_decks(&decks_json), parse_anki_models(&models_json)),
        Err(_) => (HashMap::new(), HashMap::new()),
    };

    let mut rows: Vec<(i64, i64, i64, String, String)> = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT c.did, c.ord, n.mid, n.flds, n.tags
         FROM cards c
         JOIN notes n ON n.id = c.nid
         ORDER BY c.id ASC",
    ) {
        if let Ok(mapped) = stmt.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        }) {
            for row in mapped {
                rows.push(row?);
            }
        }
    }
    if rows.is_empty() {
        let mut stmt = conn.prepare("SELECT 1, 0, mid, flds, tags FROM notes ORDER BY id ASC")?;
        let mapped = stmt.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?;
        for row in mapped {
            rows.push(row?);
        }
    }

    let mut cards = Vec::new();
    let mut tags = Vec::new();
    let mut seen_tags = HashSet::new();
    let mut deck_counts: HashMap<i64, usize> = HashMap::new();

    for (did, ord, mid, flds, note_tags) in rows {
        let fields: Vec<&str> = flds.split('\x1f').collect();
        if fields.is_empty() {
            continue;
        }
        let model = models.get(&mid);
        let is_cloze = model.is_some_and(|m| m.is_cloze)
            || (fields[0].contains("{{c") && fields[0].contains("::"));

        let (front_raw, back_raw, hint_raw) = if is_cloze {
            let (cloze_front, cloze_back) = render_cloze(fields[0], ord);
            let extra = fields.get(1).copied().filter(|s| !s.trim().is_empty());
            (cloze_front, cloze_back, extra.map(str::to_string))
        } else if fields.len() >= 2 {
            let reversed = model.is_some_and(|m| m.reversed_ords.contains(&ord));
            let (f, b) = if reversed {
                (fields[1], fields[0])
            } else {
                (fields[0], fields[1])
            };
            let h = fields.get(2).copied().filter(|s| !s.trim().is_empty());
            (f.to_string(), b.to_string(), h.map(str::to_string))
        } else {
            continue;
        };

        let front = strip_anki_html(&front_raw);
        let back = strip_anki_html(&back_raw);
        if front.is_empty() || back.is_empty() {
            continue;
        }
        let hint = hint_raw
            .map(|h| strip_anki_html(&h))
            .filter(|h| !h.is_empty() && h != &back);

        *deck_counts.entry(did).or_default() += 1;
        for tag in note_tags.split_whitespace() {
            let clean = tag.trim().to_ascii_lowercase();
            if !clean.is_empty() && tags.len() < limits::TAGS_PER_EXPLAINER && seen_tags.insert(clean.clone()) {
                tags.push(clean);
            }
        }
        cards.push(NewFlashcard { front, back, hint });
        if cards.len() > MAX_IMPORTED_CARDS {
            return Err(DbError::InvalidInput(format!(
                "deck exceeds maximum of {MAX_IMPORTED_CARDS} cards"
            )));
        }
    }

    if cards.is_empty() {
        return Err(DbError::InvalidInput(
            "no valid flashcards found in .apkg archive".to_string(),
        ));
    }

    let primary_deck_name = deck_counts
        .into_iter()
        .filter_map(|(did, count)| {
            decks
                .get(&did)
                .filter(|name| !name.eq_ignore_ascii_case("Default"))
                .map(|name| (count, name.as_str()))
        })
        .max_by_key(|(count, _)| *count)
        .map(|(_, name)| name.to_string())
        .or_else(|| {
            decks
                .values()
                .find(|name| !name.eq_ignore_ascii_case("Default"))
                .cloned()
        });

    let (title, deck_hint) = match primary_deck_name {
        Some(name) => (
            name.replace("::", " — ").chars().take(limits::TITLE_MAX).collect(),
            Some(name.replace("::", ", ")),
        ),
        None => (fallback_title.to_string(), None),
    };

    Ok(ParsedDeck { title, cards, tags, deck_hint })
}

/* ---------------- CSV / TSV parser ---------------- */

fn parse_rfc4180_records(text: &str, delimiter: u8) -> Result<Vec<Vec<String>>, DbError> {
    let mut records = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut in_quotes = false;
    let mut field_started = false;

    while i < len {
        let b = bytes[i];
        if in_quotes {
            if b == b'"' {
                if bytes.get(i + 1) == Some(&b'"') {
                    field.push('"');
                    i += 2;
                } else {
                    in_quotes = false;
                    i += 1;
                }
            } else {
                let ch = text[i..].chars().next().unwrap();
                field.push(ch);
                i += ch.len_utf8();
            }
            continue;
        }
        if !field_started && b == b'"' {
            in_quotes = true;
            field_started = true;
            i += 1;
        } else if b == delimiter {
            row.push(std::mem::take(&mut field));
            field_started = false;
            i += 1;
        } else if b == b'\r' || b == b'\n' {
            if b == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                i += 1;
            }
            row.push(std::mem::take(&mut field));
            if !row.iter().all(|c| c.trim().is_empty()) {
                records.push(std::mem::take(&mut row));
            } else {
                row.clear();
            }
            field_started = false;
            i += 1;
        } else {
            let ch = text[i..].chars().next().unwrap();
            field.push(ch);
            field_started = true;
            i += ch.len_utf8();
        }
    }

    if in_quotes {
        return Err(DbError::InvalidInput(
            "unterminated quoted field in CSV/TSV deck".to_string(),
        ));
    }
    if field_started || !row.is_empty() {
        row.push(field);
        if !row.iter().all(|c| c.trim().is_empty()) {
            records.push(row);
        }
    }
    Ok(records)
}

fn is_header_row(row: &[String]) -> bool {
    if row.len() < 2 || row.len() > 4 {
        return false;
    }
    let c0 = row[0].trim().to_ascii_lowercase();
    let c1 = row[1].trim().to_ascii_lowercase();
    let front_hdr = matches!(c0.as_str(), "front" | "term" | "question" | "word" | "prompt");
    let back_hdr = matches!(c1.as_str(), "back" | "definition" | "answer" | "meaning" | "translation");
    front_hdr && back_hdr
}

fn detect_delimiter(body: &str) -> u8 {
    let first_line = body
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("");
    if first_line.contains('\t') {
        b'\t'
    } else {
        b','
    }
}

/// Parses a two/three-column CSV or TSV flashcard file (including Anki `#` metadata headers).
pub fn parse_delimited_deck(
    bytes: &[u8],
    delimiter: Option<u8>,
    fallback_title: &str,
) -> Result<ParsedDeck, DbError> {
    if bytes.is_empty() {
        return Err(DbError::InvalidInput("flashcard file is empty".to_string()));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| DbError::InvalidInput("flashcard CSV/TSV must be UTF-8 text".to_string()))?;
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);

    let mut directive_delim: Option<u8> = None;
    let mut directive_title: Option<String> = None;
    let mut html_mode = false;
    let mut tags = Vec::new();
    let mut body_start = 0usize;

    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            body_start += line.len();
            continue;
        }
        if let Some(directive) = trimmed.strip_prefix('#') {
            body_start += line.len();
            if let Some((key, val)) = directive.split_once(':') {
                let val = val.trim();
                match key.trim().to_ascii_lowercase().as_str() {
                    "separator" => match val.to_ascii_lowercase().as_str() {
                        "tab" | "\\t" => directive_delim = Some(b'\t'),
                        "comma" | "," => directive_delim = Some(b','),
                        "semicolon" | ";" => directive_delim = Some(b';'),
                        _ => {}
                    },
                    "deck" if !val.is_empty() => directive_title = Some(val.to_string()),
                    "html" => html_mode = val.eq_ignore_ascii_case("true"),
                    "tags" => {
                        for tag in val.split_whitespace() {
                            if tags.len() < limits::TAGS_PER_EXPLAINER {
                                tags.push(tag.to_ascii_lowercase());
                            }
                        }
                    }
                    _ => {}
                }
            }
            continue;
        }
        break;
    }

    let body = &text[body_start..];
    let sep = directive_delim.or(delimiter).unwrap_or_else(|| detect_delimiter(body));
    let records = parse_rfc4180_records(body, sep)?;
    let mut rows = records.into_iter().peekable();
    if rows.peek().is_some_and(|r| is_header_row(r)) {
        rows.next();
    }

    let clean_cell = |raw: &str| -> String {
        if html_mode {
            strip_anki_html(raw)
        } else {
            raw.trim().to_string()
        }
    };

    let mut cards = Vec::new();
    for row in rows {
        if row.len() < 2 {
            continue;
        }
        let front = clean_cell(&row[0]);
        let back = clean_cell(&row[1]);
        if front.is_empty() || back.is_empty() {
            continue;
        }
        let hint = row
            .get(2)
            .map(|h| clean_cell(h))
            .filter(|h| !h.is_empty());
        cards.push(NewFlashcard { front, back, hint });
        if cards.len() > MAX_IMPORTED_CARDS {
            return Err(DbError::InvalidInput(format!(
                "deck exceeds maximum of {MAX_IMPORTED_CARDS} cards"
            )));
        }
    }

    if cards.is_empty() {
        return Err(DbError::InvalidInput(
            "no two- or three-column flashcards found in CSV/TSV file".to_string(),
        ));
    }

    let (title, deck_hint) = match directive_title {
        Some(name) => (
            name.replace("::", " — ").chars().take(limits::TITLE_MAX).collect(),
            Some(name.replace("::", ", ")),
        ),
        None => (fallback_title.to_string(), None),
    };

    Ok(ParsedDeck { title, cards, tags, deck_hint })
}

/* ---------------- .apkg / .tsv writers ---------------- */

fn format_tsv_cell(raw: &str) -> String {
    if raw.contains(['\t', '\n', '\r', '"']) {
        format!("\"{}\"", raw.replace('"', "\"\""))
    } else {
        raw.to_string()
    }
}

/// Serializes flashcards as a Quizlet/Anki-compatible UTF-8 `.tsv` file.
pub fn build_tsv_bytes(cards: &[Flashcard]) -> Vec<u8> {
    let mut out = String::new();
    for card in cards {
        out.push_str(&format_tsv_cell(&card.front));
        out.push('\t');
        out.push_str(&format_tsv_cell(&card.back));
        if let Some(hint) = card.hint.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            out.push('\t');
            out.push_str(&format_tsv_cell(hint));
        }
        out.push('\n');
    }
    out.into_bytes()
}

/// Builds a standard Anki 2.1 `.apkg` archive containing `collection.anki2` and `media`.
pub fn build_apkg_bytes(title: &str, cards: &[Flashcard]) -> Result<Vec<u8>, DbError> {
    let now = now_secs().max(1);
    let now_ms = now.saturating_mul(1000);
    let deck_id: i64 = now_ms + 1;
    let model_id: i64 = now_ms + 2;
    let has_hints = cards
        .iter()
        .any(|c| c.hint.as_deref().is_some_and(|h| !h.trim().is_empty()));

    let mut fields = vec![
        json!({ "name": "Front", "ord": 0, "sticky": false, "rtl": false, "font": "Arial", "size": 20 }),
        json!({ "name": "Back", "ord": 1, "sticky": false, "rtl": false, "font": "Arial", "size": 20 }),
    ];
    let afmt = if has_hints {
        fields.push(json!({ "name": "Hint", "ord": 2, "sticky": false, "rtl": false, "font": "Arial", "size": 16 }));
        "{{FrontSide}}<hr id=answer>{{Back}}{{#Hint}}<br><small>{{Hint}}</small>{{/Hint}}"
    } else {
        "{{FrontSide}}<hr id=answer>{{Back}}"
    };

    let decks = json!({
        "1": { "id": 1, "name": "Default", "mod": now, "desc": "", "dyn": 0, "collapsed": false },
        deck_id.to_string(): { "id": deck_id, "name": title, "mod": now, "desc": "", "dyn": 0, "collapsed": false }
    });
    let models = json!({
        model_id.to_string(): {
            "id": model_id,
            "name": "Basic",
            "type": 0,
            "mod": now,
            "usn": -1,
            "sortf": 0,
            "did": deck_id,
            "flds": fields,
            "tmpls": [{
                "name": "Card 1",
                "ord": 0,
                "qfmt": "{{Front}}",
                "afmt": afmt,
                "bqfmt": "",
                "bafmt": "",
                "did": null
            }],
            "css": ".card { font-family: arial; font-size: 20px; text-align: center; }",
            "tags": []
        }
    });
    let conf = json!({ "activeDecks": [1], "curDeck": deck_id, "nextPos": cards.len() + 1 });
    let dconf = json!({ "1": { "id": 1, "name": "Default", "mod": 0, "usn": 0, "maxTaken": 60, "autoplay": true } });

    let tmp = TempDbFile::unique("didactum-apkg-out");
    {
        let conn = Connection::open(&tmp.0)?;
        conn.execute_batch(
            "CREATE TABLE col (
                id integer primary key, crt integer not null, mod integer not null, scm integer not null,
                ver integer not null, dty integer not null, usn integer not null, ls integer not null,
                conf text not null, models text not null, decks text not null, dconf text not null, tags text not null
             );
             CREATE TABLE notes (
                id integer primary key, guid text not null, mid integer not null, mod integer not null,
                usn integer not null, tags text not null, flds text not null, sfld integer not null,
                csum integer not null, flags integer not null, data text not null
             );
             CREATE TABLE cards (
                id integer primary key, nid integer not null, did integer not null, ord integer not null,
                mod integer not null, usn integer not null, type integer not null, queue integer not null,
                due integer not null, ivl integer not null, factor integer not null, reps integer not null,
                lapses integer not null, left integer not null, odue integer not null, odid integer not null,
                flags integer not null, data text not null
             );
             CREATE TABLE revlog (
                id integer primary key, cid integer not null, usn integer not null, ease integer not null,
                ivl integer not null, lastIvl integer not null, factor integer not null, time integer not null, type integer not null
             );
             CREATE TABLE graves (usn integer not null, oid integer not null, type integer not null);",
        )?;
        conn.execute(
            "INSERT INTO col (id, crt, mod, scm, ver, dty, usn, ls, conf, models, decks, dconf, tags)
             VALUES (1, ?1, ?2, ?2, 11, 0, 0, 0, ?3, ?4, ?5, ?6, '{}')",
            rusqlite::params![
                now,
                now_ms,
                conf.to_string(),
                models.to_string(),
                decks.to_string(),
                dconf.to_string(),
            ],
        )?;

        let mut note_stmt = conn.prepare(
            "INSERT INTO notes (id, guid, mid, mod, usn, tags, flds, sfld, csum, flags, data)
             VALUES (?1, ?2, ?3, ?4, -1, '', ?5, 0, 0, 0, '')",
        )?;
        let mut card_stmt = conn.prepare(
            "INSERT INTO cards (id, nid, did, ord, mod, usn, type, queue, due, ivl, factor, reps, lapses, left, odue, odid, flags, data)
             VALUES (?1, ?2, ?3, 0, ?4, -1, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0, 0, 0, 0, '')",
        )?;

        for (idx, card) in cards.iter().enumerate() {
            let nid = now_ms + 100 + idx as i64;
            let cid = now_ms + 100_000 + idx as i64;
            let front_html = escape_html(&card.front).replace('\n', "<br>");
            let back_html = escape_html(&card.back).replace('\n', "<br>");
            let flds = if has_hints {
                let hint_html = card
                    .hint
                    .as_deref()
                    .map(|h| escape_html(h).replace('\n', "<br>"))
                    .unwrap_or_default();
                format!("{front_html}\x1f{back_html}\x1f{hint_html}")
            } else {
                format!("{front_html}\x1f{back_html}")
            };
            note_stmt.execute(rusqlite::params![nid, card.id, model_id, now, flds])?;
            let card_type = if card.repetitions > 0 { 2 } else { 0 };
            let factor = (card.ease_factor * 1000.0).round() as i64;
            card_stmt.execute(rusqlite::params![
                cid,
                nid,
                deck_id,
                now,
                card_type,
                card_type,
                idx as i64 + 1,
                card.interval_days,
                factor.max(1300),
                card.repetitions,
                card.lapses,
            ])?;
        }
    }

    let db_bytes = std::fs::read(&tmp.0)?;
    protocol::zip::write_zip(&[("collection.anki2", &db_bytes), ("media", b"{}")], true)
        .map_err(|e| DbError::InvalidInput(format!("failed to package .apkg: {e}")))
}

/* ---------------- DidactumDb import / export ---------------- */

impl DidactumDb {
    /// Imports an `.apkg`, `.tsv`, or `.csv` flashcard deck into an `ExplainerKind::Flashcards`
    /// item with SM-2 flashcards, automatically filing it under the matching active syllabus
    /// subject and topic when no explicit category is given.
    pub fn import_flashcard_deck(
        &self,
        filename: &str,
        bytes: &[u8],
        title_override: Option<&str>,
        subject_override: Option<&str>,
        topic_override: Option<&str>,
    ) -> Result<ExplainerDetail, DbError> {
        let format = DeckImportFormat::from_filename_and_bytes(filename, bytes)?;
        let fallback_title = clean_title_stem(filename);
        let parsed = match format {
            DeckImportFormat::Apkg => parse_apkg_deck(bytes, &fallback_title)?,
            DeckImportFormat::Tsv => parse_delimited_deck(bytes, Some(b'\t'), &fallback_title)?,
            DeckImportFormat::Csv => parse_delimited_deck(bytes, Some(b','), &fallback_title)?,
        };

        let deck_title = title_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(limits::TITLE_MAX).collect())
            .unwrap_or(parsed.title);

        let summary = format!(
            "Spaced-repetition deck with {} imported cards.",
            parsed.cards.len()
        );

        let mut sample = String::new();
        for card in parsed.cards.iter().take(40) {
            sample.push_str(&card.front);
            sample.push(' ');
            sample.push_str(&card.back);
            sample.push('\n');
            if sample.len() >= 2000 {
                break;
            }
        }

        let (subject, topic) = if subject_override.is_some_and(|s| !s.trim().is_empty())
            || topic_override.is_some_and(|s| !s.trim().is_empty())
        {
            self.snap_category_to_active_syllabus(subject_override, topic_override)?
        } else {
            self.classify_under_active_syllabus(
                &deck_title,
                &summary,
                &parsed.tags,
                parsed.deck_hint.as_deref().unwrap_or(""),
                &sample,
            )?
            .map(|(s, t)| (Some(s), t))
            .unwrap_or((None, None))
        };

        let card_items: Vec<Value> = parsed
            .cards
            .iter()
            .map(|c| {
                Card {
                    front: c.front.clone(),
                    back: c.back.clone(),
                    hint: c.hint.clone(),
                }
                .to_json()
            })
            .collect();
        let html_body = format!(
            "<didactum-flashcards data-title=\"{}\">\n{}\n</didactum-flashcards>",
            escape_html(&deck_title),
            json_script(&card_items),
        );

        let detail = self.create_explainer(crate::explainers::CreateExplainerInput {
            title: deck_title,
            slug: None,
            kind: ExplainerKind::Flashcards,
            difficulty: Difficulty::Intermediate,
            summary,
            subject,
            topic,
            tags: parsed.tags,
            pinned: false,
            html_body,
            version_note: Some("Imported flashcard deck".to_string()),
            state: None,
            store: None,
        })?;

        if let Err(err) = self.add_flashcards(&detail.summary.id, parsed.cards) {
            let _ = self.delete_explainer(&detail.summary.id);
            return Err(err);
        }

        self.get_explainer(&detail.summary.id)
    }

    /// Exports a deck's flashcards as a portable `.apkg` or `.tsv` package for peer sharing,
    /// preserving original card order (`created_at ASC, rowid ASC`) regardless of study progress.
    pub fn export_flashcard_deck(
        &self,
        id_or_slug: &str,
        format: DeckExportFormat,
    ) -> Result<ExportedDeck, DbError> {
        let detail = self.get_explainer(id_or_slug)?;
        let cards: Vec<Flashcard> = self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT f.id, f.explainer_id, e.title, f.front, f.back, f.hint,
                        f.ease_factor, f.interval_days, f.repetitions, f.lapses,
                        f.due_at, f.last_reviewed_at
                 FROM flashcards f
                 JOIN explainers e ON e.id = f.explainer_id
                 WHERE f.explainer_id = ?1
                 ORDER BY f.created_at ASC, f.rowid ASC",
            )?;
            let rows = stmt
                .query_map(rusqlite::params![detail.summary.id], |row| {
                    Ok(Flashcard {
                        id: row.get(0)?,
                        explainer_id: row.get(1)?,
                        explainer_title: row.get(2)?,
                        front: row.get(3)?,
                        back: row.get(4)?,
                        hint: row.get(5)?,
                        ease_factor: row.get(6)?,
                        interval_days: row.get(7)?,
                        repetitions: row.get(8)?,
                        lapses: row.get(9)?,
                        due_at: row.get(10)?,
                        last_reviewed_at: row.get(11)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })?;
        if cards.is_empty() {
            return Err(DbError::InvalidInput(
                "this deck has no flashcards to export".to_string(),
            ));
        }
        let bytes = match format {
            DeckExportFormat::Tsv => build_tsv_bytes(&cards),
            DeckExportFormat::Apkg => build_apkg_bytes(&detail.summary.title, &cards)?,
        };
        Ok(ExportedDeck {
            filename: format!("{}.{}", detail.summary.slug, format.extension()),
            mime_type: format.mime_type(),
            bytes,
        })
    }
}
