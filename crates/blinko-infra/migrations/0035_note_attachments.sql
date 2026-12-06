-- A resource has one catalog identity and may be referenced by several notes.
-- Preserve the historical primary association and all original attachment columns.
CREATE TABLE note_attachments (
    note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
    attachment_id INTEGER NOT NULL REFERENCES attachments(id) ON DELETE CASCADE,
    sort_order INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (note_id, attachment_id)
);
CREATE INDEX note_attachments_attachment_id_idx ON note_attachments(attachment_id, note_id);
INSERT INTO note_attachments(note_id, attachment_id, sort_order)
SELECT a."noteId", a.id, a."sortOrder" FROM attachments a
JOIN notes n ON n.id=a."noteId";
