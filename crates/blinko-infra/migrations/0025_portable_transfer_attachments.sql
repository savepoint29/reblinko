-- A ZIP representation fingerprint is immutable like the JSON target fingerprint.
ALTER TABLE portable_note_sources ADD COLUMN archive_digest TEXT;
-- Intents commit before object I/O; note/link publication and readiness commit
-- under the operation lease. Pending intents always have terminal cleanup.
CREATE TABLE portable_attachment_intents (
 operation_id UUID NOT NULL REFERENCES data_operations(id) ON DELETE CASCADE,
 source_index INTEGER NOT NULL,
 archive_path TEXT NOT NULL,
 attachment_id INTEGER NOT NULL REFERENCES attachments(id) ON DELETE CASCADE,
 PRIMARY KEY(operation_id,source_index,archive_path),
 UNIQUE(attachment_id)
);
CREATE FUNCTION cleanup_portable_attachments() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE a RECORD;
BEGIN
 IF NEW.state IN ('succeeded','cancelled','failed') AND OLD.state IS DISTINCT FROM NEW.state THEN
  FOR a IN UPDATE attachments SET "storageState"='failed',"updatedAt"=now()
    WHERE id IN (SELECT attachment_id FROM portable_attachment_intents WHERE operation_id=NEW.id)
      AND "storageState"='pending'
    RETURNING id,"accountId",path LOOP
   INSERT INTO jobs(kind,payload,payload_version,max_attempts)
    VALUES('attachment.object_cleanup',jsonb_build_object('attachment_id',a.id,'account_id',a."accountId",'path',a.path,'reason','portable import terminal cleanup'),1,5);
  END LOOP;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER portable_attachment_terminal_cleanup AFTER UPDATE OF state ON data_operations
 FOR EACH ROW EXECUTE FUNCTION cleanup_portable_attachments();
-- Lease death on the final attempt can bypass the operation handler's terminal
-- write; retain exactly the same cleanup path when the worker marks a job dead.
CREATE FUNCTION fail_dead_portable_operation() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.state='dead' AND OLD.state IS DISTINCT FROM NEW.state THEN
  UPDATE data_operations SET state='failed',error_code='worker_attempts_exhausted',updated_at=now()
   WHERE job_id=NEW.id AND state IN ('pending','running');
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER portable_dead_job_cleanup AFTER UPDATE OF state ON jobs
 FOR EACH ROW EXECUTE FUNCTION fail_dead_portable_operation();
