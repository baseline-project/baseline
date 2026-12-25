-- The title visitors read, where a listing can sort by it. Owned by `listings`. Range 1080–1099.
--
-- `content_item.title` is copied from the latest revision, drafts included: the content list,
-- the pickers and the editors' search read it. A public listing sorted by title ordered by it
-- too, so a draft saved with a new title moved its page in a public list before anyone
-- published it. Reading each item's published revision to sort would fix that at the cost of a
-- row fetch per live item on every draw; so the published title is kept on the item, where an
-- index holds it in order.
--
-- `published_title`: the published revision's title, NULL while nothing is published.

ALTER TABLE content_item ADD COLUMN published_title text;

-- An existing site: every item with a published revision (in the trash too: it keeps the
-- revision, and comes back with it).
UPDATE content_item i SET published_title = r.title
  FROM content_revision r
 WHERE r.id = i.published_revision_id;

-- Kept wherever the published revision is set, whoever sets it: publishing, unpublishing and
-- archiving, "Unpublish on", the scheduler, an import, a copy from production, a snapshot.
-- Revisions are immutable, so the title of one never changes under it.
--
-- Two triggers. The first sets it as the row is written, so a page drawn in the transaction
-- that publishes it is already listed by its new title. An item can be written before its
-- revision (the foreign key is deferred: an import or a seed writes the item first, and a
-- snapshot's rows arrive items first); then the title the row carries stands for the moment:
-- its own `published_title` if it has one (a snapshot's), else its `title`.
CREATE FUNCTION content_item_published_title() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.published_revision_id IS NULL THEN
        NEW.published_title := NULL;
        RETURN NEW;
    END IF;
    IF TG_OP = 'UPDATE' THEN
        IF NEW.published_revision_id IS NOT DISTINCT FROM OLD.published_revision_id
           AND NEW.published_title IS NOT NULL THEN
            RETURN NEW;
        END IF;
    END IF;
    NEW.published_title := coalesce(
        (SELECT r.title FROM content_revision r WHERE r.id = NEW.published_revision_id),
        NEW.published_title,
        NEW.title);
    RETURN NEW;
END $$;
CREATE TRIGGER content_item_published_title
    BEFORE INSERT OR UPDATE OF published_revision_id ON content_item
    FOR EACH ROW EXECUTE FUNCTION content_item_published_title();

-- The second runs at commit, when the revision is there whatever order the rows were written in
-- (the foreign key is checked then too), and makes the title exactly its. It reads one row and
-- writes only when the first could not know: an item written before its revisions whose own
-- title is a newer draft's, not the published revision's.
CREATE FUNCTION content_item_published_title_sync() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    v_title text;
BEGIN
    SELECT r.title INTO v_title
      FROM content_item i JOIN content_revision r ON r.id = i.published_revision_id
     WHERE i.id = NEW.id AND i.published_title IS DISTINCT FROM r.title;
    IF FOUND THEN
        UPDATE content_item SET published_title = v_title WHERE id = NEW.id;
    END IF;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER content_item_published_title_sync
    AFTER INSERT OR UPDATE OF published_revision_id ON content_item
    DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW WHEN (NEW.published_revision_id IS NOT NULL)
    EXECUTE FUNCTION content_item_published_title_sync();

-- Listings of one type sorted by title, in the order they ask for: the title, then the id
-- (Z to A reads it backwards). It takes the place of the index on the latest title, which only
-- those listings read.
CREATE INDEX content_item_live_by_type_published_title
    ON content_item (site_id, type, published_title, id)
    WHERE published_revision_id IS NOT NULL AND trashed_at IS NULL;
DROP INDEX content_item_live_by_type_title;
