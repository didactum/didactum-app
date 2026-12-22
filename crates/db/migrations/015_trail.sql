-- version_id is explainer_versions.id with no foreign key: a merge deletes and re-inserts version rows.
CREATE TABLE conversation_trail (
    id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    explainer_id TEXT NOT NULL REFERENCES explainers(id) ON DELETE CASCADE,
    version_id TEXT NOT NULL,
    origin TEXT NOT NULL,
    message_id TEXT,
    created_at INTEGER NOT NULL,
    UNIQUE (conversation_id, seq),
    UNIQUE (conversation_id, version_id)
);
CREATE INDEX idx_conversation_trail_explainer ON conversation_trail(explainer_id);

ALTER TABLE conversations ADD COLUMN arc_json TEXT;
