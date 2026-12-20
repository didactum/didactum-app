-- Per-profile source workbench state: page notes, ink strokes, last page, zoom, and source-to-lesson links.

CREATE TABLE IF NOT EXISTS source_view_state (
    attachment_id TEXT PRIMARY KEY REFERENCES attachments(id) ON DELETE CASCADE,
    last_page     INTEGER NOT NULL DEFAULT 1 CHECK (last_page >= 1),
    zoom          REAL NOT NULL DEFAULT 1.0,
    updated_at    INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS source_work (
    attachment_id TEXT NOT NULL REFERENCES attachments(id) ON DELETE CASCADE,
    page          INTEGER NOT NULL CHECK (page >= 1),
    notes         TEXT NOT NULL DEFAULT '',
    ink_json      TEXT NOT NULL DEFAULT '[]',
    updated_at    INTEGER NOT NULL,
    PRIMARY KEY (attachment_id, page)
);

CREATE TABLE IF NOT EXISTS source_explainer_links (
    attachment_id TEXT NOT NULL REFERENCES attachments(id) ON DELETE CASCADE,
    page          INTEGER NOT NULL DEFAULT 1 CHECK (page >= 1),
    explainer_id  TEXT NOT NULL REFERENCES explainers(id) ON DELETE CASCADE,
    created_at    INTEGER NOT NULL,
    PRIMARY KEY (attachment_id, page, explainer_id)
);
CREATE INDEX IF NOT EXISTS idx_source_explainer_links_explainer
    ON source_explainer_links(explainer_id, created_at DESC);
