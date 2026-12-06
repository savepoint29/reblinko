CREATE EXTENSION IF NOT EXISTS pg_trgm;

-- P3.4 needs attachment metadata for Blinko 1.8.8 notes.list search/withFile
-- semantics. File storage and attachment mutation behavior remain P4 work.
CREATE TABLE IF NOT EXISTS "attachments" (
    "id" SERIAL PRIMARY KEY,
    "isShare" BOOLEAN NOT NULL DEFAULT false,
    "sharePassword" VARCHAR NOT NULL DEFAULT '',
    "name" VARCHAR NOT NULL DEFAULT '',
    "path" VARCHAR NOT NULL DEFAULT '',
    "size" NUMERIC NOT NULL DEFAULT 0,
    "type" VARCHAR NOT NULL DEFAULT '',
    "noteId" INTEGER REFERENCES "notes"("id") ON DELETE SET NULL ON UPDATE CASCADE,
    "accountId" INTEGER REFERENCES "accounts"("id") ON DELETE SET NULL ON UPDATE CASCADE,
    "sortOrder" INTEGER NOT NULL DEFAULT 0,
    "createdAt" TIMESTAMPTZ(6) NOT NULL DEFAULT now(),
    "updatedAt" TIMESTAMPTZ(6) NOT NULL DEFAULT now(),
    "perfixPath" VARCHAR DEFAULT '',
    "depth" INTEGER,
    "metadata" JSON
);

CREATE INDEX IF NOT EXISTS "attachments_note_idx"
ON "attachments" ("noteId");

CREATE INDEX IF NOT EXISTS "attachments_account_idx"
ON "attachments" ("accountId");

CREATE INDEX IF NOT EXISTS "notes_content_trgm_idx"
ON "notes" USING GIN ("content" gin_trgm_ops);

CREATE INDEX IF NOT EXISTS "attachments_path_trgm_idx"
ON "attachments" USING GIN ("path" gin_trgm_ops);
