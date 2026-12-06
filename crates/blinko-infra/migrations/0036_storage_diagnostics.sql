-- Only randomly generated diagnostic objects are eligible for probe cleanup.
CREATE TABLE storage_diagnostic_probes (
 id uuid PRIMARY KEY,
 profile text NOT NULL REFERENCES storage_profiles(id),
 object_key text NOT NULL UNIQUE,
 result jsonb NOT NULL DEFAULT '{}',
 cleanup_state text NOT NULL DEFAULT 'pending' CHECK (cleanup_state IN ('pending','complete','failed')),
 created_at timestamptz NOT NULL DEFAULT now(),
 updated_at timestamptz NOT NULL DEFAULT now()
);
