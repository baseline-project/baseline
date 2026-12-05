-- Where media is used (M03 "Used on", M01 "Not used anywhere", M04 "3 pages will show the new
-- file"): which content items, sections and fields refer to which media, by the item's latest
-- and published revisions. Kept by triggers on content_item, so every way content changes
-- (save, restore, publish, trash, delete, the seed) keeps it current without the content code
-- knowing about media. Media fields hold uuids (kind "media", or "reference" to media).
CREATE TABLE media_usage (
    media_id  uuid NOT NULL REFERENCES media (id) ON DELETE CASCADE,
    item_id   uuid NOT NULL REFERENCES content_item (id) ON DELETE CASCADE,
    -- The section's id, or '' for the item's own fields.
    section   text NOT NULL DEFAULT '',
    field     text NOT NULL,
    PRIMARY KEY (media_id, item_id, section, field)
);
CREATE INDEX media_usage_item ON media_usage (item_id);

-- Every media reference in these items' latest and published revisions (items in the trash
-- use nothing). Only ids of media that exist count.
CREATE FUNCTION media_refs(p_items uuid[])
RETURNS TABLE (media_id uuid, item_id uuid, section text, field text)
LANGUAGE sql STABLE AS $$
    WITH revs AS (
        SELECT i.id AS item_id, i.type, r.field_values, r.sections
          FROM content_item i
          JOIN content_revision r ON r.id = i.latest_revision_id OR r.id = i.published_revision_id
         WHERE i.id = ANY (p_items) AND i.trashed_at IS NULL
    ),
    vals AS (
        SELECT revs.item_id, ''::text AS section, f ->> 'name' AS field,
               revs.field_values -> (f ->> 'name') AS v
          FROM revs
          JOIN content_type ct ON ct.machine_name = revs.type
          CROSS JOIN LATERAL jsonb_array_elements(ct.fields) f
         WHERE f ->> 'kind' = 'media' OR (f ->> 'kind' = 'reference' AND f ->> 'target' = 'media')
        UNION ALL
        SELECT revs.item_id, coalesce(s ->> 'id', ''), f ->> 'name',
               s -> 'values' -> (f ->> 'name')
          FROM revs
          CROSS JOIN LATERAL jsonb_array_elements(revs.sections) s
          JOIN section_type st ON st.machine_name = s ->> 'type'
          CROSS JOIN LATERAL jsonb_array_elements(st.fields) f
         WHERE f ->> 'kind' = 'media' OR (f ->> 'kind' = 'reference' AND f ->> 'target' = 'media')
    ),
    ids AS (
        SELECT vals.item_id, vals.section, vals.field, lower(x) AS id
          FROM vals
          CROSS JOIN LATERAL jsonb_array_elements_text(
              CASE jsonb_typeof(vals.v)
                  WHEN 'array' THEN vals.v
                  WHEN 'string' THEN jsonb_build_array(vals.v)
                  ELSE '[]'::jsonb
              END) x
    )
    SELECT DISTINCT m.id, ids.item_id, ids.section, ids.field
      FROM ids
      JOIN media m ON m.id = ids.id::uuid
     WHERE ids.id ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
$$;

-- Items changed in this transaction; emptied at commit by media_usage_sync.
CREATE TABLE media_usage_dirty (
    item_id uuid NOT NULL
);

CREATE FUNCTION media_usage_mark_ins() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO media_usage_dirty (item_id) SELECT id FROM new_rows;
    RETURN NULL;
END $$;

CREATE FUNCTION media_usage_mark_upd() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO media_usage_dirty (item_id)
    SELECT n.id FROM new_rows n JOIN old_rows o ON o.id = n.id
     WHERE n.latest_revision_id IS DISTINCT FROM o.latest_revision_id
        OR n.published_revision_id IS DISTINCT FROM o.published_revision_id
        OR n.trashed_at IS DISTINCT FROM o.trashed_at
        OR n.type IS DISTINCT FROM o.type;
    RETURN NULL;
END $$;

CREATE TRIGGER media_usage_ins AFTER INSERT ON content_item
    REFERENCING NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION media_usage_mark_ins();
CREATE TRIGGER media_usage_upd AFTER UPDATE ON content_item
    REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION media_usage_mark_upd();
-- A deleted item's rows go by the foreign key; its media's counts are fixed below.
CREATE FUNCTION media_usage_deleted() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE media m SET usage_count = (SELECT count(DISTINCT u.item_id) FROM media_usage u WHERE u.media_id = m.id)
     WHERE m.id IN (SELECT DISTINCT media_id FROM old_usage);
    RETURN NULL;
END $$;
CREATE TRIGGER media_usage_del AFTER DELETE ON media_usage
    REFERENCING OLD TABLE AS old_usage
    FOR EACH STATEMENT EXECUTE FUNCTION media_usage_deleted();

-- At commit (when every new revision exists), recompute the marked items' references and the
-- counts of every media item they touched, before and after. The first run in a transaction
-- does the work; the rest find nothing marked.
CREATE FUNCTION media_usage_sync() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    v_ids uuid[];
    v_media uuid[];
BEGIN
    WITH d AS (DELETE FROM media_usage_dirty RETURNING item_id)
    SELECT array_agg(DISTINCT item_id) INTO v_ids FROM d;
    IF v_ids IS NULL THEN
        RETURN NULL;
    END IF;
    -- Rows that stay are left alone, so the delete trigger only sees real removals.
    CREATE TEMP TABLE IF NOT EXISTS media_usage_new (
        media_id uuid, item_id uuid, section text, field text
    ) ON COMMIT DELETE ROWS;
    DELETE FROM media_usage_new;
    INSERT INTO media_usage_new SELECT * FROM media_refs(v_ids);
    SELECT array_agg(DISTINCT media_id) INTO v_media FROM (
        SELECT media_id FROM media_usage WHERE item_id = ANY (v_ids)
        UNION SELECT media_id FROM media_usage_new
    ) x;
    DELETE FROM media_usage u
     WHERE u.item_id = ANY (v_ids)
       AND NOT EXISTS (SELECT 1 FROM media_usage_new n
                        WHERE n.media_id = u.media_id AND n.item_id = u.item_id
                          AND n.section = u.section AND n.field = u.field);
    INSERT INTO media_usage (media_id, item_id, section, field)
    SELECT media_id, item_id, section, field FROM media_usage_new
    ON CONFLICT DO NOTHING;
    IF v_media IS NOT NULL THEN
        UPDATE media m
           SET usage_count = (SELECT count(DISTINCT u.item_id) FROM media_usage u WHERE u.media_id = m.id)
         WHERE m.id = ANY (v_media);
    END IF;
    RETURN NULL;
END $$;

CREATE CONSTRAINT TRIGGER media_usage_sync
    AFTER INSERT OR UPDATE OF latest_revision_id, published_revision_id, trashed_at, type ON content_item
    DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION media_usage_sync();

-- TRUNCATE (the seed's --reset) skips row triggers: start the counts again.
CREATE FUNCTION media_usage_reset() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE media SET usage_count = 0 WHERE usage_count <> 0;
    RETURN NULL;
END $$;
CREATE TRIGGER media_usage_truncate AFTER TRUNCATE ON media_usage
    FOR EACH STATEMENT EXECUTE FUNCTION media_usage_reset();
