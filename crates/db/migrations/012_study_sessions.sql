-- Offline study session ledger for 7-day study rhythm and Parent/Teacher Progress Digest.

CREATE TABLE IF NOT EXISTS study_sessions (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL CHECK (kind IN ('quiz', 'flashcards', 'lab_fix', 'trap_check', 'cast_recap')),
    explainer_id TEXT REFERENCES explainers(id) ON DELETE SET NULL,
    subject_id TEXT REFERENCES subjects(id) ON DELETE SET NULL,
    subject_name TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    cards_reviewed INTEGER NOT NULL DEFAULT 0 CHECK (cards_reviewed >= 0),
    quizzes_passed INTEGER NOT NULL DEFAULT 0 CHECK (quizzes_passed >= 0),
    misconceptions_cleared INTEGER NOT NULL DEFAULT 0 CHECK (misconceptions_cleared >= 0),
    score REAL,
    duration_secs INTEGER NOT NULL DEFAULT 0 CHECK (duration_secs >= 0),
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_study_sessions_created ON study_sessions(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_study_sessions_kind_created ON study_sessions(kind, created_at DESC);
