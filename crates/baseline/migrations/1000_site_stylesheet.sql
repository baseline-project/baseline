-- A site's own stylesheet and fonts. Owned by `theme::stylesheet`. Range 1000–1019.
--
-- The default public theme is raw HTML. A site that wants its own look keeps one stylesheet
-- and up to six woff2 fonts here; its public pages link them at /site-theme/<hash>/…, where
-- the hash is made from the stylesheet and every font, so an address never changes what it
-- holds and any change to the bundle makes new addresses.
--
-- In the database, not the media store: wherever the server runs it has them, and both tables
-- carry site_id, so a site's backup holds them and a restore puts them back (crate::backups).
CREATE TABLE site_stylesheet (
    site_id     uuid PRIMARY KEY REFERENCES site (id) ON DELETE CASCADE,
    -- 32 hex characters: the first half of a SHA-256 over the stylesheet and the fonts.
    hash        text NOT NULL CHECK (hash ~ '^[0-9a-f]{32}$'),
    css         text NOT NULL CHECK (octet_length(css) BETWEEN 1 AND 512000),
    -- Fonts the stylesheet marks to load early (`/* preload: fonts/Name.woff2 */`).
    preload     text[] NOT NULL DEFAULT '{}' CHECK (cardinality(preload) <= 2),
    updated_by  uuid,
    updated_at  timestamptz NOT NULL DEFAULT now()
);
-- Files are served by hash alone: an address does not say which site it is for.
CREATE INDEX site_stylesheet_hash ON site_stylesheet (hash);

CREATE TABLE site_stylesheet_font (
    site_id  uuid NOT NULL REFERENCES site_stylesheet (site_id) ON DELETE CASCADE,
    -- The file's name, as the stylesheet names it: url("fonts/<name>").
    name     text NOT NULL CHECK (name ~ '^[A-Za-z0-9][A-Za-z0-9._-]{0,57}\.woff2$'),
    bytes    bytea NOT NULL CHECK (octet_length(bytes) BETWEEN 4 AND 400000),
    PRIMARY KEY (site_id, name)
);
