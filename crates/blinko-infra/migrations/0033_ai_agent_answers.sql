-- Immutable per-question receipts, separate from tool/write approvals.
CREATE TABLE ai_agent_answers (
 step_id UUID PRIMARY KEY REFERENCES ai_agent_steps(id) ON DELETE CASCADE,
 request_id UUID NOT NULL UNIQUE,
 expected_version BIGINT NOT NULL CHECK(expected_version>=0),
 responder_id BIGINT NOT NULL,
 answer TEXT NOT NULL CHECK(char_length(answer) BETWEEN 1 AND 2000),
 answered_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);
