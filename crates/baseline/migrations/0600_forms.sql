-- Forms (0600–0619): a simple Drupal Webform. See crate::forms.
--
-- A form is a list of questions (jsonb, see forms::Question), a confirmation message and where
-- answers go: kept here (form_submission), emailed (a job per submission), or both. The Form
-- section shows one on a public page by machine name.

CREATE TABLE form (
    id                 uuid PRIMARY KEY,
    site_id            uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    machine_name       text NOT NULL,
    label              text NOT NULL,
    status             text NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'published')),
    questions          jsonb NOT NULL DEFAULT '[]',
    confirmation       text NOT NULL DEFAULT '',
    submit_label       text NOT NULL DEFAULT 'Send',
    email_to           text[] NOT NULL DEFAULT '{}',
    store              boolean NOT NULL DEFAULT true,
    -- NULL: as Settings › Privacy and retention says. Never longer than that.
    keep_days          integer CHECK (keep_days IS NULL OR keep_days > 0),
    spam_check         boolean NOT NULL DEFAULT true,
    -- Kept by the statement triggers below, so S15 never counts 50,000 rows.
    submission_count   bigint NOT NULL DEFAULT 0,
    unread_count       bigint NOT NULL DEFAULT 0,
    last_submission_at timestamptz,
    created_at         timestamptz NOT NULL DEFAULT now(),
    updated_at         timestamptz NOT NULL DEFAULT now(),
    updated_by         uuid,
    UNIQUE (site_id, machine_name)
);

-- One sent form. Ids are uuid v7, so they sort by time.
CREATE TABLE form_submission (
    id         uuid PRIMARY KEY,
    form_id    uuid NOT NULL REFERENCES form (id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    -- {question id: "text" | ["a", "b"] | {"key", "name", "size", "type"} for a file}
    answers    jsonb NOT NULL DEFAULT '{}',
    -- Media store keys of uploaded files, deleted with the submission.
    file_keys  text[] NOT NULL DEFAULT '{}',
    -- The page it was sent from.
    page_path  text NOT NULL DEFAULT '',
    read_at    timestamptz,
    read_by    uuid
);
-- The submissions list (newest first, keyset paging) and the CSV export.
CREATE INDEX form_submission_newest ON form_submission (form_id, created_at DESC, id DESC);
-- Retention: oldest first across every form.
CREATE INDEX form_submission_age ON form_submission (created_at);

CREATE FUNCTION form_submission_counts_ins() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE form f SET submission_count = f.submission_count + n.total,
                      unread_count = f.unread_count + n.unread,
                      last_submission_at = greatest(f.last_submission_at, n.latest)
      FROM (SELECT form_id, count(*) AS total, count(*) FILTER (WHERE read_at IS NULL) AS unread,
                   max(created_at) AS latest
              FROM new_rows GROUP BY form_id) n
     WHERE f.id = n.form_id;
    RETURN NULL;
END $$;

CREATE FUNCTION form_submission_counts_del() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE form f SET submission_count = greatest(f.submission_count - o.total, 0),
                      unread_count = greatest(f.unread_count - o.unread, 0)
      FROM (SELECT form_id, count(*) AS total, count(*) FILTER (WHERE read_at IS NULL) AS unread
              FROM old_rows GROUP BY form_id) o
     WHERE f.id = o.form_id;
    RETURN NULL;
END $$;

CREATE FUNCTION form_submission_counts_upd() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE form f SET unread_count = greatest(f.unread_count + d.delta, 0)
      FROM (SELECT n.form_id,
                   sum((n.read_at IS NULL)::int - (o.read_at IS NULL)::int) AS delta
              FROM new_rows n JOIN old_rows o ON o.id = n.id
             GROUP BY n.form_id) d
     WHERE f.id = d.form_id AND d.delta <> 0;
    RETURN NULL;
END $$;

CREATE TRIGGER form_submission_counts_ins AFTER INSERT ON form_submission
    REFERENCING NEW TABLE AS new_rows FOR EACH STATEMENT
    EXECUTE FUNCTION form_submission_counts_ins();
CREATE TRIGGER form_submission_counts_del AFTER DELETE ON form_submission
    REFERENCING OLD TABLE AS old_rows FOR EACH STATEMENT
    EXECUTE FUNCTION form_submission_counts_del();
CREATE TRIGGER form_submission_counts_upd AFTER UPDATE ON form_submission
    REFERENCING NEW TABLE AS new_rows OLD TABLE AS old_rows FOR EACH STATEMENT
    EXECUTE FUNCTION form_submission_counts_upd();

-- The key that signs the spam and CSRF token in every public form (forms::token). Made here,
-- once per install; it never leaves the database and the server.
CREATE TABLE form_secret (
    id  boolean PRIMARY KEY DEFAULT true CHECK (id),
    key bytea NOT NULL CHECK (length(key) = 32)
);
INSERT INTO form_secret (key)
VALUES (decode(replace(gen_random_uuid()::text || gen_random_uuid()::text, '-', ''), 'hex'));

-- The Form section shows a form on a page.
INSERT INTO section_type (machine_name, label, description, icon, allowed_everywhere, built_in, fields)
VALUES ('form', 'Form', 'Questions visitors answer and send', 'clipboard-list', true, true, '[
  {"name": "heading", "label": "Heading", "kind": "text", "max_length": 80,
   "help": "Shown above the form. Leave empty to use the form''s name."},
  {"name": "form", "label": "Form", "kind": "text", "required": true, "max_length": 64,
   "help": "Machine name of a form (Structure, Forms), e.g. report_a_pothole."}
]')
ON CONFLICT (machine_name) DO NOTHING;

-- Who may build forms and read what people send.
UPDATE role SET permissions =
    (SELECT array_agg(DISTINCT p ORDER BY p)
       FROM unnest(permissions || '{forms.change,forms.submissions.view}'::text[]) AS p)
 WHERE slug = 'publisher';
