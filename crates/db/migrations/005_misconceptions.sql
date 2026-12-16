-- Misconception engine (v0.5): wrong beliefs the learner has shown, tied to the lesson they came from.
CREATE TABLE IF NOT EXISTS misconceptions (
    id TEXT PRIMARY KEY,
    explainer_id TEXT NOT NULL REFERENCES explainers(id) ON DELETE CASCADE,
    concept TEXT NOT NULL,
    wrong_belief TEXT NOT NULL,
    correction TEXT NOT NULL,
    hits INTEGER NOT NULL DEFAULT 1 CHECK (hits >= 1),
    last_hit_at INTEGER NOT NULL,
    resolved_at INTEGER,
    created_at INTEGER NOT NULL,
    UNIQUE (explainer_id, concept, wrong_belief)
);
CREATE INDEX IF NOT EXISTS idx_misconceptions_open ON misconceptions(explainer_id) WHERE resolved_at IS NULL;

-- The id Stage gave a card, so a re-sync updates the card in place and keeps its schedule.
ALTER TABLE flashcards ADD COLUMN stage_uuid TEXT;
CREATE UNIQUE INDEX IF NOT EXISTS idx_flashcards_stage_uuid
    ON flashcards(explainer_id, stage_uuid) WHERE stage_uuid IS NOT NULL;
