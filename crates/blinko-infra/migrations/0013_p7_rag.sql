-- Additive P7 schema. Install pgvector package before running migrations.
CREATE EXTENSION IF NOT EXISTS vector;
ALTER TABLE notes ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;
CREATE TABLE rag_generations (
 id BIGSERIAL PRIMARY KEY,
 state TEXT NOT NULL CHECK (state IN ('configured','building','active','retired','failed')),
 protocol TEXT NOT NULL DEFAULT 'openai-compatible',
 base_url TEXT NOT NULL, model TEXT NOT NULL, api_key TEXT NOT NULL DEFAULT '',
 dimensions INTEGER NOT NULL CHECK (dimensions BETWEEN 1 AND 2048),
 timeout_ms BIGINT NOT NULL CHECK (timeout_ms BETWEEN 1000 AND 3600000),
 chunk_version INTEGER NOT NULL DEFAULT 1 CHECK (chunk_version = 1),
 scan_cursor INTEGER NOT NULL DEFAULT 0,
 scan_max_id INTEGER NOT NULL DEFAULT 0,
 scan_complete BOOLEAN NOT NULL DEFAULT false,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE rag_settings (
 id INTEGER PRIMARY KEY CHECK (id=1),
 enabled BOOLEAN NOT NULL DEFAULT false,
 desired_generation BIGINT REFERENCES rag_generations(id),
 active_generation BIGINT REFERENCES rag_generations(id)
);
INSERT INTO rag_settings(id) VALUES (1);
CREATE TABLE rag_work (
 generation_id BIGINT NOT NULL REFERENCES rag_generations(id) ON DELETE CASCADE,
 note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
 revision BIGINT NOT NULL,
 content_hash TEXT NOT NULL,
 state TEXT NOT NULL DEFAULT 'pending' CHECK (state IN ('pending','done','failed')),
 last_error TEXT,
 PRIMARY KEY (generation_id,note_id)
);
CREATE TABLE note_embeddings (
 generation_id BIGINT NOT NULL REFERENCES rag_generations(id) ON DELETE CASCADE,
 note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
 chunk_index INTEGER NOT NULL CHECK (chunk_index>=0),
 revision BIGINT NOT NULL, content_hash TEXT NOT NULL,
 content TEXT NOT NULL, dimensions INTEGER NOT NULL,
 embedding vector NOT NULL CHECK (vector_dims(embedding)=dimensions),
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 PRIMARY KEY (generation_id,note_id,chunk_index)
);
CREATE INDEX note_embeddings_note_idx ON note_embeddings(note_id,revision);
CREATE INDEX rag_work_state_idx ON rag_work(generation_id,state);

CREATE FUNCTION rag_enqueue_for_generation(n notes, g rag_generations) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
 IF n."isRecycle" OR n."accountId" IS NULL OR length(btrim(n.content))=0 THEN RETURN; END IF;
 INSERT INTO rag_work(generation_id,note_id,revision,content_hash)
 VALUES (g.id,n.id,n.revision,md5(n.content))
 ON CONFLICT (generation_id,note_id) DO UPDATE
 SET revision=EXCLUDED.revision,content_hash=EXCLUDED.content_hash,state='pending',last_error=NULL
 WHERE rag_work.revision < EXCLUDED.revision;
 INSERT INTO jobs(kind,payload,payload_version,idempotency_key)
 VALUES ('embedding.upsert',jsonb_build_object('generation_id',g.id,'note_id',n.id,'revision',n.revision,'content_hash',md5(n.content),'model',g.model,'dimensions',g.dimensions,'chunk_version',g.chunk_version),1,
 'rag:note:'||g.id||':'||n.id||':'||n.revision)
 ON CONFLICT (idempotency_key) WHERE idempotency_key IS NOT NULL DO NOTHING;
END $$;
CREATE FUNCTION rag_note_revision() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.content IS DISTINCT FROM OLD.content OR NEW."isRecycle" IS DISTINCT FROM OLD."isRecycle" OR NEW."accountId" IS DISTINCT FROM OLD."accountId" THEN NEW.revision=OLD.revision+1;
 ELSE NEW.revision=OLD.revision; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER rag_revision BEFORE UPDATE ON notes FOR EACH ROW EXECUTE FUNCTION rag_note_revision();
CREATE FUNCTION rag_note_changed() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE g rag_generations;
BEGIN
 IF TG_OP='UPDATE' AND NEW.revision=OLD.revision THEN RETURN NEW; END IF;
 IF NEW."isRecycle" OR NEW."accountId" IS NULL OR length(btrim(NEW.content))=0 THEN
  DELETE FROM note_embeddings WHERE note_id=NEW.id;
  DELETE FROM rag_work WHERE note_id=NEW.id;
  RETURN NEW;
 END IF;
 IF (SELECT enabled FROM rag_settings WHERE id=1) THEN
  FOR g IN SELECT * FROM rag_generations WHERE state IN ('active','building') LOOP
   PERFORM rag_enqueue_for_generation(NEW,g);
  END LOOP;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER rag_enqueue AFTER INSERT OR UPDATE ON notes FOR EACH ROW EXECUTE FUNCTION rag_note_changed();
