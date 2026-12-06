-- P5.4 durable interval scheduler.
CREATE TABLE IF NOT EXISTS job_schedules (
    id BIGSERIAL PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    job_kind TEXT NOT NULL,
    payload JSONB NOT NULL DEFAULT '{}'::JSONB,
    payload_version INTEGER NOT NULL DEFAULT 1 CHECK (payload_version > 0),
    max_attempts INTEGER NOT NULL DEFAULT 5 CHECK (max_attempts > 0),
    interval_seconds BIGINT NOT NULL CHECK (interval_seconds > 0),
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    next_run_at TIMESTAMPTZ NOT NULL,
    last_enqueued_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS job_schedules_due_enabled_idx
    ON job_schedules (next_run_at, id)
    WHERE enabled = TRUE;
