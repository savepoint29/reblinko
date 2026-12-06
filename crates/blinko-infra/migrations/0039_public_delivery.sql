-- Separate explicit opt-in from legacy attachment sharing flags.
ALTER TABLE attachments ADD COLUMN "publicDeliveryEnabled" BOOLEAN NOT NULL DEFAULT false;
