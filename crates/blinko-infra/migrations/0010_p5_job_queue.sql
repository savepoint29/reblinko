-- P5.1 durable PostgreSQL job queue.
-- Additive only: P0-P4 migrations are published and immutable.
ALTER TABLE jobs
    ADD COLUMN IF NOT EXISTS payload_version INTEGER NOT NULL DEFAULT 1
        CHECK (payload_version > 0),
    ADD COLUMN IF NOT EXISTS max_attempts INTEGER NOT NULL DEFAULT 5
        CHECK (max_attempts > 0),
    ADD COLUMN IF NOT EXISTS lease_expires_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS lease_generation BIGINT NOT NULL DEFAULT 0
        CHECK (lease_generation >= 0),
    ADD COLUMN IF NOT EXISTS idempotency_key TEXT;

CREATE UNIQUE INDEX IF NOT EXISTS jobs_idempotency_key_uidx
    ON jobs (idempotency_key)
    WHERE idempotency_key IS NOT NULL;

CREATE INDEX IF NOT EXISTS jobs_running_lease_idx
    ON jobs (lease_expires_at, id)
    WHERE state = 'running';

CREATE INDEX IF NOT EXISTS jobs_pending_available_idx
    ON jobs (available_at, id)
    WHERE state = 'pending';
