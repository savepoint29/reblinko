CREATE TABLE file_operations (
    id UUID PRIMARY KEY,
    attachment_id INTEGER NOT NULL REFERENCES attachments(id) ON DELETE CASCADE,
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    source_path TEXT NOT NULL,
    target_path TEXT NOT NULL,
    target_name TEXT NOT NULL,
    target_prefix TEXT NOT NULL,
    target_depth INTEGER,
    sha256 TEXT NOT NULL,
    size BIGINT NOT NULL CHECK(size>=0),
    state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','completed')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    completed_at TIMESTAMPTZ
);
CREATE UNIQUE INDEX file_operations_attachment_active ON file_operations(attachment_id) WHERE state='pending';
CREATE UNIQUE INDEX file_operations_target_active ON file_operations(target_path) WHERE state='pending';
-- Reserve both catalog mutation and destination ownership until recovery publishes.
CREATE FUNCTION protect_file_operation() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  -- Catalog writers and intent creation use the same transaction-scoped path lock.
  IF TG_OP <> 'DELETE' THEN
    PERFORM pg_advisory_xact_lock(hashtextextended(NEW.path, 8585));
  ELSE
    PERFORM pg_advisory_xact_lock(hashtextextended(OLD.path, 8585));
  END IF;
  IF TG_OP IN ('UPDATE','DELETE') AND EXISTS(SELECT 1 FROM file_operations WHERE attachment_id=OLD.id AND state='pending') THEN
    RAISE EXCEPTION 'attachment has pending file operation; recover it first';
  END IF;
  IF TG_OP <> 'DELETE' AND EXISTS(SELECT 1 FROM file_operations WHERE state='pending' AND NEW.path IN (source_path,target_path) AND attachment_id<>NEW.id) THEN
    RAISE EXCEPTION 'attachment path is reserved by a file operation';
  END IF;
  IF TG_OP='DELETE' THEN RETURN OLD; END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER attachments_file_operation_guard BEFORE INSERT OR UPDATE OR DELETE ON attachments FOR EACH ROW EXECUTE FUNCTION protect_file_operation();
