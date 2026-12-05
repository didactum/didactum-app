//! The telemetry outboxes: a ring of the newest [`TELEMETRY_QUEUE_CAP`] events, and a ring of
//! the newest [`TELEMETRY_DIAGNOSTICS_CAP`] crash and error reports.

use rusqlite::params;

use crate::db::DidactumDb;
use crate::error::DbError;

/// Rows kept at most; the oldest is evicted on overflow (by the trigger in migration 002).
pub const TELEMETRY_QUEUE_CAP: i64 = 500;
/// Diagnostic reports kept at most (by the trigger in migration 004).
pub const TELEMETRY_DIAGNOSTICS_CAP: i64 = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelemetryRow {
    pub id: i64,
    pub event_type: String,
    pub payload_json: String,
    pub created_at: i64,
}

impl DidactumDb {
    pub fn enqueue_telemetry(
        &self,
        event_type: &str,
        payload_json: &str,
        created_at: i64,
    ) -> Result<i64, DbError> {
        self.write_tx(|tx| {
            tx.execute(
                "INSERT INTO telemetry_queue (event_type, payload_json, created_at) VALUES (?1, ?2, ?3)",
                params![event_type, payload_json, created_at],
            )?;
            Ok(tx.last_insert_rowid())
        })
    }

    /// The oldest `limit` rows, oldest first.
    pub fn peek_telemetry(&self, limit: usize) -> Result<Vec<TelemetryRow>, DbError> {
        self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, event_type, payload_json, created_at FROM telemetry_queue ORDER BY id LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![i64::try_from(limit).unwrap_or(i64::MAX)], |r| {
                Ok(TelemetryRow {
                    id: r.get(0)?,
                    event_type: r.get(1)?,
                    payload_json: r.get(2)?,
                    created_at: r.get(3)?,
                })
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
    }

    pub fn delete_telemetry(&self, ids: &[i64]) -> Result<usize, DbError> {
        if ids.is_empty() {
            return Ok(0);
        }
        self.write_tx(|tx| {
            let mut stmt = tx.prepare("DELETE FROM telemetry_queue WHERE id = ?1")?;
            let mut deleted = 0;
            for id in ids {
                deleted += stmt.execute(params![id])?;
            }
            Ok(deleted)
        })
    }

    pub fn telemetry_queue_len(&self) -> Result<i64, DbError> {
        self.read(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM telemetry_queue", [], |r| r.get(0))?)
        })
    }

    /// Drop every queued event: the learner turned sharing off.
    pub fn clear_telemetry(&self) -> Result<usize, DbError> {
        self.write_tx(|tx| Ok(tx.execute("DELETE FROM telemetry_queue", [])?))
    }

    pub fn enqueue_diagnostic(&self, payload_json: &str, created_at: i64) -> Result<i64, DbError> {
        self.write_tx(|tx| {
            tx.execute(
                "INSERT INTO telemetry_diagnostics (payload_json, created_at) VALUES (?1, ?2)",
                params![payload_json, created_at],
            )?;
            Ok(tx.last_insert_rowid())
        })
    }

    /// The oldest `limit` reports, oldest first. `event_type` is always `app.diagnostic`.
    pub fn peek_diagnostics(&self, limit: usize) -> Result<Vec<TelemetryRow>, DbError> {
        self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, payload_json, created_at FROM telemetry_diagnostics ORDER BY id LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![i64::try_from(limit).unwrap_or(i64::MAX)], |r| {
                Ok(TelemetryRow {
                    id: r.get(0)?,
                    event_type: "app.diagnostic".into(),
                    payload_json: r.get(1)?,
                    created_at: r.get(2)?,
                })
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
    }

    pub fn delete_diagnostic(&self, id: i64) -> Result<usize, DbError> {
        self.write_tx(|tx| Ok(tx.execute("DELETE FROM telemetry_diagnostics WHERE id = ?1", params![id])?))
    }

    pub fn clear_diagnostics(&self) -> Result<usize, DbError> {
        self.write_tx(|tx| Ok(tx.execute("DELETE FROM telemetry_diagnostics", [])?))
    }

    pub fn diagnostics_len(&self) -> Result<i64, DbError> {
        self.read(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM telemetry_diagnostics", [], |r| r.get(0))?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_queue_is_a_ring_of_the_newest_500() {
        let db = DidactumDb::open_in_memory().unwrap();
        for n in 0..(TELEMETRY_QUEUE_CAP + 37) {
            db.enqueue_telemetry("app.inference", &format!("{{\"n\":{n}}}"), n).unwrap();
        }
        assert_eq!(db.telemetry_queue_len().unwrap(), TELEMETRY_QUEUE_CAP);
        let oldest = &db.peek_telemetry(1).unwrap()[0];
        assert_eq!(oldest.payload_json, "{\"n\":37}", "the oldest rows were evicted");

        let ids: Vec<i64> = db.peek_telemetry(20).unwrap().iter().map(|r| r.id).collect();
        assert_eq!(db.delete_telemetry(&ids).unwrap(), 20);
        assert_eq!(db.telemetry_queue_len().unwrap(), TELEMETRY_QUEUE_CAP - 20);
    }

    #[test]
    fn diagnostics_are_a_ring_of_the_newest_100_and_clear_with_the_queue() {
        let db = DidactumDb::open_in_memory().unwrap();
        for n in 0..(TELEMETRY_DIAGNOSTICS_CAP + 7) {
            db.enqueue_diagnostic(&format!("{{\"n\":{n}}}"), n).unwrap();
        }
        assert_eq!(db.diagnostics_len().unwrap(), TELEMETRY_DIAGNOSTICS_CAP);
        let oldest = db.peek_diagnostics(2).unwrap();
        assert_eq!(oldest[0].payload_json, "{\"n\":7}");
        assert_eq!(db.delete_diagnostic(oldest[0].id).unwrap(), 1);
        assert_eq!(db.diagnostics_len().unwrap(), TELEMETRY_DIAGNOSTICS_CAP - 1);

        db.enqueue_telemetry("app.error", "{}", 1).unwrap();
        db.clear_telemetry().unwrap();
        db.clear_diagnostics().unwrap();
        assert_eq!((db.telemetry_queue_len().unwrap(), db.diagnostics_len().unwrap()), (0, 0));
    }

    #[test]
    fn migration_002_upgrades_a_version_1_database_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v1.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(include_str!("../migrations/001_init.sql")).unwrap();
            conn.execute_batch("PRAGMA user_version = 1;").unwrap();
        }
        let db = DidactumDb::open(&path).unwrap();
        db.enqueue_telemetry("app.error", "{}", 1).unwrap();
        db.enqueue_diagnostic("{}", 1).unwrap();
        assert_eq!(db.telemetry_queue_len().unwrap(), 1);
        drop(db);
        // Re-opening applies nothing twice.
        let db = DidactumDb::open(&path).unwrap();
        assert_eq!(db.telemetry_queue_len().unwrap(), 1);
        assert_eq!(db.diagnostics_len().unwrap(), 1);
    }
}
