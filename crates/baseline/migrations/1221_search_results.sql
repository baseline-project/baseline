-- What a visitor's search shows with each result, and can be narrowed by. Owned by `search`,
-- made with the calendars. Range 1220–1239.
--
-- A result says what it is (its content type) and, where its type has one, its date
-- (`content_item.calendar_date`, migration 1220). Visitors can keep one type, with how many of
-- each were found. Files on published pages are results too, found by their title.

-- The type beside the words, as `search_doc` has it: a search for one type then reads that
-- type's documents, not the first two hundred of any type. The default stays: a release that
-- does not know the column goes on writing here (docs/upgrade.md), and the next index run gives
-- a page without its type that type (`search::index`).
ALTER TABLE search_published ADD COLUMN type text NOT NULL DEFAULT '';
UPDATE search_published p SET type = i.type FROM content_item i WHERE i.id = p.item_id;
CREATE INDEX search_published_type ON search_published (site_id, type);

-- The words of a file's title, as pages show it as a link (`media::Media::title`): the
-- editor's own, or worked out from the file's name when that was emptied. A picture is not
-- shown by a title. `search::visitors` asks with the same expression, which is how Postgres
-- knows to use the index.
CREATE INDEX media_title_words ON media USING gin (to_tsvector('english',
    CASE WHEN title ~ '\S' THEN title ELSE media_title_from_filename(filename) END))
    WHERE kind <> 'image';
