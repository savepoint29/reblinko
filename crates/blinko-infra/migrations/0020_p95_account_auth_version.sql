-- Old signed tokens retain version 0; password changes invalidate every token kind.
ALTER TABLE "accounts" ADD COLUMN IF NOT EXISTS "authVersion" BIGINT NOT NULL DEFAULT 0;
