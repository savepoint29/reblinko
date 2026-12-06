-- Completed relocation intents retain historical path identity.
CREATE INDEX file_operations_completed_source ON file_operations(source_path,attachment_id) WHERE state='completed';
CREATE INDEX file_operations_completed_attachment ON file_operations(attachment_id,source_path) WHERE state='completed';
CREATE OR REPLACE FUNCTION protect_file_operation() RETURNS trigger LANGUAGE plpgsql AS $$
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
  IF TG_OP <> 'DELETE' AND EXISTS(SELECT 1 FROM file_operations WHERE state='completed' AND source_path=NEW.path AND attachment_id<>NEW.id) THEN
    RAISE EXCEPTION 'attachment path is reserved by a completed file operation';
  END IF;
  IF TG_OP='DELETE' THEN RETURN OLD; END IF;
  RETURN NEW;
END $$;
