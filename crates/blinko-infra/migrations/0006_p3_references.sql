CREATE TABLE IF NOT EXISTS "noteReference" (
    "id" SERIAL PRIMARY KEY,
    "fromNoteId" INTEGER NOT NULL REFERENCES "notes"("id") ON DELETE RESTRICT ON UPDATE CASCADE,
    "toNoteId" INTEGER NOT NULL REFERENCES "notes"("id") ON DELETE RESTRICT ON UPDATE CASCADE,
    "createdAt" TIMESTAMPTZ(6) NOT NULL DEFAULT now(),
    CONSTRAINT "noteReference_from_to_key" UNIQUE ("fromNoteId", "toNoteId")
);

CREATE INDEX IF NOT EXISTS "noteReference_from_idx"
ON "noteReference" ("fromNoteId");

CREATE INDEX IF NOT EXISTS "noteReference_to_idx"
ON "noteReference" ("toNoteId");
