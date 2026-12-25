-- Files on published pages (the public media list, `public::read::media`). Owned by `media`.
-- Range 1140–1159.
--
-- The public edition lists the files shown on published pages: a file is one when a page that
-- is live (published, not in the trash) names the file's id anywhere in its published
-- revision's fields or sections, or has it as its sharing image. `published_media` holds
-- exactly those pairs of file and page. Triggers on content_item keep it, as they keep
-- media_usage (migration 0402), so every way a page changes keeps it right, on the management
-- side and in a database a snapshot import writes: publishing, unpublishing, the trash, a new
-- sharing image, deleting the page or the file. The list reads it by its key.
--
-- A page names a file that is already there: an editor picks from the library, and a snapshot
-- import writes the files before the pages. Rows are made for the files that exist when the
-- page is saved.

-- Every uuid written in `txt` in lower case, wherever it stands: `"<uuid>"`, `section-<uuid>`,
-- or in the middle of other letters. The same ids `strpos(txt, id::text) > 0` finds, read in
-- one pass: a uuid is five runs of hex digits joined by hyphens, so each run of hex digits and
-- hyphens is split at its hyphens, and every five parts in a row whose middle three are four
-- digits long give the uuid made of the last eight digits of the first part and the first
-- twelve of the fifth.
CREATE FUNCTION uuids_in(txt text) RETURNS SETOF uuid
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT DISTINCT (right(p[i], 8) || '-' || p[i + 1] || '-' || p[i + 2] || '-' || p[i + 3]
                     || '-' || left(p[i + 4], 12))::uuid
      FROM regexp_matches(txt, '[0-9a-f]+(?:-[0-9a-f]+){4,}', 'g') AS run (m)
      CROSS JOIN LATERAL string_to_array(run.m[1], '-') AS p
      CROSS JOIN LATERAL generate_series(1, cardinality(p) - 4) AS i
     WHERE length(p[i]) >= 8 AND length(p[i + 1]) = 4 AND length(p[i + 2]) = 4
       AND length(p[i + 3]) = 4 AND length(p[i + 4]) >= 12
$$;

CREATE TABLE published_media (
    site_id   uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    media_id  uuid NOT NULL REFERENCES media (id) ON DELETE CASCADE,
    item_id   uuid NOT NULL REFERENCES content_item (id) ON DELETE CASCADE,
    -- The list reads this in order: a site's files by id, each found once however many pages
    -- show it.
    PRIMARY KEY (site_id, media_id, item_id)
);
CREATE INDEX published_media_item ON published_media (item_id);

-- The files one page shows now: none unless it is live.
CREATE FUNCTION published_media_of(p_item uuid)
RETURNS TABLE (site_id uuid, media_id uuid, item_id uuid)
LANGUAGE sql STABLE AS $$
    WITH live AS (
        SELECT i.id, i.site_id, i.share_image, r.field_values::text || r.sections::text AS txt
          FROM content_item i
          JOIN content_revision r ON r.id = i.published_revision_id
         WHERE i.id = p_item AND i.trashed_at IS NULL
    )
    SELECT live.site_id, m.id, live.id
      FROM live
      CROSS JOIN LATERAL uuids_in(live.txt) AS named (id)
      JOIN media m ON m.id = named.id AND m.site_id = live.site_id
    UNION
    SELECT live.site_id, m.id, live.id
      FROM live
      JOIN media m ON m.id = live.share_image AND m.site_id = live.site_id
$$;

-- At commit (when the page's new revision exists), the page's rows are worked out again from
-- what it is then. A page deleted meanwhile has none: its rows went with it.
CREATE FUNCTION published_media_keep() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM published_media WHERE item_id = NEW.id;
    INSERT INTO published_media (site_id, media_id, item_id)
    SELECT site_id, media_id, item_id FROM published_media_of(NEW.id)
    ON CONFLICT DO NOTHING;
    RETURN NULL;
END $$;

CREATE CONSTRAINT TRIGGER published_media_new
    AFTER INSERT ON content_item
    DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW WHEN (NEW.published_revision_id IS NOT NULL)
    EXECUTE FUNCTION published_media_keep();
CREATE CONSTRAINT TRIGGER published_media_changed
    AFTER UPDATE OF published_revision_id, trashed_at, share_image, site_id ON content_item
    DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW WHEN (OLD.published_revision_id IS DISTINCT FROM NEW.published_revision_id
                       OR OLD.trashed_at IS DISTINCT FROM NEW.trashed_at
                       OR OLD.share_image IS DISTINCT FROM NEW.share_image
                       OR OLD.site_id IS DISTINCT FROM NEW.site_id)
    EXECUTE FUNCTION published_media_keep();

-- The pages that are live today.
INSERT INTO published_media (site_id, media_id, item_id)
SELECT f.site_id, f.media_id, f.item_id
  FROM content_item i
  CROSS JOIN LATERAL published_media_of(i.id) AS f
 WHERE i.published_revision_id IS NOT NULL AND i.trashed_at IS NULL;
