-- Additive negotiated Agent v2 metadata and durable bounded source dependencies.
ALTER TABLE ai_agent_runs ADD COLUMN capabilities_version SMALLINT NOT NULL DEFAULT 1 CHECK(capabilities_version IN (1,2));
ALTER TABLE ai_agent_runs ADD COLUMN timezone TEXT CHECK(timezone IS NULL OR char_length(timezone) BETWEEN 1 AND 100);
ALTER TABLE ai_agent_runs ADD COLUMN server_time TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp();
ALTER TABLE ai_agent_runs DROP CONSTRAINT ai_agent_runs_phase_check;
ALTER TABLE ai_agent_runs ADD CONSTRAINT ai_agent_runs_phase_check CHECK(phase IN ('preparing','model','awaiting_approval','awaiting_answer','tool','finished'));
ALTER TABLE ai_agent_steps DROP CONSTRAINT ai_agent_steps_effect_check;
ALTER TABLE ai_agent_steps ADD CONSTRAINT ai_agent_steps_effect_check CHECK(effect IN ('read','confirm_local_write','confirm_remote','ask_user'));
ALTER TABLE ai_agent_steps DROP CONSTRAINT ai_agent_steps_state_check;
ALTER TABLE ai_agent_steps ADD CONSTRAINT ai_agent_steps_state_check CHECK(state IN ('proposed','awaiting_approval','awaiting_answer','answered','approved','executing','succeeded','failed','denied','outcome_unknown','cancelled'));
CREATE TABLE ai_agent_insight_sources (
 run_id UUID NOT NULL REFERENCES ai_agent_runs(run_id) ON DELETE CASCADE,
 note_id INTEGER NOT NULL, revision BIGINT NOT NULL,
 PRIMARY KEY(run_id,note_id,revision)
);
-- Deliberately no note FK: revocation/deletion must not erase provenance.
