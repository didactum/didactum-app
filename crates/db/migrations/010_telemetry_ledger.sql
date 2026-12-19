-- Lossless per-day aggregate counter ledger for study sessions and answer guard events.
-- Unlike `telemetry_queue` (500-event ring), rows here have no count-based eviction cap so an
-- offline Mac loses zero counts across months. Rows are deleted only after a 2xx flush.
CREATE TABLE IF NOT EXISTS telemetry_daily_counters (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    day TEXT NOT NULL,
    event_type TEXT NOT NULL,
    bucket_key TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    count INTEGER NOT NULL DEFAULT 0,
    flush_id TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'open',
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_telemetry_daily_open
    ON telemetry_daily_counters(day, event_type, bucket_key)
    WHERE state = 'open';

-- Local session deduplication ledger so repeated recordings of the same completed session
-- never double-count on-device.
CREATE TABLE IF NOT EXISTS telemetry_seen_sessions (
    session_id TEXT PRIMARY KEY,
    created_at INTEGER NOT NULL
);
