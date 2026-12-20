-- Signed one-way snapshots for the public edition (docs/public-edition-snapshots.md). Owned by
-- `snapshot`. Range 1020–1039.
--
-- Management side: every change visitors can see (a publish, an unpublish, a delete, and any
-- change to what public pages read: menus, taxonomy, redirects, settings, the stylesheet, media)
-- bumps the site's publish sequence and logs the item or row and what happened to it.
-- `baseline snapshot export --since <seq>` builds a delta from the log.
--
-- Public side: which snapshot the database holds (`snapshot_state`) and the hash of every row it
-- holds (`snapshot_row`), so `snapshot verify` can say exactly what drifted.
--
-- The log is kept by triggers, so every way content changes (the editor, the API, agents, the
-- scheduler, workflows, translations, imports, the demo loader) is covered without that code
-- knowing about snapshots. A snapshot import sets `baseline.snapshot_import` for its
-- transaction, and nothing it writes is logged.

CREATE TABLE publish_sequence (
    site_id  uuid PRIMARY KEY REFERENCES site (id) ON DELETE CASCADE,
    seq      bigint NOT NULL DEFAULT 0
);

CREATE TABLE publish_log (
    site_id  uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    seq      bigint NOT NULL,
    -- 'item', 'translation' (ref <item>/<lang>), 'snapshot' (an export), or the table a row
    -- changed in ('menu_link', 'redirect', 'site_setting', ...).
    kind     text NOT NULL,
    ref      text NOT NULL,
    action   text NOT NULL CHECK (action IN ('publish', 'unpublish', 'delete', 'change', 'snapshot')),
    at       timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (site_id, seq)
);

-- Logs one change per element, each with its own sequence number. The row lock on
-- publish_sequence holds until commit, so sequence order is commit order.
CREATE FUNCTION publish_log_add(p_sites uuid[], p_kinds text[], p_refs text[], p_actions text[])
RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    IF current_setting('baseline.snapshot_import', true) = 'on' OR p_sites IS NULL
       OR cardinality(p_sites) = 0 THEN
        RETURN;
    END IF;
    WITH ch AS (
        SELECT u.site_id, u.kind, u.ref, u.action,
               row_number() OVER (PARTITION BY u.site_id ORDER BY u.ord) AS n
          FROM unnest(p_sites, p_kinds, p_refs, p_actions) WITH ORDINALITY
               AS u(site_id, kind, ref, action, ord)
         WHERE u.site_id IS NOT NULL AND EXISTS (SELECT 1 FROM site s WHERE s.id = u.site_id)
    ),
    cnt AS (SELECT site_id, count(*) AS c FROM ch GROUP BY site_id),
    bump AS (
        INSERT INTO publish_sequence AS s (site_id, seq)
        SELECT site_id, c FROM cnt
        ON CONFLICT (site_id) DO UPDATE SET seq = s.seq + excluded.seq
        RETURNING s.site_id, s.seq
    )
    INSERT INTO publish_log (site_id, seq, kind, ref, action)
    SELECT ch.site_id, bump.seq - cnt.c + ch.n, ch.kind, ch.ref, ch.action
      FROM ch JOIN cnt USING (site_id) JOIN bump USING (site_id);
END $$;

-- ---- Content items ----------------------------------------------------------------------------
-- Live: a published revision and not in the trash. Logged: going live, a new live revision,
-- coming off the site (unpublish, archive, the trash, "Unpublish on"), every delete for good,
-- and a live item's address, type, search title or sharing image changing.

CREATE FUNCTION publish_log_item_ins() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM publish_log_add(array_agg(site_id), array_agg('item'::text), array_agg(id::text),
                            array_agg('publish'::text))
       FROM new_rows WHERE published_revision_id IS NOT NULL AND trashed_at IS NULL;
    RETURN NULL;
END $$;

CREATE FUNCTION publish_log_item_upd() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM publish_log_add(array_agg(site_id), array_agg('item'::text), array_agg(id::text), array_agg(action))
      FROM (
        SELECT n.site_id, n.id,
               CASE WHEN NOT n_live THEN 'unpublish'
                    WHEN NOT o_live OR n.published_revision_id IS DISTINCT FROM o.published_revision_id
                         THEN 'publish'
                    ELSE 'change' END AS action
          FROM new_rows n JOIN old_rows o ON o.id = n.id,
               LATERAL (SELECT n.published_revision_id IS NOT NULL AND n.trashed_at IS NULL AS n_live,
                               o.published_revision_id IS NOT NULL AND o.trashed_at IS NULL AS o_live) l
         WHERE (o_live OR n_live)
           AND (o_live IS DISTINCT FROM n_live
                OR n.published_revision_id IS DISTINCT FROM o.published_revision_id
                OR n.published_at IS DISTINCT FROM o.published_at
                OR n.path IS DISTINCT FROM o.path
                OR n.type IS DISTINCT FROM o.type
                OR n.search_title IS DISTINCT FROM o.search_title
                OR n.share_image IS DISTINCT FROM o.share_image
                OR n.created_by IS DISTINCT FROM o.created_by
                OR n.site_id IS DISTINCT FROM o.site_id)
      ) x;
    RETURN NULL;
END $$;

CREATE FUNCTION publish_log_item_del() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM publish_log_add(array_agg(site_id), array_agg('item'::text), array_agg(id::text),
                            array_agg('delete'::text))
       FROM old_rows;
    RETURN NULL;
END $$;

CREATE TRIGGER publish_log_item_ins AFTER INSERT ON content_item
    REFERENCING NEW TABLE AS new_rows FOR EACH STATEMENT EXECUTE FUNCTION publish_log_item_ins();
CREATE TRIGGER publish_log_item_upd AFTER UPDATE ON content_item
    REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION publish_log_item_upd();
CREATE TRIGGER publish_log_item_del AFTER DELETE ON content_item
    REFERENCING OLD TABLE AS old_rows FOR EACH STATEMENT EXECUTE FUNCTION publish_log_item_del();

-- ---- Translations -----------------------------------------------------------------------------

CREATE FUNCTION publish_log_translation_ins() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM publish_log_add(array_agg(site_id), array_agg('translation'::text),
                            array_agg(item_id::text || '/' || lang), array_agg('publish'::text))
       FROM new_rows WHERE published_revision_id IS NOT NULL;
    RETURN NULL;
END $$;

CREATE FUNCTION publish_log_translation_upd() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM publish_log_add(array_agg(n.site_id), array_agg('translation'::text),
                            array_agg(n.item_id::text || '/' || n.lang),
                            array_agg(CASE WHEN n.published_revision_id IS NULL THEN 'unpublish'
                                           ELSE 'publish' END))
       FROM new_rows n JOIN old_rows o ON o.item_id = n.item_id AND o.lang = n.lang
      WHERE n.published_revision_id IS DISTINCT FROM o.published_revision_id
         OR (n.published_revision_id IS NOT NULL AND n.published_at IS DISTINCT FROM o.published_at);
    RETURN NULL;
END $$;

CREATE FUNCTION publish_log_translation_del() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM publish_log_add(array_agg(site_id), array_agg('translation'::text),
                            array_agg(item_id::text || '/' || lang), array_agg('delete'::text))
       FROM old_rows WHERE published_revision_id IS NOT NULL;
    RETURN NULL;
END $$;

CREATE TRIGGER publish_log_translation_ins AFTER INSERT ON content_translation
    REFERENCING NEW TABLE AS new_rows FOR EACH STATEMENT EXECUTE FUNCTION publish_log_translation_ins();
CREATE TRIGGER publish_log_translation_upd AFTER UPDATE ON content_translation
    REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION publish_log_translation_upd();
CREATE TRIGGER publish_log_translation_del AFTER DELETE ON content_translation
    REFERENCING OLD TABLE AS old_rows FOR EACH STATEMENT EXECUTE FUNCTION publish_log_translation_del();

-- ---- Everything else public pages read --------------------------------------------------------
-- One row trigger for every table: the row's site (directly, or through its parent), and a key
-- for the log. Tables every site shares (section types, image sizes, crops) log on every site.

CREATE FUNCTION publish_log_row() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    v jsonb := to_jsonb(CASE WHEN TG_OP = 'DELETE' THEN OLD ELSE NEW END);
    v_site uuid;
    v_sites uuid[];
    v_ref text;
BEGIN
    IF current_setting('baseline.snapshot_import', true) = 'on' THEN
        RETURN NULL;
    END IF;
    IF TG_TABLE_NAME = 'site_setting'
       AND v ->> 'key' NOT IN ('basics', 'text_formats', 'search', 'cache', 'extensions', 'translation') THEN
        RETURN NULL;
    END IF;
    v_site := CASE TG_TABLE_NAME
        WHEN 'site' THEN (v ->> 'id')::uuid
        WHEN 'menu_link' THEN (SELECT site_id FROM menu WHERE id = (v ->> 'menu_id')::uuid)
        WHEN 'term' THEN (SELECT site_id FROM vocabulary WHERE id = (v ->> 'vocabulary_id')::uuid)
        WHEN 'frame_block' THEN (SELECT site_id FROM page_frame WHERE id = (v ->> 'frame_id')::uuid)
        WHEN 'search_pin' THEN (SELECT site_id FROM content_item WHERE id = (v ->> 'item_id')::uuid)
        ELSE (v ->> 'site_id')::uuid
    END;
    IF TG_TABLE_NAME IN ('section_type', 'media_image_size', 'media_crop_style') THEN
        SELECT array_agg(id) INTO v_sites FROM site;
    ELSE
        v_sites := ARRAY[v_site];
    END IF;
    v_ref := coalesce(v ->> 'id', v ->> 'link_id', v ->> 'machine_name', v ->> 'key',
                      v ->> 'code', v ->> 'host', v ->> 'name', v ->> 'site_id', '');
    IF TG_TABLE_NAME = 'content_type_section_type' THEN
        v_ref := (v ->> 'content_type') || '/' || (v ->> 'section_type');
    END IF;
    PERFORM publish_log_add(v_sites,
                            array_fill(TG_TABLE_NAME::text, ARRAY[cardinality(v_sites)]),
                            array_fill(v_ref, ARRAY[cardinality(v_sites)]),
                            array_fill(CASE WHEN TG_OP = 'DELETE' THEN 'delete' ELSE 'change' END,
                                       ARRAY[cardinality(v_sites)]));
    RETURN NULL;
END $$;

-- Changes only: a redirect's hit counter, a menu link's memory of what it last drew and a
-- file's usage count are not visible changes.
CREATE TRIGGER publish_log_site AFTER UPDATE OF name, origin, time_zone ON site
    FOR EACH ROW WHEN (OLD.* IS DISTINCT FROM NEW.*) EXECUTE FUNCTION publish_log_row();
CREATE TRIGGER publish_log_redirect AFTER INSERT OR DELETE OR UPDATE OF from_path, to_path, status_code, item_id
    ON redirect FOR EACH ROW EXECUTE FUNCTION publish_log_row();
CREATE TRIGGER publish_log_menu_link AFTER INSERT OR DELETE OR UPDATE OF menu_id, parent_id, label, item_id, url, weight
    ON menu_link FOR EACH ROW EXECUTE FUNCTION publish_log_row();
CREATE TRIGGER publish_log_media AFTER UPDATE OF filename, mime, ext, sha256, width, height, alt_text,
    decorative, caption, credit, focal_x, focal_y, crops, derivatives
    ON media FOR EACH ROW WHEN (OLD.* IS DISTINCT FROM NEW.*) EXECUTE FUNCTION publish_log_row();
CREATE TRIGGER publish_log_media_delete AFTER DELETE ON media
    FOR EACH ROW EXECUTE FUNCTION publish_log_row();

DO $$
DECLARE t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['site_domain', 'site_language', 'content_type', 'section_type',
                             'content_type_section_type', 'vocabulary', 'term', 'menu',
                             'menu_link_translation', 'listing', 'page_frame', 'frame_block',
                             'site_setting', 'site_alert', 'site_stylesheet', 'site_stylesheet_font',
                             'search_synonym', 'search_pin', 'media_image_size', 'media_crop_style']
    LOOP
        EXECUTE format('CREATE TRIGGER publish_log_%1$s AFTER INSERT OR UPDATE OR DELETE ON %1$I
                        FOR EACH ROW EXECUTE FUNCTION publish_log_row()', t);
    END LOOP;
END $$;

-- ---- Public side ------------------------------------------------------------------------------

-- The snapshot this database holds, per site (a public database holds one site).
CREATE TABLE snapshot_state (
    site_id     uuid PRIMARY KEY,
    sequence    bigint NOT NULL,
    kind        text NOT NULL CHECK (kind IN ('full', 'delta')),
    -- SHA-256 over every row the public site reads (`snapshot::checksum`), as hex.
    checksum    text NOT NULL CHECK (checksum ~ '^[0-9a-f]{64}$'),
    key_id      text NOT NULL,
    applied_at  timestamptz NOT NULL DEFAULT now()
);

-- What every row should hash to, so drift is reported row by row.
CREATE TABLE snapshot_row (
    site_id  uuid NOT NULL,
    tbl      text NOT NULL,
    key      text NOT NULL,
    hash     text NOT NULL,
    PRIMARY KEY (site_id, tbl, key)
);
