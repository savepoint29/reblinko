-- Private, suggestion-first note organization. No existing contracts rewritten.
CREATE TABLE ai_organization_settings (
 owner_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
 version BIGINT NOT NULL DEFAULT 1,
 automatic BOOLEAN NOT NULL DEFAULT false,
 tags BOOLEAN NOT NULL DEFAULT true,
 summary BOOLEAN NOT NULL DEFAULT true,
 model_id UUID,
 CHECK(tags OR summary)
);
CREATE TABLE ai_organization (
 id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
 owner_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
 note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
 version BIGINT NOT NULL DEFAULT 1,
 origin TEXT NOT NULL CHECK(origin IN ('manual','automatic')),
 settings_version BIGINT NOT NULL,
 input_revision BIGINT NOT NULL,
 input_hash TEXT NOT NULL,
 options JSONB NOT NULL,
 requested_model UUID,
 model JSONB,
 state TEXT NOT NULL DEFAULT 'queued' CHECK(state IN ('queued','generating','ready','empty','failed','unknown','stale','applied','rejected','skipped')),
 result JSONB CHECK(octet_length(result::text)<=16384),
 error TEXT,
 receipt JSONB,
 job_id BIGINT REFERENCES jobs(id) ON DELETE SET NULL,
 dispatched_at TIMESTAMPTZ,
 created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);
CREATE UNIQUE INDEX ai_organization_active_note ON ai_organization(note_id) WHERE state IN ('queued','generating');
CREATE INDEX ai_organization_owner_calls ON ai_organization(owner_id,dispatched_at) WHERE dispatched_at IS NOT NULL;
CREATE INDEX ai_organization_note_history ON ai_organization(owner_id,note_id,created_at DESC);
CREATE TABLE ai_organization_summaries (
 note_id INTEGER PRIMARY KEY REFERENCES notes(id) ON DELETE CASCADE,
 owner_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
 content TEXT NOT NULL CHECK(char_length(content)<=600),
 input_hash TEXT NOT NULL,
 suggestion_id UUID REFERENCES ai_organization(id) ON DELETE SET NULL
);
CREATE FUNCTION organization_enqueue(n notes, s ai_organization_settings, source TEXT, requested UUID) RETURNS UUID LANGUAGE plpgsql AS $$
DECLARE identity UUID; jid BIGINT; pending BIGINT;
BEGIN
 SELECT id INTO identity FROM ai_organization WHERE note_id=n.id AND owner_id=n."accountId" AND state IN ('queued','generating');
 IF identity IS NOT NULL THEN RETURN identity; END IF;
 UPDATE ai_organization SET state='stale',version=version+1,error='New generation requested.' WHERE note_id=n.id AND owner_id=s.owner_id AND state='ready';
 SELECT count(*) INTO pending FROM ai_organization WHERE owner_id=s.owner_id AND state IN ('queued','generating');
 INSERT INTO ai_organization(owner_id,note_id,origin,settings_version,input_revision,input_hash,options,requested_model,state,error)
 VALUES(s.owner_id,n.id,source,s.version,n.revision,md5(n.content),jsonb_build_object('tags',s.tags,'summary',s.summary),requested,
 CASE WHEN pending>=20 THEN 'skipped' ELSE 'queued' END,CASE WHEN pending>=20 THEN 'Too many queued notes. Try again later.' END) RETURNING id INTO identity;
 IF pending<20 THEN
 INSERT INTO jobs(kind,payload,payload_version,max_attempts,available_at,idempotency_key)
 VALUES('organization.generate',jsonb_build_object('id',identity),1,3,clock_timestamp()+CASE WHEN source='automatic' THEN interval '10 seconds' ELSE interval '0 seconds' END,'organization:'||identity) RETURNING id INTO jid;
 UPDATE ai_organization SET job_id=jid WHERE id=identity;
 END IF;
 RETURN identity;
END $$;
CREATE FUNCTION organization_note_changed() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE s ai_organization_settings;
BEGIN
 IF TG_OP='UPDATE' AND NEW.content IS NOT DISTINCT FROM OLD.content AND NEW."accountId" IS NOT DISTINCT FROM OLD."accountId" AND NEW."isRecycle" IS NOT DISTINCT FROM OLD."isRecycle" THEN RETURN NEW; END IF;
 UPDATE ai_organization SET state='stale',version=version+1,error='Note changed. Generate new suggestions.' WHERE note_id=NEW.id AND state IN ('queued','generating','ready');
 IF NEW."isRecycle" OR NEW."accountId" IS NULL OR btrim(NEW.content)='' OR current_setting('blinko.organization_suppress',true)='on' THEN RETURN NEW; END IF;
 SELECT * INTO s FROM ai_organization_settings WHERE owner_id=NEW."accountId" FOR UPDATE;
 IF s.automatic THEN PERFORM organization_enqueue(NEW,s,'automatic',s.model_id); END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER organization_note_change AFTER INSERT OR UPDATE ON notes FOR EACH ROW EXECUTE FUNCTION organization_note_changed();

-- Deleting/renaming a tag must not let a stale suggestion recreate its old path.
CREATE FUNCTION organization_tags_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF TG_OP='UPDATE' THEN
  IF NEW.name IS NOT DISTINCT FROM OLD.name AND NEW.parent IS NOT DISTINCT FROM OLD.parent AND NEW."accountId" IS NOT DISTINCT FROM OLD."accountId" THEN RETURN NEW; END IF;
 END IF;
 UPDATE ai_organization SET state='stale',version=version+1,error='Tag vocabulary changed.' WHERE owner_id=OLD."accountId" AND state IN ('queued','generating','ready');
 RETURN NULL;
END $$;
CREATE TRIGGER organization_tag_change AFTER UPDATE OR DELETE ON tag FOR EACH ROW EXECUTE FUNCTION organization_tags_changed();
