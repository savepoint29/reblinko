-- P4.4 attachment lifecycle and durable cleanup outbox.
-- Existing Blinko rows represent fully published objects, so they begin in ready.
ALTER TABLE "attachments"
    ADD COLUMN IF NOT EXISTS "storageState" TEXT NOT NULL DEFAULT 'ready'
        CHECK ("storageState" IN ('pending', 'ready', 'failed', 'delete_pending')),
    ADD COLUMN IF NOT EXISTS "storageError" TEXT,
    ADD COLUMN IF NOT EXISTS "deletedAt" TIMESTAMPTZ(6);

CREATE INDEX IF NOT EXISTS "attachments_storage_state_idx"
    ON "attachments" ("storageState", "id");

CREATE INDEX IF NOT EXISTS "attachments_delete_pending_idx"
    ON "attachments" ("id")
    WHERE "storageState" = 'delete_pending';
