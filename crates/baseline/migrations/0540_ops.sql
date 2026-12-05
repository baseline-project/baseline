-- Home, search, notifications, settings and reports (H01–H03, T01–T11, R01–R09).
-- Owned by `admin::home`, `admin::settings`, `admin::reports`, `search`, `notifications` and
-- `checks`. Range 0540–0579.

CREATE EXTENSION IF NOT EXISTS pg_trgm;

-- Settings pages (T01–T11): one JSON value per page. TODO(sites): one site per install.
CREATE TABLE site_setting (
    key         text PRIMARY KEY CHECK (key ~ '^[a-z][a-z0-9_.]*$'),
    value       jsonb NOT NULL CHECK (jsonb_typeof(value) = 'object'),
    updated_by  uuid,
    updated_at  timestamptz NOT NULL DEFAULT now()
);

-- R02: what the system did and what went wrong. Kept as long as Privacy and retention says.
CREATE TABLE activity_log (
    id       bigserial PRIMARY KEY,
    at       timestamptz NOT NULL DEFAULT now(),
    level    text NOT NULL CHECK (level IN ('info', 'warning', 'failed')),
    source   text NOT NULL,
    message  text NOT NULL
);
CREATE INDEX activity_log_at ON activity_log (at DESC, id DESC);
CREATE INDEX activity_log_level ON activity_log (level, at DESC, id DESC);
CREATE INDEX activity_log_source ON activity_log (source, at DESC, id DESC);
CREATE INDEX activity_log_message ON activity_log USING gin (message gin_trgm_ops);

-- Scheduled work (nightly link check, PDF check, axe scan, retention): when each last ran.
-- The scheduler takes a row FOR UPDATE SKIP LOCKED, so one server enqueues each run.
CREATE TABLE ops_schedule (
    task          text PRIMARY KEY,
    last_run_at   timestamptz NOT NULL DEFAULT '-infinity'
);

-- Live traffic, rolled up per hour and flushed in batches (never one write per request).
-- kind 'server': Server-Timing app time per route template ("GET /admin/content/{id}").
-- kind 'ttfb': visitors' Navigation Timing TTFB per public path, from the beacon.
-- buckets: counts per log-spaced bucket (see checks::traffic::BOUNDS_US).
CREATE TABLE traffic_hour (
    kind      text NOT NULL CHECK (kind IN ('server', 'ttfb')),
    hour      timestamptz NOT NULL,
    key       text NOT NULL,
    n         bigint NOT NULL,
    total_us  bigint NOT NULL,
    buckets   bigint[] NOT NULL,
    PRIMARY KEY (kind, hour, key)
);
CREATE INDEX traffic_hour_key ON traffic_hour (kind, key, hour);

-- The last 24 hours per key, rolled up from traffic_hour every five minutes
-- (checks::traffic::rollup), so R01 reads a few rows instead of summing thousands.
CREATE TABLE traffic_24h (
    kind      text NOT NULL,
    key       text NOT NULL,
    n         bigint NOT NULL,
    total_us  bigint NOT NULL,
    mean_us   bigint NOT NULL,
    buckets   bigint[] NOT NULL,
    PRIMARY KEY (kind, key)
);
CREATE INDEX traffic_24h_slowest ON traffic_24h (kind, mean_us DESC);

-- Page views per public path per day (from the beacon): "Visits, 30 days" on R08 and R09.
CREATE TABLE page_visit_day (
    path    text NOT NULL,
    day     date NOT NULL,
    visits  bigint NOT NULL,
    PRIMARY KEY (path, day)
);
CREATE INDEX page_visit_day_day ON page_visit_day (day);

-- The last 30 days of visits per path, rolled up every ten minutes (checks::traffic::rollup), so
-- reports can rank pages by visits with one join.
CREATE TABLE page_visits (
    path        text PRIMARY KEY,
    visits_30d  bigint NOT NULL
);

-- R05: addresses visitors tried that answered 404, per day, with where most came from.
CREATE TABLE not_found_day (
    path      text NOT NULL,
    day       date NOT NULL,
    hits      bigint NOT NULL,
    referrer  text NOT NULL DEFAULT '',
    PRIMARY KEY (path, day)
);
CREATE INDEX not_found_day_day ON not_found_day (day);

-- The last 30 days per address, rolled up every five minutes (R05 reads this).
CREATE TABLE not_found_30d (
    path      text PRIMARY KEY,
    hits      bigint NOT NULL,
    referrer  text NOT NULL DEFAULT ''
);
CREATE INDEX not_found_30d_hits ON not_found_30d (hits DESC, path);

-- H03: notifications, one row per person per event. source_key makes generation idempotent.
CREATE TABLE notification (
    id            uuid PRIMARY KEY,
    principal_id  uuid NOT NULL REFERENCES principal (id) ON DELETE CASCADE,
    kind          text NOT NULL CHECK (kind IN ('review', 'mention', 'agent', 'check')),
    title         text NOT NULL,
    body          text NOT NULL DEFAULT '',
    href          text NOT NULL,
    action        text NOT NULL,
    actor_id      uuid,
    source_key    text NOT NULL,
    created_at    timestamptz NOT NULL DEFAULT now(),
    read_at       timestamptz,
    UNIQUE (principal_id, source_key)
);
CREATE INDEX notification_inbox ON notification (principal_id, created_at DESC, id DESC);
CREATE INDEX notification_unread ON notification (principal_id) WHERE read_at IS NULL;

-- Where each event source was read up to (audit_event ids sort by time).
CREATE TABLE notification_cursor (
    source   text PRIMARY KEY,
    last_at  timestamptz NOT NULL DEFAULT '-infinity',
    last_id  text NOT NULL DEFAULT ''
);

-- Search (H02, T05): one document per content item, its latest revision's words.
CREATE TABLE search_doc (
    item_id      uuid PRIMARY KEY REFERENCES content_item (id) ON DELETE CASCADE,
    site_id      uuid NOT NULL,
    type         text NOT NULL,
    revision_id  uuid NOT NULL,
    title        text NOT NULL,
    body         text NOT NULL,
    published    boolean NOT NULL,
    tsv          tsvector GENERATED ALWAYS AS (
                     setweight(to_tsvector('english', title), 'A')
                     || setweight(to_tsvector('english', left(body, 200000)), 'B')) STORED,
    indexed_at   timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX search_doc_tsv ON search_doc USING gin (tsv);
-- Titles and people by trigram, for typos and partial words in the ⌘K box.
CREATE INDEX content_item_title_trgm ON content_item USING gin (title gin_trgm_ops);
CREATE INDEX person_name_trgm ON person USING gin ((name || ' ' || email) gin_trgm_ops);
CREATE INDEX agent_name_trgm ON agent USING gin (name gin_trgm_ops);

-- Words that appear in titles, for "did you mean" when a search finds little ("permt").
CREATE TABLE search_word (
    word  text PRIMARY KEY
);
CREATE INDEX search_word_trgm ON search_word USING gin (word gin_trgm_ops);

CREATE TABLE search_synonym (
    id          uuid PRIMARY KEY,
    term        text NOT NULL CHECK (term = lower(term) AND length(term) BETWEEN 1 AND 100),
    also        text NOT NULL CHECK (length(also) BETWEEN 1 AND 200),
    created_at  timestamptz NOT NULL DEFAULT now(),
    UNIQUE (term, also)
);

CREATE TABLE search_pin (
    id          uuid PRIMARY KEY,
    term        text NOT NULL CHECK (term = lower(term) AND length(term) BETWEEN 1 AND 100),
    item_id     uuid NOT NULL REFERENCES content_item (id) ON DELETE CASCADE,
    created_at  timestamptz NOT NULL DEFAULT now(),
    UNIQUE (term, item_id)
);

-- R03: every link on a published page that did not work at the last check.
CREATE TABLE link_problem (
    id             uuid PRIMARY KEY,
    item_id        uuid NOT NULL REFERENCES content_item (id) ON DELETE CASCADE,
    url            text NOT NULL,
    link_text      text NOT NULL DEFAULT '',
    -- The section's id ('' for the item's own fields) and how people name it.
    section_id     text NOT NULL DEFAULT '',
    section_label  text NOT NULL DEFAULT '',
    -- not_found, gone, no_answer, refused, error
    problem        text NOT NULL,
    detail         text NOT NULL DEFAULT '',
    first_seen     timestamptz NOT NULL DEFAULT now(),
    last_seen      timestamptz NOT NULL DEFAULT now(),
    ignored_at     timestamptz,
    ignored_by     uuid,
    fixed_at       timestamptz,
    UNIQUE (item_id, url)
);
CREATE INDEX link_problem_open ON link_problem (first_seen DESC) WHERE fixed_at IS NULL AND ignored_at IS NULL;

-- R08: what the PDF check found in each PDF in the media library.
CREATE TABLE pdf_check (
    media_id          uuid PRIMARY KEY REFERENCES media (id) ON DELETE CASCADE,
    sha256            text NOT NULL,
    pages             integer,
    tagged            boolean,
    has_title         boolean,
    has_lang          boolean,
    has_text          boolean,
    form_fields       integer NOT NULL DEFAULT 0,
    unlabeled_fields  integer NOT NULL DEFAULT 0,
    -- ok, cannot_read, cannot_fill, hard_to_follow, damaged, missing
    result            text NOT NULL,
    problems          text[] NOT NULL DEFAULT '{}',
    checked_at        timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX pdf_check_result ON pdf_check (result);

-- Background axe-core scans of published pages in headless Chrome (feeds R04 and R09).
CREATE TABLE axe_scan (
    item_id      uuid PRIMARY KEY REFERENCES content_item (id) ON DELETE CASCADE,
    revision_id  uuid NOT NULL,
    violations   integer NOT NULL,
    nodes        integer NOT NULL,
    -- [{"id","impact","help","wcag","nodes"}]
    result       jsonb NOT NULL DEFAULT '[]',
    error        text NOT NULL DEFAULT '',
    scanned_at   timestamptz NOT NULL DEFAULT now()
);

-- Reports and settings on the starting roles: editors and publishers see reports.
UPDATE role SET permissions =
    (SELECT array_agg(DISTINCT p ORDER BY p) FROM unnest(permissions || '{reports.view}'::text[]) AS p)
 WHERE slug IN ('editor', 'publisher');
