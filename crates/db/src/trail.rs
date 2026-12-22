use std::collections::{HashMap, HashSet};

use rusqlite::{params, Connection};
use serde_json::Value;

use crate::db::new_id;
use crate::error::DbError;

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

/// Relabels legacy boards (`stage`-tagged lessons) and decks (`slideshow`-tagged lessons)
/// to their real kinds once the CHECK constraint has been removed (RANGE T10).
pub(crate) fn relabel_legacy_kinds(tx: &Connection) -> Result<(), DbError> {
    tx.execute_batch(
        "UPDATE explainers SET kind = 'board'
          WHERE kind = 'lesson' AND EXISTS (SELECT 1 FROM json_each(explainers.tags_json) WHERE value = 'stage');
         UPDATE explainers SET kind = 'slideshow'
          WHERE kind = 'lesson' AND EXISTS (SELECT 1 FROM json_each(explainers.tags_json) WHERE value = 'slideshow');",
    )?;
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
            let eid: String = r.get(0)?;
            let vid: Option<String> = r.get(1)?;
            let vts: Option<i64> = r.get(2)?;
            Ok((eid, vid.zip(vts)))
        })?;
        for row in rows {
            let (eid, cur) = row?;
            explainer_current.insert(eid, cur);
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
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (vid, eid, created_at) = row?;
            versions_by_explainer
                .entry(eid)
                .or_default()
                .push((vid, created_at));
        }
    }

    struct MsgRow {
        id: String,
        role: String,
        tool_calls_json: String,
        created_at: i64,
    }
    let mut msgs_by_conv: HashMap<String, Vec<MsgRow>> = HashMap::new();
    {
        let mut stmt = tx.prepare(
            "SELECT id, conversation_id, role,
                    CASE WHEN role = 'assistant' AND tool_calls_json != '[]' THEN tool_calls_json ELSE '' END,
                    created_at
             FROM messages
             ORDER BY conversation_id, created_at ASC, rowid ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(1)?,
                MsgRow {
                    id: r.get(0)?,
                    role: r.get(2)?,
                    tool_calls_json: r.get(3)?,
                    created_at: r.get(4)?,
                },
            ))
        })?;
        for row in rows {
            let (cid, msg) = row?;
            msgs_by_conv.entry(cid).or_default().push(msg);
        }
    }

    let conversations: Vec<(String, Option<String>, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT id, active_explainer_id, created_at
             FROM conversations
             ORDER BY created_at ASC, rowid ASC",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<Result<Vec<_>, _>>()?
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
                if msg.role == "assistant" && !msg.tool_calls_json.is_empty() {
                    if let Ok(Value::Array(calls)) =
                        serde_json::from_str::<Value>(&msg.tool_calls_json)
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
