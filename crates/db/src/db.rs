use std::path::Path;
use std::sync::{Arc, Mutex};

use protocol::validation::slugify;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior};

use crate::error::DbError;
use crate::recall;

const INIT_SQL: &str = include_str!("../migrations/001_init.sql");
const TELEMETRY_QUEUE_SQL: &str = include_str!("../migrations/002_telemetry_queue.sql");
const SYLLABUS_SQL: &str = include_str!("../migrations/003_syllabus.sql");
const TELEMETRY_DIAGNOSTICS_SQL: &str = include_str!("../migrations/004_telemetry_diagnostics.sql");
const MISCONCEPTIONS_SQL: &str = include_str!("../migrations/005_misconceptions.sql");
const ATTACHMENT_SOURCE_APP_SQL: &str = include_str!("../migrations/006_attachment_source_app.sql");
const SESSION_CHECKPOINTS_SQL: &str = include_str!("../migrations/007_session_checkpoints.sql");
const SOFT_DELETE_SQL: &str = include_str!("../migrations/008_soft_delete.sql");
const SOURCE_WORK_SQL: &str = include_str!("../migrations/009_source_work.sql");
const TELEMETRY_LEDGER_SQL: &str = include_str!("../migrations/010_telemetry_ledger.sql");
const SYLLABUS_TARGET_DATE_SQL: &str = include_str!("../migrations/011_syllabus_target_date.sql");
const STUDY_SESSIONS_SQL: &str = include_str!("../migrations/012_study_sessions.sql");
const FLASHCARDS_EXPLAINER_DUE_INDEX_SQL: &str =
    include_str!("../migrations/013_flashcards_explainer_due.sql");
const OPEN_KINDS_SQL: &str = include_str!("../migrations/014_open_kinds.sql");
const TRAIL_SQL: &str = include_str!("../migrations/015_trail.sql");
const LESSON_BUILDS_SQL: &str = include_str!("../migrations/016_lesson_builds.sql");

/// Thread-safe handle to Didactum's local SQLite + FTS5 knowledge database.
///
/// File-backed instances maintain a WAL-mode writer connection and a separate
/// read-only connection; in-memory instances share a single connection behind
/// both handles so all reads observe uncommitted/committed writes consistently.
#[derive(Clone)]
pub struct DidactumDb {
    writer: Arc<Mutex<Connection>>,
    reader: Arc<Mutex<Connection>>,
}

impl std::fmt::Debug for DidactumDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DidactumDb").finish_non_exhaustive()
    }
}

impl DidactumDb {
    /// Opens (or creates) a WAL-mode SQLite database at `path` with a dedicated
    /// read-only connection and applies the initial migration if needed.
    pub fn open(path: &Path) -> Result<Self, DbError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }

        let writer = Connection::open(path)?;
        configure_writer(&writer)?;
        apply_migrations(&writer)?;

        let reader = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )?;
        configure_reader(&reader)?;

        Ok(Self {
            writer: Arc::new(Mutex::new(writer)),
            reader: Arc::new(Mutex::new(reader)),
        })
    }

    /// Opens an existing database strictly read-only: no migration, no WAL switch, no writes.
    /// For out-of-process readers such as the MCP bridge while the app is closed.
    pub fn open_read_only(path: &Path) -> Result<Self, DbError> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )?;
        configure_reader(&conn)?;
        let shared = Arc::new(Mutex::new(conn));
        Ok(Self {
            writer: Arc::clone(&shared),
            reader: shared,
        })
    }

    /// Opens an isolated in-memory SQLite database with the full schema and FTS5 tables.
    pub fn open_in_memory() -> Result<Self, DbError> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;\n\
             PRAGMA busy_timeout = 5000;",
        )?;
        recall::register(&conn)?;
        apply_migrations(&conn)?;

        let shared = Arc::new(Mutex::new(conn));
        Ok(Self {
            writer: Arc::clone(&shared),
            reader: shared,
        })
    }

    /// Folds the write-ahead log back into the database file, so a build swapped in
    /// underneath finds one self-contained file. Fails if another connection kept the
    /// log from being folded back.
    pub fn checkpoint(&self) -> Result<(), DbError> {
        let conn = self
            .writer
            .lock()
            .map_err(|_| DbError::Conflict("database writer lock poisoned".to_string()))?;
        // The pragma reports a blocked checkpoint in its first column, not as an error.
        let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
        if busy != 0 {
            return Err(DbError::Conflict("database is in use; write-ahead log not folded back".to_string()));
        }
        Ok(())
    }

    pub(crate) fn writer_lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, DbError> {
        self.writer
            .lock()
            .map_err(|_| DbError::Conflict("database writer lock poisoned".to_string()))
    }

    /// Returns `(journal_mode, synchronous)` configured on the writer connection.
    pub fn writer_wal_sync_mode(&self) -> Result<(String, i64), DbError> {
        let conn = self
            .writer
            .lock()
            .map_err(|_| DbError::Conflict("database writer lock poisoned".to_string()))?;
        let journal: String = conn.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
        let sync_mode: i64 = conn.query_row("PRAGMA synchronous", [], |row| row.get(0))?;
        Ok((journal, sync_mode))
    }

    pub(crate) fn read<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, DbError>,
    ) -> Result<T, DbError> {
        let conn = self
            .reader
            .lock()
            .map_err(|_| DbError::Conflict("database reader lock poisoned".to_string()))?;
        f(&conn)
    }

    pub(crate) fn write_tx<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, DbError>,
    ) -> Result<T, DbError> {
        let mut conn = self
            .writer
            .lock()
            .map_err(|_| DbError::Conflict("database writer lock poisoned".to_string()))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = f(&tx)?;
        tx.commit()?;
        Ok(result)
    }
}

fn configure_writer(conn: &Connection) -> Result<(), DbError> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;\n\
         PRAGMA synchronous = NORMAL;\n\
         PRAGMA foreign_keys = ON;\n\
         PRAGMA busy_timeout = 5000;",
    )?;
    recall::register(conn)?;
    Ok(())
}

fn configure_reader(conn: &Connection) -> Result<(), DbError> {
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;\n\
         PRAGMA busy_timeout = 5000;\n\
         PRAGMA query_only = ON;",
    )?;
    recall::register(conn)?;
    Ok(())
}

/// Brings the schema up to date one version at a time. Each step and its `user_version` bump
/// commit together, so a crash or a failed statement leaves the previous version whole. A newer
/// schema is left alone: the updater may roll back to an older build.
fn apply_migrations(conn: &Connection) -> Result<(), DbError> {
    let steps = [
        INIT_SQL,
        TELEMETRY_QUEUE_SQL,
        SYLLABUS_SQL,
        TELEMETRY_DIAGNOSTICS_SQL,
        MISCONCEPTIONS_SQL,
        ATTACHMENT_SOURCE_APP_SQL,
        SESSION_CHECKPOINTS_SQL,
        SOFT_DELETE_SQL,
        SOURCE_WORK_SQL,
        TELEMETRY_LEDGER_SQL,
        SYLLABUS_TARGET_DATE_SQL,
        STUDY_SESSIONS_SQL,
        FLASHCARDS_EXPLAINER_DUE_INDEX_SQL,
        OPEN_KINDS_SQL,
        TRAIL_SQL,
        LESSON_BUILDS_SQL,
    ];
    for (version, sql) in (1_i64..).zip(steps) {
        if user_version(conn)? >= version {
            continue;
        }
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        // Read again under the write lock: another connection may have just applied it.
        if user_version(&tx)? < version {
            tx.execute_batch(sql)?;
            if version == 3 {
                crate::syllabus::seed_standard_syllabus(&tx)?;
            }
            if version == 14 {
                crate::trail::open_explainer_kinds(&tx)?;
                crate::trail::relabel_legacy_kinds(&tx)?;
            }
            if version == 15 {
                crate::trail::backfill(&tx)?;
            }
            tx.pragma_update(None, "user_version", version)?;
        }
        tx.commit()?;
    }
    Ok(())
}

fn user_version(conn: &Connection) -> Result<i64, DbError> {
    Ok(conn.query_row("PRAGMA user_version", [], |row| row.get(0))?)
}

pub(crate) use protocol::clock::{now_secs, stamp_after};

/// The latest stamp already on an explainer row: a write to it never lands before this.
pub(crate) fn explainer_floor(conn: &Connection, explainer_id: &str) -> Result<i64, DbError> {
    Ok(conn.query_row(
        "SELECT MAX(updated_at, COALESCE(last_studied_at, 0)) FROM explainers WHERE id = ?1",
        params![explainer_id],
        |row| row.get(0),
    )?)
}

/// Stamp for a write to an explainer row.
pub(crate) fn stamp_explainer(conn: &Connection, explainer_id: &str) -> Result<i64, DbError> {
    Ok(stamp_after(now_secs(), explainer_floor(conn, explainer_id)?))
}

/// Stamp for a write to a flashcard and its explainer: past both rows' last stamps.
pub(crate) fn stamp_card(conn: &Connection, card_id: &str) -> Result<i64, DbError> {
    let floor: Option<i64> = conn
        .query_row(
            "SELECT MAX(f.updated_at, COALESCE(f.last_reviewed_at, 0),
                        e.updated_at, COALESCE(e.last_studied_at, 0))
             FROM flashcards f JOIN explainers e ON e.id = f.explainer_id
             WHERE f.id = ?1",
            params![card_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(stamp_after(now_secs(), floor.unwrap_or(0)))
}

pub(crate) fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub(crate) fn resolve_subject_id(conn: &Connection, id_or_name: &str) -> Result<Option<String>, DbError> {
    let trimmed = id_or_name.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let candidate_slug = slugify(trimmed);
    conn.query_row(
        "SELECT id FROM subjects
         WHERE id = ?1 OR slug = ?2 OR slug = ?3 OR lower(name) = lower(?1)
         LIMIT 1",
        params![trimmed, trimmed.to_ascii_lowercase(), candidate_slug],
        |row| row.get(0),
    )
    .optional()
    .map_err(DbError::from)
}

pub(crate) fn resolve_or_create_subject(
    conn: &Connection,
    name_or_id: &str,
    color: Option<&str>,
    icon: Option<&str>,
    sort_order: Option<i64>,
    now: i64,
) -> Result<String, DbError> {
    let trimmed = name_or_id.trim();
    if trimmed.is_empty() {
        return Err(DbError::InvalidInput("subject name cannot be empty".to_string()));
    }
    if let Some(existing_id) = resolve_subject_id(conn, trimmed)? {
        return Ok(existing_id);
    }
    let id = new_id();
    let slug = slugify(trimmed);
    conn.execute(
        "INSERT INTO subjects (id, slug, name, color, icon, sort_order, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
        params![
            id,
            slug,
            trimmed,
            color.unwrap_or("#F7D16C"),
            icon.unwrap_or("book"),
            sort_order.unwrap_or(0),
            now,
        ],
    )?;
    Ok(id)
}

pub(crate) fn resolve_topic_id(
    conn: &Connection,
    subject_id: &str,
    id_or_name: &str,
) -> Result<Option<String>, DbError> {
    let trimmed = id_or_name.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let candidate_slug = slugify(trimmed);
    conn.query_row(
        "SELECT id FROM topics
         WHERE subject_id = ?1
           AND (id = ?2 OR slug = ?3 OR slug = ?4 OR lower(name) = lower(?2))
         LIMIT 1",
        params![
            subject_id,
            trimmed,
            trimmed.to_ascii_lowercase(),
            candidate_slug
        ],
        |row| row.get(0),
    )
    .optional()
    .map_err(DbError::from)
}

pub(crate) fn resolve_or_create_topic(
    conn: &Connection,
    subject_id: &str,
    name_or_id: &str,
    sort_order: Option<i64>,
    now: i64,
) -> Result<String, DbError> {
    let trimmed = name_or_id.trim();
    if trimmed.is_empty() {
        return Err(DbError::InvalidInput("topic name cannot be empty".to_string()));
    }
    if let Some(existing_id) = resolve_topic_id(conn, subject_id, trimmed)? {
        return Ok(existing_id);
    }
    let id = new_id();
    let slug = slugify(trimmed);
    conn.execute(
        "INSERT INTO topics (id, subject_id, slug, name, sort_order, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
        params![id, subject_id, slug, trimmed, sort_order.unwrap_or(0), now],
    )?;
    Ok(id)
}

pub(crate) fn resolve_explainer_id(conn: &Connection, id_or_slug: &str) -> Result<String, DbError> {
    let trimmed = id_or_slug.trim();
    conn.query_row(
        "SELECT id FROM explainers WHERE (id = ?1 OR slug = ?1) AND deleted_at IS NULL LIMIT 1",
        params![trimmed],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| DbError::NotFound(format!("explainer '{id_or_slug}' not found")))
}

struct ExplainerFtsRow {
    title: String,
    summary: String,
    tags_json: String,
    subject_name: Option<String>,
    topic_name: Option<String>,
    body: String,
}

/// Rebuilds the `explainer_fts` row for `explainer_id` inside the active transaction.
pub(crate) fn sync_explainer_fts(conn: &Connection, explainer_id: &str) -> Result<(), DbError> {
    conn.execute(
        "DELETE FROM explainer_fts WHERE explainer_id = ?1",
        params![explainer_id],
    )?;

    let row = conn
        .query_row(
            "SELECT e.title, e.summary, e.tags_json, s.name, t.name, e.body_text
             FROM explainers e
             LEFT JOIN subjects s ON s.id = e.subject_id
             LEFT JOIN topics t ON t.id = e.topic_id
             WHERE e.id = ?1 AND e.deleted_at IS NULL",
            params![explainer_id],
            |r| {
                Ok(ExplainerFtsRow {
                    title: r.get(0)?,
                    summary: r.get(1)?,
                    tags_json: r.get(2)?,
                    subject_name: r.get(3)?,
                    topic_name: r.get(4)?,
                    body: r.get(5)?,
                })
            },
        )
        .optional()?;

    let Some(row) = row else {
        return Ok(());
    };

    let tags_vec: Vec<String> = serde_json::from_str(&row.tags_json).unwrap_or_default();
    let tags_joined = tags_vec.join(" ");

    conn.execute(
        "INSERT INTO explainer_fts
         (explainer_id, title, summary, tags, subject_name, topic_name, body)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            explainer_id,
            row.title,
            row.summary,
            tags_joined,
            row.subject_name.unwrap_or_default(),
            row.topic_name.unwrap_or_default(),
            row.body,
        ],
    )?;
    Ok(())
}

pub(crate) fn sync_explainer_fts_many(conn: &Connection, ids: &[String]) -> Result<(), DbError> {
    for id in ids {
        sync_explainer_fts(conn, id)?;
    }
    Ok(())
}
