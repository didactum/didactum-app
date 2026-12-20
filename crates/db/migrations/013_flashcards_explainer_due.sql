-- Composite covering index for per-explainer due-card counts and lookups in list_explainers and get_explainer.

CREATE INDEX IF NOT EXISTS idx_flashcards_explainer_due ON flashcards(explainer_id, due_at);
