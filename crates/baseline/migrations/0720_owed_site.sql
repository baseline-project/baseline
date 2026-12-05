-- Owed before release: the alert bar, editable email templates, "Unpublish on", the title for
-- search and the sharing image (C10).

-- The alert bar: one site-wide notice at the top of every public page, shown between its start
-- and end (either may be open). Kept by crate::theme::alert.
CREATE TABLE site_alert (
    site_id     uuid PRIMARY KEY REFERENCES site (id) ON DELETE CASCADE,
    message     text NOT NULL CHECK (length(btrim(message)) BETWEEN 1 AND 300),
    link_url    text NOT NULL DEFAULT '',
    link_text   text NOT NULL DEFAULT '',
    severity    text NOT NULL CHECK (severity IN ('info', 'urgent')),
    starts_at   timestamptz,
    ends_at     timestamptz,
    updated_by  uuid,
    updated_at  timestamptz NOT NULL DEFAULT now(),
    CHECK (starts_at IS NULL OR ends_at IS NULL OR ends_at > starts_at)
);

-- Email templates as editors changed them (T07). No row: Baseline's own words.
CREATE TABLE email_template (
    name        text PRIMARY KEY CHECK (name IN ('invitation', 'reset', 'form')),
    subject     text NOT NULL CHECK (length(btrim(subject)) BETWEEN 1 AND 200),
    body        text NOT NULL CHECK (length(btrim(body)) BETWEEN 1 AND 5000),
    updated_by  uuid,
    updated_at  timestamptz NOT NULL DEFAULT now()
);

-- C10: when a live page comes off the site (a job runs at that time), the <title> search
-- engines show, and the picture shown when the page is shared.
ALTER TABLE content_item
    ADD COLUMN unpublish_at  timestamptz,
    ADD COLUMN unpublish_by  uuid,
    ADD COLUMN search_title  text NOT NULL DEFAULT '' CHECK (length(search_title) <= 60),
    ADD COLUMN share_image   uuid REFERENCES media (id) ON DELETE SET NULL;
CREATE INDEX content_item_unpublish_at ON content_item (unpublish_at) WHERE unpublish_at IS NOT NULL;
