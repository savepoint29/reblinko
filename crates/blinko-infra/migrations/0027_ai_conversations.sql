-- AI-1 additive native conversation data. Historical AI rows remain untouched.
CREATE TABLE ai_conversations (
 id UUID PRIMARY KEY, account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
 title TEXT NOT NULL CHECK(char_length(title)<=200), mode TEXT NOT NULL CHECK(mode IN ('chat','notes')),
 version BIGINT NOT NULL DEFAULT 0, created_at TIMESTAMPTZ NOT NULL DEFAULT now(), updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX ai_conversations_owner_page ON ai_conversations(account_id,updated_at DESC,id DESC);
CREATE TABLE ai_runs (
 id UUID PRIMARY KEY, conversation_id UUID NOT NULL REFERENCES ai_conversations(id) ON DELETE CASCADE,
 account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
 input JSONB NOT NULL, model TEXT NOT NULL DEFAULT '', protocol TEXT NOT NULL DEFAULT '', status TEXT NOT NULL DEFAULT 'running' CHECK(status IN ('running','completed','failed','cancelled','interrupted')),
 user_message_id UUID NOT NULL, assistant_message_id UUID NOT NULL,
 claimed BOOLEAN NOT NULL DEFAULT false, cancel_requested BOOLEAN NOT NULL DEFAULT false,
 lease_token UUID, expires_at TIMESTAMPTZ NOT NULL DEFAULT now()+interval '30 seconds',
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(), error TEXT
);
CREATE UNIQUE INDEX ai_one_running_per_conversation ON ai_runs(conversation_id) WHERE status='running';
CREATE INDEX ai_runs_owner_active ON ai_runs(account_id,status,expires_at);
CREATE TABLE ai_messages (
 id UUID PRIMARY KEY, conversation_id UUID NOT NULL REFERENCES ai_conversations(id) ON DELETE CASCADE,
 sequence BIGINT NOT NULL, role TEXT NOT NULL CHECK(role IN ('user','assistant')),
 content TEXT NOT NULL DEFAULT '' CHECK(octet_length(content)<=1048576),
 reasoning TEXT NOT NULL DEFAULT '' CHECK(octet_length(reasoning)<=1048576),
 run_id UUID NOT NULL REFERENCES ai_runs(id) ON DELETE CASCADE,
 status TEXT NOT NULL CHECK(status IN ('running','completed','failed','cancelled','interrupted')),
 sources JSONB NOT NULL DEFAULT '[]', usage JSONB, finish_reason TEXT,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(), UNIQUE(conversation_id,sequence)
);
