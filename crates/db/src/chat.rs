use std::collections::HashMap;

use protocol::text::truncate_chars;
use protocol::types::{
    AttachmentRecord, ChatMessage, Conversation, ConversationTurn, ConversationWindow,
    ExplainerSourceLink,
    SourceLessonLink, SourcePageWork, SourceWorkState, ToolCallRecord,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

use crate::db::{
    new_id, now_secs, resolve_explainer_id, resolve_subject_id, DidactumDb,
};
use crate::error::DbError;
use crate::html_text::chat_plain_text;
use crate::recall::live_mastery_sql;

/// Maximum persisted notes size per source page.
pub const MAX_SOURCE_NOTES_BYTES: usize = 128 * 1024;
/// Maximum persisted freehand ink JSON size per source page.
pub const MAX_SOURCE_INK_BYTES: usize = 512 * 1024;

/// Turns [`DidactumDb::read_conversation_window`] returns when the caller names no size.
pub const DEFAULT_WINDOW_TURNS: usize = 8;
const MAX_WINDOW_TURNS: usize = 16;
/// Characters of message text one window may carry, shared across its turns.
pub const MAX_WINDOW_CHARS: usize = 4_000;

/// Cuts `texts` to `budget` characters in total: short turns stay whole and the long ones share
/// what is left, so no turn in the window goes missing.
fn fit_to_budget(texts: &mut [String], budget: usize) {
    let mut order: Vec<(usize, usize)> = texts
        .iter()
        .enumerate()
        .map(|(i, text)| (text.chars().count(), i))
        .collect();
    order.sort_unstable();
    let (mut left, mut waiting) = (budget, order.len());
    for (len, i) in order {
        let share = left / waiting;
        if len > share {
            let mut cut = truncate_chars(&texts[i], share.saturating_sub(1));
            cut.push('…');
            texts[i] = cut;
        }
        left -= len.min(share);
        waiting -= 1;
    }
}

/// Input payload for [`DidactumDb::append_message`].
#[derive(Debug, Clone)]
pub struct AppendMessageInput {
    pub conversation_id: String,
    pub role: String,
    pub content: String,
    pub reasoning: Option<String>,
    pub tool_calls: Vec<ToolCallRecord>,
    pub attachment_ids: Vec<String>,
}

/// Input payload for [`DidactumDb::save_attachment`].
#[derive(Debug, Clone)]
pub struct SaveAttachmentInput {
    pub conversation_id: Option<String>,
    pub message_id: Option<String>,
    pub filename: String,
    pub mime_type: String,
    pub byte_size: i64,
    pub sha256: String,
    pub storage_path: String,
    pub extracted_text: Option<String>,
    pub page_count: Option<i64>,
    pub source_app: Option<String>,
}

/// Input payload for [`DidactumDb::save_source_work`].
#[derive(Debug, Clone, Default)]
pub struct SaveSourceWorkInput {
    pub attachment_id: String,
    pub last_page: Option<i64>,
    pub zoom: Option<f64>,
    pub page: Option<i64>,
    pub notes: Option<String>,
    pub ink_strokes: Option<Vec<Vec<[f64; 2]>>>,
}

impl DidactumDb {
    /// Creates a new tutor conversation thread.
    pub fn create_conversation(
        &self,
        title: &str,
        subject_id: Option<&str>,
        active_explainer_id: Option<&str>,
    ) -> Result<Conversation, DbError> {
        let trimmed = title.trim();
        let clean_title = if trimmed.is_empty() {
            "New Conversation"
        } else {
            trimmed
        };
        let now = now_secs();

        let id = self.write_tx(|tx| {
            let resolved_subject = match subject_id.map(str::trim).filter(|s| !s.is_empty()) {
                Some(s) => Some(
                    resolve_subject_id(tx, s)?
                        .ok_or_else(|| DbError::NotFound(format!("subject '{s}' not found")))?,
                ),
                None => None,
            };
            let resolved_explainer =
                match active_explainer_id.map(str::trim).filter(|s| !s.is_empty()) {
                    Some(e) => Some(resolve_explainer_id(tx, e)?),
                    None => None,
                };

            let id = new_id();
            tx.execute(
                "INSERT INTO conversations (id, title, subject_id, active_explainer_id, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                params![id, clean_title, resolved_subject, resolved_explainer, now],
            )?;
            Ok(id)
        })?;

        self.read(|conn| load_conversation(conn, &id))
    }

    /// Lists conversations ordered by most recently updated first.
    pub fn list_conversations(&self, limit: Option<usize>) -> Result<Vec<Conversation>, DbError> {
        let cap = limit.unwrap_or(100).clamp(1, 500) as i64;
        self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT c.id, c.title, c.subject_id, c.active_explainer_id,
                        COUNT(m.id) AS message_count, c.created_at, c.updated_at
                 FROM conversations c
                 LEFT JOIN messages m ON m.conversation_id = c.id
                 WHERE c.deleted_at IS NULL
                 GROUP BY c.id
                 ORDER BY c.updated_at DESC, c.rowid DESC
                 LIMIT ?1",
            )?;
            let rows = stmt
                .query_map(params![cap], row_to_conversation)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    /// Fetches a single conversation by ID.
    pub fn get_conversation(&self, id: &str) -> Result<Conversation, DbError> {
        self.read(|conn| load_conversation(conn, id))
    }

    /// Updates a conversation's title, subject, or active explainer.
    pub fn update_conversation(
        &self,
        id: &str,
        title: Option<&str>,
        subject_id: Option<Option<&str>>,
        active_explainer_id: Option<Option<&str>>,
    ) -> Result<Conversation, DbError> {
        let now = now_secs();
        self.write_tx(|tx| {
            let (mut cur_title, mut cur_sub, mut cur_exp): (
                String,
                Option<String>,
                Option<String>,
            ) = tx
                .query_row(
                    "SELECT title, subject_id, active_explainer_id FROM conversations WHERE id = ?1 AND deleted_at IS NULL",
                    params![id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?
                .ok_or_else(|| DbError::NotFound(format!("conversation '{id}' not found")))?;

            if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
                cur_title = t.to_string();
            }
            if let Some(sub_opt) = subject_id {
                cur_sub = match sub_opt.map(str::trim).filter(|s| !s.is_empty()) {
                    Some(s) => Some(
                        resolve_subject_id(tx, s)?
                            .ok_or_else(|| DbError::NotFound(format!("subject '{s}' not found")))?,
                    ),
                    None => None,
                };
            }
            if let Some(exp_opt) = active_explainer_id {
                cur_exp = match exp_opt.map(str::trim).filter(|s| !s.is_empty()) {
                    Some(e) => Some(resolve_explainer_id(tx, e)?),
                    None => None,
                };
            }

            tx.execute(
                "UPDATE conversations
                 SET title = ?1, subject_id = ?2, active_explainer_id = ?3, updated_at = ?4
                 WHERE id = ?5",
                params![cur_title, cur_sub, cur_exp, now, id],
            )?;
            Ok(())
        })?;

        self.read(|conn| load_conversation(conn, id))
    }

    /// Soft-deletes a conversation (`deleted_at = now`) and cleans up `messages_fts` and `attachments_fts`.
    pub fn delete_conversation(&self, id: &str) -> Result<(), DbError> {
        let now = now_secs();
        self.write_tx(|tx| {
            let updated = tx.execute(
                "UPDATE conversations SET deleted_at = ?1 WHERE id = ?2 AND deleted_at IS NULL",
                params![now, id],
            )?;
            if updated == 0 {
                return Err(DbError::NotFound(format!("conversation '{id}' not found")));
            }
            tx.execute(
                "DELETE FROM messages_fts WHERE conversation_id = ?1",
                params![id],
            )?;
            tx.execute(
                "DELETE FROM attachments_fts WHERE conversation_id = ?1",
                params![id],
            )?;
            Ok(())
        })
    }

    /// Restores a soft-deleted conversation and rebuilds its `messages_fts` and `attachments_fts` rows.
    pub fn restore_conversation(&self, id: &str) -> Result<Conversation, DbError> {
        self.write_tx(|tx| {
            let updated = tx.execute(
                "UPDATE conversations SET deleted_at = NULL WHERE id = ?1 AND deleted_at IS NOT NULL",
                params![id],
            )?;
            if updated == 0 {
                return Err(DbError::NotFound(format!("deleted conversation '{id}' not found")));
            }
            tx.execute(
                "DELETE FROM messages_fts WHERE conversation_id = ?1",
                params![id],
            )?;
            tx.execute(
                "INSERT INTO messages_fts (message_id, conversation_id, content)
                 SELECT id, conversation_id, content
                 FROM messages
                 WHERE conversation_id = ?1",
                params![id],
            )?;
            tx.execute(
                "DELETE FROM attachments_fts WHERE conversation_id = ?1",
                params![id],
            )?;
            tx.execute(
                "INSERT INTO attachments_fts (attachment_id, conversation_id, filename, extracted_text)
                 SELECT id, COALESCE(conversation_id, ''), filename, COALESCE(extracted_text, '')
                 FROM attachments
                 WHERE conversation_id = ?1",
                params![id],
            )?;
            Ok(())
        })?;
        self.read(|conn| load_conversation(conn, id))
    }

    /// Permanently deletes a conversation (active or soft-deleted), returning its attachment blob IDs for blob purge.
    pub fn purge_conversation(&self, id: &str) -> Result<Vec<String>, DbError> {
        self.write_tx(|tx| {
            let mut stmt = tx.prepare("SELECT id, storage_path FROM attachments WHERE conversation_id = ?1")?;
            let att_ids: Vec<String> = stmt
                .query_map(params![id], |r| {
                    let att_id: String = r.get(0)?;
                    let storage_path: String = r.get(1)?;
                    Ok(attachment_blob_id(&att_id, &storage_path))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            drop(stmt);

            tx.execute(
                "DELETE FROM messages_fts WHERE conversation_id = ?1",
                params![id],
            )?;
            tx.execute(
                "DELETE FROM attachments_fts WHERE conversation_id = ?1",
                params![id],
            )?;
            let deleted = tx.execute("DELETE FROM conversations WHERE id = ?1", params![id])?;
            if deleted == 0 {
                return Err(DbError::NotFound(format!("conversation '{id}' not found")));
            }
            Ok(att_ids)
        })
    }

    /// Lists attachment blob IDs linked to a conversation (used to trash/restore attachment blobs).
    pub fn list_conversation_attachment_ids(&self, conversation_id: &str) -> Result<Vec<String>, DbError> {
        self.read(|conn| {
            let mut stmt = conn.prepare("SELECT id, storage_path FROM attachments WHERE conversation_id = ?1")?;
            let rows = stmt
                .query_map(params![conversation_id], |r| {
                    let att_id: String = r.get(0)?;
                    let storage_path: String = r.get(1)?;
                    Ok(attachment_blob_id(&att_id, &storage_path))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    /// Appends a message to a conversation, indexes it in `messages_fts`, and links any attachments.
    pub fn append_message(&self, input: AppendMessageInput) -> Result<ChatMessage, DbError> {
        let role = input.role.trim();
        if role.is_empty() {
            return Err(DbError::InvalidInput("message role cannot be empty".to_string()));
        }
        let now = now_secs();
        let msg_id = new_id();
        let tool_calls_json = serde_json::to_string(&input.tool_calls)?;

        self.write_tx(|tx| {
            let exists: Option<String> = tx
                .query_row(
                    "SELECT id FROM conversations WHERE id = ?1 AND deleted_at IS NULL",
                    params![input.conversation_id],
                    |row| row.get(0),
                )
                .optional()?;
            if exists.is_none() {
                return Err(DbError::NotFound(format!(
                    "conversation '{}' not found",
                    input.conversation_id
                )));
            }

            tx.execute(
                "INSERT INTO messages (id, conversation_id, role, content, reasoning, tool_calls_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    msg_id,
                    input.conversation_id,
                    role,
                    input.content,
                    input.reasoning,
                    tool_calls_json,
                    now,
                ],
            )?;

            tx.execute(
                "INSERT INTO messages_fts (message_id, conversation_id, content)
                 VALUES (?1, ?2, ?3)",
                params![msg_id, input.conversation_id, input.content],
            )?;

            link_attachments_tx(tx, &msg_id, &input.conversation_id, &input.attachment_ids)?;

            tx.execute(
                "UPDATE conversations SET updated_at = ?1 WHERE id = ?2",
                params![now, input.conversation_id],
            )?;
            Ok(())
        })?;

        self.read(|conn| {
            let attachments = load_attachments_for_message(conn, &msg_id)?;
            Ok(ChatMessage {
                id: msg_id,
                conversation_id: input.conversation_id,
                role: role.to_string(),
                content: input.content,
                reasoning: input.reasoning,
                tool_calls: input.tool_calls,
                attachments,
                created_at: now,
            })
        })
    }

    /// Lists all messages in chronological order for a conversation, including attachments.
    pub fn list_messages(&self, conversation_id: &str) -> Result<Vec<ChatMessage>, DbError> {
        self.read(|conn| {
            let exists: Option<String> = conn
                .query_row(
                    "SELECT id FROM conversations WHERE id = ?1 AND deleted_at IS NULL",
                    params![conversation_id],
                    |row| row.get(0),
                )
                .optional()?;
            if exists.is_none() {
                return Err(DbError::NotFound(format!(
                    "conversation '{conversation_id}' not found"
                )));
            }

            let mut att_stmt = conn.prepare(
                "SELECT id, conversation_id, message_id, filename, mime_type, byte_size,
                        sha256, storage_path, extracted_text, page_count, source_app, created_at
                 FROM attachments
                 WHERE conversation_id = ?1
                 ORDER BY created_at ASC, rowid ASC",
            )?;
            let mut attachments_by_msg: HashMap<String, Vec<AttachmentRecord>> = HashMap::new();
            let att_rows = att_stmt.query_map(params![conversation_id], row_to_attachment)?;
            for att in att_rows {
                let rec = att?;
                if let Some(ref mid) = rec.message_id {
                    attachments_by_msg
                        .entry(mid.clone())
                        .or_default()
                        .push(rec);
                }
            }

            let mut msg_stmt = conn.prepare(
                "SELECT id, conversation_id, role, content, reasoning, tool_calls_json, created_at
                 FROM messages
                 WHERE conversation_id = ?1
                 ORDER BY created_at ASC, rowid ASC",
            )?;
            let msgs = msg_stmt
                .query_map(params![conversation_id], |row| {
                    let id: String = row.get(0)?;
                    let tc_json: String = row.get(5)?;
                    Ok(ChatMessage {
                        attachments: attachments_by_msg.remove(&id).unwrap_or_default(),
                        id,
                        conversation_id: row.get(1)?,
                        role: row.get(2)?,
                        content: row.get(3)?,
                        reasoning: row.get(4)?,
                        tool_calls: serde_json::from_str(&tc_json).unwrap_or_default(),
                        created_at: row.get(6)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(msgs)
        })
    }

    /// A bounded, plain-text slice of one chat: the `window` turns around `around_message_id`,
    /// or the latest ones. Never more than [`MAX_WINDOW_CHARS`] characters of text.
    pub fn read_conversation_window(
        &self,
        conversation_id: &str,
        around_message_id: Option<&str>,
        window: usize,
    ) -> Result<ConversationWindow, DbError> {
        let window = match window {
            0 => DEFAULT_WINDOW_TURNS,
            n => n.min(MAX_WINDOW_TURNS),
        };
        self.read(|conn| {
            let title: String = conn
                .query_row(
                    "SELECT title FROM conversations WHERE id = ?1 AND deleted_at IS NULL",
                    params![conversation_id],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(|| {
                    DbError::NotFound(format!("conversation '{conversation_id}' not found"))
                })?;

            let ids: Vec<String> = conn
                .prepare(
                    "SELECT id FROM messages
                     WHERE conversation_id = ?1 AND role IN ('user', 'assistant')
                     ORDER BY created_at ASC, rowid ASC",
                )?
                .query_map(params![conversation_id], |r| r.get(0))?
                .collect::<Result<_, _>>()?;

            let last_start = ids.len().saturating_sub(window);
            let start = match around_message_id {
                None => last_start,
                Some(anchor) => ids
                    .iter()
                    .position(|id| id == anchor)
                    .ok_or_else(|| {
                        DbError::NotFound(format!("message '{anchor}' is not in this chat"))
                    })?
                    .saturating_sub(window / 2)
                    .min(last_start),
            };

            let artifacts = crate::trail::trail_artifacts(conn, conversation_id)?;
            let mut turn_stmt = conn
                .prepare("SELECT role, content, created_at FROM messages WHERE id = ?1")?;
            let mut messages = Vec::new();
            for id in ids.iter().skip(start).take(window) {
                let (role, content, timestamp): (String, String, i64) = turn_stmt
                    .query_row(params![id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                let mut made: Vec<_> = Vec::new();
                for (message_id, artifact) in &artifacts {
                    if message_id.as_deref() == Some(id) && made.len() < 4 && !made.contains(artifact)
                    {
                        made.push(artifact.clone());
                    }
                }
                messages.push(ConversationTurn {
                    id: id.clone(),
                    role,
                    timestamp,
                    text: chat_plain_text(&content),
                    artifacts: made,
                });
            }

            let mut texts: Vec<String> =
                messages.iter_mut().map(|m| std::mem::take(&mut m.text)).collect();
            fit_to_budget(&mut texts, MAX_WINDOW_CHARS);
            for (message, text) in messages.iter_mut().zip(texts) {
                message.text = text;
            }

            Ok(ConversationWindow {
                conversation_id: conversation_id.to_string(),
                title,
                total_messages: ids.len(),
                messages,
            })
        })
    }

    /// Persists attachment metadata and indexes `filename` + `extracted_text` in `attachments_fts`.
    pub fn save_attachment(&self, input: SaveAttachmentInput) -> Result<AttachmentRecord, DbError> {
        let filename = input.filename.trim();
        if filename.is_empty() {
            return Err(DbError::InvalidInput("attachment filename cannot be empty".to_string()));
        }
        let now = now_secs();
        let id = new_id();

        self.write_tx(|tx| {
            tx.execute(
                "INSERT INTO attachments (
                    id, conversation_id, message_id, filename, mime_type, byte_size,
                    sha256, storage_path, extracted_text, page_count, source_app, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    id,
                    input.conversation_id,
                    input.message_id,
                    filename,
                    input.mime_type,
                    input.byte_size,
                    input.sha256,
                    input.storage_path,
                    input.extracted_text,
                    input.page_count,
                    input.source_app,
                    now,
                ],
            )?;

            tx.execute(
                "INSERT INTO attachments_fts (attachment_id, conversation_id, filename, extracted_text)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    id,
                    input.conversation_id.as_deref().unwrap_or(""),
                    filename,
                    input.extracted_text.as_deref().unwrap_or(""),
                ],
            )?;
            Ok(())
        })?;

        self.read(|conn| load_attachment(conn, &id))
    }

    /// Fetches an attachment record by ID.
    pub fn get_attachment(&self, id: &str) -> Result<AttachmentRecord, DbError> {
        self.read(|conn| load_attachment(conn, id))
    }

    /// Lists all stored attachment `storage_path` values for orphan blob reconciliation.
    pub fn list_attachment_storage_paths(&self) -> Result<Vec<String>, DbError> {
        self.read(|conn| {
            let mut stmt = conn.prepare("SELECT storage_path FROM attachments")?;
            let paths = stmt
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(paths)
        })
    }

    /// Lists ingested sources/attachments, newest first, skipping those from deleted chats.
    pub fn list_attachments(&self, limit: Option<usize>) -> Result<Vec<AttachmentRecord>, DbError> {
        let cap = limit.unwrap_or(100).clamp(1, 500) as i64;
        self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT a.id, a.conversation_id, a.message_id, a.filename, a.mime_type, a.byte_size,
                        a.sha256, a.storage_path, a.extracted_text, a.page_count, a.source_app, a.created_at
                 FROM attachments a
                 LEFT JOIN conversations c ON c.id = a.conversation_id
                 WHERE c.id IS NULL OR c.deleted_at IS NULL
                 ORDER BY a.created_at DESC, a.rowid DESC
                 LIMIT ?1",
            )?;
            let rows = stmt
                .query_map(params![cap], row_to_attachment)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    /// Links existing attachments to `message_id` and syncs `attachments_fts.conversation_id`.
    pub fn link_attachments_to_message(
        &self,
        message_id: &str,
        attachment_ids: &[String],
    ) -> Result<(), DbError> {
        if attachment_ids.is_empty() {
            return Ok(());
        }
        self.write_tx(|tx| {
            let conversation_id: String = tx
                .query_row(
                    "SELECT m.conversation_id FROM messages m
                     JOIN conversations c ON c.id = m.conversation_id
                     WHERE m.id = ?1 AND c.deleted_at IS NULL",
                    params![message_id],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| DbError::NotFound(format!("message '{message_id}' not found")))?;

            link_attachments_tx(tx, message_id, &conversation_id, attachment_ids)
        })
    }

    /// Reads a JSON setting value by key.
    pub fn get_setting(&self, key: &str) -> Result<Option<Value>, DbError> {
        self.read(|conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT value_json FROM settings WHERE key = ?1",
                    params![key],
                    |row| row.get(0),
                )
                .optional()?;
            match raw {
                Some(s) => Ok(Some(serde_json::from_str(&s)?)),
                None => Ok(None),
            }
        })
    }

    /// Writes a JSON setting value by key.
    pub fn set_setting(&self, key: &str, value: &Value) -> Result<(), DbError> {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            return Err(DbError::InvalidInput("setting key cannot be empty".to_string()));
        }
        let json = serde_json::to_string(value)?;
        let now = now_secs();
        self.write_tx(|tx| {
            tx.execute(
                "INSERT INTO settings (key, value_json, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
                params![trimmed, json, now],
            )?;
            Ok(())
        })
    }

    pub fn delete_setting(&self, key: &str) -> Result<(), DbError> {
        self.write_tx(|tx| {
            tx.execute("DELETE FROM settings WHERE key = ?1", params![key.trim()])?;
            Ok(())
        })
    }

    /// Reads persisted workbench state (last page, zoom, per-page notes/ink, and derived lessons)
    /// for `attachment_id` in this learner's database.
    pub fn get_source_work(&self, attachment_id: &str) -> Result<SourceWorkState, DbError> {
        let now = now_secs();
        self.read(|conn| load_source_work(conn, attachment_id, now))
    }

    /// Persists view state (`last_page`, `zoom`) and/or per-page notes and ink strokes for
    /// `attachment_id` in this learner's database.
    pub fn save_source_work(&self, input: SaveSourceWorkInput) -> Result<SourceWorkState, DbError> {
        let attachment_id = input.attachment_id.trim().to_string();
        if attachment_id.is_empty() {
            return Err(DbError::InvalidInput("attachmentId cannot be empty".to_string()));
        }
        if let Some(lp) = input.last_page {
            if lp < 1 {
                return Err(DbError::InvalidInput("lastPage must be >= 1".to_string()));
            }
        }
        if let Some(z) = input.zoom {
            if !z.is_finite() || !(0.25..=4.0).contains(&z) {
                return Err(DbError::InvalidInput("zoom must be between 0.25 and 4.0".to_string()));
            }
        }
        if let Some(p) = input.page {
            if p < 1 {
                return Err(DbError::InvalidInput("page must be >= 1".to_string()));
            }
        }
        if let Some(ref notes) = input.notes {
            if notes.len() > MAX_SOURCE_NOTES_BYTES {
                return Err(DbError::InvalidInput("source page notes exceed size limit".to_string()));
            }
        }
        let encoded_ink = match input.ink_strokes {
            Some(ref strokes) => {
                for stroke in strokes {
                    for pt in stroke {
                        if !pt[0].is_finite() || !pt[1].is_finite() {
                            return Err(DbError::InvalidInput("ink stroke coordinates must be finite".to_string()));
                        }
                    }
                }
                let json = serde_json::to_string(strokes)?;
                if json.len() > MAX_SOURCE_INK_BYTES {
                    return Err(DbError::InvalidInput("source page ink exceeds size limit".to_string()));
                }
                Some(json)
            }
            None => None,
        };
        if (input.notes.is_some() || encoded_ink.is_some()) && input.page.is_none() {
            return Err(DbError::InvalidInput("page is required when saving notes or inkStrokes".to_string()));
        }

        let now = now_secs();
        self.write_tx(|tx| {
            ensure_attachment_exists(tx, &attachment_id)?;

            if input.last_page.is_some() || input.zoom.is_some() {
                let existing: Option<(i64, f64)> = tx
                    .query_row(
                        "SELECT last_page, zoom FROM source_view_state WHERE attachment_id = ?1",
                        params![attachment_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                let next_page = input
                    .last_page
                    .unwrap_or_else(|| existing.map(|e| e.0).unwrap_or(1));
                let next_zoom = input
                    .zoom
                    .unwrap_or_else(|| existing.map(|e| e.1).unwrap_or(1.0));
                tx.execute(
                    "INSERT INTO source_view_state (attachment_id, last_page, zoom, updated_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(attachment_id) DO UPDATE SET
                         last_page = excluded.last_page,
                         zoom = excluded.zoom,
                         updated_at = excluded.updated_at",
                    params![attachment_id, next_page, next_zoom, now],
                )?;
            }

            if let Some(page) = input.page {
                if input.notes.is_some() || encoded_ink.is_some() {
                    let existing: Option<(String, String)> = tx
                        .query_row(
                            "SELECT notes, ink_json FROM source_work WHERE attachment_id = ?1 AND page = ?2",
                            params![attachment_id, page],
                            |row| Ok((row.get(0)?, row.get(1)?)),
                        )
                        .optional()?;
                    let next_notes = input
                        .notes
                        .unwrap_or_else(|| existing.as_ref().map(|e| e.0.clone()).unwrap_or_default());
                    let next_ink = encoded_ink
                        .unwrap_or_else(|| existing.as_ref().map(|e| e.1.clone()).unwrap_or_else(|| "[]".to_string()));
                    if next_notes.is_empty() && next_ink == "[]" {
                        tx.execute(
                            "DELETE FROM source_work WHERE attachment_id = ?1 AND page = ?2",
                            params![attachment_id, page],
                        )?;
                    } else {
                        tx.execute(
                            "INSERT INTO source_work (attachment_id, page, notes, ink_json, updated_at)
                             VALUES (?1, ?2, ?3, ?4, ?5)
                             ON CONFLICT(attachment_id, page) DO UPDATE SET
                                 notes = excluded.notes,
                                 ink_json = excluded.ink_json,
                                 updated_at = excluded.updated_at",
                            params![attachment_id, page, next_notes, next_ink, now],
                        )?;
                    }
                }
            }
            Ok(())
        })?;

        self.read(|conn| load_source_work(conn, &attachment_id, now))
    }

    /// Links a source attachment page to a derived explainer (idempotent).
    pub fn link_source_explainer(
        &self,
        attachment_id: &str,
        page: i64,
        explainer_id_or_slug: &str,
    ) -> Result<SourceLessonLink, DbError> {
        let attachment_id = attachment_id.trim();
        if attachment_id.is_empty() {
            return Err(DbError::InvalidInput("attachmentId cannot be empty".to_string()));
        }
        if page < 1 {
            return Err(DbError::InvalidInput("page must be >= 1".to_string()));
        }
        let now = now_secs();
        let explainer_id = self.write_tx(|tx| {
            ensure_attachment_exists(tx, attachment_id)?;
            let explainer_id = resolve_explainer_id(tx, explainer_id_or_slug)?;
            tx.execute(
                "INSERT INTO source_explainer_links (attachment_id, page, explainer_id, created_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(attachment_id, page, explainer_id) DO NOTHING",
                params![attachment_id, page, explainer_id, now],
            )?;
            Ok(explainer_id)
        })?;

        self.read(|conn| {
            conn.query_row(
                &format!(
                    "SELECT l.attachment_id, l.page, l.explainer_id, e.slug, e.title, e.kind, {}, l.created_at
                     FROM source_explainer_links l
                     JOIN explainers e ON e.id = l.explainer_id
                     WHERE l.attachment_id = ?1 AND l.page = ?2 AND l.explainer_id = ?3",
                    live_mastery_sql("e", now)
                ),
                params![attachment_id, page, explainer_id],
                row_to_source_lesson_link,
            )
            .map_err(DbError::from)
        })
    }

    /// Lists all source pages linked to an explainer, newest first.
    pub fn list_explainer_sources(
        &self,
        explainer_id_or_slug: &str,
    ) -> Result<Vec<ExplainerSourceLink>, DbError> {
        self.read(|conn| {
            let explainer_id = resolve_explainer_id(conn, explainer_id_or_slug)?;
            let mut stmt = conn.prepare(
                "SELECT l.attachment_id, a.filename, l.page, a.page_count, a.source_app, l.created_at
                 FROM source_explainer_links l
                 JOIN attachments a ON a.id = l.attachment_id
                 LEFT JOIN conversations c ON c.id = a.conversation_id
                 WHERE l.explainer_id = ?1 AND (c.id IS NULL OR c.deleted_at IS NULL)
                 ORDER BY l.created_at DESC, l.page ASC",
            )?;
            let rows = stmt
                .query_map(params![explainer_id], |row| {
                    Ok(ExplainerSourceLink {
                        attachment_id: row.get(0)?,
                        filename: row.get(1)?,
                        page: row.get(2)?,
                        page_count: row.get(3)?,
                        source_app: row.get(4)?,
                        created_at: row.get(5)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }
}

pub(crate) fn attachment_blob_id(id: &str, storage_path: &str) -> String {
    storage_path
        .strip_prefix("attachments/")
        .and_then(|rest| rest.split_once('/'))
        .map(|(blob_id, _)| blob_id.to_string())
        .unwrap_or_else(|| id.to_string())
}

fn link_attachments_tx(
    conn: &Connection,
    message_id: &str,
    conversation_id: &str,
    attachment_ids: &[String],
) -> Result<(), DbError> {
    for att_id in attachment_ids {
        let updated = conn.execute(
            "UPDATE attachments
             SET message_id = ?1,
                 conversation_id = COALESCE(conversation_id, ?2)
             WHERE id = ?3",
            params![message_id, conversation_id, att_id],
        )?;
        if updated == 0 {
            return Err(DbError::NotFound(format!("attachment '{att_id}' not found")));
        }
        conn.execute(
            "DELETE FROM attachments_fts WHERE attachment_id = ?1",
            params![att_id],
        )?;
        conn.execute(
            "INSERT INTO attachments_fts (attachment_id, conversation_id, filename, extracted_text)
             SELECT id, COALESCE(conversation_id, ''), filename, COALESCE(extracted_text, '')
             FROM attachments WHERE id = ?1",
            params![att_id],
        )?;
    }
    Ok(())
}

fn row_to_conversation(row: &rusqlite::Row<'_>) -> rusqlite::Result<Conversation> {
    Ok(Conversation {
        id: row.get(0)?,
        title: row.get(1)?,
        subject_id: row.get(2)?,
        active_explainer_id: row.get(3)?,
        message_count: row.get(4)?,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
    })
}

fn load_conversation(conn: &Connection, id: &str) -> Result<Conversation, DbError> {
    conn.query_row(
        "SELECT c.id, c.title, c.subject_id, c.active_explainer_id,
                COUNT(m.id) AS message_count, c.created_at, c.updated_at
         FROM conversations c
         LEFT JOIN messages m ON m.conversation_id = c.id
         WHERE c.id = ?1 AND c.deleted_at IS NULL
         GROUP BY c.id",
        params![id],
        row_to_conversation,
    )
    .optional()?
    .ok_or_else(|| DbError::NotFound(format!("conversation '{id}' not found")))
}

fn row_to_attachment(row: &rusqlite::Row<'_>) -> rusqlite::Result<AttachmentRecord> {
    Ok(AttachmentRecord {
        id: row.get(0)?,
        conversation_id: row.get(1)?,
        message_id: row.get(2)?,
        filename: row.get(3)?,
        mime_type: row.get(4)?,
        byte_size: row.get(5)?,
        sha256: row.get(6)?,
        storage_path: row.get(7)?,
        extracted_text: row.get(8)?,
        page_count: row.get(9)?,
        source_app: row.get(10)?,
        created_at: row.get(11)?,
    })
}

fn load_attachment(conn: &Connection, id: &str) -> Result<AttachmentRecord, DbError> {
    conn.query_row(
        "SELECT a.id, a.conversation_id, a.message_id, a.filename, a.mime_type, a.byte_size,
                a.sha256, a.storage_path, a.extracted_text, a.page_count, a.source_app, a.created_at
         FROM attachments a
         LEFT JOIN conversations c ON c.id = a.conversation_id
         WHERE a.id = ?1 AND (c.id IS NULL OR c.deleted_at IS NULL)",
        params![id],
        row_to_attachment,
    )
    .optional()?
    .ok_or_else(|| DbError::NotFound(format!("attachment '{id}' not found")))
}

fn load_attachments_for_message(
    conn: &Connection,
    message_id: &str,
) -> Result<Vec<AttachmentRecord>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT id, conversation_id, message_id, filename, mime_type, byte_size,
                sha256, storage_path, extracted_text, page_count, source_app, created_at
         FROM attachments
         WHERE message_id = ?1
         ORDER BY created_at ASC, rowid ASC",
    )?;
    let rows = stmt
        .query_map(params![message_id], row_to_attachment)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn ensure_attachment_exists(conn: &Connection, attachment_id: &str) -> Result<(), DbError> {
    let exists: Option<String> = conn
        .query_row(
            "SELECT id FROM attachments WHERE id = ?1",
            params![attachment_id],
            |row| row.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(DbError::NotFound(format!("attachment '{attachment_id}' not found")));
    }
    Ok(())
}

fn row_to_source_lesson_link(row: &rusqlite::Row<'_>) -> rusqlite::Result<SourceLessonLink> {
    let kind_str: String = row.get(5)?;
    Ok(SourceLessonLink {
        attachment_id: row.get(0)?,
        page: row.get(1)?,
        explainer_id: row.get(2)?,
        explainer_slug: row.get(3)?,
        explainer_title: row.get(4)?,
        explainer_kind: crate::explainers::decode_explainer_kind(&kind_str),
        explainer_mastery: row.get(6)?,
        created_at: row.get(7)?,
    })
}

fn load_source_work(conn: &Connection, attachment_id: &str, now: i64) -> Result<SourceWorkState, DbError> {
    ensure_attachment_exists(conn, attachment_id)?;
    let view: Option<(i64, f64)> = conn
        .query_row(
            "SELECT last_page, zoom FROM source_view_state WHERE attachment_id = ?1",
            params![attachment_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (last_page, zoom, has_view_state) = match view {
        Some((p, z)) => (p, z, true),
        None => (1, 1.0, false),
    };

    let mut page_stmt = conn.prepare(
        "SELECT page, notes, ink_json, updated_at
         FROM source_work
         WHERE attachment_id = ?1
         ORDER BY page ASC",
    )?;
    let pages = page_stmt
        .query_map(params![attachment_id], |row| {
            let ink_json: String = row.get(2)?;
            Ok(SourcePageWork {
                page: row.get(0)?,
                notes: row.get(1)?,
                ink_strokes: serde_json::from_str(&ink_json).unwrap_or_default(),
                updated_at: row.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut link_stmt = conn.prepare(&format!(
        "SELECT l.attachment_id, l.page, l.explainer_id, e.slug, e.title, e.kind, {}, l.created_at
         FROM source_explainer_links l
         JOIN explainers e ON e.id = l.explainer_id
         WHERE l.attachment_id = ?1 AND e.deleted_at IS NULL
         ORDER BY l.created_at DESC, l.page ASC",
        live_mastery_sql("e", now)
    ))?;
    let lessons = link_stmt
        .query_map(params![attachment_id], row_to_source_lesson_link)?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(SourceWorkState {
        attachment_id: attachment_id.to_string(),
        last_page,
        zoom,
        has_view_state,
        pages,
        lessons,
    })
}
