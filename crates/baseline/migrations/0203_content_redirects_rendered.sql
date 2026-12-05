-- Redirects (S14). Paths are normalised in Rust (content::path) before they get here.
CREATE TABLE redirect (
    id           uuid PRIMARY KEY,
    site_id      uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    from_path    text NOT NULL CHECK (from_path ~ '^/[a-z0-9/._-]*$'),
    to_path      text NOT NULL CHECK (length(to_path) > 0),
    status_code  smallint NOT NULL DEFAULT 301 CHECK (status_code IN (301, 302)),
    item_id      uuid REFERENCES content_item (id) ON DELETE CASCADE,  -- set when made by a path change
    created_by   uuid NOT NULL,
    created_at   timestamptz NOT NULL DEFAULT now(),
    hits         bigint NOT NULL DEFAULT 0,
    last_hit_at  timestamptz,
    CHECK (from_path <> to_path)
);
CREATE UNIQUE INDEX redirect_from ON redirect (site_id, from_path);
CREATE INDEX redirect_to ON redirect (site_id, to_path);
CREATE INDEX redirect_item ON redirect (item_id) WHERE item_id IS NOT NULL;

-- Rendered public pages. A public GET is one primary-key lookup on (site_id, path).
CREATE TABLE rendered_page (
    site_id      uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    path         text NOT NULL,
    item_id      uuid NOT NULL REFERENCES content_item (id) ON DELETE CASCADE,
    revision_id  uuid NOT NULL,
    html         text NOT NULL,
    etag         text NOT NULL,
    rendered_at  timestamptz NOT NULL DEFAULT now(),
    -- What the page was built from: item:<uuid>, listing:<type>, menu:<id>, type:<name>,
    -- section_type:<name>. A change to any of these deletes the page; it is rebuilt on the
    -- next request or the next publish.
    dependencies text[] NOT NULL DEFAULT '{}',
    PRIMARY KEY (site_id, path)
);
CREATE INDEX rendered_page_deps ON rendered_page USING gin (dependencies);
CREATE INDEX rendered_page_item ON rendered_page (item_id);
