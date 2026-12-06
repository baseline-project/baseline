-- Translation (T02, C13). Owned by `content::languages` and `content::translations`.
-- Range 0860–0879.
--
-- The original of a page is the content_item and its revisions, in the site's default
-- language. A translation is one row per item and language, with its own immutable revisions
-- that hold only the translated values; everything else comes from the original. Translations
-- move through the item's content type workflow like the original does
-- (`items::transition` with a language).

-- The site's languages. Exactly one is the default: its pages have no prefix (/about); the
-- others are under their code (/es/about). Codes never change once added.
CREATE TABLE site_language (
    site_id     uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    code        text NOT NULL CHECK (code ~ '^[a-z]{2,3}(-[A-Za-z0-9]{2,8})?$'),
    name        text NOT NULL CHECK (length(btrim(name)) BETWEEN 1 AND 60),   -- "Spanish"
    native_name text NOT NULL CHECK (length(btrim(native_name)) BETWEEN 1 AND 60), -- "Español"
    is_default  boolean NOT NULL DEFAULT false,
    -- Visitors can reach it. The default language is always live.
    live        boolean NOT NULL DEFAULT false,
    -- Other languages to show, in order, when a page has no translation in this one. The
    -- default language always ends the chain.
    fallback    text[] NOT NULL DEFAULT '{}',
    position    integer NOT NULL DEFAULT 0,
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (site_id, code),
    CHECK (NOT is_default OR live)
);
CREATE UNIQUE INDEX site_language_one_default ON site_language (site_id) WHERE is_default;

-- Every site starts with English as its default; a new site gets it too.
INSERT INTO site_language (site_id, code, name, native_name, is_default, live)
SELECT id, 'en', 'English', 'English', true, true FROM site
ON CONFLICT DO NOTHING;

CREATE FUNCTION site_language_for_new_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO site_language (site_id, code, name, native_name, is_default, live)
    VALUES (NEW.id, 'en', 'English', 'English', true, true) ON CONFLICT DO NOTHING;
    RETURN NULL;
END $$;
CREATE TRIGGER site_language_for_new_site AFTER INSERT ON site
    FOR EACH ROW EXECUTE FUNCTION site_language_for_new_site();

-- One translation of an item. Status and state work as on content_item: the shape of its
-- named state in the item's type's workflow.
CREATE TABLE content_translation (
    item_id                uuid NOT NULL REFERENCES content_item (id) ON DELETE CASCADE,
    lang                   text NOT NULL,
    site_id                uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    status                 text NOT NULL DEFAULT 'draft'
                           CHECK (status IN ('draft', 'in_review', 'scheduled', 'published', 'archived')),
    state_id               uuid REFERENCES workflow_state (id) ON DELETE SET NULL,
    title                  text NOT NULL DEFAULT '',
    latest_revision_id     uuid NOT NULL,
    published_revision_id  uuid,
    published_at           timestamptz,
    revision_count         integer NOT NULL DEFAULT 0,
    created_by             uuid NOT NULL,
    updated_by             uuid NOT NULL,
    created_at             timestamptz NOT NULL DEFAULT now(),
    updated_at             timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (item_id, lang),
    FOREIGN KEY (site_id, lang) REFERENCES site_language (site_id, code) ON DELETE CASCADE,
    CHECK (status <> 'published' OR published_revision_id = latest_revision_id),
    CHECK (status <> 'scheduled')
);
-- T02 "412 of 1,284 pages" and the public lookup by language.
CREATE INDEX content_translation_lang ON content_translation (site_id, lang);
CREATE INDEX content_translation_live ON content_translation (item_id)
    WHERE published_revision_id IS NOT NULL;

CREATE TABLE content_translation_revision (
    id                  uuid PRIMARY KEY,
    item_id             uuid NOT NULL,
    lang                text NOT NULL,
    number              integer NOT NULL CHECK (number > 0),
    title               text NOT NULL DEFAULT '',
    -- Only the translated item fields: {"title": "...", "summary": "<p>...</p>"}.
    field_values        jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(field_values) = 'object'),
    -- Only the translated section fields, by section id: {"<uuid>": {"body": "..."}}.
    sections            jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(sections) = 'object'),
    -- The original's revision this was translated from: what "changed in the original" is
    -- measured against.
    source_revision_id  uuid NOT NULL REFERENCES content_revision (id) ON DELETE CASCADE,
    -- Per part ("field:title", "section:<uuid>"): a fingerprint of the original's words that
    -- part was translated from. A different fingerprint now: the original changed since.
    source              jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(source) = 'object'),
    author_id           uuid NOT NULL,
    credited_ids        uuid[] NOT NULL DEFAULT '{}',
    message             text NOT NULL DEFAULT '',
    created_at          timestamptz NOT NULL DEFAULT now(),
    UNIQUE (item_id, lang, number),
    FOREIGN KEY (item_id, lang) REFERENCES content_translation (item_id, lang)
        ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED
);

ALTER TABLE content_translation
    ADD CONSTRAINT content_translation_latest_fk FOREIGN KEY (latest_revision_id)
        REFERENCES content_translation_revision (id) DEFERRABLE INITIALLY DEFERRED,
    ADD CONSTRAINT content_translation_published_fk FOREIGN KEY (published_revision_id)
        REFERENCES content_translation_revision (id) DEFERRABLE INITIALLY DEFERRED;

CREATE TRIGGER content_translation_revision_no_update BEFORE UPDATE ON content_translation_revision
    FOR EACH ROW EXECUTE FUNCTION content_revision_immutable();

-- As on content_item: a status change that names no state lands in the first of its shape.
CREATE TRIGGER content_translation_state_follows_status BEFORE UPDATE OF status ON content_translation
    FOR EACH ROW EXECUTE FUNCTION content_item_state_follows_status();

-- A suggested translation of one part of a page (a field, or a section), usually from an
-- agent. Accepting saves a translation revision with it; the suggester is credited.
CREATE TABLE translation_suggestion (
    id                     uuid PRIMARY KEY,
    item_id                uuid NOT NULL,
    lang                   text NOT NULL,
    site_id                uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    -- `field:<name>` or `section:<uuid>`.
    unit                   text NOT NULL CHECK (unit ~ '^(field|section):'),
    proposed_values        jsonb NOT NULL CHECK (jsonb_typeof(proposed_values) = 'object'),
    -- The original's revision it was translated from.
    source_revision_id     uuid NOT NULL REFERENCES content_revision (id) ON DELETE CASCADE,
    note                   text NOT NULL DEFAULT '',
    suggested_by           uuid NOT NULL,
    created_at             timestamptz NOT NULL DEFAULT now(),
    status                 text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'accepted', 'dismissed')),
    decided_by             uuid,
    decided_at             timestamptz,
    dismiss_reason         text,
    FOREIGN KEY (item_id) REFERENCES content_item (id) ON DELETE CASCADE,
    FOREIGN KEY (site_id, lang) REFERENCES site_language (site_id, code) ON DELETE CASCADE,
    CHECK ((status = 'pending') = (decided_by IS NULL)),
    CHECK (status <> 'dismissed' OR dismiss_reason IS NOT NULL)
);
CREATE INDEX translation_suggestion_pending ON translation_suggestion (item_id, lang, created_at)
    WHERE status = 'pending';

-- "Suggest a translation" (C13): a person asks agents for a translation. Agents list the open
-- requests and answer with suggestions.
CREATE TABLE translation_request (
    item_id       uuid NOT NULL REFERENCES content_item (id) ON DELETE CASCADE,
    lang          text NOT NULL,
    site_id       uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    requested_by  uuid NOT NULL,
    requested_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (item_id, lang),
    FOREIGN KEY (site_id, lang) REFERENCES site_language (site_id, code) ON DELETE CASCADE
);
CREATE INDEX translation_request_open ON translation_request (site_id, requested_at);

-- Stored public pages carry their language: '' for the default language's own address,
-- else the code of the address's prefix (/es/about).
ALTER TABLE rendered_page ADD COLUMN lang text NOT NULL DEFAULT '';
