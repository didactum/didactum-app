-- Canonical syllabi (U4): the names lessons must be filed under.
--
-- Kept apart from `subjects`/`topics` on purpose: those tables are the populated library the
-- NavRail shows, so a syllabus never surfaces as a column of empty "(0)" folders. A syllabus
-- subject becomes a library subject only when a lesson is filed under it.

CREATE TABLE IF NOT EXISTS syllabi (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    is_active INTEGER NOT NULL DEFAULT 0 CHECK (is_active IN (0, 1)),
    is_builtin INTEGER NOT NULL DEFAULT 0 CHECK (is_builtin IN (0, 1)),
    created_at INTEGER NOT NULL
);
-- At most one active syllabus.
CREATE UNIQUE INDEX IF NOT EXISTS idx_syllabi_one_active ON syllabi(is_active) WHERE is_active = 1;

-- One row per subject (topic_name = '') and one per unit under it.
CREATE TABLE IF NOT EXISTS syllabus_nodes (
    id TEXT PRIMARY KEY,
    syllabus_id TEXT NOT NULL REFERENCES syllabi(id) ON DELETE CASCADE,
    subject_name TEXT NOT NULL,
    topic_name TEXT NOT NULL DEFAULT '',
    code TEXT NOT NULL DEFAULT '',
    aliases_json TEXT NOT NULL DEFAULT '[]',
    sort_order INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_syllabus_nodes_syllabus ON syllabus_nodes(syllabus_id, sort_order);
