CREATE TABLE media_grants (
 token_hash TEXT PRIMARY KEY,
 attachment_id BIGINT NOT NULL,
 account_id BIGINT NOT NULL,
 auth_version BIGINT,
 share_key TEXT,
 share_ticket TEXT,
 expires_at TIMESTAMPTZ NOT NULL,
 CHECK ((auth_version IS NOT NULL AND share_key IS NULL AND share_ticket IS NULL)
 OR (auth_version IS NULL AND share_key IS NOT NULL AND share_ticket IS NOT NULL))
);
CREATE INDEX media_grants_expiry ON media_grants(expires_at);
