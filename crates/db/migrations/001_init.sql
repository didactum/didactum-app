-- Didactum initial SQLite schema + FTS5 knowledge index (Unit 1B)

CREATE TABLE IF NOT EXISTS subjects (
    id TEXT PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    color TEXT NOT NULL DEFAULT '#F7D16C',
    icon TEXT NOT NULL DEFAULT 'book',
    sort_order INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS topics (
    id TEXT PRIMARY KEY,
    subject_id TEXT NOT NULL REFERENCES subjects(id) ON DELETE CASCADE,
    slug TEXT NOT NULL,
    name TEXT NOT NULL,
    sort_order INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE(subject_id, slug)
);
CREATE INDEX IF NOT EXISTS idx_topics_subject ON topics(subject_id, sort_order, name);

CREATE TABLE IF NOT EXISTS explainers (
    id TEXT PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('lesson', 'quiz', 'flashcards', 'explainer', 'cheatsheet')),
    difficulty TEXT NOT NULL DEFAULT 'intermediate' CHECK (difficulty IN ('introductory', 'intermediate', 'advanced')),
    summary TEXT NOT NULL DEFAULT '',
    subject_id TEXT REFERENCES subjects(id) ON DELETE SET NULL,
    topic_id TEXT REFERENCES topics(id) ON DELETE SET NULL,
    tags_json TEXT NOT NULL DEFAULT '[]',
    pinned INTEGER NOT NULL DEFAULT 0 CHECK (pinned IN (0, 1)),
    mastery_score REAL NOT NULL DEFAULT 0.0,
    current_version INTEGER NOT NULL DEFAULT 1,
    state_json TEXT NOT NULL DEFAULT '{}',
    state_revision INTEGER NOT NULL DEFAULT 0,
    store_json TEXT NOT NULL DEFAULT '{}',
    body_text TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    last_studied_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_explainers_subject ON explainers(subject_id);
CREATE INDEX IF NOT EXISTS idx_explainers_topic ON explainers(topic_id);
CREATE INDEX IF NOT EXISTS idx_explainers_kind ON explainers(kind);
CREATE INDEX IF NOT EXISTS idx_explainers_pinned_updated ON explainers(pinned DESC, updated_at DESC);

CREATE TABLE IF NOT EXISTS explainer_versions (
    id TEXT PRIMARY KEY,
    explainer_id TEXT NOT NULL REFERENCES explainers(id) ON DELETE CASCADE,
    version INTEGER NOT NULL,
    note TEXT NOT NULL DEFAULT '',
    body_text TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    UNIQUE(explainer_id, version)
);
CREATE INDEX IF NOT EXISTS idx_explainer_versions_explainer ON explainer_versions(explainer_id, version DESC);

CREATE TABLE IF NOT EXISTS explainer_links (
    source_id TEXT NOT NULL REFERENCES explainers(id) ON DELETE CASCADE,
    target_id TEXT NOT NULL REFERENCES explainers(id) ON DELETE CASCADE,
    relation TEXT NOT NULL CHECK (relation IN ('prerequisite', 'related', 'next_step', 'deep_dive')),
    created_at INTEGER NOT NULL,
    PRIMARY KEY (source_id, target_id, relation),
    CHECK (source_id != target_id)
);
CREATE INDEX IF NOT EXISTS idx_explainer_links_target ON explainer_links(target_id, relation);

CREATE TABLE IF NOT EXISTS flashcards (
    id TEXT PRIMARY KEY,
    explainer_id TEXT NOT NULL REFERENCES explainers(id) ON DELETE CASCADE,
    front TEXT NOT NULL,
    back TEXT NOT NULL,
    hint TEXT,
    ease_factor REAL NOT NULL DEFAULT 2.5,
    interval_days INTEGER NOT NULL DEFAULT 0,
    repetitions INTEGER NOT NULL DEFAULT 0,
    lapses INTEGER NOT NULL DEFAULT 0,
    due_at INTEGER NOT NULL,
    last_reviewed_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_flashcards_explainer ON flashcards(explainer_id);
CREATE INDEX IF NOT EXISTS idx_flashcards_due ON flashcards(due_at);

CREATE TABLE IF NOT EXISTS quiz_attempts (
    id TEXT PRIMARY KEY,
    explainer_id TEXT NOT NULL REFERENCES explainers(id) ON DELETE CASCADE,
    score REAL NOT NULL,
    correct_count INTEGER NOT NULL,
    total_count INTEGER NOT NULL,
    missed_concepts_json TEXT NOT NULL DEFAULT '[]',
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_quiz_attempts_explainer ON quiz_attempts(explainer_id, created_at DESC);

CREATE TABLE IF NOT EXISTS conversations (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    subject_id TEXT REFERENCES subjects(id) ON DELETE SET NULL,
    active_explainer_id TEXT REFERENCES explainers(id) ON DELETE SET NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_conversations_updated ON conversations(updated_at DESC);

CREATE TABLE IF NOT EXISTS messages (
    id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    role TEXT NOT NULL,
    content TEXT NOT NULL,
    reasoning TEXT,
    tool_calls_json TEXT NOT NULL DEFAULT '[]',
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_messages_conversation ON messages(conversation_id, created_at ASC);

CREATE TABLE IF NOT EXISTS attachments (
    id TEXT PRIMARY KEY,
    conversation_id TEXT REFERENCES conversations(id) ON DELETE CASCADE,
    message_id TEXT REFERENCES messages(id) ON DELETE SET NULL,
    filename TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    byte_size INTEGER NOT NULL,
    sha256 TEXT NOT NULL,
    storage_path TEXT NOT NULL,
    extracted_text TEXT,
    page_count INTEGER,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_attachments_conversation ON attachments(conversation_id);
CREATE INDEX IF NOT EXISTS idx_attachments_message ON attachments(message_id);

CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE VIRTUAL TABLE IF NOT EXISTS explainer_fts USING fts5(
    explainer_id UNINDEXED,
    title,
    summary,
    tags,
    subject_name,
    topic_name,
    body,
    tokenize = 'porter unicode61 remove_diacritics 2',
    prefix = '2 3'
);

CREATE VIRTUAL TABLE IF NOT EXISTS flashcards_fts USING fts5(
    flashcard_id UNINDEXED,
    explainer_id UNINDEXED,
    front,
    back,
    hint,
    tokenize = 'porter unicode61 remove_diacritics 2',
    prefix = '2 3'
);

CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
    message_id UNINDEXED,
    conversation_id UNINDEXED,
    content,
    tokenize = 'porter unicode61 remove_diacritics 2',
    prefix = '2 3'
);

CREATE VIRTUAL TABLE IF NOT EXISTS attachments_fts USING fts5(
    attachment_id UNINDEXED,
    conversation_id UNINDEXED,
    filename,
    extracted_text,
    tokenize = 'porter unicode61 remove_diacritics 2',
    prefix = '2 3'
);
