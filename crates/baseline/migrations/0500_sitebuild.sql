-- Site building (0500–0539): taxonomies and terms, menus, listings and the page frame.
-- Machine names are unique per site and never change; they appear in dependency keys
-- (menu:<name>, listing-def:<name>, frame:<name>) and in agent tool arguments.

-- Taxonomies (S07) and their terms (S08): a tree, ordered by weight among siblings.
CREATE TABLE vocabulary (
    id            uuid PRIMARY KEY,
    site_id       uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    machine_name  text NOT NULL CHECK (machine_name ~ '^[a-z][a-z0-9_]{0,63}$'),
    label         text NOT NULL CHECK (length(btrim(label)) BETWEEN 1 AND 80),
    description   text NOT NULL DEFAULT '',
    created_at    timestamptz NOT NULL DEFAULT now(),
    updated_at    timestamptz NOT NULL DEFAULT now(),
    UNIQUE (site_id, machine_name)
);

CREATE TABLE term (
    id             uuid PRIMARY KEY,
    vocabulary_id  uuid NOT NULL REFERENCES vocabulary (id) ON DELETE CASCADE,
    -- Deleting a term moves its children up a level (in Rust); the key only stops orphans.
    parent_id      uuid REFERENCES term (id) ON DELETE CASCADE,
    name           text NOT NULL CHECK (length(btrim(name)) BETWEEN 1 AND 120),
    weight         integer NOT NULL DEFAULT 0,
    created_at     timestamptz NOT NULL DEFAULT now(),
    updated_at     timestamptz NOT NULL DEFAULT now(),
    CHECK (parent_id IS DISTINCT FROM id)
);
CREATE INDEX term_tree ON term (vocabulary_id, parent_id, weight, name);
CREATE INDEX term_parent ON term (parent_id) WHERE parent_id IS NOT NULL;

-- Which live items carry which terms: from term reference fields on the item's published
-- revision. Kept by triggers on content_item (as media_usage is), so listings filter by term
-- with one index and S08 counts items without scanning content.
CREATE TABLE content_item_term (
    term_id       uuid NOT NULL REFERENCES term (id) ON DELETE CASCADE,
    item_id       uuid NOT NULL REFERENCES content_item (id) ON DELETE CASCADE,
    -- Copied from the item, so "how many live News carry this term" never reads content_item.
    type          text NOT NULL,
    published_at  timestamptz,
    PRIMARY KEY (term_id, item_id)
);
CREATE INDEX content_item_term_item ON content_item_term (item_id);
CREATE INDEX content_item_term_newest ON content_item_term (term_id, published_at DESC);
CREATE INDEX content_item_term_type ON content_item_term (term_id, type, item_id);

CREATE FUNCTION content_item_term_refs(p_items uuid[])
RETURNS TABLE (term_id uuid, item_id uuid, type text, published_at timestamptz)
LANGUAGE sql STABLE AS $$
    WITH vals AS (
        SELECT i.id AS item_id, i.type, i.published_at, r.field_values -> (f ->> 'name') AS v
          FROM content_item i
          JOIN content_revision r ON r.id = i.published_revision_id
          JOIN content_type ct ON ct.machine_name = i.type
          CROSS JOIN LATERAL jsonb_array_elements(ct.fields) f
         WHERE i.id = ANY (p_items) AND i.trashed_at IS NULL
           AND f ->> 'kind' = 'reference' AND f ->> 'target' = 'term'
    ),
    ids AS (
        SELECT vals.item_id, vals.type, vals.published_at, lower(x) AS id
          FROM vals
          CROSS JOIN LATERAL jsonb_array_elements_text(
              CASE jsonb_typeof(vals.v)
                  WHEN 'array' THEN vals.v
                  WHEN 'string' THEN jsonb_build_array(vals.v)
                  ELSE '[]'::jsonb
              END) x
    )
    SELECT DISTINCT t.id, ids.item_id, ids.type, ids.published_at
      FROM ids
      JOIN term t ON t.id = ids.id::uuid
     WHERE ids.id ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
$$;

CREATE TABLE content_item_term_dirty (
    item_id uuid NOT NULL
);

CREATE FUNCTION content_item_term_mark_ins() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO content_item_term_dirty (item_id) SELECT id FROM new_rows;
    RETURN NULL;
END $$;

CREATE FUNCTION content_item_term_mark_upd() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO content_item_term_dirty (item_id)
    SELECT n.id FROM new_rows n JOIN old_rows o ON o.id = n.id
     WHERE n.published_revision_id IS DISTINCT FROM o.published_revision_id
        OR n.published_at IS DISTINCT FROM o.published_at
        OR n.trashed_at IS DISTINCT FROM o.trashed_at
        OR n.type IS DISTINCT FROM o.type;
    RETURN NULL;
END $$;

CREATE TRIGGER content_item_term_ins AFTER INSERT ON content_item
    REFERENCING NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION content_item_term_mark_ins();
CREATE TRIGGER content_item_term_upd AFTER UPDATE ON content_item
    REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION content_item_term_mark_upd();

-- At commit, when the new revisions exist: recompute the marked items' terms.
CREATE FUNCTION content_item_term_sync() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    v_ids uuid[];
BEGIN
    WITH d AS (DELETE FROM content_item_term_dirty RETURNING item_id)
    SELECT array_agg(DISTINCT item_id) INTO v_ids FROM d;
    IF v_ids IS NULL THEN
        RETURN NULL;
    END IF;
    DELETE FROM content_item_term WHERE item_id = ANY (v_ids);
    INSERT INTO content_item_term (term_id, item_id, type, published_at)
    SELECT term_id, item_id, type, published_at FROM content_item_term_refs(v_ids)
    ON CONFLICT DO NOTHING;
    RETURN NULL;
END $$;

CREATE CONSTRAINT TRIGGER content_item_term_sync
    AFTER INSERT OR UPDATE OF published_revision_id, published_at, trashed_at, type ON content_item
    DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION content_item_term_sync();

-- Menus (S09, S10): links to pages (content items) or addresses, one level of nesting.
CREATE TABLE menu (
    id            uuid PRIMARY KEY,
    site_id       uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    machine_name  text NOT NULL CHECK (machine_name ~ '^[a-z][a-z0-9_]{0,63}$'),
    label         text NOT NULL CHECK (length(btrim(label)) BETWEEN 1 AND 80),
    description   text NOT NULL DEFAULT '',
    created_at    timestamptz NOT NULL DEFAULT now(),
    updated_at    timestamptz NOT NULL DEFAULT now(),
    updated_by    uuid,
    UNIQUE (site_id, machine_name)
);

CREATE TABLE menu_link (
    id         uuid PRIMARY KEY,
    menu_id    uuid NOT NULL REFERENCES menu (id) ON DELETE CASCADE,
    parent_id  uuid REFERENCES menu_link (id) ON DELETE CASCADE,
    label      text NOT NULL CHECK (length(btrim(label)) BETWEEN 1 AND 80),
    -- A page (followed when its address changes) or an address.
    item_id    uuid REFERENCES content_item (id) ON DELETE CASCADE,
    url        text,
    weight     integer NOT NULL DEFAULT 0,
    -- What the page's address and visibility were when menus last rendered, so a publish
    -- that changes neither leaves every page alone.
    seen_path  text,
    seen_live  boolean NOT NULL DEFAULT false,
    CHECK ((item_id IS NULL) <> (url IS NULL)),
    CHECK (parent_id IS DISTINCT FROM id)
);
CREATE INDEX menu_link_tree ON menu_link (menu_id, parent_id, weight);
CREATE INDEX menu_link_item ON menu_link (item_id) WHERE item_id IS NOT NULL;

-- Listings (S11, S12): saved queries over content (simple Drupal Views).
--   filters: {"status": "published"|"any", "terms": [uuid], "authors": [uuid],
--             "published_after": "YYYY-MM-DD", "published_before": "YYYY-MM-DD"}
--   fields:  ["title", "published", "summary", "type", "author", "updated", "f:<field>"]
CREATE TABLE listing (
    id            uuid PRIMARY KEY,
    site_id       uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    machine_name  text NOT NULL CHECK (machine_name ~ '^[a-z][a-z0-9_]{0,63}$'),
    label         text NOT NULL CHECK (length(btrim(label)) BETWEEN 1 AND 80),
    content_type  text REFERENCES content_type (machine_name) ON UPDATE CASCADE ON DELETE SET NULL,
    filters       jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(filters) = 'object'),
    sort          text NOT NULL DEFAULT 'newest'
                  CHECK (sort IN ('newest', 'oldest', 'title', 'title_desc', 'updated')),
    per_page      integer NOT NULL DEFAULT 10 CHECK (per_page BETWEEN 1 AND 100),
    fields        jsonb NOT NULL DEFAULT '["title"]' CHECK (jsonb_typeof(fields) = 'array'),
    created_at    timestamptz NOT NULL DEFAULT now(),
    updated_at    timestamptz NOT NULL DEFAULT now(),
    updated_by    uuid,
    UNIQUE (site_id, machine_name)
);

-- Listings sorted by title read the published revision's title.
CREATE INDEX content_item_live_by_type_title ON content_item (site_id, type, title)
    WHERE published_revision_id IS NOT NULL AND trashed_at IS NULL;
CREATE INDEX content_item_live_newest ON content_item (site_id, published_at DESC)
    WHERE published_revision_id IS NOT NULL AND trashed_at IS NULL;

-- The page frame (S13): what sits around every page of a template, by region.
CREATE TABLE page_frame (
    id             uuid PRIMARY KEY,
    site_id        uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    machine_name   text NOT NULL CHECK (machine_name ~ '^[a-z][a-z0-9_]{0,63}$'),
    label          text NOT NULL,
    -- Content types that use this frame; the default frame takes every other type.
    content_types  text[] NOT NULL DEFAULT '{}',
    is_default     boolean NOT NULL DEFAULT false,
    updated_at     timestamptz NOT NULL DEFAULT now(),
    UNIQUE (site_id, machine_name)
);
CREATE UNIQUE INDEX page_frame_one_default ON page_frame (site_id) WHERE is_default;

-- A region holds an ordered list of blocks: a menu, some text or a listing.
CREATE TABLE frame_block (
    id         uuid PRIMARY KEY,
    frame_id   uuid NOT NULL REFERENCES page_frame (id) ON DELETE CASCADE,
    region     text NOT NULL CHECK (region IN ('header', 'side', 'footer')),
    weight     integer NOT NULL DEFAULT 0,
    kind       text NOT NULL CHECK (kind IN ('menu', 'text', 'listing')),
    heading    text NOT NULL DEFAULT '',
    body       text NOT NULL DEFAULT '',                -- formatted text (content::html)
    menu_id    uuid REFERENCES menu (id) ON DELETE CASCADE,
    listing_id uuid REFERENCES listing (id) ON DELETE CASCADE,
    CHECK ((kind = 'menu') = (menu_id IS NOT NULL)),
    CHECK ((kind = 'listing') = (listing_id IS NOT NULL))
);
CREATE INDEX frame_block_region ON frame_block (frame_id, region, weight);
CREATE INDEX frame_block_menu ON frame_block (menu_id) WHERE menu_id IS NOT NULL;
CREATE INDEX frame_block_listing ON frame_block (listing_id) WHERE listing_id IS NOT NULL;

-- A fresh site starts with a main menu in the header, a footer menu, and the default frame.
CREATE FUNCTION sitebuild_defaults(p_site uuid) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    v_main uuid := gen_random_uuid();
    v_footer uuid := gen_random_uuid();
    v_frame uuid := gen_random_uuid();
BEGIN
    IF EXISTS (SELECT 1 FROM page_frame WHERE site_id = p_site) THEN
        RETURN;
    END IF;
    INSERT INTO menu (id, site_id, machine_name, label, description) VALUES
        (v_main, p_site, 'main', 'Main menu', 'The site''s main sections'),
        (v_footer, p_site, 'footer', 'Footer', 'Links at the foot of every page')
    ON CONFLICT DO NOTHING;
    SELECT id INTO v_main FROM menu WHERE site_id = p_site AND machine_name = 'main';
    SELECT id INTO v_footer FROM menu WHERE site_id = p_site AND machine_name = 'footer';
    INSERT INTO page_frame (id, site_id, machine_name, label, is_default)
    VALUES (v_frame, p_site, 'default', 'Default', true);
    INSERT INTO frame_block (id, frame_id, region, weight, kind, heading, menu_id) VALUES
        (gen_random_uuid(), v_frame, 'header', 0, 'menu', '', v_main),
        (gen_random_uuid(), v_frame, 'footer', 0, 'menu', '', v_footer);
END $$;

SELECT sitebuild_defaults(id) FROM site;

CREATE FUNCTION sitebuild_site_created() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM sitebuild_defaults(NEW.id);
    RETURN NULL;
END $$;
CREATE TRIGGER sitebuild_site_created AFTER INSERT ON site
    FOR EACH ROW EXECUTE FUNCTION sitebuild_site_created();

-- The Listing section shows a saved listing (by machine name). A content type and a number
-- still work, for sections saved before listings existed.
UPDATE section_type SET fields = '[
  {"name": "heading", "label": "Heading", "kind": "text", "max_length": 80},
  {"name": "listing", "label": "Listing", "kind": "text", "max_length": 64,
   "help": "Machine name of a saved listing (Structure, Listings), e.g. latest_news."},
  {"name": "content_type", "label": "Content type", "kind": "text", "max_length": 64,
   "help": "Without a listing: the machine name of a content type to list, newest first."},
  {"name": "limit", "label": "How many", "kind": "number", "min": 1, "max": 50, "decimals": 0, "default": 5}
]', description = 'A saved listing, or the newest pages of one type'
WHERE machine_name = 'listing';
