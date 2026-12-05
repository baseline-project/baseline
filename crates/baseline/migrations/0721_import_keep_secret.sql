-- Drupal import: the sign-in is kept only when the person ticks "Keep this sign-in for
-- importing again" (Matt, 2026-12-05). Otherwise the password or token is stored, encrypted,
-- for the run it was entered for, and wiped when that run ends (done, failed or stopped).
-- Sources saved before this kept theirs, as people were told then.
ALTER TABLE import_source ADD COLUMN keep_secret boolean NOT NULL DEFAULT false;
UPDATE import_source SET keep_secret = true WHERE secret_enc IS NOT NULL;

-- A source that signs in may now have no secret stored (wiped, waiting to be asked again).
ALTER TABLE import_source DROP CONSTRAINT import_source_check;
ALTER TABLE import_source ADD CONSTRAINT import_source_secret_needs_auth
    CHECK (auth_kind <> 'none' OR secret_enc IS NULL);

CREATE FUNCTION import_run_wipe_secret() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.status IN ('done', 'failed', 'cancelled') AND OLD.status IN ('queued', 'running') THEN
        UPDATE import_source SET secret_enc = NULL, updated_at = now()
         WHERE id = NEW.source_id AND NOT keep_secret AND secret_enc IS NOT NULL;
    END IF;
    RETURN NULL;
END $$;

CREATE TRIGGER import_run_wipe_secret AFTER UPDATE OF status ON import_run
    FOR EACH ROW EXECUTE FUNCTION import_run_wipe_secret();
