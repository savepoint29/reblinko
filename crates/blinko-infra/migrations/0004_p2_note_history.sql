CREATE TABLE IF NOT EXISTS "noteHistory" (
    "id" SERIAL PRIMARY KEY,
    "noteId" INTEGER NOT NULL REFERENCES "notes"("id") ON DELETE CASCADE,
    "content" TEXT NOT NULL,
    "metadata" JSON,
    "version" INTEGER NOT NULL,
    "accountId" INTEGER,
    "createdAt" TIMESTAMPTZ(6) NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS "noteHistory_noteId_idx"
ON "noteHistory" ("noteId");

CREATE INDEX IF NOT EXISTS "noteHistory_accountId_idx"
ON "noteHistory" ("accountId");
