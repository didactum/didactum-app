-- Outbox for anonymous crash and error reports (a Rust panic, an engine crash, a frontend error):
-- a scrubbed summary and at most 30 scrubbed log lines each. Like `telemetry_queue`, rows leave
-- only after the server answers 2xx, and the trigger keeps the 100 newest so an install that is
-- never online cannot grow it without bound.
CREATE TABLE IF NOT EXISTS telemetry_diagnostics (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    payload_json TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TRIGGER IF NOT EXISTS telemetry_diagnostics_ring
AFTER INSERT ON telemetry_diagnostics
BEGIN
    DELETE FROM telemetry_diagnostics WHERE id <= NEW.id - 100;
END;
