-- Usage counters for the Structure screens (S01, S04, S05, X04): how many items use each
-- content type, field, section type and section field. Kept current by a trigger so the
-- screens never scan content.
--
-- Keys:
--   type:<content type>                    the item is of this type
--   field:<content type>.<field>           the item's field has a value (not empty)
--   section:<section type>                 the item has at least one such section
--   section_field:<section type>.<field>   one of its sections of that type has a value there
-- n counts items that are not in the trash, by their latest revision.
CREATE TABLE structure_usage (
    site_id  uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    key      text NOT NULL,
    n        bigint NOT NULL DEFAULT 0,
    PRIMARY KEY (site_id, key)
);

-- What each item counts towards right now, so a change applies only the difference. Also
-- answers "which items have a value here" (X04) through the GIN index. No foreign key: the row
-- has to outlive a deleted item until the commit-time sync has subtracted it.
CREATE TABLE content_item_usage (
    item_id  uuid PRIMARY KEY,
    site_id  uuid NOT NULL,
    keys     text[] NOT NULL
);
CREATE INDEX content_item_usage_keys ON content_item_usage USING gin (keys);

CREATE FUNCTION structure_value_empty(v jsonb) RETURNS boolean LANGUAGE sql IMMUTABLE AS $$
    SELECT v IS NULL OR v = 'null'::jsonb OR v = '[]'::jsonb OR v = '{}'::jsonb
        OR (jsonb_typeof(v) = 'string' AND btrim(v #>> '{}') = '')
$$;

-- The keys an item counts towards: none when it is trashed or gone.
CREATE FUNCTION content_item_usage_keys(p_item uuid) RETURNS text[] LANGUAGE sql STABLE AS $$
    SELECT coalesce((
        SELECT array_agg(DISTINCT k ORDER BY k) FROM (
            SELECT 'type:' || i.type AS k
            UNION ALL
            SELECT 'field:' || i.type || '.' || f.key
              FROM jsonb_each(r.field_values) f
             WHERE NOT structure_value_empty(f.value)
            UNION ALL
            SELECT 'section:' || (s ->> 'type')
              FROM jsonb_array_elements(r.sections) s
            UNION ALL
            SELECT 'section_field:' || (s ->> 'type') || '.' || v.key
              FROM jsonb_array_elements(r.sections) s,
                   jsonb_each(CASE WHEN jsonb_typeof(s -> 'values') = 'object'
                                   THEN s -> 'values' ELSE '{}'::jsonb END) v
             WHERE NOT structure_value_empty(v.value)
        ) x
    ), '{}')
      FROM content_item i JOIN content_revision r ON r.id = i.latest_revision_id
     WHERE i.id = p_item AND i.trashed_at IS NULL
$$;

-- Items changed in this transaction whose counts are not applied yet. Filled per statement
-- and emptied at commit, so it is always empty between transactions.
CREATE TABLE content_item_usage_dirty (
    item_id  uuid NOT NULL
);

CREATE FUNCTION content_item_usage_mark_ins() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO content_item_usage_dirty (item_id) SELECT id FROM new_rows;
    RETURN NULL;
END $$;

CREATE FUNCTION content_item_usage_mark_upd() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO content_item_usage_dirty (item_id)
    SELECT n.id FROM new_rows n JOIN old_rows o ON o.id = n.id
     WHERE n.latest_revision_id IS DISTINCT FROM o.latest_revision_id
        OR n.trashed_at IS DISTINCT FROM o.trashed_at
        OR n.type IS DISTINCT FROM o.type;
    RETURN NULL;
END $$;

CREATE FUNCTION content_item_usage_mark_del() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO content_item_usage_dirty (item_id) SELECT id FROM old_rows;
    RETURN NULL;
END $$;

CREATE TRIGGER content_item_usage_ins AFTER INSERT ON content_item
    REFERENCING NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION content_item_usage_mark_ins();
CREATE TRIGGER content_item_usage_upd AFTER UPDATE ON content_item
    REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION content_item_usage_mark_upd();
CREATE TRIGGER content_item_usage_del AFTER DELETE ON content_item
    REFERENCING OLD TABLE AS old_rows
    FOR EACH STATEMENT EXECUTE FUNCTION content_item_usage_mark_del();

-- At commit (deferred, when every new revision exists: an item is inserted before its first
-- revision), recomputes the marked items' keys in one pass and applies the difference. The
-- first run of a transaction does the work; the rest find nothing marked.
CREATE FUNCTION content_item_usage_sync() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    v_ids uuid[];
BEGIN
    WITH d AS (DELETE FROM content_item_usage_dirty RETURNING item_id)
    SELECT array_agg(DISTINCT item_id) INTO v_ids FROM d;
    IF v_ids IS NULL THEN
        RETURN NULL;
    END IF;
    IF to_regclass('pg_temp.content_item_usage_new') IS NULL THEN
        CREATE TEMP TABLE content_item_usage_new (
            item_id uuid, site_id uuid, keys text[]
        ) ON COMMIT DELETE ROWS;
    END IF;
    DELETE FROM content_item_usage_new;
    INSERT INTO content_item_usage_new
    SELECT x, i.site_id, coalesce(content_item_usage_keys(x), '{}')
      FROM unnest(v_ids) x LEFT JOIN content_item i ON i.id = x;
    -- Counters in key order, so concurrent commits cannot deadlock on them.
    INSERT INTO structure_usage AS u (site_id, key, n)
    SELECT site_id, k, sum(d) FROM (
        SELECT site_id, unnest(keys) AS k, -1 AS d
          FROM content_item_usage WHERE item_id = ANY (v_ids)
        UNION ALL
        SELECT site_id, unnest(keys), 1 FROM content_item_usage_new WHERE site_id IS NOT NULL
    ) z
    GROUP BY site_id, k HAVING sum(d) <> 0
    ORDER BY site_id, k
    ON CONFLICT (site_id, key) DO UPDATE SET n = u.n + excluded.n;
    DELETE FROM content_item_usage WHERE item_id = ANY (v_ids);
    INSERT INTO content_item_usage (item_id, site_id, keys)
    SELECT item_id, site_id, keys FROM content_item_usage_new
     WHERE site_id IS NOT NULL AND keys <> '{}';
    RETURN NULL;
END $$;

CREATE CONSTRAINT TRIGGER content_item_usage_sync
    AFTER INSERT OR UPDATE OF latest_revision_id, trashed_at, type OR DELETE ON content_item
    DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION content_item_usage_sync();

-- TRUNCATE (the load-test seed's --reset) skips row triggers; start the counts again.
CREATE FUNCTION content_item_usage_reset() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM content_item_usage;
    DELETE FROM content_item_usage_dirty;
    DELETE FROM structure_usage;
    RETURN NULL;
END $$;
CREATE TRIGGER content_item_usage_truncate AFTER TRUNCATE ON content_item
    FOR EACH STATEMENT EXECUTE FUNCTION content_item_usage_reset();

-- Count what is already there.
INSERT INTO content_item_usage (item_id, site_id, keys)
SELECT i.id, i.site_id, k
  FROM content_item i, LATERAL content_item_usage_keys(i.id) k
 WHERE k IS NOT NULL AND k <> '{}';
INSERT INTO structure_usage (site_id, key, n)
SELECT site_id, k, count(*) FROM content_item_usage, unnest(keys) k GROUP BY site_id, k;
