CREATE TABLE IF NOT EXISTS "comments" (
    "id" SERIAL PRIMARY KEY,
    "content" TEXT NOT NULL,
    "accountId" INTEGER REFERENCES "accounts"("id") ON DELETE SET NULL ON UPDATE CASCADE,
    "guestName" VARCHAR,
    "guestIP" VARCHAR,
    "guestUA" VARCHAR,
    "noteId" INTEGER NOT NULL REFERENCES "notes"("id") ON DELETE RESTRICT ON UPDATE CASCADE,
    "parentId" INTEGER REFERENCES "comments"("id") ON DELETE SET NULL ON UPDATE CASCADE,
    "createdAt" TIMESTAMPTZ(6) NOT NULL DEFAULT now(),
    "updatedAt" TIMESTAMPTZ(6) NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS "comments_note_parent_created_idx"
ON "comments" ("noteId", "parentId", "createdAt");

CREATE INDEX IF NOT EXISTS "comments_account_idx"
ON "comments" ("accountId");
