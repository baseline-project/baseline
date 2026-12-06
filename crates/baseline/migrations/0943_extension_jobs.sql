-- Extensions, phase 4: scheduled jobs (`extensions::cron`, baseline:ext@1.2 `jobs`).
-- Range 0940–0959. One row per [[job]] per site: when it next runs and how it last went, for E02.
CREATE TABLE extension_job (
    site_id          uuid NOT NULL,
    extension        text NOT NULL,
    name             text NOT NULL,
    title            text NOT NULL,
    schedule         text NOT NULL,
    next_at          timestamptz,
    last_started_at  timestamptz,
    last_finished_at timestamptz,
    last_status      text NOT NULL DEFAULT 'never'
                     CHECK (last_status IN ('never', 'running', 'ok', 'failed')),
    last_note        text NOT NULL DEFAULT '',
    last_error       text NOT NULL DEFAULT '',
    -- Failures in a row.
    failures         integer NOT NULL DEFAULT 0,
    PRIMARY KEY (site_id, extension, name),
    FOREIGN KEY (site_id, extension) REFERENCES extension (site_id, name) ON DELETE CASCADE
);
CREATE INDEX extension_job_due ON extension_job (site_id, next_at);
