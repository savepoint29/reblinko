-- Destinations are immutable under normal admin configuration. Credentials are
-- server-side only; generic config readers never query these tables.
CREATE TABLE storage_profiles (
    id text PRIMARY KEY,
    identity text NOT NULL,
    config jsonb NOT NULL,
    CHECK (id ~ '^[A-Za-z0-9_-]{1,64}$')
);
CREATE TABLE storage_upload_default (
    id integer PRIMARY KEY CHECK (id = 1),
    profile text REFERENCES storage_profiles(id)
);
INSERT INTO storage_upload_default(id,profile) VALUES(1,NULL);
