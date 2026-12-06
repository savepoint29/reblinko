CREATE TABLE IF NOT EXISTS "noteInternalShare" (
    "id" SERIAL PRIMARY KEY,
    "noteId" INTEGER NOT NULL REFERENCES "notes"("id") ON DELETE CASCADE,
    "accountId" INTEGER NOT NULL REFERENCES "accounts"("id"),
    "canEdit" BOOLEAN NOT NULL DEFAULT true,
    "createdAt" TIMESTAMPTZ(6) NOT NULL DEFAULT now(),
    "updatedAt" TIMESTAMPTZ(6) NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX IF NOT EXISTS "noteInternalShare_noteId_accountId_key" ON "noteInternalShare"("noteId","accountId");
CREATE INDEX IF NOT EXISTS "noteInternalShare_accountId_idx" ON "noteInternalShare"("accountId");
