-- Searching a form's answers (words, an email address) from the answers list. The words are
-- kept beside the answers, so a search that walks the newest-first index checks each row
-- cheaply, and a rare word is found through the GIN index.
ALTER TABLE form_submission
    ADD COLUMN words tsvector GENERATED ALWAYS AS (to_tsvector('simple', answers)) STORED;
CREATE INDEX form_submission_words ON form_submission USING gin (words);
-- The answers list's "New" filter: the few unread, newest first, without walking the read ones.
CREATE INDEX form_submission_unread ON form_submission (form_id, created_at DESC, id DESC)
    WHERE read_at IS NULL;
