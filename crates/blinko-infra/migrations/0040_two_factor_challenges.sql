CREATE TABLE IF NOT EXISTS auth_two_factor_challenges (
    challenge_hash TEXT PRIMARY KEY,
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    auth_version BIGINT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    max_attempts INTEGER NOT NULL DEFAULT 5 CHECK (max_attempts > 0),
    consumed BOOLEAN NOT NULL DEFAULT FALSE,
    expires_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS auth_two_factor_challenges_expires_idx
    ON auth_two_factor_challenges (expires_at);

CREATE INDEX IF NOT EXISTS auth_two_factor_challenges_account_idx
    ON auth_two_factor_challenges (account_id);
