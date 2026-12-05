-- Outbox for anonymous diagnostics. Rows wait here (offline, or with sharing paused) and leave
-- only after the server answers 2xx. The trigger keeps the 500 newest: an install that is never
-- online cannot grow it without bound.
CREATE TABLE IF NOT EXISTS telemetry_queue (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    event_type TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TRIGGER IF NOT EXISTS telemetry_queue_ring
AFTER INSERT ON telemetry_queue
BEGIN
    DELETE FROM telemetry_queue WHERE id <= NEW.id - 500;
END;
