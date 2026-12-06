-- Normalize legacy roots and merge duplicates without losing note associations.
-- Run under the migration transaction; stop old writers before upgrading.
LOCK TABLE tag, "tagsToNote" IN ACCESS EXCLUSIVE MODE;
UPDATE tag SET parent=0 WHERE parent IS NULL;
ALTER TABLE tag ALTER COLUMN parent SET DEFAULT 0;
ALTER TABLE tag ALTER COLUMN parent SET NOT NULL;
CREATE TABLE tag_merge_history (
    old_tag_id INTEGER PRIMARY KEY,
    canonical_tag_id INTEGER NOT NULL,
    account_id INTEGER,
    merged_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TEMP TABLE p85_tag_merge (old_id INTEGER PRIMARY KEY, canonical_id INTEGER NOT NULL) ON COMMIT DROP;
DO $$
BEGIN
  LOOP
    TRUNCATE p85_tag_merge;
    INSERT INTO p85_tag_merge
      SELECT id,canonical_id FROM (
        SELECT id,min(id) OVER(PARTITION BY COALESCE("accountId",0),parent,name) AS canonical_id FROM tag
      ) grouped WHERE id<>canonical_id;
    EXIT WHEN NOT FOUND;
    INSERT INTO tag_merge_history(old_tag_id,canonical_tag_id,account_id)
      SELECT m.old_id,m.canonical_id,t."accountId" FROM p85_tag_merge m JOIN tag t ON t.id=m.old_id
      ON CONFLICT(old_tag_id) DO UPDATE SET canonical_tag_id=EXCLUDED.canonical_tag_id;
    UPDATE tag_merge_history h SET canonical_tag_id=m.canonical_id FROM p85_tag_merge m WHERE h.canonical_tag_id=m.old_id;
    -- Prefer the first nonempty icon if the canonical tag has no icon.
    UPDATE tag c SET icon=(SELECT d.icon FROM tag d JOIN p85_tag_merge m ON d.id=m.old_id WHERE m.canonical_id=c.id AND d.icon<>'' ORDER BY d.id LIMIT 1)
      WHERE c.icon='' AND EXISTS(SELECT 1 FROM tag d JOIN p85_tag_merge m ON d.id=m.old_id WHERE m.canonical_id=c.id AND d.icon<>'');
    INSERT INTO "tagsToNote"("noteId","tagId") SELECT r."noteId",m.canonical_id FROM "tagsToNote" r JOIN p85_tag_merge m ON r."tagId"=m.old_id ON CONFLICT("noteId","tagId") DO NOTHING;
    UPDATE tag c SET parent=m.canonical_id FROM p85_tag_merge m WHERE c.parent=m.old_id;
    DELETE FROM "tagsToNote" r USING p85_tag_merge m WHERE r."tagId"=m.old_id;
    DELETE FROM tag t USING p85_tag_merge m WHERE t.id=m.old_id;
  END LOOP;
END $$;
CREATE UNIQUE INDEX tag_owner_parent_name_key ON tag(COALESCE("accountId",0),parent,name);
