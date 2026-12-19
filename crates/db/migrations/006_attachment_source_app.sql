-- Record the originating macOS application for passages captured via macOS Services.

ALTER TABLE attachments ADD COLUMN source_app TEXT;
