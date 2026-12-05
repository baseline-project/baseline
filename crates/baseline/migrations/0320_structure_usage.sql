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
-- has to outlive a deleted item until the deferred trigger has subtracted it.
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

-- Recomputes one item's keys and applies the difference. Runs at commit (deferred), when the
-- item's new revision exists: an item is inserted before its first revision. Running it more
-- than once for the same item is harmless; later runs find nothing to change.
CREATE FUNCTION content_item_usage_sync() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    v_id   uuid := CASE WHEN TG_OP = 'DELETE' THEN OLD.id ELSE NEW.id END;
    v_site uuid := CASE WHEN TG_OP = 'DELETE' THEN OLD.site_id ELSE NEW.site_id END;
    v_new  text[];
    v_old  text[];
BEGIN
    v_new := coalesce(content_item_usage_keys(v_id), '{}');
    SELECT keys INTO v_old FROM content_item_usage WHERE item_id = v_id FOR UPDATE;
    v_old := coalesce(v_old, '{}');
    IF v_old = v_new THEN
        RETURN NULL;
    END IF;
    -- Lock the counters in key order so concurrent commits cannot deadlock on them.
    PERFORM 1 FROM structure_usage
      WHERE site_id = v_site AND key = ANY (v_old || v_new) ORDER BY key FOR UPDATE;
    UPDATE structure_usage u SET n = u.n - 1
     WHERE u.site_id = v_site
       AND u.key IN (SELECT unnest(v_old) EXCEPT SELECT unnest(v_new));
    INSERT INTO structure_usage AS u (site_id, key, n)
    SELECT v_site, k, 1 FROM (SELECT unnest(v_new) EXCEPT SELECT unnest(v_old)) x (k)
    ON CONFLICT (site_id, key) DO UPDATE SET n = u.n + 1;
    IF v_new = '{}' THEN
        DELETE FROM content_item_usage WHERE item_id = v_id;
    ELSE
        INSERT INTO content_item_usage (item_id, site_id, keys) VALUES (v_id, v_site, v_new)
        ON CONFLICT (item_id) DO UPDATE SET keys = excluded.keys;
    END IF;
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
