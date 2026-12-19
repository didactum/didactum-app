-- Soft delete for explainers and conversations (Recently Deleted, 30-day retention).

ALTER TABLE explainers ADD COLUMN deleted_at INTEGER;
ALTER TABLE conversations ADD COLUMN deleted_at INTEGER;

CREATE INDEX IF NOT EXISTS idx_explainers_deleted_at ON explainers(deleted_at);
CREATE INDEX IF NOT EXISTS idx_conversations_deleted_at ON conversations(deleted_at);
