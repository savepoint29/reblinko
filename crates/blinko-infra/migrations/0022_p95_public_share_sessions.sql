ALTER TABLE "notes" ADD COLUMN "shareGeneration" BIGINT NOT NULL DEFAULT 0;
CREATE TABLE "publicShareSession" (
 "ticket" UUID PRIMARY KEY,
 "noteId" INTEGER NOT NULL REFERENCES "notes"("id") ON DELETE CASCADE,
 "generation" BIGINT NOT NULL,
 "expiresAt" TIMESTAMPTZ NOT NULL
);
CREATE INDEX "publicShareSession_note" ON "publicShareSession" ("noteId");
CREATE INDEX "publicShareSession_expiry" ON "publicShareSession" ("expiresAt");
CREATE FUNCTION bump_public_share_generation() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF ROW(NEW."isShare",NEW."isRecycle",NEW."sharePassword",NEW."shareEncryptedUrl",NEW."shareExpiryDate") IS DISTINCT FROM ROW(OLD."isShare",OLD."isRecycle",OLD."sharePassword",OLD."shareEncryptedUrl",OLD."shareExpiryDate") THEN
  NEW."shareGeneration" := OLD."shareGeneration" + 1;
  DELETE FROM "publicShareSession" WHERE "noteId"=OLD."id";
 END IF;
 RETURN NEW;
END;
$$;
CREATE TRIGGER public_share_generation BEFORE UPDATE ON "notes" FOR EACH ROW EXECUTE FUNCTION bump_public_share_generation();
