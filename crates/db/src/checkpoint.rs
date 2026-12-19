//! Durable checkpoints of in-flight study state: one row per kind and scope, replaced atomically.

use rusqlite::params;
use serde::Serialize;

use crate::db::{now_secs, DidactumDb};
use crate::error::DbError;

/// The state kinds a session can leave behind. `shell` carries the window state across a reload.
pub const CHECKPOINT_KINDS: [&str; 6] =
    ["review_round", "recall_draft", "teachback_draft", "chat_draft", "quiz_progress", "shell"];

/// Larger than any real draft or queue; a runaway writer cannot grow the database through here.
pub const MAX_CHECKPOINT_BYTES: usize = 512 * 1024;

/// A checkpoint older than this belongs to a session nobody is coming back to.
const CHECKPOINT_TTL_SECS: i64 = 14 * 24 * 3600;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCheckpoint {
    pub kind: String,
    pub scope: String,
    pub payload: String,
    pub updated_at: i64,
}

fn check_kind(kind: &str) -> Result<(), DbError> {
    if CHECKPOINT_KINDS.contains(&kind) {
        Ok(())
    } else {
        Err(DbError::InvalidInput(format!("unknown checkpoint kind: {kind}")))
    }
}

impl DidactumDb {
    /// Replaces the checkpoint for `(kind, scope)` in one transaction.
    pub fn save_session_checkpoint(&self, kind: &str, scope: &str, payload: &str) -> Result<(), DbError> {
        check_kind(kind)?;
        if payload.len() > MAX_CHECKPOINT_BYTES {
            return Err(DbError::InvalidInput("checkpoint is too large".to_string()));
        }
        serde_json::from_str::<serde_json::Value>(payload)?;
        let now = now_secs();
        self.write_tx(|tx| {
            tx.execute(
                "INSERT INTO session_checkpoints (kind, scope, payload, updated_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(kind, scope) DO UPDATE SET payload = excluded.payload, updated_at = excluded.updated_at",
                params![kind, scope, payload, now],
            )?;
            Ok(())
        })
    }

    /// Drops a finished checkpoint. Clearing one that is not there is fine.
    pub fn clear_session_checkpoint(&self, kind: &str, scope: &str) -> Result<(), DbError> {
        check_kind(kind)?;
        self.write_tx(|tx| {
            tx.execute("DELETE FROM session_checkpoints WHERE kind = ?1 AND scope = ?2", params![kind, scope])?;
            Ok(())
        })
    }

    /// Every live checkpoint, oldest first. Stale ones are removed on the way.
    pub fn take_session_checkpoints(&self) -> Result<Vec<SessionCheckpoint>, DbError> {
        let cutoff = now_secs() - CHECKPOINT_TTL_SECS;
        self.write_tx(|tx| {
            tx.execute("DELETE FROM session_checkpoints WHERE updated_at < ?1", params![cutoff])?;
            let mut stmt = tx
                .prepare("SELECT kind, scope, payload, updated_at FROM session_checkpoints ORDER BY updated_at, kind, scope")?;
            let rows = stmt
                .query_map([], |row| {
                    Ok(SessionCheckpoint { kind: row.get(0)?, scope: row.get(1)?, payload: row.get(2)?, updated_at: row.get(3)? })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }
}
