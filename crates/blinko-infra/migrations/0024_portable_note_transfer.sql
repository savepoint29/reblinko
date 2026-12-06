-- Owner-scoped provenance survives target deletion (NULL is a durable tombstone).
CREATE TABLE portable_note_sources (
 owner_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
 source_namespace TEXT NOT NULL CHECK(length(source_namespace) BETWEEN 1 AND 256),
 source_id TEXT NOT NULL CHECK(length(source_id) BETWEEN 1 AND 256),
 source_digest TEXT NOT NULL,
 -- Initial target representation admits v1-origin v2 round trips without
 -- treating later user edits as the original source.
 export_digest TEXT,
 target_note_id INTEGER REFERENCES notes(id) ON DELETE SET NULL,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 PRIMARY KEY(owner_id,source_namespace,source_id)
);
CREATE INDEX portable_note_sources_target ON portable_note_sources(owner_id,target_note_id);
CREATE TABLE portable_transfer_namespace (
 id INTEGER PRIMARY KEY CHECK(id=1),
 namespace UUID NOT NULL
);
-- Independent installation identity, retained through instance backup/restore.
INSERT INTO portable_transfer_namespace VALUES(1,gen_random_uuid());
CREATE TABLE portable_transfer_previews (
 id UUID PRIMARY KEY,
 owner_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
 input JSONB NOT NULL,
 expires_at TIMESTAMPTZ NOT NULL DEFAULT now()+interval '30 minutes',
 operation_id UUID REFERENCES data_operations(id) ON DELETE SET NULL,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX portable_transfer_previews_expiry ON portable_transfer_previews(expires_at);
ALTER TABLE data_operation_items ALTER COLUMN target_note_id DROP NOT NULL;
ALTER TABLE data_operation_items ADD COLUMN outcome TEXT NOT NULL DEFAULT 'new' CHECK(outcome IN ('new','duplicate','conflict'));
