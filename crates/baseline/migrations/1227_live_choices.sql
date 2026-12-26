-- What a list can be narrowed by, on the item. Owned by `listings`. Range 1220–1239.
--
-- A list that visitors can narrow by a field (`listings::filter`) asks which values the type's
-- live items have, for the items with one of them, and how many those are. The values are in the
-- published revisions' JSON, and opening each of them three times for one page cost more each
-- year a town keeps its notices. So they are kept on the item, as `calendar_date` is (1220).
--
-- `live_choices`: the values of the published revision's fields that have a set of values, each
-- as `field=value` (`notice_type=public_hearing`, or a term's id). NULL while nothing is
-- published and for an item with none.

-- A type's fields with a set of values: a list of options, or terms. Not the parts of an
-- extension's field (`group`). `listings::filter::field` picks the same ones, which a test
-- holds it to. NULL for none.
CREATE FUNCTION content_choice_fields(fields jsonb) RETURNS text[]
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT array_agg(f.value ->> 'name' ORDER BY f.n)
      FROM jsonb_array_elements(CASE WHEN jsonb_typeof(fields) = 'array' THEN fields ELSE '[]' END)
           WITH ORDINALITY AS f (value, n)
     WHERE (f.value ->> 'kind' = 'list'
            OR (f.value ->> 'kind' = 'reference' AND f.value ->> 'target' = 'term'))
       AND coalesce(jsonb_typeof(f.value -> 'group'), 'null') = 'null'
$$;

-- The values of those fields: one value, or one of several.
CREATE FUNCTION content_choices(names text[], field_values jsonb) RETURNS text[]
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT array_agg(DISTINCT n.name || '=' || v.value)
      FROM unnest(names) AS n (name)
     CROSS JOIN LATERAL jsonb_array_elements_text(
           CASE jsonb_typeof(field_values -> n.name)
                WHEN 'array' THEN field_values -> n.name
                WHEN 'string' THEN jsonb_build_array(field_values -> n.name)
                ELSE '[]' END) AS v (value)
     WHERE v.value <> ''
$$;

ALTER TABLE content_item ADD COLUMN live_choices text[];

-- An existing site: only the items that have a value are written.
UPDATE content_item i SET live_choices = found.choices
  FROM (SELECT x.id, content_choices(t.names, r.field_values) AS choices
          FROM (SELECT site_id, machine_name, content_choice_fields(fields) AS names
                  FROM content_type) t
          JOIN content_item x ON x.site_id = t.site_id AND x.type = t.machine_name
          JOIN content_revision r ON r.id = x.published_revision_id
         WHERE t.names IS NOT NULL) found
 WHERE i.id = found.id AND found.choices IS NOT NULL;

-- Kept as `calendar_date` is: as the row is written, and once more at commit for an item that is
-- written before its revision (an import, a seed, a snapshot).
CREATE FUNCTION content_item_live_choices() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    v_names text[];
BEGIN
    IF NEW.published_revision_id IS NULL THEN
        NEW.live_choices := NULL;
        RETURN NEW;
    END IF;
    IF TG_OP = 'UPDATE' THEN
        IF NEW.published_revision_id IS NOT DISTINCT FROM OLD.published_revision_id
           AND NEW.type = OLD.type THEN
            RETURN NEW;
        END IF;
    END IF;
    SELECT content_choice_fields(c.fields) INTO v_names
      FROM content_type c WHERE c.site_id = NEW.site_id AND c.machine_name = NEW.type;
    IF v_names IS NULL THEN
        NEW.live_choices := NULL;
        RETURN NEW;
    END IF;
    SELECT content_choices(v_names, r.field_values) INTO NEW.live_choices
      FROM content_revision r WHERE r.id = NEW.published_revision_id;
    RETURN NEW;
END $$;
CREATE TRIGGER content_item_live_choices
    BEFORE INSERT OR UPDATE OF published_revision_id, type ON content_item
    FOR EACH ROW EXECUTE FUNCTION content_item_live_choices();

CREATE FUNCTION content_item_live_choices_sync() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE content_item i
       SET live_choices = content_choices(content_choice_fields(c.fields), r.field_values)
      FROM content_revision r, content_type c
     WHERE i.id = NEW.id AND r.id = i.published_revision_id
       AND c.site_id = i.site_id AND c.machine_name = i.type
       AND i.live_choices IS DISTINCT FROM
           content_choices(content_choice_fields(c.fields), r.field_values);
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER content_item_live_choices_sync
    AFTER INSERT OR UPDATE OF published_revision_id, type ON content_item
    DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW WHEN (NEW.published_revision_id IS NOT NULL)
    EXECUTE FUNCTION content_item_live_choices_sync();

-- A type that gets such a field or loses one: its items' values are read again. A derived value,
-- which logs no publish.
CREATE FUNCTION content_type_live_choices() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE content_item i
       SET live_choices = content_choices(content_choice_fields(NEW.fields), r.field_values)
      FROM content_revision r
     WHERE i.site_id = NEW.site_id AND i.type = NEW.machine_name
       AND r.id = i.published_revision_id
       AND i.live_choices IS DISTINCT FROM
           content_choices(content_choice_fields(NEW.fields), r.field_values);
    RETURN NULL;
END $$;
CREATE TRIGGER content_type_live_choices
    AFTER UPDATE OF fields ON content_type
    FOR EACH ROW
    WHEN (content_choice_fields(OLD.fields) IS DISTINCT FROM content_choice_fields(NEW.fields))
    EXECUTE FUNCTION content_type_live_choices();
