-- Listings shown as a calendar. Owned by `listings`. Range 1220–1239.
--
-- A Listing section can show one month at a time instead of a list (`listings::calendar`). It
-- asks for a type's live items by the day they are on. That day is a field of the type, in the
-- published revision's JSON: reading every live item's revision to find a month's few would
-- cost more each year the town keeps its meetings. So the day is kept on the item, in an index.
--
-- `calendar_date`: the value of the type's date field in the published revision, as the
-- revision holds it (`2027-01-11`, or `2027-01-11T18:00:00-05:00` for a date with a time).
-- NULL while nothing is published, for a type with no date field and for an item with no date.
-- The search page and the calendar files read it too.

-- A type's date field: its first field that holds one date. Not the parts of an extension's
-- field (`group`), nor a field that takes several dates. `content::dates::of` picks the same
-- one, which a test holds it to.
CREATE FUNCTION content_date_field(fields jsonb) RETURNS text
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT f.value ->> 'name'
      FROM jsonb_array_elements(CASE WHEN jsonb_typeof(fields) = 'array' THEN fields ELSE '[]' END)
           WITH ORDINALITY AS f (value, n)
     WHERE f.value ->> 'kind' = 'date'
       AND coalesce(f.value ->> 'cardinality', '1') = '1'
       AND coalesce(jsonb_typeof(f.value -> 'group'), 'null') = 'null'
     ORDER BY f.n LIMIT 1
$$;

-- Compared byte by byte, so days and times sort in order whatever the database's language.
ALTER TABLE content_item ADD COLUMN calendar_date text COLLATE "C";

-- An existing site.
UPDATE content_item i SET calendar_date = nullif(r.field_values ->> content_date_field(c.fields), '')
  FROM content_revision r, content_type c
 WHERE r.id = i.published_revision_id AND c.site_id = i.site_id AND c.machine_name = i.type
   AND content_date_field(c.fields) IS NOT NULL;

-- Kept as `published_title` is (migration 1080), wherever the published revision is set and
-- whoever sets it. The first trigger sets it as the row is written, so a calendar drawn in the
-- transaction that publishes an item already has it on its new day. An item can be written
-- before its revision (an import, a seed, a snapshot); then the row's own value stands, and the
-- second trigger, at commit, makes it the revision's.
CREATE FUNCTION content_item_calendar_date() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    v_field text;
BEGIN
    IF NEW.published_revision_id IS NULL THEN
        NEW.calendar_date := NULL;
        RETURN NEW;
    END IF;
    IF TG_OP = 'UPDATE' THEN
        IF NEW.published_revision_id IS NOT DISTINCT FROM OLD.published_revision_id
           AND NEW.type = OLD.type THEN
            RETURN NEW;
        END IF;
    END IF;
    SELECT content_date_field(c.fields) INTO v_field
      FROM content_type c WHERE c.site_id = NEW.site_id AND c.machine_name = NEW.type;
    IF v_field IS NULL THEN
        NEW.calendar_date := NULL;
        RETURN NEW;
    END IF;
    SELECT nullif(r.field_values ->> v_field, '') INTO NEW.calendar_date
      FROM content_revision r WHERE r.id = NEW.published_revision_id;
    RETURN NEW;
END $$;
CREATE TRIGGER content_item_calendar_date
    BEFORE INSERT OR UPDATE OF published_revision_id, type ON content_item
    FOR EACH ROW EXECUTE FUNCTION content_item_calendar_date();

CREATE FUNCTION content_item_calendar_date_sync() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE content_item i SET calendar_date = nullif(r.field_values ->> content_date_field(c.fields), '')
      FROM content_revision r, content_type c
     WHERE i.id = NEW.id AND r.id = i.published_revision_id
       AND c.site_id = i.site_id AND c.machine_name = i.type
       AND i.calendar_date IS DISTINCT FROM nullif(r.field_values ->> content_date_field(c.fields), '');
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER content_item_calendar_date_sync
    AFTER INSERT OR UPDATE OF published_revision_id, type ON content_item
    DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW WHEN (NEW.published_revision_id IS NOT NULL)
    EXECUTE FUNCTION content_item_calendar_date_sync();

-- A type that gets a date field, loses it or puts another one first: its items' days are read
-- again. The write is a derived value and logs no publish: a public database does the same when
-- a snapshot changes the type there.
CREATE FUNCTION content_type_calendar_date() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE content_item i
       SET calendar_date = nullif(r.field_values ->> content_date_field(NEW.fields), '')
      FROM content_revision r
     WHERE i.site_id = NEW.site_id AND i.type = NEW.machine_name
       AND r.id = i.published_revision_id;
    RETURN NULL;
END $$;
CREATE TRIGGER content_type_calendar_date
    AFTER UPDATE OF fields ON content_type
    FOR EACH ROW WHEN (content_date_field(OLD.fields) IS DISTINCT FROM content_date_field(NEW.fields))
    EXECUTE FUNCTION content_type_calendar_date();

-- One type's live items by day: a month of a calendar is one short scan.
CREATE INDEX content_item_live_by_calendar_date
    ON content_item (site_id, type, calendar_date, id)
    WHERE published_revision_id IS NOT NULL AND trashed_at IS NULL AND calendar_date IS NOT NULL;

-- A stored page that says which day it is (a calendar, a list of what is "today or later") is
-- right until the site's next midnight. The page keeps that moment, and is drawn again when it
-- is asked for after it. The nightly job still drops such pages at midnight; this covers the
-- time before the job has run, and the public edition, which runs no jobs and stores nothing.
-- NULL: the page does not depend on the day.
ALTER TABLE rendered_page ADD COLUMN fresh_until timestamptz;
-- Pages stored by the release before do not say. They are drawn again at their next visit.
DELETE FROM rendered_page WHERE dependencies @> ARRAY['day'];

-- The Listing section's choice (docs/theme.md): a list, or a calendar. On a new install there
-- is no site yet, and no publish to log (migration 1020's trigger needs one): the log is left
-- out there as an import leaves it out.
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM site) THEN
        PERFORM set_config('baseline.snapshot_import', 'on', true);
    END IF;
    UPDATE section_type SET fields = fields || '[
      {"name": "display", "label": "Show as", "kind": "list",
       "help": "A calendar shows one month at a time.",
       "options": [{"value": "list", "label": "List"}, {"value": "calendar", "label": "Calendar"}]}
    ]'::jsonb
     WHERE machine_name = 'listing' AND NOT fields @> '[{"name": "display"}]';
    PERFORM set_config('baseline.snapshot_import', '', true);
END $$;
