//! Portable learner archives and conflict-free merging.
//!
//! An archive carries a learner's lessons, version history, concept links, SM-2 card schedules,
//! quiz attempts and the files under their blob directory. Merging two diverged copies is
//! additive and order-independent: lessons are matched by id, then by slug (two Macs that each
//! seeded or wrote "Waves" share one lesson), quiz attempts only ever append, a card keeps its
//! furthest review progress, and a lesson's versions are unioned (a version number both sides took
//! for different content is moved to a fresh number, never overwritten, and the page files move
//! with it). The lesson shows its newest version; progress never rolls a rewrite back.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{params_from_iter, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::db::{new_id, now_secs, sync_explainer_fts_many, DidactumDb};
use crate::error::DbError;

pub const ARCHIVE_FORMAT: &str = "didactum-archive";
pub const ARCHIVE_VERSION: i64 = 2;
/// File extension of an exported archive, without the dot.
pub const ARCHIVE_EXTENSION: &str = "didactum-archive";

const LEGACY_ARCHIVE_KINDS: &[&str] = &["lesson", "quiz", "flashcards", "explainer", "cheatsheet"];

type Row = Map<String, Value>;

const SUBJECT_COLS: &[&str] = &["id", "slug", "name", "color", "icon", "sort_order", "created_at", "updated_at"];
const TOPIC_COLS: &[&str] = &["id", "subject_id", "slug", "name", "sort_order", "created_at", "updated_at"];
const EXPLAINER_COLS: &[&str] = &[
    "id", "slug", "title", "kind", "difficulty", "summary", "subject_id", "topic_id", "tags_json", "pinned",
    "mastery_score", "current_version", "state_json", "state_revision", "store_json", "body_text", "created_at",
    "updated_at", "last_studied_at", "deleted_at",
];
const VERSION_COLS: &[&str] = &["id", "explainer_id", "version", "note", "title", "body_text", "created_at"];
const LINK_COLS: &[&str] = &["source_id", "target_id", "relation", "created_at"];
const CARD_COLS: &[&str] = &[
    "id", "explainer_id", "front", "back", "hint", "ease_factor", "interval_days", "repetitions", "lapses", "due_at",
    "last_reviewed_at", "created_at", "updated_at", "stage_uuid",
];
const QUIZ_COLS: &[&str] =
    &["id", "explainer_id", "score", "correct_count", "total_count", "missed_concepts_json", "created_at"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveBlob {
    /// Path under the learner's blob directory, `/`-separated.
    pub path: String,
    pub sha256: String,
    pub size: u64,
    /// Standard base64.
    pub data: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Archive {
    pub format: String,
    pub version: i64,
    pub learner: String,
    pub subjects: Vec<Row>,
    pub topics: Vec<Row>,
    pub explainers: Vec<Row>,
    pub explainer_versions: Vec<Row>,
    pub explainer_links: Vec<Row>,
    pub flashcards: Vec<Row>,
    pub quiz_attempts: Vec<Row>,
    pub blobs: Vec<ArchiveBlob>,
}

impl Archive {
    pub fn to_bytes(&self) -> Result<Vec<u8>, DbError> {
        Ok(serde_json::to_vec(self)?)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DbError> {
        let archive: Archive = serde_json::from_slice(bytes)
            .map_err(|_| DbError::InvalidInput(concat!("this is not a ", protocol::brand_display!(), " archive").to_string()))?;
        if archive.format != ARCHIVE_FORMAT {
            return Err(DbError::InvalidInput(concat!("this is not a ", protocol::brand_display!(), " archive").to_string()));
        }
        if archive.version > ARCHIVE_VERSION {
            return Err(DbError::InvalidInput(concat!("this archive was made by a newer ", protocol::brand_display!()).to_string()));
        }
        Ok(archive)
    }
}

/// What a merge changed. Nothing local is ever removed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeReport {
    pub lessons_added: u32,
    pub lessons_updated: u32,
    /// Lessons where this Mac had the newer copy and kept it.
    pub lessons_kept_newer: u32,
    pub versions_added: u32,
    pub flashcards_added: u32,
    pub flashcards_merged: u32,
    pub quiz_attempts_added: u32,
    /// Incoming attempts this Mac already had.
    pub quiz_attempts_preserved: u32,
    pub links_added: u32,
    pub blobs_added: u32,
    /// Files whose bytes differ from the local copy at the same path: the local file stays.
    pub blobs_kept_local: u32,
    /// Where the pre-merge copy of the database was saved.
    pub snapshot: Option<String>,
}

impl MergeReport {
    /// Adds another merge's counts to this one.
    pub fn absorb(&mut self, o: &Self) {
        self.lessons_added += o.lessons_added;
        self.lessons_updated += o.lessons_updated;
        self.lessons_kept_newer += o.lessons_kept_newer;
        self.versions_added += o.versions_added;
        self.flashcards_added += o.flashcards_added;
        self.flashcards_merged += o.flashcards_merged;
        self.quiz_attempts_added += o.quiz_attempts_added;
        self.quiz_attempts_preserved += o.quiz_attempts_preserved;
        self.links_added += o.links_added;
        self.blobs_added += o.blobs_added;
        self.blobs_kept_local += o.blobs_kept_local;
    }
}

fn sql_to_json(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::from(i),
        ValueRef::Real(f) => serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number),
        ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(_) => Value::Null,
    }
}

fn json_to_sql(v: &Value) -> SqlValue {
    match v {
        Value::Null => SqlValue::Null,
        Value::Bool(b) => SqlValue::Integer(i64::from(*b)),
        Value::Number(n) => n.as_i64().map_or_else(|| SqlValue::Real(n.as_f64().unwrap_or(0.0)), SqlValue::Integer),
        Value::String(s) => SqlValue::Text(s.clone()),
        other => SqlValue::Text(other.to_string()),
    }
}

fn select_rows(conn: &Connection, table: &str, cols: &[&str], order: &str) -> Result<Vec<Row>, DbError> {
    let sql = format!("SELECT {} FROM {table} ORDER BY {order}", cols.join(", "));
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |r| {
        let mut row = Row::new();
        for (i, c) in cols.iter().enumerate() {
            row.insert((*c).to_string(), sql_to_json(r.get_ref(i)?));
        }
        Ok(row)
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn select_where(conn: &Connection, table: &str, cols: &[&str], clause: &str, args: &[&str]) -> Result<Vec<Row>, DbError> {
    let sql = format!("SELECT {} FROM {table} WHERE {clause}", cols.join(", "));
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(args.iter()), |r| {
        let mut row = Row::new();
        for (i, c) in cols.iter().enumerate() {
            row.insert((*c).to_string(), sql_to_json(r.get_ref(i)?));
        }
        Ok(row)
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn insert_row(conn: &Connection, table: &str, cols: &[&str], row: &Row) -> Result<(), DbError> {
    let marks = (1..=cols.len()).map(|i| format!("?{i}")).collect::<Vec<_>>().join(", ");
    let sql = format!("INSERT INTO {table} ({}) VALUES ({marks})", cols.join(", "));
    let values: Vec<SqlValue> = cols.iter().map(|c| json_to_sql(row.get(*c).unwrap_or(&Value::Null))).collect();
    conn.execute(&sql, params_from_iter(values))?;
    Ok(())
}

fn s(row: &Row, key: &str) -> String {
    row.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}
fn i(row: &Row, key: &str) -> i64 {
    row.get(key).and_then(Value::as_i64).unwrap_or(0)
}
fn oi(row: &Row, key: &str) -> Option<i64> {
    row.get(key).and_then(Value::as_i64)
}
fn f(row: &Row, key: &str) -> f64 {
    row.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn sha_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn walk_blobs(root: &Path, dir: &Path, out: &mut Vec<ArchiveBlob>) -> Result<(), DbError> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            continue;
        }
        let path = entry.path();
        if kind.is_dir() {
            walk_blobs(root, &path, out)?;
        } else if kind.is_file() {
            let bytes = std::fs::read(&path)?;
            let rel = path
                .strip_prefix(root)
                .map_err(|_| DbError::InvalidInput("blob outside its directory".to_string()))?
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push(ArchiveBlob { path: rel, sha256: sha_hex(&bytes), size: bytes.len() as u64, data: B64.encode(&bytes) });
        }
    }
    Ok(())
}

/// A blob path that stays inside the blob directory: plain names only.
fn safe_blob_path(root: &Path, rel: &str) -> Result<PathBuf, DbError> {
    let mut out = root.to_path_buf();
    let mut any = false;
    for part in rel.split('/') {
        let ok = !part.is_empty()
            && !part.starts_with('.')
            && Path::new(part).components().all(|c| matches!(c, Component::Normal(_)))
            && !part.contains('\\');
        if !ok {
            return Err(DbError::InvalidInput(format!("archive file path is not allowed: {rel}")));
        }
        out.push(part);
        any = true;
    }
    if !any {
        return Err(DbError::InvalidInput("archive file path is empty".to_string()));
    }
    Ok(out)
}

impl DidactumDb {
    /// Everything this learner has studied, as a deterministic archive: rows and files are
    /// sorted, so the same data always produces the same bytes.
    pub fn export_archive(&self, learner: &str, blobs_dir: Option<&Path>) -> Result<Archive, DbError> {
        let mut blobs = Vec::new();
        if let Some(dir) = blobs_dir.filter(|d| d.is_dir()) {
            walk_blobs(dir, dir, &mut blobs)?;
        }
        self.read(|c| {
            let explainers = select_rows(c, "explainers", EXPLAINER_COLS, "id")?;
            let version = if explainers
                .iter()
                .any(|row| !LEGACY_ARCHIVE_KINDS.contains(&s(row, "kind").as_str()))
            {
                ARCHIVE_VERSION
            } else {
                1
            };
            Ok(Archive {
                format: ARCHIVE_FORMAT.to_string(),
                version,
                learner: learner.to_string(),
                subjects: select_rows(c, "subjects", SUBJECT_COLS, "id")?,
                topics: select_rows(c, "topics", TOPIC_COLS, "id")?,
                explainers,
                explainer_versions: select_rows(c, "explainer_versions", VERSION_COLS, "id")?,
                explainer_links: select_rows(c, "explainer_links", LINK_COLS, "source_id, target_id, relation")?,
                flashcards: select_rows(c, "flashcards", CARD_COLS, "id")?,
                quiz_attempts: select_rows(c, "quiz_attempts", QUIZ_COLS, "id")?,
                blobs,
            })
        })
    }

    /// Merges `archive` into this database in one transaction. A copy of the database is saved
    /// first under `snapshot_dir`; any failure leaves the learner exactly as they were.
    pub fn merge_archive(
        &self,
        archive: &Archive,
        blobs_dir: Option<&Path>,
        snapshot_dir: Option<&Path>,
    ) -> Result<MergeReport, DbError> {
        if archive.format != ARCHIVE_FORMAT || archive.version > ARCHIVE_VERSION {
            return Err(DbError::InvalidInput(concat!("this is not a ", protocol::brand_display!(), " archive").to_string()));
        }
        // Verify every file before touching anything.
        let mut planned = Vec::new();
        for blob in &archive.blobs {
            let bytes = B64
                .decode(&blob.data)
                .map_err(|_| DbError::InvalidInput(format!("archive file is damaged: {}", blob.path)))?;
            if sha_hex(&bytes) != blob.sha256.to_ascii_lowercase() {
                return Err(DbError::InvalidInput(format!("archive file is damaged: {}", blob.path)));
            }
            if let Some(root) = blobs_dir {
                safe_blob_path(root, &blob.path)?;
                planned.push((blob.path.clone(), bytes));
            }
        }

        let snapshot = match snapshot_dir {
            Some(dir) => Some(self.snapshot_to(dir)?),
            None => None,
        };

        // Files move inside the transaction: an I/O failure undoes them and rolls the rows back.
        let mut report = self.write_tx(|tx| {
            let (mut report, files) = merge_rows(tx, archive, blobs_dir)?;
            if let Some(root) = blobs_dir {
                apply_files(root, &planned, &files, &mut report)?;
            }
            Ok(report)
        })?;
        report.snapshot = snapshot.map(|p| p.display().to_string());
        Ok(report)
    }

    /// Saves a consistent copy of the database into `dir` and returns its path.
    pub fn snapshot_to(&self, dir: &Path) -> Result<PathBuf, DbError> {
        std::fs::create_dir_all(dir)?;
        let target = dir.join(format!("pre-merge-{}-{}.db", now_secs(), &new_id()[..8]));
        let quoted = target.to_string_lossy().replace('\'', "''");
        let conn = self
            .writer_lock()?;
        conn.execute_batch(&format!("VACUUM INTO '{quoted}'"))?;
        Ok(target)
    }
}

/// Where a merge put each lesson version: pages live at `explainers/<id>/v<version>/`.
#[derive(Default)]
struct FileMoves {
    /// Incoming `(lesson id, version)` -> the `(lesson id, version)` it became here.
    incoming: HashMap<(String, i64), (String, i64)>,
    /// Versions already here that took a new number: `(lesson id, from, to)`.
    local: Vec<(String, i64, i64)>,
}

fn remapped_path(rel: &str, files: &FileMoves) -> String {
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.len() >= 4 && parts[0] == "explainers" {
        if let Some(no) = parts[2].strip_prefix('v').and_then(|n| n.parse::<i64>().ok()) {
            if let Some((id, new)) = files.incoming.get(&(parts[1].to_string(), no)) {
                return format!("explainers/{id}/v{new}/{}", parts[3..].join("/"));
            }
        }
    }
    rel.to_string()
}

enum Undo {
    Remove(PathBuf),
    Rename(PathBuf, PathBuf),
}

fn apply_files(root: &Path, planned: &[(String, Vec<u8>)], files: &FileMoves, report: &mut MergeReport) -> Result<(), DbError> {
    let mut undo: Vec<Undo> = Vec::new();
    let result = write_files(root, planned, files, report, &mut undo);
    if result.is_err() {
        for step in undo.into_iter().rev() {
            match step {
                Undo::Remove(p) => {
                    let _ = std::fs::remove_file(p);
                }
                Undo::Rename(from, to) => {
                    let _ = std::fs::rename(from, to);
                }
            }
        }
    }
    result
}

fn write_files(
    root: &Path,
    planned: &[(String, Vec<u8>)],
    files: &FileMoves,
    report: &mut MergeReport,
    undo: &mut Vec<Undo>,
) -> Result<(), DbError> {
    // Versions that took a new number move aside first, so two that swap never collide.
    let mut parked = Vec::new();
    for (id, from, to) in &files.local {
        let src = root.join("explainers").join(id).join(format!("v{from}"));
        if src.is_dir() {
            let tmp = src.with_file_name(format!(".mv-{}", new_id()));
            std::fs::rename(&src, &tmp)?;
            undo.push(Undo::Rename(tmp.clone(), src));
            parked.push((tmp, root.join("explainers").join(id).join(format!("v{to}"))));
        }
    }
    for (tmp, dst) in parked {
        std::fs::rename(&tmp, &dst)?;
        undo.push(Undo::Rename(dst, tmp));
    }
    for (rel, bytes) in planned {
        let path = safe_blob_path(root, &remapped_path(rel, files))?;
        match std::fs::read(&path) {
            Ok(existing) if sha_hex(&existing) == sha_hex(bytes) => {}
            Ok(_) => report.blobs_kept_local += 1,
            Err(_) => {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let tmp = path.with_file_name(format!(".tmp-{}", new_id()));
                let landed = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, &path));
                if let Err(e) = landed {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(e.into());
                }
                undo.push(Undo::Remove(path));
                report.blobs_added += 1;
            }
        }
    }
    Ok(())
}

fn req<'a>(row: &'a Row, key: &str) -> Result<&'a Value, DbError> {
    row.get(key).ok_or_else(|| DbError::InvalidInput(format!("archive row is missing field: {key}")))
}

fn hash_dir_files(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) -> Result<(), DbError> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            continue;
        }
        let path = entry.path();
        if kind.is_dir() {
            hash_dir_files(base, &path, out)?;
        } else if kind.is_file() {
            let rel = path
                .strip_prefix(base)
                .map_err(|_| DbError::InvalidInput("blob outside version directory".to_string()))?
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.insert(rel, sha_hex(&std::fs::read(&path)?));
        }
    }
    Ok(())
}

fn fingerprint_files(files: &BTreeMap<String, String>) -> String {
    if files.is_empty() {
        return String::new();
    }
    let mut h = Sha256::new();
    for (rel, sha) in files {
        h.update(rel.as_bytes());
        h.update([0]);
        h.update(sha.as_bytes());
        h.update(b"\n");
    }
    hex::encode(h.finalize())
}

fn merge_rows(tx: &Connection, a: &Archive, blobs_dir: Option<&Path>) -> Result<(MergeReport, FileMoves), DbError> {
    let mut files = FileMoves::default();
    let mut lesson_map: HashMap<String, String> = HashMap::new();
    let mut report = MergeReport::default();
    let mut touched: BTreeSet<String> = BTreeSet::new();
    let mut inc_blob_map: HashMap<(String, i64), BTreeMap<String, String>> = HashMap::new();
    for blob in &a.blobs {
        let parts: Vec<&str> = blob.path.split('/').collect();
        if parts.len() >= 4 && parts[0] == "explainers" {
            if let Some(no) = parts[2].strip_prefix('v').and_then(|n| n.parse::<i64>().ok()) {
                inc_blob_map
                    .entry((parts[1].to_string(), no))
                    .or_default()
                    .insert(parts[3..].join("/"), blob.sha256.to_ascii_lowercase());
            }
        }
    }

    // Subjects and topics: matched by id, then by name slug, so two Macs that each created
    // "Physics" end up with one.
    let mut subject_map: HashMap<String, String> = HashMap::new();
    for row in &a.subjects {
        let id = s(row, "id");
        let local: Option<String> = tx
            .query_row("SELECT id FROM subjects WHERE id = ?1 OR slug = ?2 ORDER BY id = ?1 DESC LIMIT 1", [&id, &s(row, "slug")], |r| r.get(0))
            .optional()?;
        match local {
            Some(l) => {
                subject_map.insert(id, l);
            }
            None => {
                insert_row(tx, "subjects", SUBJECT_COLS, row)?;
                subject_map.insert(id.clone(), id);
            }
        }
    }
    let mut topic_map: HashMap<String, String> = HashMap::new();
    for row in &a.topics {
        let id = s(row, "id");
        let subject = subject_map.get(&s(row, "subject_id")).cloned().unwrap_or_else(|| s(row, "subject_id"));
        let local: Option<String> = tx
            .query_row(
                "SELECT id FROM topics WHERE id = ?1 OR (subject_id = ?2 AND slug = ?3) ORDER BY id = ?1 DESC LIMIT 1",
                [&id, &subject, &s(row, "slug")],
                |r| r.get(0),
            )
            .optional()?;
        match local {
            Some(l) => {
                topic_map.insert(id, l);
            }
            None => {
                let mut fixed = row.clone();
                fixed.insert("subject_id".into(), Value::String(subject));
                insert_row(tx, "topics", TOPIC_COLS, &fixed)?;
                topic_map.insert(id.clone(), id);
            }
        }
    }

    // Lessons.
    let mut incoming_versions: BTreeMap<String, Vec<Row>> = BTreeMap::new();
    for v in &a.explainer_versions {
        incoming_versions.entry(s(v, "explainer_id")).or_default().push(v.clone());
    }
    for inc in &a.explainers {
        let inc_id = s(inc, "id");
        let mut inc = inc.clone();
        remap(&mut inc, "subject_id", &subject_map);
        remap(&mut inc, "topic_id", &topic_map);
        let local = select_where(
            tx,
            "explainers",
            EXPLAINER_COLS,
            "id = ?1 OR slug = ?2 ORDER BY id = ?1 DESC",
            &[&inc_id, &s(&inc, "slug")],
        )?
        .into_iter()
        .next();
        let id = local.as_ref().map_or_else(|| inc_id.clone(), |l| s(l, "id"));
        lesson_map.insert(inc_id.clone(), id.clone());
        inc.insert("id".into(), Value::String(id.clone()));
        let local_versions = select_where(tx, "explainer_versions", VERSION_COLS, "explainer_id = ?1", &[&id])?;
        let inc_versions = incoming_versions.remove(&inc_id).unwrap_or_default();
        let cur_id = |row: &Row, versions: &[Row]| -> Option<String> {
            versions.iter().find(|v| i(v, "version") == i(row, "current_version")).map(|v| s(v, "id"))
        };

        // Versions: union by id (a version both sides numbered differently keeps the lower number),
        // merge identical number + text + page files, then move clashes to fresh numbers.
        let before: BTreeSet<String> = local_versions.iter().map(|v| s(v, "id")).collect();
        let local_fp = |ver: i64| -> Result<String, DbError> {
            let Some(root) = blobs_dir else {
                return Ok(String::new());
            };
            let dir = root.join("explainers").join(&id).join(format!("v{ver}"));
            if !dir.is_dir() {
                return Ok(String::new());
            }
            let mut map = BTreeMap::new();
            hash_dir_files(&dir, &dir, &mut map)?;
            Ok(fingerprint_files(&map))
        };
        let inc_fp = |ver: i64| -> String {
            inc_blob_map.get(&(inc_id.clone(), ver)).map_or_else(String::new, fingerprint_files)
        };
        let mut by_id: BTreeMap<String, (Row, String)> = BTreeMap::new();
        for v in &local_versions {
            let fp = local_fp(i(v, "version"))?;
            let slot = by_id.entry(s(v, "id")).or_insert_with(|| (v.clone(), fp.clone()));
            if i(v, "version") < i(&slot.0, "version") {
                *slot = (v.clone(), fp);
            }
        }
        for v in &inc_versions {
            let fp = inc_fp(i(v, "version"));
            let slot = by_id.entry(s(v, "id")).or_insert_with(|| (v.clone(), fp.clone()));
            if i(v, "version") < i(&slot.0, "version") {
                *slot = (v.clone(), fp);
            }
        }
        let mut union: BTreeMap<String, Row> = BTreeMap::new();
        let mut alias: HashMap<String, String> = HashMap::new();
        let mut by_content: HashMap<(i64, String, String), String> = HashMap::new();
        for (vid, (v, fp)) in by_id {
            let key = (i(&v, "version"), s(&v, "body_text"), fp);
            if let Some(canon) = by_content.get(&key) {
                alias.insert(vid, canon.clone());
                continue;
            }
            by_content.insert(key, vid.clone());
            union.insert(vid, v);
        }
        let canon = |vid: &str| alias.get(vid).cloned().unwrap_or_else(|| vid.to_string());
        let mut max_no = union.values().map(|v| i(v, "version")).max().unwrap_or(0);
        let mut groups: BTreeMap<i64, Vec<String>> = BTreeMap::new();
        for (vid, v) in &union {
            groups.entry(i(v, "version")).or_default().push(vid.clone());
        }
        let mut final_no: HashMap<String, i64> = HashMap::new();
        let mut moved = Vec::new();
        for (no, mut ids) in groups {
            ids.sort_by_key(|vid| (i(&union[vid], "created_at"), vid.clone()));
            final_no.insert(ids[0].clone(), no);
            moved.extend(ids.into_iter().skip(1));
        }
        for vid in moved {
            max_no += 1;
            final_no.insert(vid, max_no);
        }
        let number_of = |vid: &str| final_no[&canon(vid)];
        for v in &local_versions {
            let (old, new) = (i(v, "version"), number_of(&s(v, "id")));
            if old != new {
                files.local.push((id.clone(), old, new));
            }
        }
        for v in &inc_versions {
            files.incoming.insert((inc_id.clone(), i(v, "version")), (id.clone(), number_of(&s(v, "id"))));
        }

        let (inc_cur, loc_cur) = (cur_id(&inc, &inc_versions).map(|c| canon(&c)), local.as_ref().and_then(|l| cur_id(l, &local_versions)).map(|c| canon(&c)));
        let (merged_row, win_cur) = match &local {
            None => {
                report.lessons_added += 1;
                (inc.clone(), inc_cur)
            }
            Some(l) => {
                // Progress (a quiz bumps `updated_at`) must not roll back a rewrite: the lesson shows
                // its newest version, and only when both sides are on the same one does the newer row win.
                let row_inc_newer = (i(&inc, "updated_at"), i(&inc, "state_revision"), s(&inc, "body_text"))
                    > (i(l, "updated_at"), i(l, "state_revision"), s(l, "body_text"));
                let newest = |c: &Option<String>| c.as_ref().map(|c| (i(&union[c], "created_at"), number_of(c), c.clone()));
                let content_inc = match (&inc_cur, &loc_cur) {
                    (Some(x), Some(y)) if x != y => newest(&inc_cur) > newest(&loc_cur),
                    _ => row_inc_newer,
                };
                let differs = EXPLAINER_COLS.iter().any(|c| {
                    !matches!(*c, "id" | "slug" | "mastery_score" | "last_studied_at" | "created_at" | "updated_at")
                        && l.get(*c) != inc.get(*c)
                });
                let mut row = if content_inc { inc.clone() } else { l.clone() };
                row.insert("slug".into(), req(l, "slug")?.clone());
                row.insert("id".into(), Value::String(id.clone()));
                let del_inc = (i(&inc, "updated_at"), oi(&inc, "deleted_at").is_some(), oi(&inc, "deleted_at").unwrap_or(0))
                    > (i(l, "updated_at"), oi(l, "deleted_at").is_some(), oi(l, "deleted_at").unwrap_or(0));
                row.insert("deleted_at".into(), if del_inc { inc.get("deleted_at") } else { l.get("deleted_at") }.cloned().unwrap_or(Value::Null));
                row.insert("mastery_score".into(), Value::from(f(l, "mastery_score").max(f(&inc, "mastery_score"))));
                row.insert("last_studied_at".into(), opt_max(oi(l, "last_studied_at"), oi(&inc, "last_studied_at")));
                row.insert("created_at".into(), Value::from(i(l, "created_at").min(i(&inc, "created_at"))));
                row.insert("updated_at".into(), Value::from(i(l, "updated_at").max(i(&inc, "updated_at"))));
                if differs {
                    if content_inc {
                        report.lessons_updated += 1;
                    } else {
                        report.lessons_kept_newer += 1;
                    }
                }
                (row, if content_inc { inc_cur } else { loc_cur })
            }
        };

        if local.is_none() {
            insert_row(tx, "explainers", EXPLAINER_COLS, &merged_row)?;
        }
        tx.execute("DELETE FROM explainer_versions WHERE explainer_id = ?1", [&id])?;
        for (vid, mut v) in union.clone() {
            v.insert("version".into(), Value::from(final_no[&vid]));
            v.insert("explainer_id".into(), Value::String(id.clone()));
            insert_row(tx, "explainer_versions", VERSION_COLS, &v)?;
            if !before.contains(&vid) {
                report.versions_added += 1;
            }
        }
        for (vid, canon) in &alias {
            tx.execute(
                "UPDATE OR IGNORE conversation_trail SET version_id = ?2 WHERE version_id = ?1",
                rusqlite::params![vid, canon],
            )?;
            tx.execute(
                "DELETE FROM conversation_trail WHERE version_id = ?1",
                rusqlite::params![vid],
            )?;
        }
        let mut row = merged_row;
        if let Some(no) = win_cur.map(|c| number_of(&c)) {
            row.insert("current_version".into(), Value::from(no));
        }
        if local.is_some() {
            let sets = EXPLAINER_COLS[1..].iter().enumerate().map(|(n, c)| format!("{c} = ?{}", n + 2)).collect::<Vec<_>>().join(", ");
            let mut vals = vec![json_to_sql(req(&row, "id")?)];
            vals.extend(EXPLAINER_COLS[1..].iter().map(|c| json_to_sql(row.get(*c).unwrap_or(&Value::Null))));
            tx.execute(&format!("UPDATE explainers SET {sets} WHERE id = ?1"), params_from_iter(vals))?;
        } else {
            tx.execute(
                "UPDATE explainers SET current_version = ?2 WHERE id = ?1",
                rusqlite::params![id, i(&row, "current_version")],
            )?;
        }
        touched.insert(id);
    }

    // Concept links: union in canonical slug order so conflicting prerequisites break cycles
    // identically on every Mac regardless of merge order.
    let mut id_to_slug: HashMap<String, String> = HashMap::new();
    {
        let mut stmt = tx.prepare("SELECT id, slug FROM explainers")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for pair in rows {
            let (lid, slug) = pair?;
            id_to_slug.insert(lid, slug);
        }
    }
    let existing_links = select_rows(tx, "explainer_links", LINK_COLS, "source_id, target_id, relation")?;
    let mut local_keys: BTreeSet<(String, String, String)> = BTreeSet::new();
    let mut all_links: BTreeMap<(String, String, String), (String, String, i64)> = BTreeMap::new();
    for l in &existing_links {
        let (src, dst, rel) = (s(l, "source_id"), s(l, "target_id"), s(l, "relation"));
        if let (Some(ss), Some(ds)) = (id_to_slug.get(&src), id_to_slug.get(&dst)) {
            let key = (ss.clone(), ds.clone(), rel);
            local_keys.insert(key.clone());
            all_links.insert(key, (src, dst, i(l, "created_at")));
        }
    }
    for l in &a.explainer_links {
        let (src, dst, rel) = (s(l, "source_id"), s(l, "target_id"), s(l, "relation"));
        let (src, dst) = (lesson_map.get(&src).cloned().unwrap_or(src), lesson_map.get(&dst).cloned().unwrap_or(dst));
        if src == dst {
            continue;
        }
        if let (Some(ss), Some(ds)) = (id_to_slug.get(&src), id_to_slug.get(&dst)) {
            let key = (ss.clone(), ds.clone(), rel);
            let ts = i(l, "created_at");
            all_links
                .entry(key)
                .and_modify(|e| e.2 = e.2.min(ts))
                .or_insert((src, dst, ts));
        }
    }
    tx.execute("DELETE FROM explainer_links", [])?;
    let mut kept_keys: BTreeSet<(String, String, String)> = BTreeSet::new();
    for (key, (src, dst, created_at)) in all_links {
        if key.2 == "prerequisite" && reaches(tx, &dst, &src)? {
            continue;
        }
        tx.execute(
            "INSERT OR IGNORE INTO explainer_links (source_id, target_id, relation, created_at) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![src, dst, key.2, created_at],
        )?;
        kept_keys.insert(key);
    }
    report.links_added = kept_keys.difference(&local_keys).count() as u32;

    // Cards: one card per id (or per same text on the same lesson); the furthest review wins.
    let mut cards: Vec<&Row> = a.flashcards.iter().collect();
    cards.sort_by_key(|c| s(c, "id"));
    for inc in cards {
        let exp = s(inc, "explainer_id");
        let exp = lesson_map.get(&exp).cloned().unwrap_or(exp);
        let mut inc = inc.clone();
        inc.insert("explainer_id".into(), Value::String(exp.clone()));
        let inc = &inc;
        let exists: i64 = tx.query_row("SELECT COUNT(*) FROM explainers WHERE id = ?1", [&exp], |r| r.get(0))?;
        if exists == 0 {
            continue;
        }
        let id = s(inc, "id");
        let local = select_where(
            tx,
            "flashcards",
            CARD_COLS,
            "id = ?1 OR (explainer_id = ?2 AND (stage_uuid = ?5 OR (front = ?3 AND back = ?4))) ORDER BY id = ?1 DESC",
            &[&id, &exp, &s(inc, "front"), &s(inc, "back"), &s(inc, "stage_uuid")],
        )?
        .into_iter()
        .next();
        let Some(l) = local else {
            insert_row(tx, "flashcards", CARD_COLS, inc)?;
            sync_card_fts(tx, &id)?;
            report.flashcards_added += 1;
            continue;
        };
        let rank = |c: &Row| {
            (oi(c, "last_reviewed_at").unwrap_or(-1), i(c, "repetitions"), i(c, "lapses"), i(c, "interval_days"), i(c, "due_at"))
        };
        let (sched, text) = (if rank(inc) > rank(&l) { inc } else { &l }, if (i(inc, "updated_at"), s(inc, "back")) > (i(&l, "updated_at"), s(&l, "back")) { inc } else { &l });
        let mut m = text.clone();
        for k in ["ease_factor", "interval_days", "repetitions", "due_at"] {
            m.insert(k.into(), req(sched, k)?.clone());
        }
        if m.get("stage_uuid").is_none_or(Value::is_null) {
            let local_stage = l.get("stage_uuid").filter(|v| !v.is_null());
            let inc_stage = inc.get("stage_uuid").filter(|v| !v.is_null());
            m.insert("stage_uuid".into(), local_stage.or(inc_stage).cloned().unwrap_or(Value::Null));
        }
        m.insert("lapses".into(), Value::from(i(inc, "lapses").max(i(&l, "lapses"))));
        m.insert("last_reviewed_at".into(), opt_max(oi(inc, "last_reviewed_at"), oi(&l, "last_reviewed_at")));
        m.insert("created_at".into(), Value::from(i(inc, "created_at").min(i(&l, "created_at"))));
        m.insert("updated_at".into(), Value::from(i(inc, "updated_at").max(i(&l, "updated_at"))));
        let canon = s(&l, "id").min(id);
        m.insert("id".into(), Value::String(canon.clone()));
        m.insert("explainer_id".into(), Value::String(exp));
        if m != l {
            let old = s(&l, "id");
            tx.execute("DELETE FROM flashcards WHERE id = ?1", [&old])?;
            tx.execute("DELETE FROM flashcards_fts WHERE flashcard_id = ?1", [&old])?;
            insert_row(tx, "flashcards", CARD_COLS, &m)?;
            sync_card_fts(tx, &canon)?;
            report.flashcards_merged += 1;
        }
    }

    // Quiz attempts only ever append.
    let mut quizzes: Vec<&Row> = a.quiz_attempts.iter().collect();
    quizzes.sort_by_key(|q| s(q, "id"));
    for q in quizzes {
        let exp = s(q, "explainer_id");
        let exp = lesson_map.get(&exp).cloned().unwrap_or(exp);
        let mut q = q.clone();
        q.insert("explainer_id".into(), Value::String(exp.clone()));
        let q = &q;
        let exists: i64 = tx.query_row("SELECT COUNT(*) FROM explainers WHERE id = ?1", [&exp], |r| r.get(0))?;
        if exists == 0 {
            continue;
        }
        let seen: i64 = tx.query_row("SELECT COUNT(*) FROM quiz_attempts WHERE id = ?1", [s(q, "id")], |r| r.get(0))?;
        if seen > 0 {
            report.quiz_attempts_preserved += 1;
        } else {
            insert_row(tx, "quiz_attempts", QUIZ_COLS, q)?;
            report.quiz_attempts_added += 1;
        }
    }

    let touched: Vec<String> = touched.into_iter().collect();
    sync_explainer_fts_many(tx, &touched)?;
    Ok((report, files))
}

fn remap(row: &mut Row, key: &str, map: &HashMap<String, String>) {
    if let Some(Value::String(old)) = row.get(key) {
        if let Some(new) = map.get(old) {
            row.insert(key.to_string(), Value::String(new.clone()));
        }
    }
}

fn opt_max(a: Option<i64>, b: Option<i64>) -> Value {
    match (a, b) {
        (Some(x), Some(y)) => Value::from(x.max(y)),
        (Some(x), None) | (None, Some(x)) => Value::from(x),
        (None, None) => Value::Null,
    }
}

/// Whether `from` already leads to `to` through prerequisite links.
fn reaches(conn: &Connection, from: &str, to: &str) -> Result<bool, DbError> {
    let mut seen = BTreeSet::new();
    let mut stack = vec![from.to_string()];
    while let Some(node) = stack.pop() {
        if node == to {
            return Ok(true);
        }
        if !seen.insert(node.clone()) {
            continue;
        }
        let mut stmt = conn.prepare("SELECT target_id FROM explainer_links WHERE source_id = ?1 AND relation = 'prerequisite'")?;
        let next = stmt.query_map([&node], |r| r.get::<_, String>(0))?;
        for n in next {
            stack.push(n?);
        }
    }
    Ok(false)
}

fn sync_card_fts(conn: &Connection, card_id: &str) -> Result<(), DbError> {
    conn.execute("DELETE FROM flashcards_fts WHERE flashcard_id = ?1", [card_id])?;
    conn.execute(
        "INSERT INTO flashcards_fts (flashcard_id, explainer_id, front, back, hint)
         SELECT id, explainer_id, front, back, COALESCE(hint, '') FROM flashcards WHERE id = ?1",
        [card_id],
    )?;
    Ok(())
}
