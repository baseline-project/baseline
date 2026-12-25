-- Visitors' search reads the published revision. Owned by `search`. Range 1060–1079.
--
-- `search_doc` holds each item's latest revision, drafts included: it is what signed-in editors
-- search. Visitors' search read it too (finding
-- 2026-12-25-baseline-search-indexes-draft-revision). It now reads `search_published`: one
-- document per live item, the words of its published revision and nothing else.
-- `search::index::sync` keeps both.

CREATE TABLE search_published (
    item_id      uuid PRIMARY KEY REFERENCES content_item (id) ON DELETE CASCADE,
    site_id      uuid NOT NULL,
    -- The published revision the title and body are from.
    revision_id  uuid NOT NULL,
    title        text NOT NULL,
    body         text NOT NULL,
    tsv          tsvector GENERATED ALWAYS AS (
                     setweight(to_tsvector('english', title), 'A')
                     || setweight(to_tsvector('english', left(body, 200000)), 'B')) STORED,
    indexed_at   timestamptz NOT NULL DEFAULT now()
);

-- An existing site: where the indexed revision is the published one, its words are the
-- published words, so visitors' search works as soon as this release starts. A live item with a
-- newer draft has only the draft's words indexed; it gets its document from the first run of the
-- index job, which reads the published revision (within a minute of the start).
INSERT INTO search_published (item_id, site_id, revision_id, title, body)
SELECT d.item_id, i.site_id, d.revision_id, d.title, d.body
  FROM search_doc d JOIN content_item i ON i.id = d.item_id
 WHERE i.published_revision_id = d.revision_id AND i.trashed_at IS NULL;

CREATE INDEX search_published_tsv ON search_published USING gin (tsv);

-- Words in titles, for "did you mean". A visitor's search is corrected only to words that are
-- in a published title; an editor's to any. The list was only ever added to, from the latest
-- titles, drafts included: it is built again here, and the index job now keeps it exact.
ALTER TABLE search_word ADD COLUMN published boolean NOT NULL DEFAULT false;
DELETE FROM search_word;
INSERT INTO search_word (site_id, word, published)
SELECT x.site_id, x.w, bool_or(x.live)
  FROM (SELECT i.site_id, regexp_split_to_table(lower(d.title), '[^[:alnum:]]+') AS w, false AS live
          FROM search_doc d JOIN content_item i ON i.id = d.item_id
        UNION ALL
        SELECT p.site_id, regexp_split_to_table(lower(p.title), '[^[:alnum:]]+'), true
          FROM search_published p) x
 WHERE length(x.w) BETWEEN 3 AND 40
 GROUP BY x.site_id, x.w;
