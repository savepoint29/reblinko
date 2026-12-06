-- Additive P8 contracts. Legacy global mcpServers rows are not modified.
CREATE TABLE remote_mcp_servers (
 id BIGSERIAL PRIMARY KEY,
 owner_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
 name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
 url TEXT NOT NULL CHECK (length(url) BETWEEN 1 AND 2048),
 token TEXT NOT NULL DEFAULT '',
 enabled BOOLEAN NOT NULL DEFAULT true,
 revision BIGINT NOT NULL DEFAULT 1,
 legacy_id INTEGER UNIQUE,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 UNIQUE(owner_id,name)
);
CREATE TABLE mcp_call_audit (
 id UUID PRIMARY KEY,
 owner_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
 server_id BIGINT REFERENCES remote_mcp_servers(id) ON DELETE SET NULL,
 tool_name TEXT,
 kind TEXT NOT NULL CHECK(kind IN ('call','run')),
 status TEXT NOT NULL CHECK(status IN ('running','succeeded','failed','cancelled')),
 error_code TEXT,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX mcp_audit_owner_idx ON mcp_call_audit(owner_id,created_at DESC);
CREATE TABLE data_operations (
 id UUID PRIMARY KEY,
 owner_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
 kind TEXT NOT NULL CHECK(kind IN ('import.notes','export.notes','backup.create')),
 state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','running','succeeded','failed','cancelled')),
 input JSONB,
 processed INTEGER NOT NULL DEFAULT 0 CHECK(processed>=0),
 total INTEGER NOT NULL DEFAULT 0 CHECK(total>=0),
 job_id BIGINT REFERENCES jobs(id) ON DELETE SET NULL,
 artifact JSONB,
 error_code TEXT,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX data_operations_owner_idx ON data_operations(owner_id,created_at DESC);
CREATE TABLE data_operation_items (
 operation_id UUID NOT NULL REFERENCES data_operations(id) ON DELETE CASCADE,
 source_index INTEGER NOT NULL CHECK(source_index>=0),
 target_note_id INTEGER NOT NULL,
 PRIMARY KEY(operation_id,source_index)
);
CREATE TABLE maintenance_state (
 id INTEGER PRIMARY KEY CHECK(id=1),
 owner_token UUID,
 expires_at TIMESTAMPTZ,
 started_at TIMESTAMPTZ,
 reason TEXT
);
INSERT INTO maintenance_state(id) VALUES(1);
