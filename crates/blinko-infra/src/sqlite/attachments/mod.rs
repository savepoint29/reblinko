//! SQLite attachment catalog. DDL is appended to the frozen prototype schema.
mod order;
pub mod relocation;
mod repository;
pub use order::SqliteAttachmentOrder;
pub use repository::SqliteAttachmentRepository;
pub(crate) use repository::link_paths_in_transaction;
pub const SCHEMA: &[&str] = &[
    "ALTER TABLE attachments ADD COLUMN name TEXT NOT NULL DEFAULT ''",
    "ALTER TABLE attachments ADD COLUMN size TEXT NOT NULL DEFAULT '0'",
    "ALTER TABLE attachments ADD COLUMN \"isShare\" INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE attachments ADD COLUMN \"sharePassword\" TEXT NOT NULL DEFAULT ''",
    "ALTER TABLE attachments ADD COLUMN \"sortOrder\" INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE attachments ADD COLUMN \"createdAt\" INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE attachments ADD COLUMN \"perfixPath\" TEXT",
    "ALTER TABLE attachments ADD COLUMN depth INTEGER",
    "ALTER TABLE attachments ADD COLUMN metadata TEXT",
    "ALTER TABLE attachments ADD COLUMN \"storageError\" TEXT",
    "ALTER TABLE attachments ADD COLUMN \"deletedAt\" INTEGER",
    "ALTER TABLE attachments ADD COLUMN public_enabled INTEGER NOT NULL DEFAULT 0",
    "CREATE TABLE note_attachments(note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,attachment_id INTEGER NOT NULL REFERENCES attachments(id) ON DELETE CASCADE,sort_order INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(note_id,attachment_id))",
    "INSERT INTO note_attachments(note_id,attachment_id,sort_order) SELECT \"noteId\",id,\"sortOrder\" FROM attachments WHERE \"noteId\" IN (SELECT id FROM notes)",
    "CREATE TABLE file_operations(id TEXT PRIMARY KEY,attachment_id INTEGER NOT NULL REFERENCES attachments(id) ON DELETE CASCADE,account_id INTEGER NOT NULL,source_path TEXT NOT NULL,target_path TEXT NOT NULL,target_name TEXT NOT NULL,target_prefix TEXT,target_depth INTEGER,sha256 TEXT NOT NULL,size INTEGER NOT NULL,state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','completed')),created_at INTEGER NOT NULL DEFAULT (CAST(strftime('%s','now') AS INTEGER)*1000),completed_at INTEGER)",
    "CREATE UNIQUE INDEX file_operations_pending_attachment ON file_operations(attachment_id) WHERE state='pending'",
    "CREATE UNIQUE INDEX file_operations_pending_target ON file_operations(target_path) WHERE state='pending'",
    "CREATE TRIGGER attachments_created_clock AFTER INSERT ON attachments WHEN NEW.\"createdAt\"=0 BEGIN UPDATE attachments SET \"createdAt\"=(CAST(strftime('%s','now') AS INTEGER)*1000) WHERE id=NEW.id; END",
    "CREATE INDEX attachments_path_idx ON attachments(path)",
    "CREATE INDEX note_attachments_attachment_idx ON note_attachments(attachment_id)",
    "CREATE TRIGGER attachments_reserved_path_insert BEFORE INSERT ON attachments WHEN EXISTS(SELECT 1 FROM file_operations WHERE state='pending' AND NEW.path IN (source_path,target_path)) BEGIN SELECT RAISE(ABORT,'path reserved by pending relocation'); END",
    "CREATE TRIGGER notes_relocation_delete_fence BEFORE DELETE ON notes WHEN EXISTS(SELECT 1 FROM file_operations f JOIN attachments a ON a.id=f.attachment_id WHERE f.state='pending' AND (a.\"noteId\"=OLD.id OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=OLD.id AND na.attachment_id=a.id))) BEGIN SELECT RAISE(ABORT,'note has pending relocation'); END",
    "CREATE TRIGGER note_attachments_relocation_insert_fence BEFORE INSERT ON note_attachments WHEN EXISTS(SELECT 1 FROM file_operations WHERE attachment_id=NEW.attachment_id AND state='pending') BEGIN SELECT RAISE(ABORT,'attachment has pending relocation'); END",
    "CREATE TRIGGER note_attachments_relocation_delete_fence BEFORE DELETE ON note_attachments WHEN EXISTS(SELECT 1 FROM file_operations WHERE attachment_id=OLD.attachment_id AND state='pending') BEGIN SELECT RAISE(ABORT,'attachment has pending relocation'); END",
    "CREATE TRIGGER attachments_relocation_fence BEFORE UPDATE OF path,\"storageState\",\"noteId\",\"accountId\" ON attachments WHEN EXISTS(SELECT 1 FROM file_operations WHERE attachment_id=OLD.id AND state='pending') BEGIN SELECT RAISE(ABORT,'attachment has pending relocation'); END",
    "CREATE TRIGGER attachments_relocation_delete_fence BEFORE DELETE ON attachments WHEN EXISTS(SELECT 1 FROM file_operations WHERE attachment_id=OLD.id AND state='pending') BEGIN SELECT RAISE(ABORT,'attachment has pending relocation'); END",
];
