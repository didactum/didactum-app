use std::collections::{HashSet, VecDeque};

use protocol::constants::limits;
use protocol::types::{
    DeletedItem, DeletedItemKind, Difficulty, ExplainerDetail, ExplainerKind, ExplainerLink,
    ExplainerSummary, ExplainerVersion, Flashcard, LinkRelation, QuizAttempt, SearchQuery,
};
use protocol::validation::{json_bounds_check, slugify};
use rusqlite::{params, params_from_iter, types::Value as SqlValue, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::db::{
    explainer_floor, new_id, now_secs, resolve_explainer_id, stamp_explainer, resolve_or_create_subject, resolve_or_create_topic,
    sync_explainer_fts, DidactumDb,
};
use crate::error::DbError;
use crate::html_text::extract_plain_text;
use crate::recall::{due_cards_sql, live_mastery_sql};
use crate::search::{append_explainer_filters, append_explainer_substring, parse_search_query};

/// Number of days soft-deleted items stay in Recently Deleted before hard purge.
pub const RETENTION_DAYS: i64 = 30;
/// Retention window in seconds (`30 * 86_400`).
pub const RETENTION_SECS: i64 = RETENTION_DAYS * 86_400;

/// IDs permanently purged by [`DidactumDb::purge_expired_deleted_at`] so callers can delete blobs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PurgeReport {
    pub explainer_ids: Vec<String>,
    pub conversation_ids: Vec<String>,
    pub attachment_ids: Vec<String>,
}

/// Input payload for [`DidactumDb::create_explainer`].
#[derive(Debug, Clone)]
pub struct CreateExplainerInput {
    pub title: String,
    pub slug: Option<String>,
    pub kind: ExplainerKind,
    pub difficulty: Difficulty,
    pub summary: String,
    pub subject: Option<String>,
    pub topic: Option<String>,
    pub tags: Vec<String>,
    pub pinned: bool,
    pub html_body: String,
    pub version_note: Option<String>,
    pub state: Option<Value>,
    pub store: Option<Value>,
}

impl Default for CreateExplainerInput {
    fn default() -> Self {
        Self {
            title: String::new(),
            slug: None,
            kind: ExplainerKind::Explainer,
            difficulty: Difficulty::Intermediate,
            summary: String::new(),
            subject: None,
            topic: None,
            tags: Vec::new(),
            pinned: false,
            html_body: String::new(),
            version_note: None,
            state: None,
            store: None,
        }
    }
}

/// Input payload for [`DidactumDb::organize_explainer`].
#[derive(Debug, Clone, Default)]
pub struct OrganizeExplainerInput {
    pub subject: Option<Option<String>>,
    pub topic: Option<Option<String>>,
    pub kind: Option<ExplainerKind>,
    pub difficulty: Option<Difficulty>,
    pub tags: Option<Vec<String>>,
    pub pinned: Option<bool>,
    pub title: Option<String>,
    pub summary: Option<String>,
}

/// Full concept graph returned by [`DidactumDb::list_concept_graph`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConceptGraph {
    pub nodes: Vec<ExplainerSummary>,
    pub edges: Vec<ExplainerLink>,
}

impl DidactumDb {
    /// Creates an explainer, auto-resolving/creating its subject & topic, deduplicating
    /// the slug, extracting plain text from `html_body`, recording v1, and updating `explainer_fts`.
    pub fn create_explainer(&self, input: CreateExplainerInput) -> Result<ExplainerDetail, DbError> {
        let title = input.title.trim().to_string();
        if title.is_empty() {
            return Err(DbError::InvalidInput("explainer title cannot be empty".to_string()));
        }
        let tags = normalize_tags(&input.tags);
        let state_val = input.state.unwrap_or_else(|| Value::Object(Default::default()));
        let store_val = input.store.unwrap_or_else(|| Value::Object(Default::default()));
        validate_state_value(&state_val)?;
        json_bounds_check(&store_val).map_err(DbError::InvalidInput)?;

        let plain_text = extract_plain_text(&input.html_body);
        let base_slug = input
            .slug
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(slugify)
            .unwrap_or_else(|| slugify(&title));

        let now = now_secs();
        let explainer_id = self.write_tx(|tx| {
            let subject_id = match input.subject.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(sub) => Some(resolve_or_create_subject(tx, sub, None, None, None, now)?),
                None if input.topic.as_deref().is_some_and(|t| !t.trim().is_empty()) => {
                    Some(resolve_or_create_subject(tx, "General", None, None, None, now)?)
                }
                None => None,
            };

            let topic_id = match (
                subject_id.as_deref(),
                input.topic.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            ) {
                (Some(sid), Some(top)) => Some(resolve_or_create_topic(tx, sid, top, None, now)?),
                _ => None,
            };

            let slug = deduplicate_slug(tx, &base_slug)?;
            let id = new_id();
            let tags_json = serde_json::to_string(&tags)?;
            let state_json = serde_json::to_string(&state_val)?;
            let store_json = serde_json::to_string(&store_val)?;

            tx.execute(
                "INSERT INTO explainers (
                    id, slug, title, kind, difficulty, summary,
                    subject_id, topic_id, tags_json, pinned, mastery_score,
                    current_version, state_json, state_revision, store_json, body_text,
                    created_at, updated_at, last_studied_at
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6,
                    ?7, ?8, ?9, ?10, 0.0,
                    1, ?11, 0, ?12, ?13,
                    ?14, ?14, NULL
                 )",
                params![
                    id,
                    slug,
                    title,
                    input.kind.as_str(),
                    input.difficulty.as_str(),
                    input.summary.trim(),
                    subject_id,
                    topic_id,
                    tags_json,
                    i64::from(input.pinned),
                    state_json,
                    store_json,
                    plain_text,
                    now,
                ],
            )?;

            let ver_id = new_id();
            let note = input
                .version_note
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Initial version")
                .to_string();
            tx.execute(
                "INSERT INTO explainer_versions (id, explainer_id, version, note, title, body_text, created_at)
                 VALUES (?1, ?2, 1, ?3, ?4, ?5, ?6)",
                params![ver_id, id, note, title, plain_text, now],
            )?;

            sync_explainer_fts(tx, &id)?;
            Ok(id)
        })?;

        self.read(|conn| load_explainer_detail(conn, &explainer_id, now))
    }

    /// The number the next version of this lesson takes: past the current page and every stored version.
    pub fn next_explainer_version(&self, id_or_slug: &str) -> Result<i64, DbError> {
        self.read(|c| {
            let id = resolve_explainer_id(c, id_or_slug)?;
            next_version_number(c, &id)
        })
    }

    /// Appends a new version to an explainer, refreshes extracted plain text & `explainer_fts`.
    pub fn record_explainer_version(
        &self,
        id_or_slug: &str,
        html_body: &str,
        note: &str,
        title: Option<&str>,
        summary: Option<&str>,
    ) -> Result<ExplainerDetail, DbError> {
        let plain_text = extract_plain_text(html_body);
        let now = now_secs();

        let explainer_id = self.write_tx(|tx| {
            let id = resolve_explainer_id(tx, id_or_slug)?;
            let now = stamp_explainer(tx, &id)?;
            let next_version = next_version_number(tx, &id)?;
            let ver_id = new_id();
            let clean_note = if note.trim().is_empty() {
                format!("Version {next_version}")
            } else {
                note.trim().to_string()
            };

            let clean_title = title.map(str::trim).filter(|s| !s.is_empty());
            let effective_title: String = match clean_title {
                Some(t) => t.to_string(),
                None => tx.query_row(
                    "SELECT title FROM explainers WHERE id = ?1",
                    params![id],
                    |r| r.get(0),
                )?,
            };

            tx.execute(
                "INSERT INTO explainer_versions (id, explainer_id, version, note, title, body_text, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![ver_id, id, next_version, clean_note, effective_title, plain_text, now],
            )?;

            tx.execute(
                "UPDATE explainers
                 SET current_version = ?1,
                     body_text = ?2,
                     title = COALESCE(?3, title),
                     summary = COALESCE(?4, summary),
                     updated_at = ?5
                 WHERE id = ?6",
                params![
                    next_version,
                    plain_text,
                    clean_title,
                    summary.map(str::trim),
                    now,
                    id,
                ],
            )?;

            sync_explainer_fts(tx, &id)?;
            Ok(id)
        })?;

        self.read(|conn| load_explainer_detail(conn, &explainer_id, now))
    }

    /// Fetches a complete [`ExplainerDetail`] by ID or slug.
    pub fn get_explainer(&self, id_or_slug: &str) -> Result<ExplainerDetail, DbError> {
        let now = now_secs();
        self.read(|conn| {
            let id = resolve_explainer_id(conn, id_or_slug)?;
            load_explainer_detail(conn, &id, now)
        })
    }

    /// Lists explainer summaries matching `filter` (supporting inline facets and FTS5 ranking).
    pub fn list_explainers(&self, filter: &SearchQuery) -> Result<Vec<ExplainerSummary>, DbError> {
        let parsed = parse_search_query(filter);
        let now = now_secs();

        self.read(|conn| {
            let mut clauses = vec!["e.deleted_at IS NULL".to_string()];
            let mut params: Vec<SqlValue> = Vec::new();

            let (from_join, order_by) = if let Some(ref fts) = parsed.fts_match {
                params.push(SqlValue::Text(fts.clone()));
                clauses.push("explainer_fts MATCH ?1".to_string());
                (
                    "FROM explainer_fts
                     JOIN explainers e ON e.id = explainer_fts.explainer_id
                     LEFT JOIN subjects s ON s.id = e.subject_id
                     LEFT JOIN topics t ON t.id = e.topic_id",
                    "ORDER BY bm25(explainer_fts, 0.0, 10.0, 5.0, 4.0, 3.0, 3.0, 1.0) ASC, e.pinned DESC, e.updated_at DESC",
                )
            } else if !parsed.substring_terms.is_empty() {
                (
                    "FROM explainer_fts
                     JOIN explainers e ON e.id = explainer_fts.explainer_id
                     LEFT JOIN subjects s ON s.id = e.subject_id
                     LEFT JOIN topics t ON t.id = e.topic_id",
                    "ORDER BY e.pinned DESC, e.updated_at DESC",
                )
            } else {
                (
                    "FROM explainers e
                     LEFT JOIN subjects s ON s.id = e.subject_id
                     LEFT JOIN topics t ON t.id = e.topic_id",
                    "ORDER BY e.pinned DESC, e.updated_at DESC",
                )
            };

            append_explainer_substring(&parsed, &mut clauses, &mut params);
            append_explainer_filters(&parsed, now, &mut clauses, &mut params);

            let where_sql = if clauses.is_empty() {
                String::new()
            } else {
                format!("WHERE {}", clauses.join(" AND "))
            };
            let now_idx = params.len() + 1;
            params.push(SqlValue::Integer(now));
            let limit_idx = params.len() + 1;
            params.push(SqlValue::Integer(parsed.limit as i64));

            let mastery = live_mastery_sql("e", now);
            let due_cards = due_cards_sql("e.id", now_idx);
            let sql = format!(
                "SELECT e.id, e.slug, e.title, e.kind, e.difficulty, e.summary,
                        e.subject_id, s.name, s.color, e.topic_id, t.name,
                        e.tags_json, e.pinned, {mastery}, e.current_version,
                        {due_cards} AS due_cards,
                        e.created_at, e.updated_at, e.last_studied_at
                 {from_join}
                 {where_sql}
                 {order_by}
                 LIMIT ?{limit_idx}"
            );

            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt
                .query_map(params_from_iter(params.iter()), row_to_explainer_summary)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    /// Re-categorizes or updates metadata (`subject`, `topic`, `kind`, `difficulty`, `tags`, `pinned`)
    /// and synchronizes `explainer_fts` inside the same transaction.
    pub fn organize_explainer(
        &self,
        id_or_slug: &str,
        input: OrganizeExplainerInput,
    ) -> Result<ExplainerDetail, DbError> {
        let now = now_secs();
        let explainer_id = self.write_tx(|tx| {
            let id = resolve_explainer_id(tx, id_or_slug)?;
            let now = stamp_explainer(tx, &id)?;
            let (mut subject_id, mut topic_id): (Option<String>, Option<String>) = tx.query_row(
                "SELECT subject_id, topic_id FROM explainers WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;

            if let Some(sub_opt) = input.subject {
                match sub_opt.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(sub_name) => {
                        let new_sid = resolve_or_create_subject(tx, sub_name, None, None, None, now)?;
                        if subject_id.as_deref() != Some(new_sid.as_str()) {
                            topic_id = None;
                        }
                        subject_id = Some(new_sid);
                    }
                    None => {
                        subject_id = None;
                        topic_id = None;
                    }
                }
            }

            if let Some(top_opt) = input.topic {
                match top_opt.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(top_name) => {
                        let sid = match subject_id.clone() {
                            Some(s) => s,
                            None => {
                                let s = resolve_or_create_subject(tx, "General", None, None, None, now)?;
                                subject_id = Some(s.clone());
                                s
                            }
                        };
                        topic_id = Some(resolve_or_create_topic(tx, &sid, top_name, None, now)?);
                    }
                    None => {
                        topic_id = None;
                    }
                }
            }

            let tags_json = input
                .tags
                .as_ref()
                .map(|t| serde_json::to_string(&normalize_tags(t)))
                .transpose()?;
            let clean_title = input
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let clean_summary = input
                .summary
                .as_deref()
                .map(str::trim)
                .map(str::to_string);

            tx.execute(
                "UPDATE explainers
                 SET subject_id = ?1,
                     topic_id = ?2,
                     kind = COALESCE(?3, kind),
                     difficulty = COALESCE(?4, difficulty),
                     tags_json = COALESCE(?5, tags_json),
                     pinned = COALESCE(?6, pinned),
                     title = COALESCE(?7, title),
                     summary = COALESCE(?8, summary),
                     updated_at = ?9
                 WHERE id = ?10",
                params![
                    subject_id,
                    topic_id,
                    input.kind.map(|k| k.as_str().to_string()),
                    input.difficulty.map(|d| d.as_str().to_string()),
                    tags_json,
                    input.pinned.map(i64::from),
                    clean_title,
                    clean_summary,
                    now,
                    id,
                ],
            )?;

            sync_explainer_fts(tx, &id)?;
            Ok(id)
        })?;

        self.read(|conn| load_explainer_detail(conn, &explainer_id, now))
    }

    /// Soft-deletes an explainer (`deleted_at = now`) and removes its rows from FTS indexes
    /// while preserving all flashcards, SM-2 schedule, quiz attempts, versions, links, and state.
    pub fn delete_explainer(&self, id_or_slug: &str) -> Result<(), DbError> {
        let now = now_secs();
        self.write_tx(|tx| {
            let id = resolve_explainer_id(tx, id_or_slug)?;
            let stamp = stamp_explainer(tx, &id)?;
            tx.execute(
                "UPDATE explainers SET deleted_at = ?1, updated_at = ?3 WHERE id = ?2",
                params![now, id, stamp],
            )?;
            tx.execute(
                "DELETE FROM explainer_fts WHERE explainer_id = ?1",
                params![id],
            )?;
            tx.execute(
                "DELETE FROM flashcards_fts WHERE explainer_id = ?1",
                params![id],
            )?;
            Ok(())
        })
    }

    /// Restores a soft-deleted explainer and rebuilds its `explainer_fts` and `flashcards_fts` rows.
    pub fn restore_explainer(&self, id_or_slug: &str) -> Result<ExplainerDetail, DbError> {
        let now = now_secs();
        let trimmed = id_or_slug.trim();
        let explainer_id = self.write_tx(|tx| {
            let id: String = tx
                .query_row(
                    "SELECT id FROM explainers WHERE (id = ?1 OR slug = ?1) AND deleted_at IS NOT NULL LIMIT 1",
                    params![trimmed],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| DbError::NotFound(format!("deleted explainer '{id_or_slug}' not found")))?;

            // Past the delete's own stamp: on a tie a merge keeps the delete.
            let stamp = stamp_explainer(tx, &id)?.max(explainer_floor(tx, &id)? + 1);
            tx.execute(
                "UPDATE explainers SET deleted_at = NULL, updated_at = ?2 WHERE id = ?1",
                params![id, stamp],
            )?;
            sync_explainer_fts(tx, &id)?;
            tx.execute(
                "DELETE FROM flashcards_fts WHERE explainer_id = ?1",
                params![id],
            )?;
            tx.execute(
                "INSERT INTO flashcards_fts (flashcard_id, explainer_id, front, back, hint)
                 SELECT id, explainer_id, front, back, COALESCE(hint, '')
                 FROM flashcards
                 WHERE explainer_id = ?1",
                params![id],
            )?;
            Ok(id)
        })?;

        self.read(|conn| load_explainer_detail(conn, &explainer_id, now))
    }

    /// Permanently deletes an explainer (active or soft-deleted) and its FTS/cascaded rows.
    /// Returns the canonical explainer ID.
    pub fn purge_explainer(&self, id_or_slug: &str) -> Result<String, DbError> {
        let trimmed = id_or_slug.trim();
        self.write_tx(|tx| {
            let id: String = tx
                .query_row(
                    "SELECT id FROM explainers WHERE id = ?1 OR slug = ?1 LIMIT 1",
                    params![trimmed],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| DbError::NotFound(format!("explainer '{id_or_slug}' not found")))?;
            tx.execute(
                "DELETE FROM explainer_fts WHERE explainer_id = ?1",
                params![id],
            )?;
            tx.execute(
                "DELETE FROM flashcards_fts WHERE explainer_id = ?1",
                params![id],
            )?;
            tx.execute("DELETE FROM explainers WHERE id = ?1", params![id])?;
            Ok(id)
        })
    }

    /// Lists all soft-deleted lessons and conversations in Recently Deleted, newest deletion first.
    pub fn list_recently_deleted(&self) -> Result<Vec<DeletedItem>, DbError> {
        self.read(|conn| {
            let mut items = Vec::new();

            let mut exp_stmt = conn.prepare(
                "SELECT e.id, e.title, e.kind, e.summary, s.name, s.color, t.name,
                        (SELECT COUNT(*) FROM flashcards f WHERE f.explainer_id = e.id) AS card_count,
                        e.deleted_at
                 FROM explainers e
                 LEFT JOIN subjects s ON s.id = e.subject_id
                 LEFT JOIN topics t ON t.id = e.topic_id
                 WHERE e.deleted_at IS NOT NULL",
            )?;
            let exp_rows = exp_stmt.query_map([], |row| {
                let kind_str: String = row.get(2)?;
                let deleted_at: i64 = row.get(8)?;
                Ok(DeletedItem {
                    item_type: DeletedItemKind::Explainer,
                    id: row.get(0)?,
                    title: row.get(1)?,
                    kind: ExplainerKind::parse(&kind_str),
                    summary: row.get(3)?,
                    subject_name: row.get(4)?,
                    subject_color: row.get(5)?,
                    topic_name: row.get(6)?,
                    item_count: row.get(7)?,
                    deleted_at,
                    expires_at: deleted_at.saturating_add(RETENTION_SECS),
                })
            })?;
            for row in exp_rows {
                items.push(row?);
            }

            let mut conv_stmt = conn.prepare(
                "SELECT c.id, c.title, s.name, s.color, COUNT(m.id) AS message_count, c.deleted_at
                 FROM conversations c
                 LEFT JOIN subjects s ON s.id = c.subject_id
                 LEFT JOIN messages m ON m.conversation_id = c.id
                 WHERE c.deleted_at IS NOT NULL
                 GROUP BY c.id",
            )?;
            let conv_rows = conv_stmt.query_map([], |row| {
                let deleted_at: i64 = row.get(5)?;
                Ok(DeletedItem {
                    item_type: DeletedItemKind::Conversation,
                    id: row.get(0)?,
                    title: row.get(1)?,
                    kind: None,
                    summary: String::new(),
                    subject_name: row.get(2)?,
                    subject_color: row.get(3)?,
                    topic_name: None,
                    item_count: row.get(4)?,
                    deleted_at,
                    expires_at: deleted_at.saturating_add(RETENTION_SECS),
                })
            })?;
            for row in conv_rows {
                items.push(row?);
            }

            items.sort_by(|a, b| b.deleted_at.cmp(&a.deleted_at).then_with(|| a.id.cmp(&b.id)));
            Ok(items)
        })
    }

    /// Hard-purges any soft-deleted items whose 30-day retention window has elapsed.
    pub fn purge_expired_deleted(&self) -> Result<PurgeReport, DbError> {
        self.purge_expired_deleted_at(now_secs())
    }

    /// Hard-purges soft-deleted explainers and conversations with `deleted_at <= now - RETENTION_SECS`.
    /// Items deleted less than 30 days ago are never touched.
    pub fn purge_expired_deleted_at(&self, now: i64) -> Result<PurgeReport, DbError> {
        let cutoff = now.saturating_sub(RETENTION_SECS);
        let has_expired = self.read(|conn| {
            let exp: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM explainers WHERE deleted_at IS NOT NULL AND deleted_at <= ?1)",
                params![cutoff],
                |r| r.get(0),
            )?;
            if exp {
                return Ok(true);
            }
            Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM conversations WHERE deleted_at IS NOT NULL AND deleted_at <= ?1)",
                params![cutoff],
                |r| r.get(0),
            )?)
        })?;
        if !has_expired {
            return Ok(PurgeReport::default());
        }

        self.write_tx(|tx| {
            let mut exp_stmt = tx.prepare(
                "SELECT id FROM explainers WHERE deleted_at IS NOT NULL AND deleted_at <= ?1",
            )?;
            let explainer_ids: Vec<String> = exp_stmt
                .query_map(params![cutoff], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            drop(exp_stmt);

            let mut conv_stmt = tx.prepare(
                "SELECT id FROM conversations WHERE deleted_at IS NOT NULL AND deleted_at <= ?1",
            )?;
            let conversation_ids: Vec<String> = conv_stmt
                .query_map(params![cutoff], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            drop(conv_stmt);

            let mut att_stmt = tx.prepare(
                "SELECT a.id, a.storage_path FROM attachments a
                 JOIN conversations c ON c.id = a.conversation_id
                 WHERE c.deleted_at IS NOT NULL AND c.deleted_at <= ?1",
            )?;
            let attachment_ids: Vec<String> = att_stmt
                .query_map(params![cutoff], |r| {
                    let att_id: String = r.get(0)?;
                    let storage_path: String = r.get(1)?;
                    Ok(crate::chat::attachment_blob_id(&att_id, &storage_path))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            drop(att_stmt);

            for id in &explainer_ids {
                tx.execute("DELETE FROM explainer_fts WHERE explainer_id = ?1", params![id])?;
                tx.execute("DELETE FROM flashcards_fts WHERE explainer_id = ?1", params![id])?;
                tx.execute("DELETE FROM explainers WHERE id = ?1", params![id])?;
            }
            for id in &conversation_ids {
                tx.execute("DELETE FROM messages_fts WHERE conversation_id = ?1", params![id])?;
                tx.execute("DELETE FROM attachments_fts WHERE conversation_id = ?1", params![id])?;
                tx.execute("DELETE FROM conversations WHERE id = ?1", params![id])?;
            }

            Ok(PurgeReport {
                explainer_ids,
                conversation_ids,
                attachment_ids,
            })
        })
    }

    /// Replaces the explainer's interactive state JSON with optional optimistic concurrency check.
    pub fn update_explainer_state(
        &self,
        id_or_slug: &str,
        state: Value,
        expected_revision: Option<i64>,
    ) -> Result<i64, DbError> {
        validate_state_value(&state)?;
        let state_json = serde_json::to_string(&state)?;

        self.write_tx(|tx| {
            let id = resolve_explainer_id(tx, id_or_slug)?;
            let now = stamp_explainer(tx, &id)?;
            let current_rev: i64 = tx.query_row(
                "SELECT state_revision FROM explainers WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )?;
            if let Some(expected) = expected_revision {
                if current_rev != expected {
                    return Err(DbError::Conflict(format!(
                        "state revision mismatch: expected {expected}, actual {current_rev}"
                    )));
                }
            }
            let next_rev = current_rev + 1;
            tx.execute(
                "UPDATE explainers
                 SET state_json = ?1, state_revision = ?2, updated_at = ?3
                 WHERE id = ?4",
                params![state_json, next_rev, now, id],
            )?;
            Ok(next_rev)
        })
    }

    /// Applies key/value patches (`Some(v)` = set, `None` = delete) to the explainer's `_page` store.
    pub fn patch_explainer_store(
        &self,
        id_or_slug: &str,
        changes: &[(String, Option<String>)],
    ) -> Result<Value, DbError> {
        for (k, v) in changes {
            if k.is_empty() || k.len() > 256 {
                return Err(DbError::InvalidInput("invalid store key length".to_string()));
            }
            if let Some(val) = v {
                if val.len() > limits::STORE_VALUE_BYTES {
                    return Err(DbError::InvalidInput(format!(
                        "store value for '{k}' exceeds {} bytes",
                        limits::STORE_VALUE_BYTES
                    )));
                }
            }
        }

        self.write_tx(|tx| {
            let id = resolve_explainer_id(tx, id_or_slug)?;
            let now = stamp_explainer(tx, &id)?;
            let store_json: String = tx.query_row(
                "SELECT store_json FROM explainers WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )?;
            let mut map: serde_json::Map<String, Value> =
                serde_json::from_str(&store_json).unwrap_or_default();

            for (k, v) in changes {
                match v {
                    Some(val) => {
                        map.insert(k.clone(), Value::String(val.clone()));
                    }
                    None => {
                        map.remove(k);
                    }
                }
            }

            if map.len() > limits::STORE_KEYS {
                return Err(DbError::InvalidInput(format!(
                    "store exceeds maximum key count ({})",
                    limits::STORE_KEYS
                )));
            }

            let updated_val = Value::Object(map);
            let updated_json = serde_json::to_string(&updated_val)?;
            tx.execute(
                "UPDATE explainers SET store_json = ?1, updated_at = ?2 WHERE id = ?3",
                params![updated_json, now, id],
            )?;
            Ok(updated_val)
        })
    }

    /// Creates a directed link between two explainers, enforcing a DAG cycle guard
    /// on `LinkRelation::Prerequisite` (BFS from `target_id` checking reachability to `source_id`).
    pub fn link_explainers(
        &self,
        source_id_or_slug: &str,
        target_id_or_slug: &str,
        relation: LinkRelation,
    ) -> Result<ExplainerLink, DbError> {
        let now = now_secs();
        let (source_id, target_id) = self.write_tx(|tx| {
            let source_id = resolve_explainer_id(tx, source_id_or_slug)?;
            let target_id = resolve_explainer_id(tx, target_id_or_slug)?;

            if source_id == target_id {
                return Err(DbError::InvalidInput(
                    "cannot link an explainer to itself".to_string(),
                ));
            }

            if relation == LinkRelation::Prerequisite
                && would_create_prerequisite_cycle(tx, &source_id, &target_id)?
            {
                return Err(DbError::CycleDetected(format!(
                    "prerequisite link {source_id} -> {target_id} forms a cycle"
                )));
            }

            tx.execute(
                "INSERT INTO explainer_links (source_id, target_id, relation, created_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(source_id, target_id, relation) DO NOTHING",
                params![source_id, target_id, relation.as_str(), now],
            )?;
            Ok((source_id, target_id))
        })?;

        self.read(|conn| {
            conn.query_row(
                &format!(
                    "SELECT l.source_id, l.target_id, t.slug, t.title, t.kind, {}, l.relation
                 FROM explainer_links l
                 JOIN explainers t ON t.id = l.target_id
                 WHERE l.source_id = ?1 AND l.target_id = ?2 AND l.relation = ?3",
                    live_mastery_sql("t", now)
                ),
                params![source_id, target_id, relation.as_str()],
                row_to_explainer_link,
            )
            .map_err(DbError::from)
        })
    }

    /// Returns nodes and edges of the knowledge concept graph, optionally filtered by subject.
    pub fn list_concept_graph(&self, subject: Option<&str>) -> Result<ConceptGraph, DbError> {
        let query = SearchQuery {
            subject: subject.map(str::to_string),
            limit: Some(500),
            ..Default::default()
        };
        let nodes = self.list_explainers(&query)?;
        let node_ids: HashSet<String> = nodes.iter().map(|n| n.id.clone()).collect();

        let now = now_secs();
        let edges = self.read(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT l.source_id, l.target_id, t.slug, t.title, t.kind, {}, l.relation
                 FROM explainer_links l
                 JOIN explainers src ON src.id = l.source_id
                 JOIN explainers t ON t.id = l.target_id
                 WHERE src.deleted_at IS NULL AND t.deleted_at IS NULL
                 ORDER BY l.created_at ASC",
                live_mastery_sql("t", now)
            ))?;
            let all = stmt
                .query_map([], row_to_explainer_link)?
                .collect::<Result<Vec<_>, _>>()?;
            if subject.is_some() {
                Ok(all
                    .into_iter()
                    .filter(|e| node_ids.contains(&e.source_id) && node_ids.contains(&e.target_id))
                    .collect())
            } else {
                Ok(all)
            }
        })?;

        Ok(ConceptGraph { nodes, edges })
    }
}

fn would_create_prerequisite_cycle(
    conn: &Connection,
    source_id: &str,
    target_id: &str,
) -> Result<bool, DbError> {
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    visited.insert(target_id.to_string());
    queue.push_back(target_id.to_string());

    let mut stmt = conn.prepare(
        "SELECT target_id FROM explainer_links
         WHERE source_id = ?1 AND relation = 'prerequisite'",
    )?;

    while let Some(curr) = queue.pop_front() {
        if curr == source_id {
            return Ok(true);
        }
        let nexts = stmt
            .query_map(params![curr], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        for next in nexts {
            if next == source_id {
                return Ok(true);
            }
            if visited.insert(next.clone()) {
                queue.push_back(next);
            }
        }
    }
    Ok(false)
}

fn deduplicate_slug(conn: &Connection, base_slug: &str) -> Result<String, DbError> {
    let exists = |candidate: &str| -> Result<bool, DbError> {
        conn.query_row(
            "SELECT 1 FROM explainers WHERE slug = ?1 LIMIT 1",
            params![candidate],
            |_| Ok(()),
        )
        .optional()
        .map(|o| o.is_some())
        .map_err(DbError::from)
    };

    if !exists(base_slug)? {
        return Ok(base_slug.to_string());
    }

    for n in 2..=10_000 {
        let suffix = format!("-{n}");
        let max_prefix = limits::SLUG_MAX.saturating_sub(suffix.len());
        let mut prefix = if base_slug.len() > max_prefix {
            base_slug[..max_prefix].trim_end_matches('-')
        } else {
            base_slug
        };
        if prefix.is_empty() {
            prefix = "e";
        }
        let candidate = format!("{prefix}{suffix}");
        if !exists(&candidate)? {
            return Ok(candidate);
        }
    }
    Ok(format!("exp-{}", &new_id()[..8]))
}

fn normalize_tags(tags: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in tags {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > limits::TAG_MAX {
            continue;
        }
        let key = trimmed.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(trimmed.to_string());
            if out.len() >= limits::TAGS_PER_EXPLAINER {
                break;
            }
        }
    }
    out
}

fn validate_state_value(val: &Value) -> Result<(), DbError> {
    json_bounds_check(val).map_err(DbError::InvalidInput)?;
    let bytes = serde_json::to_vec(val)?.len();
    if bytes > limits::STATE_BYTES {
        return Err(DbError::InvalidInput(format!(
            "state exceeds maximum size ({} bytes)",
            limits::STATE_BYTES
        )));
    }
    Ok(())
}

pub(crate) fn decode_explainer_kind(raw: &str) -> ExplainerKind {
    ExplainerKind::parse(raw).unwrap_or(ExplainerKind::Explainer)
}

pub(crate) fn row_to_explainer_summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<ExplainerSummary> {
    let kind_str: String = row.get(3)?;
    let diff_str: String = row.get(4)?;
    let tags_json: String = row.get(11)?;
    let pinned_int: i64 = row.get(12)?;

    Ok(ExplainerSummary {
        id: row.get(0)?,
        slug: row.get(1)?,
        title: row.get(2)?,
        kind: decode_explainer_kind(&kind_str),
        difficulty: Difficulty::parse(&diff_str),
        summary: row.get(5)?,
        subject_id: row.get(6)?,
        subject_name: row.get(7)?,
        subject_color: row.get(8)?,
        topic_id: row.get(9)?,
        topic_name: row.get(10)?,
        tags: serde_json::from_str(&tags_json).unwrap_or_default(),
        pinned: pinned_int != 0,
        mastery_score: row.get(13)?,
        current_version: row.get(14)?,
        due_cards: row.get(15)?,
        created_at: row.get(16)?,
        updated_at: row.get(17)?,
        last_studied_at: row.get(18)?,
    })
}

fn row_to_explainer_link(row: &rusqlite::Row<'_>) -> rusqlite::Result<ExplainerLink> {
    let kind_str: String = row.get(4)?;
    let rel_str: String = row.get(6)?;
    Ok(ExplainerLink {
        source_id: row.get(0)?,
        target_id: row.get(1)?,
        target_slug: row.get(2)?,
        target_title: row.get(3)?,
        target_kind: decode_explainer_kind(&kind_str),
        target_mastery: row.get(5)?,
        relation: LinkRelation::parse(&rel_str),
    })
}

pub(crate) fn load_explainer_detail(
    conn: &Connection,
    explainer_id: &str,
    now: i64,
) -> Result<ExplainerDetail, DbError> {
    let (summary, state_json, state_revision, store_json) = conn
        .query_row(
            &format!(
                "SELECT e.id, e.slug, e.title, e.kind, e.difficulty, e.summary,
                    e.subject_id, s.name, s.color, e.topic_id, t.name,
                    e.tags_json, e.pinned, {}, e.current_version,
                    {} AS due_cards,
                    e.created_at, e.updated_at, e.last_studied_at,
                    e.state_json, e.state_revision, e.store_json
             FROM explainers e
             LEFT JOIN subjects s ON s.id = e.subject_id
             LEFT JOIN topics t ON t.id = e.topic_id
             WHERE e.id = ?1",
                live_mastery_sql("e", now),
                due_cards_sql("e.id", 2),
            ),
            params![explainer_id, now],
            |row| {
                let sum = row_to_explainer_summary(row)?;
                let st_json: String = row.get(19)?;
                let st_rev: i64 = row.get(20)?;
                let str_json: String = row.get(21)?;
                Ok((sum, st_json, st_rev, str_json))
            },
        )
        .optional()?
        .ok_or_else(|| DbError::NotFound(format!("explainer '{explainer_id}' not found")))?;

    let versions = match conn.prepare(
        "SELECT version, note, title, created_at
         FROM explainer_versions
         WHERE explainer_id = ?1
         ORDER BY version DESC",
    ) {
        Ok(mut ver_stmt) => {
            let rows = ver_stmt
                .query_map(params![explainer_id], |row| {
                    Ok(ExplainerVersion {
                        version: row.get(0)?,
                        note: row.get(1)?,
                        title: row.get(2)?,
                        created_at: row.get(3)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        }
        Err(rusqlite::Error::SqliteFailure(_, Some(ref msg)))
        | Err(rusqlite::Error::SqlInputError { ref msg, .. })
            if msg.contains("no such column") =>
        {
            let mut ver_stmt = conn.prepare(
                "SELECT version, note, created_at
                 FROM explainer_versions
                 WHERE explainer_id = ?1
                 ORDER BY version DESC",
            )?;
            let rows = ver_stmt
                .query_map(params![explainer_id], |row| {
                    Ok(ExplainerVersion {
                        version: row.get(0)?,
                        note: row.get(1)?,
                        title: None,
                        created_at: row.get(2)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        }
        Err(e) => return Err(e.into()),
    };

    let mut link_stmt = conn.prepare(&format!(
        "SELECT l.source_id, l.target_id, t.slug, t.title, t.kind, {}, l.relation
         FROM explainer_links l
         JOIN explainers t ON t.id = l.target_id
         WHERE l.source_id = ?1 AND t.deleted_at IS NULL
         ORDER BY l.created_at ASC",
        live_mastery_sql("t", now)
    ))?;
    let links = link_stmt
        .query_map(params![explainer_id], row_to_explainer_link)?
        .collect::<Result<Vec<_>, _>>()?;

    let mut card_stmt = conn.prepare(
        "SELECT f.id, f.explainer_id, e.title, f.front, f.back, f.hint,
                f.ease_factor, f.interval_days, f.repetitions, f.lapses,
                f.due_at, f.last_reviewed_at
         FROM flashcards f
         JOIN explainers e ON e.id = f.explainer_id
         WHERE f.explainer_id = ?1
         ORDER BY f.due_at ASC, f.created_at ASC, f.rowid ASC",
    )?;
    let flashcards = card_stmt
        .query_map(params![explainer_id], |row| {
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

    let mut quiz_stmt = conn.prepare(
        "SELECT id, explainer_id, score, correct_count, total_count, missed_concepts_json, created_at
         FROM quiz_attempts
         WHERE explainer_id = ?1
         ORDER BY created_at DESC, rowid DESC
         LIMIT 20",
    )?;
    let recent_quizzes = quiz_stmt
        .query_map(params![explainer_id], |row| {
            let missed_json: String = row.get(5)?;
            Ok(QuizAttempt {
                id: row.get(0)?,
                explainer_id: row.get(1)?,
                score: row.get(2)?,
                correct_count: row.get(3)?,
                total_count: row.get(4)?,
                missed_concepts: serde_json::from_str(&missed_json).unwrap_or_default(),
                created_at: row.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(ExplainerDetail {
        summary,
        state: serde_json::from_str(&state_json).unwrap_or_else(|_| Value::Object(Default::default())),
        state_revision,
        store: serde_json::from_str(&store_json).unwrap_or_else(|_| Value::Object(Default::default())),
        versions,
        links,
        flashcards,
        recent_quizzes,
        origin_chat: crate::trail::origin_chat(conn, explainer_id)?,
    })
}

fn next_version_number(conn: &rusqlite::Connection, id: &str) -> Result<i64, DbError> {
    Ok(conn.query_row(
        "SELECT MAX(e.current_version, COALESCE((SELECT MAX(version) FROM explainer_versions WHERE explainer_id = e.id), 0)) + 1
         FROM explainers e WHERE e.id = ?1",
        params![id],
        |row| row.get(0),
    )?)
}
