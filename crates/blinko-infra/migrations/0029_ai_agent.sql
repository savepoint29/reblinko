-- Additive Agent journal; existing conversation/run inputs remain unchanged.
ALTER TABLE ai_conversations DROP CONSTRAINT ai_conversations_mode_check;
ALTER TABLE ai_conversations ADD CONSTRAINT ai_conversations_mode_check CHECK(mode IN ('chat','notes','agent'));
CREATE TABLE ai_agent_runs (
 run_id UUID PRIMARY KEY REFERENCES ai_runs(id) ON DELETE CASCADE,
 phase TEXT NOT NULL DEFAULT 'preparing' CHECK(phase IN ('preparing','model','awaiting_approval','tool','finished')),
 tools JSONB NOT NULL CHECK(jsonb_typeof(tools)='array' AND jsonb_array_length(tools) BETWEEN 1 AND 16 AND octet_length(tools::text)<=655360),
 model_rounds INTEGER NOT NULL DEFAULT 0 CHECK(model_rounds BETWEEN 0 AND 6),
 tool_calls INTEGER NOT NULL DEFAULT 0 CHECK(tool_calls BETWEEN 0 AND 8)
);
CREATE TABLE ai_agent_rounds (
 run_id UUID NOT NULL REFERENCES ai_agent_runs(run_id) ON DELETE CASCADE,
 round INTEGER NOT NULL CHECK(round BETWEEN 1 AND 6),
 response JSONB NOT NULL CHECK(octet_length(response::text)<=13631488),
 results JSONB NOT NULL DEFAULT '[]' CHECK(jsonb_typeof(results)='array' AND jsonb_array_length(results)<=8 AND octet_length(results::text)<=4194304),
 PRIMARY KEY(run_id,round)
);
CREATE TABLE ai_agent_steps (
 id UUID PRIMARY KEY,run_id UUID NOT NULL REFERENCES ai_agent_runs(run_id) ON DELETE CASCADE,
 sequence BIGINT NOT NULL CHECK(sequence BETWEEN 1 AND 8),round INTEGER NOT NULL CHECK(round BETWEEN 1 AND 6),
 call_id TEXT NOT NULL CHECK(octet_length(call_id) BETWEEN 1 AND 128),
 alias TEXT NOT NULL CHECK(octet_length(alias) BETWEEN 1 AND 128),name TEXT NOT NULL CHECK(octet_length(name) BETWEEN 1 AND 256),
 source JSONB NOT NULL CHECK(octet_length(source::text)<=2048),
 effect TEXT NOT NULL CHECK(effect IN ('read','confirm_local_write','confirm_remote')),
 arguments JSONB NOT NULL CHECK(jsonb_typeof(arguments)='object' AND octet_length(arguments::text)<=32768),
 target_snapshot JSONB CHECK(octet_length(target_snapshot::text)<=131072),
 version BIGINT NOT NULL DEFAULT 0,
 state TEXT NOT NULL CHECK(state IN ('proposed','awaiting_approval','approved','executing','succeeded','failed','denied','outcome_unknown','cancelled')),
 result JSONB CHECK(octet_length(result::text)<=524288),error TEXT CHECK(octet_length(error)<=2048),
 approval_expires_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()+interval '120 seconds',
 UNIQUE(run_id,sequence),UNIQUE(run_id,call_id)
);
CREATE TABLE ai_agent_tool_catalog (
 owner_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
 server_id BIGINT NOT NULL REFERENCES remote_mcp_servers(id) ON DELETE CASCADE,
 revision BIGINT NOT NULL,name TEXT NOT NULL,fingerprint TEXT NOT NULL,
 definition JSONB NOT NULL CHECK(octet_length(definition::text)<=262144),
 PRIMARY KEY(owner_id,server_id,name)
);
