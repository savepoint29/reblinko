mod repository;
pub use repository::SqliteShareRepository;
pub const SCHEMA: &[&str] = &[
    r#"ALTER TABLE notes ADD COLUMN shareGeneration INTEGER NOT NULL DEFAULT 0"#,
    r#"CREATE TABLE publicShareSession(ticket TEXT PRIMARY KEY,noteId INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,generation INTEGER NOT NULL,expiresAt INTEGER NOT NULL)"#,
    "CREATE INDEX publicShareSession_note ON publicShareSession(noteId)",
    "CREATE INDEX publicShareSession_expiry ON publicShareSession(expiresAt)",
    r#"CREATE TRIGGER public_share_generation AFTER UPDATE OF isShare,isRecycle,sharePassword,shareEncryptedUrl,shareExpiryDate ON notes WHEN NEW.isShare IS NOT OLD.isShare OR NEW.isRecycle IS NOT OLD.isRecycle OR NEW.sharePassword IS NOT OLD.sharePassword OR NEW.shareEncryptedUrl IS NOT OLD.shareEncryptedUrl OR NEW.shareExpiryDate IS NOT OLD.shareExpiryDate BEGIN UPDATE notes SET shareGeneration=OLD.shareGeneration+1 WHERE id=NEW.id; DELETE FROM publicShareSession WHERE noteId=NEW.id; END"#,
];
