-- P5.5 durable webhook outbox and delivery audit.
CREATE TABLE IF NOT EXISTS webhook_config (
    id SMALLINT PRIMARY KEY CHECK (id = 1),
    endpoint TEXT,
    secret TEXT,
    enabled BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

INSERT INTO webhook_config (id)
VALUES (1)
ON CONFLICT (id) DO NOTHING;

CREATE TABLE IF NOT EXISTS webhook_deliveries (
    event_id UUID PRIMARY KEY,
    job_id BIGINT UNIQUE REFERENCES jobs(id) ON DELETE SET NULL,
    webhook_type TEXT NOT NULL,
    activity_type TEXT NOT NULL,
    endpoint TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'retrying', 'succeeded', 'permanent_failed', 'dead')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    status_code INTEGER,
    latency_ms BIGINT,
    response_body TEXT,
    last_error TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    delivered_at TIMESTAMPTZ
);

CREATE INDEX IF NOT EXISTS webhook_deliveries_status_created_idx
    ON webhook_deliveries (status, created_at);
