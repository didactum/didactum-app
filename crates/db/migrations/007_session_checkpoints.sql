-- In-flight study state (review round, drafts, quiz place) so a crash, quit or update restart resumes in place.

CREATE TABLE session_checkpoints (
    kind       TEXT NOT NULL,
    scope      TEXT NOT NULL DEFAULT '',
    payload    TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (kind, scope)
);
