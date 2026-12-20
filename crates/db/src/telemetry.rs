//! The telemetry outboxes: a ring of the newest [`TELEMETRY_QUEUE_CAP`] events, a ring of
//! the newest [`TELEMETRY_DIAGNOSTICS_CAP`] crash and error reports, and the lossless
//! per-day aggregate counter ledger (`telemetry_daily_counters`) with no count eviction cap.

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyCounterRow {
    pub id: i64,
    pub day: String,
    pub event_type: String,
    pub bucket_key: String,
    pub payload_json: String,
    pub count: i64,
    pub flush_id: String,
    pub state: String,
    pub created_at: i64,
    pub updated_at: i64,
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

    /// Drop every queued event and counter ledger row: the learner turned sharing off.
    pub fn clear_telemetry(&self) -> Result<usize, DbError> {
        self.write_tx(|tx| {
            let mut removed = tx.execute("DELETE FROM telemetry_queue", [])?;
            removed += tx.execute("DELETE FROM telemetry_daily_counters", [])?;
            tx.execute("DELETE FROM telemetry_seen_sessions", [])?;
            Ok(removed)
        })
    }

    /// Increments an open per-day aggregate counter row, deduplicating on `session_id` when
    /// provided. Returns `true` if counted, or `false` if `session_id` was already seen.
    pub fn increment_daily_counter(
        &self,
        day: &str,
        event_type: &str,
        bucket_key: &str,
        payload_json: &str,
        session_id: Option<&str>,
        now: i64,
    ) -> Result<bool, DbError> {
        self.write_tx(|tx| {
            if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
                let inserted = tx.execute(
                    "INSERT OR IGNORE INTO telemetry_seen_sessions (session_id, created_at) VALUES (?1, ?2)",
                    params![sid, now],
                )?;
                if inserted == 0 {
                    return Ok(false);
                }
            }
            let flush_id = uuid::Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO telemetry_daily_counters
                    (day, event_type, bucket_key, payload_json, count, flush_id, state, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 1, ?5, 'open', ?6, ?6)
                 ON CONFLICT(day, event_type, bucket_key) WHERE state = 'open'
                 DO UPDATE SET
                    count = telemetry_daily_counters.count + 1,
                    updated_at = MAX(telemetry_daily_counters.updated_at, excluded.updated_at)",
                params![day, event_type, bucket_key, payload_json, flush_id, now],
            )?;
            Ok(true)
        })
    }

    /// Oldest pending daily counter rows, sealed retries first so lost-2xx retries finish
    /// before newer days.
    pub fn peek_daily_counters(&self, limit: usize) -> Result<Vec<DailyCounterRow>, DbError> {
        self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, day, event_type, bucket_key, payload_json, count, flush_id, state, created_at, updated_at
                 FROM telemetry_daily_counters
                 ORDER BY CASE state WHEN 'sealed' THEN 0 ELSE 1 END, id ASC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![i64::try_from(limit).unwrap_or(i64::MAX)], |r| {
                Ok(DailyCounterRow {
                    id: r.get(0)?,
                    day: r.get(1)?,
                    event_type: r.get(2)?,
                    bucket_key: r.get(3)?,
                    payload_json: r.get(4)?,
                    count: r.get(5)?,
                    flush_id: r.get(6)?,
                    state: r.get(7)?,
                    created_at: r.get(8)?,
                    updated_at: r.get(9)?,
                })
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
    }

    /// Freezes the selected rows as `'sealed'` so their `flush_id` and `count` cannot mutate
    /// while a flush retry is in flight.
    pub fn seal_daily_counters(&self, ids: &[i64]) -> Result<usize, DbError> {
        if ids.is_empty() {
            return Ok(0);
        }
        self.write_tx(|tx| {
            let mut stmt = tx.prepare(
                "UPDATE telemetry_daily_counters SET state = 'sealed' WHERE id = ?1 AND state = 'open'",
            )?;
            let mut sealed = 0;
            for id in ids {
                sealed += stmt.execute(params![id])?;
            }
            Ok(sealed)
        })
    }

    pub fn delete_daily_counters(&self, ids: &[i64]) -> Result<usize, DbError> {
        if ids.is_empty() {
            return Ok(0);
        }
        self.write_tx(|tx| {
            let mut stmt = tx.prepare("DELETE FROM telemetry_daily_counters WHERE id = ?1")?;
            let mut deleted = 0;
            for id in ids {
                deleted += stmt.execute(params![id])?;
            }
            Ok(deleted)
        })
    }

    pub fn daily_counters_len(&self) -> Result<i64, DbError> {
        self.read(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM telemetry_daily_counters", [], |r| r.get(0))?)
        })
    }

    pub fn daily_counters_total_count(&self) -> Result<i64, DbError> {
        self.read(|conn| {
            Ok(conn.query_row(
                "SELECT COALESCE(SUM(count), 0) FROM telemetry_daily_counters",
                [],
                |r| r.get(0),
            )?)
        })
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

    #[test]
    fn daily_counter_ledger_survives_queue_ring_overflow_and_dedupes_by_session_id() {
        let db = DidactumDb::open_in_memory().unwrap();
        // Overflow the 500-row telemetry_queue ring while recording 200 study sessions across 30 days.
        for n in 0..750 {
            db.enqueue_telemetry("app.inference", &format!("{{\"n\":{n}}}"), n).unwrap();
        }
        for i in 0..200_i64 {
            let day_num = (i % 30) + 1;
            let day = format!("2026-11-{day_num:02}");
            let sid = format!("sess-{i}");
            assert!(
                db.increment_daily_counter(
                    &day,
                    "app.study",
                    "review_round|offline=true",
                    r#"{"session_kind":"review_round","offline":true}"#,
                    Some(&sid),
                    1_700_000_000 + day_num * 86_400 + i,
                )
                .unwrap()
            );
            // Repeated recording with the same session_id is ignored.
            assert!(
                !db.increment_daily_counter(
                    &day,
                    "app.study",
                    "review_round|offline=true",
                    r#"{"session_kind":"review_round","offline":true}"#,
                    Some(&sid),
                    1_700_000_000 + day_num * 86_400 + i,
                )
                .unwrap()
            );
        }
        assert_eq!(db.telemetry_queue_len().unwrap(), TELEMETRY_QUEUE_CAP);
        assert_eq!(db.daily_counters_len().unwrap(), 30);
        assert_eq!(db.daily_counters_total_count().unwrap(), 200);

        // Sealing keeps flush_id and count fixed while new sessions on the same day open a new row.
        let rows = db.peek_daily_counters(10).unwrap();
        let sealed_ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        let first_flush_id = rows[0].flush_id.clone();
        let first_count = rows[0].count;
        let first_day = rows[0].day.clone();
        assert_eq!(db.seal_daily_counters(&sealed_ids).unwrap(), 10);

        assert!(
            db.increment_daily_counter(
                &first_day,
                "app.study",
                "review_round|offline=true",
                r#"{"session_kind":"review_round","offline":true}"#,
                Some("sess-extra"),
                1_700_999_999,
            )
            .unwrap()
        );
        let after = db.peek_daily_counters(10).unwrap();
        assert_eq!(after[0].flush_id, first_flush_id);
        assert_eq!(after[0].count, first_count);
        assert_eq!(after[0].state, "sealed");
        assert_eq!(db.daily_counters_total_count().unwrap(), 201);

        // Clearing telemetry wipes both the queue and the counter/dedupe ledger.
        db.clear_telemetry().unwrap();
        assert_eq!(db.daily_counters_len().unwrap(), 0);
        assert!(
            db.increment_daily_counter(
                &first_day,
                "app.study",
                "review_round|offline=true",
                r#"{"session_kind":"review_round","offline":true}"#,
                Some("sess-0"),
                1_700_999_999,
            )
            .unwrap(),
            "seen sessions were cleared with consent revocation"
        );
    }
}
