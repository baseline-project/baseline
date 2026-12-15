-- The page for an address with nothing at it (404), in the site's own frame. Owned by
-- `content::render`.
--
-- Drawn once per site and language and kept here, so every address that leads nowhere is
-- answered from one row: a visitor or a robot trying random addresses adds nothing. Like a
-- stored page (rendered_page) it records what it was drawn from, and a change to any of that
-- drops it; it is drawn again on the next miss.
CREATE TABLE not_found_page (
    site_id      uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    -- A live language's code for addresses under it (/es/…), '' for the default language.
    lang         text NOT NULL,
    html         text NOT NULL,
    dependencies text[] NOT NULL DEFAULT '{}',
    rendered_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (site_id, lang)
);
CREATE INDEX not_found_page_deps ON not_found_page USING gin (dependencies);
