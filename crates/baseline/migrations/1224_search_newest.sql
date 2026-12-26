-- The site search sorted by date. Owned by `search`, made with the calendars. Range 1220–1239.
--
-- Live items of every type with a date, by date (`content_item.calendar_date`, migration 1220).
-- A word that is on thousands of pages is searched "newest first" by reading these from the
-- newest on until enough match, not by reading every match to find the newest among them.
CREATE INDEX content_item_live_by_date ON content_item (site_id, calendar_date DESC, id)
    WHERE published_revision_id IS NOT NULL AND trashed_at IS NULL AND calendar_date IS NOT NULL;
