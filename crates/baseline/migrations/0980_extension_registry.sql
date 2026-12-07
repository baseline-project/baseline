-- Extensions, phase 3: the registry, signed packages, updates, and Remove with a 30-day hold
-- (E01 Available and Updates, E03, E03-remove, E04). Range 0980–0999.

-- The registry's index as last fetched, for the whole install (one registry per server). Kept
-- with its root signature; checked again whenever it is read into memory.
CREATE TABLE extension_registry (
    id         boolean PRIMARY KEY DEFAULT true CHECK (id),
    source     text NOT NULL,
    body       bytea,
    signature  text NOT NULL DEFAULT '',
    sha256     text NOT NULL DEFAULT '',
    fetched_at timestamptz,
    checked_at timestamptz NOT NULL DEFAULT now(),
    -- Why the last fetch failed, in words; empty when it worked.
    error      text NOT NULL DEFAULT ''
);

-- The id of the publisher key that signed a registry install ('' for a file).
ALTER TABLE extension ADD COLUMN publisher_key text NOT NULL DEFAULT '';

-- Remove keeps everything for 30 days (E03-remove): the extension is off and hidden, its items
-- are held out of sight, and installing it again brings it all back. After that a sweep deletes
-- it for good.
ALTER TABLE extension ADD COLUMN removed_at timestamptz;
ALTER TABLE extension ADD COLUMN removed_by uuid REFERENCES principal (id) ON DELETE SET NULL;
CREATE INDEX extension_removed ON extension (removed_at) WHERE removed_at IS NOT NULL;

-- An item held by a removed extension: off the site (trashed_at is set) but not in the trash,
-- and not emptied with it.
ALTER TABLE content_item ADD COLUMN held_by_extension text;
CREATE INDEX content_item_held ON content_item (site_id, held_by_extension)
    WHERE held_by_extension IS NOT NULL;

-- Backup-then-update (E04): one row per Update or Update all.
CREATE TABLE extension_update (
    id          uuid PRIMARY KEY,
    site_id     uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    -- Extension names, and 'core' for Baseline itself.
    names       text[] NOT NULL,
    -- The version of each to install, as shown when the person pressed Update: what they
    -- confirmed is what gets installed.
    versions    jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(versions) = 'object'),
    status      text NOT NULL DEFAULT 'waiting'
                CHECK (status IN ('waiting', 'backing_up', 'updating', 'done', 'failed')),
    backup_id   uuid,
    -- Names updated so far.
    done        text[] NOT NULL DEFAULT '{}',
    error       text NOT NULL DEFAULT '',
    started_by  uuid REFERENCES principal (id) ON DELETE SET NULL,
    started_at  timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz
);
CREATE INDEX extension_update_site ON extension_update (site_id, started_at DESC);

-- The backup an update takes first.
ALTER TABLE backup DROP CONSTRAINT backup_reason_check;
ALTER TABLE backup ADD CONSTRAINT backup_reason_check
    CHECK (reason IN ('scheduled', 'manual', 'before_restore', 'before_update'));
