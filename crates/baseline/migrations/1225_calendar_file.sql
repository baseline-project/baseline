-- Calendar files as drawn (`content::ics`). Owned by `content`, made with the calendars.
-- Range 1220–1239.
--
-- A live item with a date answers at its address with `.ics` after it, and a page with a
-- calendar has a feed of it. Each is drawn at the first request and kept here with the keys it
-- was drawn from, as a page is in `rendered_page`: a change to any of them drops the row, and
-- the file is drawn again when it is asked for. A table of its own, since what counts and lists
-- stored pages means pages.

CREATE TABLE calendar_file (
    site_id       uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    -- The file's own address, `/meetings/select-board.ics`.
    path          text NOT NULL,
    -- The item, or the page the calendar is on.
    item_id       uuid NOT NULL REFERENCES content_item (id) ON DELETE CASCADE,
    body          text NOT NULL,
    etag          text NOT NULL,
    dependencies  text[] NOT NULL,
    -- As `rendered_page.fresh_until`: a feed holds the months around now.
    fresh_until   timestamptz,
    drawn_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (site_id, path)
);
CREATE INDEX calendar_file_deps ON calendar_file USING gin (dependencies);
CREATE INDEX calendar_file_item ON calendar_file (item_id);
