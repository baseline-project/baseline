-- The sitemap and RSS feed as last drawn, per site (`routes::feeds`). Range 1020–1039.
--
-- A feed is good while `seq` is the site's version: its publish sequence on the management side
-- (`publish_sequence`, bumped by every change visitors can see), the snapshot it holds on the
-- public side (`snapshot_state`, written by the import in the same transaction as these). A
-- request reads the row; only a stale or missing one is drawn again.

CREATE TABLE feed_cache (
    site_id   uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    kind      text NOT NULL CHECK (kind IN ('sitemap', 'rss')),
    seq       bigint NOT NULL,
    xml       text NOT NULL,
    etag      text NOT NULL,
    drawn_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (site_id, kind)
);
