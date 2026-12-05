-- Import from Drupal (G07, Content › Import). Owned by `import` and `admin::import`.
-- Range 0620–0639.

-- Where to read from. One source per site for now; the newest is the one in use.
CREATE TABLE import_source (
    id           uuid PRIMARY KEY,
    site_id      uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    kind         text NOT NULL DEFAULT 'drupal' CHECK (kind IN ('drupal')),
    -- The Drupal site's address, e.g. https://old.portalder.gov (no trailing slash).
    base_url     text NOT NULL,
    -- none: anonymous reads. basic: a Drupal username and password. bearer: an OAuth token.
    auth_kind    text NOT NULL DEFAULT 'none' CHECK (auth_kind IN ('none', 'basic', 'bearer')),
    username     text NOT NULL DEFAULT '',
    -- AES-256-GCM with BASELINE_SECRET_KEY: the password or token. Never shown again.
    secret_enc   bytea,
    -- Last four characters, for "ends in …4f2a".
    secret_hint  text NOT NULL DEFAULT '',
    created_by   uuid,
    created_at   timestamptz NOT NULL DEFAULT now(),
    updated_at   timestamptz NOT NULL DEFAULT now(),
    CHECK ((auth_kind = 'none') = (secret_enc IS NULL))
);
CREATE INDEX import_source_site ON import_source (site_id, created_at DESC);

-- A plan (read only: what would be made, and what cannot be brought across) or an import.
-- Runs as a chain of `import.step` jobs; `cursor` says where the next one starts, so a run
-- survives a restart and a step can safely run twice.
CREATE TABLE import_run (
    id           uuid PRIMARY KEY,                     -- UUID v7
    source_id    uuid NOT NULL REFERENCES import_source (id) ON DELETE CASCADE,
    mode         text NOT NULL CHECK (mode IN ('plan', 'import')),
    status       text NOT NULL DEFAULT 'queued'
                 CHECK (status IN ('queued', 'running', 'done', 'failed', 'cancelled')),
    -- {"steps": ["structure", "people", "terms:tags", …], "at": 2, "next": "<url>" | null}
    cursor       jsonb NOT NULL DEFAULT '{}',
    -- What was found and how it maps (see import::plan::Plan).
    plan         jsonb,
    -- {"items": {"created": 3, "updated": 1, "unchanged": 0}, "media": {…}, …}
    counts       jsonb NOT NULL DEFAULT '{}',
    -- Resources read so far, and how many there are (from the plan; 0 when not known yet).
    done         integer NOT NULL DEFAULT 0,
    total        integer NOT NULL DEFAULT 0,
    -- Why the run stopped, in plain words.
    error        text NOT NULL DEFAULT '',
    started_by   uuid,
    created_at   timestamptz NOT NULL DEFAULT now(),
    updated_at   timestamptz NOT NULL DEFAULT now(),
    finished_at  timestamptz
);
CREATE INDEX import_run_source ON import_run (source_id, created_at DESC);
-- At most one plan or import at a time per source.
CREATE UNIQUE INDEX import_run_one_active ON import_run (source_id)
    WHERE status IN ('queued', 'running');

-- What each Drupal thing became, so a second run updates instead of duplicating. Keyed by the
-- Drupal uuid; `source_key` holds the numeric id (node 12 → '12') and `source_path` the alias,
-- so links to /node/12 and to /about-us both find the page.
CREATE TABLE import_map (
    source_id    uuid NOT NULL REFERENCES import_source (id) ON DELETE CASCADE,
    -- node, paragraph, term, vocabulary, media, file, user, menu, menu_link, redirect,
    -- content_type, section_type
    entity       text NOT NULL,
    source_uuid  text NOT NULL,
    source_key   text,
    source_path  text,
    target_id    text NOT NULL,
    -- For nodes: the Baseline address chosen for it.
    target_path  text,
    -- A digest of what was written, so an unchanged thing is skipped on the next run.
    hash         text NOT NULL DEFAULT '',
    updated_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (source_id, entity, source_uuid)
);
CREATE INDEX import_map_key ON import_map (source_id, entity, source_key) WHERE source_key IS NOT NULL;
CREATE INDEX import_map_path ON import_map (source_id, source_path) WHERE source_path IS NOT NULL;

-- What could not be brought across, or needs a person's eye. Plain words.
CREATE TABLE import_problem (
    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    run_id      uuid NOT NULL REFERENCES import_run (id) ON DELETE CASCADE,
    -- unmappable: Baseline has nowhere to put it. warning: brought across with a change.
    -- error: this one thing failed; the run went on.
    severity    text NOT NULL CHECK (severity IN ('unmappable', 'warning', 'error')),
    -- What it is about: "Article: Our history", "Field Location on Event".
    subject     text NOT NULL,
    message     text NOT NULL,
    -- The thing in Drupal, when there is one to open.
    source_url  text NOT NULL DEFAULT '',
    created_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX import_problem_run ON import_problem (run_id, id);
