-- v1.1 operations: search terms (R06), configuration sync (T09), backups and environments (T10).
-- Owned by `search::terms`, `configsync` and `backups`. Range 0900–0919.

-- R06: what visitors typed into the site search, counted per day. Only the words and how many
-- results they found: no IP address, session or anything else about the visitor. Kept as long
-- as Privacy and retention keeps activity logs (`checks::retention`).
CREATE TABLE search_term_day (
    site_id   uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    day       date NOT NULL,
    term      text NOT NULL CHECK (term = lower(term) AND length(term) BETWEEN 1 AND 100),
    -- Searches for the term that day, and how many of them found nothing.
    searches  bigint NOT NULL DEFAULT 0,
    empty     bigint NOT NULL DEFAULT 0,
    -- Results the last search found.
    results   integer NOT NULL DEFAULT 0,
    PRIMARY KEY (site_id, day, term)
);
CREATE INDEX search_term_day_term ON search_term_day (site_id, term, day);
CREATE INDEX search_term_day_day ON search_term_day (day);

-- T09: the configuration as it was at the last export or import, one row per file, so the
-- compare can say which side changed ("Here, not in files" or "In files, not here").
CREATE TABLE config_sync_base (
    site_id  uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    path     text NOT NULL,
    value    jsonb NOT NULL,
    at       timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (site_id, path)
);

-- T10: each backup of one site. The archive (a SQL COPY dump of every table plus the media files) is at
-- `store_key` in the backup store (a local directory or an S3 bucket).
CREATE TABLE backup (
    id           uuid PRIMARY KEY,
    site_id      uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    -- scheduled, manual, before_restore
    reason       text NOT NULL DEFAULT 'scheduled'
                 CHECK (reason IN ('scheduled', 'manual', 'before_restore')),
    status       text NOT NULL DEFAULT 'running'
                 CHECK (status IN ('running', 'complete', 'failed')),
    error        text NOT NULL DEFAULT '',
    store_key    text NOT NULL DEFAULT '',
    bytes        bigint NOT NULL DEFAULT 0,
    -- The last migration the dump was taken at: a restore needs the same schema.
    schema_version bigint NOT NULL DEFAULT 0,
    started_at   timestamptz NOT NULL DEFAULT now(),
    finished_at  timestamptz,
    started_by   uuid
);
CREATE INDEX backup_newest ON backup (site_id, started_at DESC);

-- T10: other copies of a site that configuration and content can be pushed to. The token
-- is an API token on the target, kept encrypted with BASELINE_SECRET_KEY, and never exported.
CREATE TABLE environment (
    site_id         uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    name            text NOT NULL CHECK (name ~ '^[a-z][a-z0-9_]{0,31}$'),
    url             text NOT NULL,
    token_enc       bytea,
    last_copied_at  timestamptz,
    -- '', running, complete, failed
    last_status     text NOT NULL DEFAULT '',
    last_error      text NOT NULL DEFAULT '',
    updated_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (site_id, name)
);
