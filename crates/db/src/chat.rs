use std::collections::HashMap;

use protocol::types::{AttachmentRecord, ChatMessage, Conversation, ToolCallRecord};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

use crate::db::{
    new_id, now_secs, resolve_explainer_id, resolve_subject_id, DidactumDb,
};
use crate::error::DbError;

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
