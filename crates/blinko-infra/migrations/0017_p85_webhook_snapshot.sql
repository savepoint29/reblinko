-- New events freeze the destination and signing key as one private subscription snapshot.
ALTER TABLE webhook_deliveries ADD COLUMN signing_secret TEXT;
-- An old event's historical signing key cannot be reconstructed after rotation.
-- Quarantine it instead of sending an old destination a potentially new key.
UPDATE jobs SET state='dead', last_error='P8.5 upgrade: legacy webhook signing key unavailable', updated_at=now()
WHERE id IN (SELECT job_id FROM webhook_deliveries WHERE status IN ('pending','retrying'));
UPDATE webhook_deliveries SET status='permanent_failed',
    last_error='P8.5 upgrade: legacy webhook signing key unavailable', updated_at=now()
WHERE status IN ('pending','retrying');
