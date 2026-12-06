-- Serialize note mutations with generation creation/promotion before row locks.
-- Otherwise an INSERT begun before rebuild creation could commit after its
-- scan_max_id snapshot and never enqueue work for the new generation.
CREATE FUNCTION rag_note_generation_barrier() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 PERFORM id FROM rag_settings WHERE id=1 FOR SHARE;
 RETURN NULL;
END $$;
CREATE TRIGGER rag_generation_barrier BEFORE INSERT OR UPDATE OR DELETE ON notes
 FOR EACH STATEMENT EXECUTE FUNCTION rag_note_generation_barrier();
