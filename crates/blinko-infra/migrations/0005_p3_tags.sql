CREATE TABLE IF NOT EXISTS "tag" (
    "id" SERIAL PRIMARY KEY,
    "name" VARCHAR NOT NULL DEFAULT '',
    "icon" VARCHAR NOT NULL DEFAULT '',
    "parent" INTEGER NOT NULL DEFAULT 0,
    "accountId" INTEGER REFERENCES "accounts"("id") ON DELETE SET NULL ON UPDATE CASCADE,
    "createdAt" TIMESTAMPTZ(6) NOT NULL DEFAULT now(),
    "updatedAt" TIMESTAMPTZ(6) NOT NULL DEFAULT now(),
    "sortOrder" INTEGER NOT NULL DEFAULT 0
);

ALTER TABLE "tag" ADD COLUMN IF NOT EXISTS "accountId" INTEGER;
ALTER TABLE "tag" ADD COLUMN IF NOT EXISTS "sortOrder" INTEGER NOT NULL DEFAULT 0;

CREATE TABLE IF NOT EXISTS "tagsToNote" (
    "id" SERIAL NOT NULL,
    "noteId" INTEGER NOT NULL DEFAULT 0,
    "tagId" INTEGER NOT NULL DEFAULT 0,
    CONSTRAINT "tagsToNote_pkey" PRIMARY KEY ("noteId", "tagId"),
    CONSTRAINT "tagsToNote_noteId_fkey"
        FOREIGN KEY ("noteId") REFERENCES "notes"("id") ON DELETE RESTRICT ON UPDATE CASCADE,
    CONSTRAINT "tagsToNote_tagId_fkey"
        FOREIGN KEY ("tagId") REFERENCES "tag"("id") ON DELETE RESTRICT ON UPDATE CASCADE
);

CREATE INDEX IF NOT EXISTS "tag_account_sort_idx"
ON "tag" ("accountId", "sortOrder", "id");

CREATE INDEX IF NOT EXISTS "tagsToNote_tagId_idx"
ON "tagsToNote" ("tagId");
