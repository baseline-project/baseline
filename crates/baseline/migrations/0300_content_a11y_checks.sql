-- Accessibility check results for published pages (R04), from baseline-a11y. Written whenever
-- a page is rendered for visitors (on publish, and when a page it shows changes), so a result
-- belongs to one published revision. The report only counts results whose revision is still
-- the one visitors see, so unpublished, archived and trashed pages drop out without a delete.

CREATE TABLE a11y_page_check (
    item_id        uuid PRIMARY KEY REFERENCES content_item (id) ON DELETE CASCADE,
    site_id        uuid NOT NULL REFERENCES site (id),
    revision_id    uuid NOT NULL,
    rules_version  integer NOT NULL,
    problems       integer NOT NULL,   -- errors and warnings: what blocks review
    notices        integer NOT NULL,
    checked_at     timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX a11y_page_check_site ON a11y_page_check (site_id, problems);

-- One row per problem (errors and warnings; notices are only counted).
CREATE TABLE a11y_issue (
    item_id   uuid NOT NULL REFERENCES a11y_page_check (item_id) ON DELETE CASCADE,
    n         integer NOT NULL,          -- document order
    rule      text NOT NULL,             -- e.g. img-alt-missing
    check_id  text NOT NULL,             -- e.g. images
    severity  text NOT NULL,             -- error or warning
    wcag      text NOT NULL,             -- e.g. 1.1.1
    title     text NOT NULL,
    message   text NOT NULL,
    PRIMARY KEY (item_id, n)
);
CREATE INDEX a11y_issue_rule ON a11y_issue (rule, item_id);
