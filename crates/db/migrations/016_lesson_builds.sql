CREATE TABLE lesson_builds (
  id              TEXT PRIMARY KEY,              -- 'bld_' + 8 hex
  conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
  message_id      TEXT,                          -- the reply that queued it, once saved
  kind            TEXT NOT NULL,
  title           TEXT NOT NULL,
  brief           TEXT NOT NULL,
  request_json    TEXT NOT NULL,                 -- BuildRequest
  update_ref      TEXT,                          -- artifact id or build id
  source_ref      TEXT,                          -- artifact id or build id
  state           TEXT NOT NULL DEFAULT 'queued'
                  CHECK (state IN ('queued','building','saving','done','failed','cancelled')),
  tries           INTEGER NOT NULL DEFAULT 0,    -- bodies refused by make
  faults          INTEGER NOT NULL DEFAULT 0,    -- server errors
  gave_way        INTEGER NOT NULL DEFAULT 0,
  not_before_ms   INTEGER NOT NULL DEFAULT 0,
  error           TEXT,
  explainer_id    TEXT,
  version         INTEGER,
  passive         INTEGER NOT NULL DEFAULT 0,
  summary         TEXT,
  told            INTEGER NOT NULL DEFAULT 0,    -- the tutor has replied knowing the result
  rev             INTEGER NOT NULL DEFAULT 1,
  created_ms      INTEGER NOT NULL,
  started_ms      INTEGER,
  finished_ms     INTEGER
);
CREATE INDEX lesson_builds_by_chat ON lesson_builds(conversation_id, created_ms);
CREATE INDEX lesson_builds_open ON lesson_builds(state) WHERE state IN ('queued','building','saving');
