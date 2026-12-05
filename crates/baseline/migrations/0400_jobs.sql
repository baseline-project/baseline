-- The background job queue (crate::jobs). Shared: media derivatives use it first; link checks
-- and scans will too. Workers claim one due job at a time with FOR UPDATE SKIP LOCKED, so any
-- number of server processes can run workers against one database.
CREATE TABLE job (
    id           bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- What to do, e.g. 'media.derive'. Workers only claim kinds they have a handler for.
    kind         text NOT NULL,
    payload      jsonb NOT NULL DEFAULT '{}',
    -- Not before this time (retries back off by moving it forward).
    run_at       timestamptz NOT NULL DEFAULT now(),
    attempts     integer NOT NULL DEFAULT 0,
    max_attempts integer NOT NULL DEFAULT 5 CHECK (max_attempts > 0),
    -- Set while a worker runs it. A lock older than the stale timeout is taken over.
    locked_at    timestamptz,
    locked_by    text,
    last_error   text,
    -- Set when the last attempt failed; the job is kept for people to see and is never claimed.
    failed_at    timestamptz,
    -- At most one waiting job per key (e.g. 'media.derive:<id>'); enqueueing it again is a no-op.
    dedupe_key   text,
    created_at   timestamptz NOT NULL DEFAULT now()
);

-- The claim query: due, unlocked, not failed, oldest first.
CREATE INDEX job_due ON job (run_at, id) WHERE failed_at IS NULL AND locked_at IS NULL;
CREATE INDEX job_locked ON job (locked_at) WHERE locked_at IS NOT NULL;
CREATE UNIQUE INDEX job_dedupe ON job (dedupe_key) WHERE dedupe_key IS NOT NULL AND locked_at IS NULL AND failed_at IS NULL;
