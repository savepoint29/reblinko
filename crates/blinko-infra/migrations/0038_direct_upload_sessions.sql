-- Credentials are server-only and pinned, following storage_profiles configuration storage.
CREATE TABLE direct_upload_sessions (
 id uuid PRIMARY KEY,
 -- Keep cleanup evidence after catalog deletion, just like file_operations.
 attachment_id integer NOT NULL UNIQUE,
 account_id bigint NOT NULL,
 profile_id text NOT NULL,
 profile_identity text NOT NULL,
 profile_snapshot jsonb NOT NULL,
 stage_key text NOT NULL UNIQUE,
 final_key text NOT NULL UNIQUE,
 expected_size bigint NOT NULL CHECK(expected_size>=0),
 content_type text NOT NULL,
 expires_at timestamptz NOT NULL,
 cleanup_after timestamptz NOT NULL,
 state text NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','publishing','completed','aborted','expired')),
 verified_sha256 text,
 cleanup_done boolean NOT NULL DEFAULT false,
 created_at timestamptz NOT NULL DEFAULT now(),
 updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX direct_upload_cleanup ON direct_upload_sessions(cleanup_after) WHERE NOT cleanup_done;
