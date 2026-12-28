use std::collections::{HashMap, HashSet};

use protocol::text::{clip, collapse_whitespace, containment, content_tokens};
use protocol::types::{
    ArtifactOriginChat, ConversationArtifact, ExplainerKind, TrailEntry, TrailOrigin,
};
use rusqlite::{params, types::ValueRef, Connection, OptionalExtension, Row};
use serde_json::Value;

use crate::db::{new_id, now_secs, DidactumDb};
use crate::error::DbError;
use crate::html_text::extract_plain_text;

const FOREIGN_BELOW: f64 = 0.15;
const SAME_FROM: f64 = 0.85;
const MIN_WORDS: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteIntent<'a> {
    New,
    Update { explainer_id: &'a str },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Draft<'a> {
    pub kind: ExplainerKind,
    pub title: Option<&'a str>,
    pub html: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteVerdict {
    AsAsked,
    SaveAsNew { instead_of_title: String },
    SaveAsUpdate { explainer_id: String, title: String },
}

fn same_family(a: ExplainerKind, b: ExplainerKind) -> bool {
    a == b
        || matches!(
            (a, b),
            (ExplainerKind::Lesson, ExplainerKind::Explainer)
                | (ExplainerKind::Explainer, ExplainerKind::Lesson)
        )
}

fn has_min_words(plain: &str, tokens: &HashSet<String>) -> bool {
    plain.split_whitespace().count().max(tokens.len()) >= MIN_WORDS
}

fn normalize_title(title: &str) -> String {
    collapse_whitespace(title).to_lowercase()
}

const KIND_CHECK: &str =
    " CHECK (kind IN ('lesson', 'quiz', 'flashcards', 'explainer', 'cheatsheet'))";

const BACKFILL_WRITE_TOOLS: &[&str] = &[
    "create_explainer",
    "patch_explainer",
    "update_explainer",
    "create_quiz",
    "create_slideshow",
    "create_flashcards",
];

type TableColumn = (i64, String, String, i64, Option<String>, i64);

fn explainers_table_info(tx: &Connection) -> Result<Vec<TableColumn>, DbError> {
    let mut stmt = tx.prepare("PRAGMA table_info(explainers)")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
        ))
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Applies a schema edit to `explainers` inside the caller's migration transaction,
/// re-parses via `PRAGMA writable_schema = RESET`, verifies `table_info(explainers)` is
/// unchanged, and probes a non-legacy kind insert inside a rolled-back savepoint.
/// Any error leaves the caller to roll back the migration transaction with every row intact.
pub fn apply_explainer_schema_edit(tx: &Connection, new_sql: &str) -> Result<(), DbError> {
    let before_info = explainers_table_info(tx)?;
    let cookie: i64 = tx.query_row("PRAGMA schema_version", [], |r| r.get(0))?;

    tx.execute_batch("PRAGMA writable_schema = ON;")?;
    let edit_res = (|| -> Result<(), DbError> {
        tx.execute(
            "UPDATE sqlite_schema SET sql = ?1 WHERE type = 'table' AND name = 'explainers'",
            params![new_sql],
        )?;
        tx.execute_batch(&format!("PRAGMA schema_version = {};", cookie + 1))?;
        Ok(())
    })();
    let reset_res = tx.execute_batch("PRAGMA writable_schema = RESET;");
    edit_res?;
    reset_res?;

    let after_info = explainers_table_info(tx)?;
    if after_info != before_info {
        return Err(DbError::Conflict(
            "explainers schema columns changed after edit".to_string(),
        ));
    }

    let probe_id = new_id();
    tx.execute_batch("SAVEPOINT open_kinds_probe;")?;
    let probe_res = tx.execute(
        "INSERT INTO explainers (id, slug, title, kind, created_at, updated_at)
         VALUES (?1, ?1, '', 'board', 0, 0)",
        params![probe_id],
    );
    let rollback_res = tx.execute_batch(
        "ROLLBACK TO SAVEPOINT open_kinds_probe; RELEASE SAVEPOINT open_kinds_probe;",
    );
    probe_res?;
    rollback_res?;

    Ok(())
}

pub(crate) fn open_explainer_kinds(tx: &Connection) -> Result<(), DbError> {
    let sql: String = tx.query_row(
        "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'explainers'",
        [],
        |r| r.get(0),
    )?;
    if !sql.contains(KIND_CHECK) {
        if sql.contains("CHECK (kind") {
            return Err(DbError::Conflict(
                "explainers.kind has an unexpected CHECK".to_string(),
            ));
        }
        return Ok(());
    }
    let new_sql = sql.replace(KIND_CHECK, "");
    apply_explainer_schema_edit(tx, &new_sql)
}

fn ref_text_bytes<'a>(r: &'a Row<'_>, idx: usize) -> Option<&'a [u8]> {
    match r.get_ref(idx).ok()? {
        ValueRef::Text(bytes) => Some(bytes),
        _ => None,
    }
}

fn ref_utf8(r: &Row<'_>, idx: usize) -> Option<String> {
    std::str::from_utf8(ref_text_bytes(r, idx)?)
        .ok()
        .map(str::to_string)
}

/// Relabels legacy boards (`stage`-tagged lessons) and decks (`slideshow`-tagged lessons)
/// to their real kinds once the CHECK constraint has been removed (RANGE T10).
/// Rows whose `tags_json` is unreadable, non-UTF-8, or not a JSON array keep their kind.
pub(crate) fn relabel_legacy_kinds(tx: &Connection) -> Result<(), DbError> {
    let mut updates: Vec<(String, &'static str)> = Vec::new();
    {
        let mut stmt = tx.prepare("SELECT id, tags_json FROM explainers WHERE kind = 'lesson'")?;
        let rows = stmt.query_map([], |r| {
            let Some(id) = ref_utf8(r, 0) else {
                return Ok(None);
            };
            let Some(raw) = ref_text_bytes(r, 1) else {
                return Ok(None);
            };
            let Ok(Value::Array(tags)) = serde_json::from_slice::<Value>(raw) else {
                return Ok(None);
            };
            let new_kind = if tags.iter().any(|t| t.as_str() == Some("stage")) {
                Some("board")
            } else if tags.iter().any(|t| t.as_str() == Some("slideshow")) {
                Some("slideshow")
            } else {
                None
            };
            Ok(new_kind.map(|k| (id, k)))
        })?;
        for row in rows {
            if let Some(pair) = row? {
                updates.push(pair);
            }
        }
    }
    if !updates.is_empty() {
        let mut update_stmt = tx.prepare("UPDATE explainers SET kind = ?1 WHERE id = ?2")?;
        for (id, new_kind) in updates {
            update_stmt.execute(params![new_kind, id])?;
        }
    }
    Ok(())
}

/// Populates `conversation_trail` from existing conversations and message tool calls.
pub(crate) fn backfill(tx: &Connection) -> Result<(), DbError> {
    let mut explainer_current: HashMap<String, Option<(String, i64)>> = HashMap::new();
    {
        let mut stmt = tx.prepare(
            "SELECT e.id, v.id, v.created_at
             FROM explainers e
             LEFT JOIN explainer_versions v
               ON v.explainer_id = e.id AND v.version = e.current_version",
        )?;
        let rows = stmt.query_map([], |r| {
            let Some(eid) = ref_utf8(r, 0) else {
                return Ok(None);
            };
            let vid = ref_utf8(r, 1);
            let vts: Option<i64> = r.get(2).ok().flatten();
            Ok(Some((eid, vid.zip(vts))))
        })?;
        for row in rows {
            if let Some((eid, cur)) = row? {
                explainer_current.insert(eid, cur);
            }
        }
    }

    let mut versions_by_explainer: HashMap<String, Vec<(String, i64)>> = HashMap::new();
    {
        let mut stmt = tx.prepare(
            "SELECT id, explainer_id, created_at
             FROM explainer_versions
             ORDER BY explainer_id, created_at ASC, version ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let (Some(vid), Some(eid), Ok(created_at)) =
                (ref_utf8(r, 0), ref_utf8(r, 1), r.get::<_, i64>(2))
            else {
                return Ok(None);
            };
            Ok(Some((vid, eid, created_at)))
        })?;
        for row in rows {
            if let Some((vid, eid, created_at)) = row? {
                versions_by_explainer
                    .entry(eid)
                    .or_default()
                    .push((vid, created_at));
            }
        }
    }

    struct MsgRow {
        id: String,
        role: String,
        tool_calls_bytes: Vec<u8>,
        created_at: i64,
    }
    let mut msgs_by_conv: HashMap<String, Vec<MsgRow>> = HashMap::new();
    {
        let mut stmt = tx.prepare(
            "SELECT id, conversation_id, role,
                    CASE WHEN role = 'assistant' AND typeof(tool_calls_json) = 'text' AND tool_calls_json != '[]' THEN tool_calls_json ELSE '' END,
                    created_at
             FROM messages
             ORDER BY conversation_id, created_at ASC, rowid ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let (Some(id), Some(cid), Some(role), Ok(created_at)) = (
                ref_utf8(r, 0),
                ref_utf8(r, 1),
                ref_utf8(r, 2),
                r.get::<_, i64>(4),
            ) else {
                return Ok(None);
            };
            let tool_calls_bytes = ref_text_bytes(r, 3)
                .map(|b| b.to_vec())
                .unwrap_or_default();
            Ok(Some((
                cid,
                MsgRow {
                    id,
                    role,
                    tool_calls_bytes,
                    created_at,
                },
            )))
        })?;
        for row in rows {
            if let Some((cid, msg)) = row? {
                msgs_by_conv.entry(cid).or_default().push(msg);
            }
        }
    }

    let conversations: Vec<(String, Option<String>, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT id, active_explainer_id, created_at
             FROM conversations
             ORDER BY created_at ASC, rowid ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let (Some(id), Ok(created_at)) = (ref_utf8(r, 0), r.get::<_, i64>(2)) else {
                return Ok(None);
            };
            let active_explainer_id = ref_utf8(r, 1);
            Ok(Some((id, active_explainer_id, created_at)))
        })?;
        let mut out = Vec::new();
        for row in rows {
            if let Some(conv) = row? {
                out.push(conv);
            }
        }
        out
    };

    let mut insert_stmt = tx.prepare(
        "INSERT OR IGNORE INTO conversation_trail
            (id, conversation_id, seq, explainer_id, version_id, origin, message_id, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?;

    for (conv_id, active_explainer_id, conv_created_at) in conversations {
        let mut prev = conv_created_at;
        let mut seq: i64 = 0;
        let mut used_versions: HashSet<String> = HashSet::new();
        let mut used_explainers: HashSet<String> = HashSet::new();

        if let Some(msgs) = msgs_by_conv.remove(&conv_id) {
            for msg in msgs {
                if msg.role == "assistant" && !msg.tool_calls_bytes.is_empty() {
                    if let Ok(Value::Array(calls)) =
                        serde_json::from_slice::<Value>(&msg.tool_calls_bytes)
                    {
                        for call in calls {
                            if call.get("ok").and_then(Value::as_bool) != Some(true) {
                                continue;
                            }
                            let Some(name) = call.get("name").and_then(Value::as_str) else {
                                continue;
                            };
                            if !BACKFILL_WRITE_TOOLS.contains(&name) {
                                continue;
                            }
                            let Some(eid) = call
                                .get("explainerId")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            else {
                                continue;
                            };
                            if !explainer_current.contains_key(eid) {
                                continue;
                            }
                            let Some(versions) = versions_by_explainer.get(eid) else {
                                continue;
                            };
                            let upper = msg.created_at.saturating_add(2);
                            let picked = versions
                                .iter()
                                .find(|(vid, vts)| {
                                    !used_versions.contains(vid) && *vts > prev && *vts <= upper
                                })
                                .or_else(|| {
                                    versions.iter().rev().find(|(vid, vts)| {
                                        !used_versions.contains(vid) && *vts <= upper
                                    })
                                });
                            let Some((vid, vts)) = picked else {
                                continue;
                            };
                            seq += 1;
                            let id = new_id();
                            insert_stmt.execute(params![
                                id,
                                conv_id,
                                seq,
                                eid,
                                vid,
                                "made",
                                msg.id,
                                vts,
                            ])?;
                            used_versions.insert(vid.clone());
                            used_explainers.insert(eid.to_string());
                        }
                    }
                }
                prev = msg.created_at;
            }
        }

        if let Some(active_eid) = active_explainer_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !used_explainers.contains(active_eid) && explainer_current.contains_key(active_eid) {
                let current_ver = explainer_current
                    .get(active_eid)
                    .and_then(|c| c.as_ref())
                    .or_else(|| versions_by_explainer.get(active_eid).and_then(|v| v.last()));
                if let Some((vid, _vts)) = current_ver {
                    seq += 1;
                    let id = new_id();
                    insert_stmt.execute(params![
                        id,
                        conv_id,
                        seq,
                        active_eid,
                        vid,
                        "opened",
                        Option::<&str>::None,
                        conv_created_at,
                    ])?;
                }
            }
        }
    }

    Ok(())
}

fn is_missing_schema_object(err: &rusqlite::Error, needle: &str) -> bool {
    match err {
        rusqlite::Error::SqliteFailure(_, Some(msg)) => msg.contains(needle),
        rusqlite::Error::SqlInputError { msg, .. } => msg.contains(needle),
        _ => false,
    }
}

/// The live chat that first made the artifact, else the first one that opened it.
pub(crate) fn origin_chat(
    conn: &Connection,
    explainer_id: &str,
) -> Result<Option<ArtifactOriginChat>, DbError> {
    let found = conn
        .query_row(
            "SELECT t.conversation_id, c.title, m.id
             FROM conversation_trail t
             JOIN conversations c ON c.id = t.conversation_id
             LEFT JOIN messages m ON m.id = t.message_id AND m.conversation_id = t.conversation_id
             WHERE t.explainer_id = ?1 AND c.deleted_at IS NULL
             ORDER BY (t.origin = 'made') DESC, t.created_at ASC, t.rowid ASC
             LIMIT 1",
            params![explainer_id],
            |r| {
                Ok(ArtifactOriginChat {
                    conversation_id: r.get(0)?,
                    conversation_title: r.get(1)?,
                    message_id: r.get(2)?,
                })
            },
        )
        .optional();
    match found {
        Ok(origin) => Ok(origin),
        // A read-only database from before the trail or soft delete has no origin to offer.
        Err(e)
            if is_missing_schema_object(&e, "no such table")
                || is_missing_schema_object(&e, "no such column") =>
        {
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}

/// The live artifacts on a chat's trail in order, each with the reply that made or opened it.
pub(crate) fn trail_artifacts(
    conn: &Connection,
    conversation_id: &str,
) -> Result<Vec<(Option<String>, ConversationArtifact)>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT t.message_id, e.id, e.title, e.kind
         FROM conversation_trail t
         JOIN explainers e ON e.id = t.explainer_id
         WHERE t.conversation_id = ?1 AND e.deleted_at IS NULL
         ORDER BY t.seq ASC",
    )?;
    let rows = stmt.query_map(params![conversation_id], |r| {
        let title: String = r.get(2)?;
        let kind: String = r.get(3)?;
        Ok((
            r.get::<_, Option<String>>(0)?,
            ConversationArtifact {
                explainer_id: r.get(1)?,
                title: clip(&title, 80),
                kind: crate::explainers::decode_explainer_kind(&kind),
            },
        ))
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// [`DidactumDb::record_trail`] inside the caller's transaction, for a given reply.
pub(crate) fn record_trail_tx(
    tx: &Connection,
    conversation_id: &str,
    explainer_id: &str,
    version: Option<i64>,
    origin: TrailOrigin,
    message_id: Option<&str>,
) -> Result<Option<TrailEntry>, DbError> {
    let conv_exists: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM conversations WHERE id = ?1",
            params![conversation_id],
            |r| r.get(0),
        )
        .optional()?;
    if conv_exists.is_none() {
        return Err(DbError::NotFound(format!(
            "conversation '{conversation_id}' not found"
        )));
    }

    let exp = tx
        .query_row(
            "SELECT id, slug, title, kind, current_version, deleted_at
             FROM explainers
             WHERE id = ?1 OR slug = ?1
             ORDER BY id = ?1 DESC
             LIMIT 1",
            params![explainer_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((eid, slug, title, kind_str, current_version, deleted_at)) = exp else {
        return Err(DbError::NotFound(format!(
            "explainer '{explainer_id}' not found"
        )));
    };

    let target_version = version.unwrap_or(current_version);
    let version_id: Option<String> = tx
        .query_row(
            "SELECT id FROM explainer_versions WHERE explainer_id = ?1 AND version = ?2 LIMIT 1",
            params![eid, target_version],
            |r| r.get(0),
        )
        .optional()?;
    let Some(version_id) = version_id else {
        return Ok(None);
    };

    if origin == TrailOrigin::Opened {
        let already: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM conversation_trail WHERE conversation_id = ?1 AND explainer_id = ?2 LIMIT 1",
                params![conversation_id, eid],
                |r| r.get(0),
            )
            .optional()?;
        if already.is_some() {
            return Ok(None);
        }
    }

    let seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM conversation_trail WHERE conversation_id = ?1",
        params![conversation_id],
        |r| r.get(0),
    )?;
    let id = new_id();
    let created_at = now_secs();
    let inserted = tx.execute(
        "INSERT OR IGNORE INTO conversation_trail
            (id, conversation_id, seq, explainer_id, version_id, origin, message_id, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            id,
            conversation_id,
            seq,
            eid,
            version_id,
            origin.as_str(),
            message_id,
            created_at,
        ],
    )?;
    if inserted == 0 {
        return Ok(None);
    }

    Ok(Some(TrailEntry {
        id,
        conversation_id: conversation_id.to_string(),
        seq,
        explainer_id: eid,
        slug,
        title,
        kind: crate::explainers::decode_explainer_kind(&kind_str),
        version: target_version,
        current_version,
        origin,
        message_id: message_id.map(str::to_string),
        deleted: deleted_at.is_some(),
        created_at,
    }))
}

impl DidactumDb {
    /// Records an artifact visit or creation on a conversation's trail.
    /// `version: None` resolves to the explainer's `current_version`.
    /// `Opened` is a no-op if the conversation already has any entry for that explainer;
    /// `Made` uses `INSERT OR IGNORE` on `(conversation_id, version_id)`.
    pub fn record_trail(
        &self,
        conversation_id: &str,
        explainer_id: &str,
        version: Option<i64>,
        origin: TrailOrigin,
    ) -> Result<Option<TrailEntry>, DbError> {
        self.write_tx(|tx| record_trail_tx(tx, conversation_id, explainer_id, version, origin, None))
    }

    /// Lists all trail entries for a conversation in sequence order.
    /// Returns an empty list on pre-migration read-only databases without `conversation_trail`.
    pub fn list_trail(&self, conversation_id: &str) -> Result<Vec<TrailEntry>, DbError> {
        self.read(|conn| {
            let mut stmt = match conn.prepare(
                "SELECT t.id, t.conversation_id, t.seq, t.explainer_id,
                        e.slug, e.title, e.kind,
                        COALESCE(v.version, e.current_version),
                        e.current_version,
                        t.origin, t.message_id,
                        (e.deleted_at IS NOT NULL),
                        t.created_at
                 FROM conversation_trail t
                 JOIN explainers e ON e.id = t.explainer_id
                 LEFT JOIN explainer_versions v ON v.id = t.version_id
                 WHERE t.conversation_id = ?1
                 ORDER BY t.seq ASC",
            ) {
                Ok(stmt) => stmt,
                Err(e) if is_missing_schema_object(&e, "no such table") => {
                    return Ok(Vec::new());
                }
                Err(e) => return Err(e.into()),
            };
            let rows = stmt.query_map(params![conversation_id], |r| {
                let kind_str: String = r.get(6)?;
                let origin_str: String = r.get(9)?;
                let deleted_int: i64 = r.get(11)?;
                Ok(TrailEntry {
                    id: r.get(0)?,
                    conversation_id: r.get(1)?,
                    seq: r.get(2)?,
                    explainer_id: r.get(3)?,
                    slug: r.get(4)?,
                    title: r.get(5)?,
                    kind: crate::explainers::decode_explainer_kind(&kind_str),
                    version: r.get(7)?,
                    current_version: r.get(8)?,
                    origin: TrailOrigin::parse(&origin_str),
                    message_id: r.get(10)?,
                    deleted: deleted_int != 0,
                    created_at: r.get(12)?,
                })
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
    }

    /// Links unattached `made` trail entries in a conversation to the saved assistant message.
    pub fn attach_trail_to_message(
        &self,
        conversation_id: &str,
        message_id: &str,
    ) -> Result<usize, DbError> {
        self.write_tx(|tx| {
            let updated = tx.execute(
                // What a background build made belongs to the reply that asked for it, not to
                // whichever reply is saved next.
                "UPDATE conversation_trail
                 SET message_id = ?2
                 WHERE conversation_id = ?1 AND message_id IS NULL AND origin = 'made'
                   AND NOT EXISTS (
                       SELECT 1 FROM lesson_builds b
                       JOIN explainer_versions v
                         ON v.explainer_id = b.explainer_id AND v.version = b.version
                       WHERE b.conversation_id = ?1 AND v.id = conversation_trail.version_id
                         AND b.message_id IS NOT ?2
                   )",
                params![conversation_id, message_id],
            )?;
            Ok(updated)
        })
    }

    /// Returns true if the conversation's trail contains any entry for `explainer_id`.
    pub fn trail_has(&self, conversation_id: &str, explainer_id: &str) -> Result<bool, DbError> {
        self.read(|conn| {
            let res = conn
                .query_row(
                    "SELECT 1 FROM conversation_trail
                     WHERE conversation_id = ?1 AND explainer_id = ?2
                     LIMIT 1",
                    params![conversation_id, explainer_id],
                    |r| r.get::<_, i64>(0),
                )
                .optional();
            match res {
                Ok(opt) => Ok(opt.is_some()),
                Err(e) if is_missing_schema_object(&e, "no such table") => Ok(false),
                Err(e) => Err(e.into()),
            }
        })
    }

    /// Returns the stored JSON arc for `conversation_id`, if any (RANGE T10).
    pub fn get_conversation_arc(
        &self,
        conversation_id: &str,
    ) -> Result<Option<String>, DbError> {
        self.read(|conn| {
            let res = conn
                .query_row(
                    "SELECT arc_json FROM conversations WHERE id = ?1",
                    params![conversation_id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional();
            let raw = match res {
                Ok(opt) => opt.flatten(),
                Err(e) if is_missing_schema_object(&e, "no such column") => None,
                Err(e) => return Err(e.into()),
            };
            raw.map(|raw| crate::builds::hydrate_arc(conn, raw)).transpose()
        })
    }

    /// Persists or clears the JSON arc for `conversation_id` (RANGE T10).
    pub fn set_conversation_arc(
        &self,
        conversation_id: &str,
        arc_json: Option<&str>,
    ) -> Result<(), DbError> {
        self.write_tx(|tx| {
            let updated = tx.execute(
                "UPDATE conversations SET arc_json = ?2 WHERE id = ?1",
                params![conversation_id, arc_json],
            )?;
            if updated == 0 {
                return Err(DbError::NotFound(format!(
                    "conversation '{conversation_id}' not found"
                )));
            }
            Ok(())
        })
    }

    /// Finds the active (non-deleted) conversation associated with `explainer_id` (RANGE T10).
    /// Prefers the most recent conversation that made the artifact, then opened it, then
    /// falls back to `conversations.active_explainer_id`.
    pub fn conversation_for_artifact(
        &self,
        explainer_id: &str,
    ) -> Result<Option<String>, DbError> {
        self.read(|conn| {
            let from_trail = conn
                .query_row(
                    "SELECT t.conversation_id
                     FROM conversation_trail t
                     JOIN conversations c ON c.id = t.conversation_id
                     WHERE t.explainer_id = ?1 AND c.deleted_at IS NULL
                     ORDER BY (t.origin = 'made') DESC, t.created_at DESC, t.rowid DESC
                     LIMIT 1",
                    params![explainer_id],
                    |r| r.get::<_, String>(0),
                )
                .optional();
            match from_trail {
                Ok(Some(cid)) => return Ok(Some(cid)),
                Ok(None) => {}
                Err(e) if is_missing_schema_object(&e, "no such table") => {}
                Err(e) => return Err(e.into()),
            }

            let from_active = conn
                .query_row(
                    "SELECT id FROM conversations
                     WHERE active_explainer_id = ?1 AND deleted_at IS NULL
                     ORDER BY updated_at DESC, rowid DESC
                     LIMIT 1",
                    params![explainer_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?;
            Ok(from_active)
        })
    }

    /// Server check on whether an artifact write should proceed as asked, be saved as a new
    /// artifact (when an update targets an unrelated topic or kind family), or update an existing
    /// artifact already on this conversation's trail.
    pub fn judge_write(
        &self,
        conversation_id: Option<&str>,
        intent: WriteIntent<'_>,
        draft: &Draft<'_>,
    ) -> Result<WriteVerdict, DbError> {
        let draft_text = extract_plain_text(draft.html);
        let draft_tokens = content_tokens(&draft_text);
        let draft_has_min = has_min_words(&draft_text, &draft_tokens);

        match intent {
            WriteIntent::Update { explainer_id } => self.read(|conn| {
                let target = conn
                    .query_row(
                        "SELECT title, kind, body_text
                         FROM explainers
                         WHERE id = ?1 OR slug = ?1
                         ORDER BY id = ?1 DESC
                         LIMIT 1",
                        params![explainer_id],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                            ))
                        },
                    )
                    .optional()?;
                let Some((target_title, target_kind_str, target_body)) = target else {
                    return Ok(WriteVerdict::AsAsked);
                };
                let target_kind = crate::explainers::decode_explainer_kind(&target_kind_str);
                if !same_family(draft.kind, target_kind) {
                    return Ok(WriteVerdict::SaveAsNew {
                        instead_of_title: target_title,
                    });
                }
                let target_tokens = content_tokens(&target_body);
                if draft_has_min
                    && has_min_words(&target_body, &target_tokens)
                    && containment(&draft_tokens, &target_tokens) < FOREIGN_BELOW
                {
                    if let Some(raw_title) = draft.title.map(str::trim).filter(|s| !s.is_empty()) {
                        let draft_title_tokens = content_tokens(raw_title);
                        let target_title_tokens = content_tokens(&target_title);
                        let shares_title_token =
                            if !draft_title_tokens.is_empty() && !target_title_tokens.is_empty() {
                                !draft_title_tokens.is_disjoint(&target_title_tokens)
                            } else {
                                normalize_title(raw_title) == normalize_title(&target_title)
                            };
                        if !shares_title_token {
                            return Ok(WriteVerdict::SaveAsNew {
                                instead_of_title: target_title,
                            });
                        }
                    }
                }
                Ok(WriteVerdict::AsAsked)
            }),
            WriteIntent::New => {
                let Some(conv_id) = conversation_id else {
                    return Ok(WriteVerdict::AsAsked);
                };
                let draft_title_norm = draft
                    .title
                    .map(normalize_title)
                    .filter(|s| !s.is_empty());
                self.read(|conn| {
                    let mut stmt = match conn.prepare(
                        "SELECT t.explainer_id, e.title, e.kind, e.body_text
                         FROM conversation_trail t
                         JOIN explainers e ON e.id = t.explainer_id
                         WHERE t.conversation_id = ?1 AND e.deleted_at IS NULL
                         ORDER BY t.seq DESC",
                    ) {
                        Ok(stmt) => stmt,
                        Err(e) if is_missing_schema_object(&e, "no such table") => {
                            return Ok(WriteVerdict::AsAsked);
                        }
                        Err(e) => return Err(e.into()),
                    };
                    let rows = stmt
                        .query_map(params![conv_id], |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, String>(3)?,
                            ))
                        })?
                        .collect::<Result<Vec<_>, _>>()?;

                    let mut seen = HashSet::new();
                    for (eid, title, kind_str, body_text) in rows {
                        if !seen.insert(eid.clone()) {
                            continue;
                        }
                        let existing_kind = crate::explainers::decode_explainer_kind(&kind_str);
                        if !same_family(draft.kind, existing_kind) {
                            continue;
                        }
                        let existing_tokens = content_tokens(&body_text);
                        let score = containment(&draft_tokens, &existing_tokens);
                        let same_title = draft_title_norm
                            .as_deref()
                            .is_some_and(|dt| dt == normalize_title(&title));
                        if same_title && score >= FOREIGN_BELOW {
                            return Ok(WriteVerdict::SaveAsUpdate {
                                explainer_id: eid,
                                title,
                            });
                        }
                        if draft_has_min
                            && has_min_words(&body_text, &existing_tokens)
                            && score >= SAME_FROM
                        {
                            return Ok(WriteVerdict::SaveAsUpdate {
                                explainer_id: eid,
                                title,
                            });
                        }
                    }
                    Ok(WriteVerdict::AsAsked)
                })
            }
        }
    }
}
