-- AI-2: nonsecret admission snapshot. Never infer provider IDs for historical runs.
ALTER TABLE ai_runs ADD COLUMN selection JSONB;
ALTER TABLE ai_runs ADD CONSTRAINT ai_runs_selection_shape CHECK (
 selection IS NULL OR (
  jsonb_typeof(selection)='object'
  AND octet_length(selection::text)<=8192
  AND NOT (selection ? 'api_key')
  AND NOT (selection ? 'credentials')
 )
);
