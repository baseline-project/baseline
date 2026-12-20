-- Bylines on the public edition (`snapshot`). Range 1020–1039.
--
-- A public database has no people. For listings that show who wrote a page, a snapshot carries
-- one row per person or agent credited on the site's live content: the id and the display name,
-- nothing else (no email, roles, sign-in or anything a person row holds). Empty on the
-- management side, where `person` and `agent` answer instead.
CREATE TABLE public_person (
    site_id  uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    id       uuid NOT NULL,
    name     text NOT NULL CHECK (length(btrim(name)) BETWEEN 1 AND 200),
    PRIMARY KEY (site_id, id)
);
