-- New verified identities only; historical loginType/linkAccountId remain untouched.
CREATE TABLE oauth_providers (
 id TEXT PRIMARY KEY,
 config JSONB NOT NULL,
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE oauth_identities (
 provider_id TEXT NOT NULL REFERENCES oauth_providers(id),
 subject TEXT NOT NULL,
 account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 PRIMARY KEY(provider_id,subject),
 UNIQUE(account_id,provider_id)
);
CREATE TABLE oauth_tickets (
 digest TEXT PRIMARY KEY,
 kind TEXT NOT NULL CHECK(kind IN ('flow','exchange','proof')),
 browser TEXT NOT NULL,
 payload JSONB NOT NULL,
 expires_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX oauth_tickets_expiry ON oauth_tickets(expires_at);
