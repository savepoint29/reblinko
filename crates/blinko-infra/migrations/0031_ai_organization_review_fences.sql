-- Preserve 0030; tighten automatic provenance and retain actual dispatch facts.
CREATE TABLE ai_organization_dispatches (
 id UUID PRIMARY KEY,
 owner_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
 job_id BIGINT REFERENCES jobs(id) ON DELETE SET NULL,
 dispatched_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX ai_organization_dispatches_owner_time ON ai_organization_dispatches(owner_id,dispatched_at);
INSERT INTO ai_organization_dispatches(id,owner_id,job_id,dispatched_at)
 SELECT id,owner_id,job_id,dispatched_at FROM ai_organization WHERE dispatched_at IS NOT NULL;
CREATE FUNCTION organization_record_dispatch() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.dispatched_at IS NOT NULL THEN
  INSERT INTO ai_organization_dispatches(id,owner_id,job_id,dispatched_at)
  VALUES(NEW.id,NEW.owner_id,NEW.job_id,NEW.dispatched_at) ON CONFLICT(id) DO NOTHING;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER organization_dispatch_receipt AFTER INSERT OR UPDATE OF dispatched_at ON ai_organization
 FOR EACH ROW EXECUTE FUNCTION organization_record_dispatch();

CREATE OR REPLACE FUNCTION organization_note_changed() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE s ai_organization_settings;
BEGIN
 IF TG_OP='UPDATE' AND NEW.content IS NOT DISTINCT FROM OLD.content AND NEW."accountId" IS NOT DISTINCT FROM OLD."accountId" AND NEW."isRecycle" IS NOT DISTINCT FROM OLD."isRecycle" THEN RETURN NEW; END IF;
 UPDATE ai_organization SET state='stale',version=version+1,error='Note changed. Generate new suggestions.' WHERE note_id=NEW.id AND state IN ('queued','generating','ready');
 -- Restores and ownership changes invalidate old work but never imply consent
 -- to send old content, even when combined with an edit in the same command.
 IF TG_OP='UPDATE' THEN
  IF OLD."isRecycle" OR NEW.content IS NOT DISTINCT FROM OLD.content OR NEW."accountId" IS DISTINCT FROM OLD."accountId" THEN RETURN NEW; END IF;
 END IF;
 IF NEW."isRecycle" OR NEW."accountId" IS NULL OR btrim(NEW.content)='' OR current_setting('blinko.organization_suppress',true)='on' THEN RETURN NEW; END IF;
 SELECT * INTO s FROM ai_organization_settings WHERE owner_id=NEW."accountId" FOR UPDATE;
 IF s.automatic THEN PERFORM organization_enqueue(NEW,s,'automatic',s.model_id); END IF;
 RETURN NEW;
END $$;

CREATE OR REPLACE FUNCTION organization_tags_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 -- Trusted, transaction-local provenance from the shared tag indexer. A user
 -- deleting/renaming a vocabulary entry still invalidates existing suggestions.
 IF TG_OP='DELETE' AND current_setting('blinko.organization_tag_gc',true)='on' THEN RETURN NULL; END IF;
 IF TG_OP='UPDATE' THEN
  IF NEW.name IS NOT DISTINCT FROM OLD.name AND NEW.parent IS NOT DISTINCT FROM OLD.parent AND NEW."accountId" IS NOT DISTINCT FROM OLD."accountId" THEN RETURN NEW; END IF;
 END IF;
 UPDATE ai_organization SET state='stale',version=version+1,error='Tag vocabulary changed.' WHERE owner_id=OLD."accountId" AND state IN ('queued','generating','ready');
 RETURN NULL;
END $$;
