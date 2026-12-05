-- Content items and their immutable revisions.
--
-- Principal ids (created_by, author_id, actor_id, ...) are plain uuids with no foreign key:
-- the people table is built separately and the keys are added when the two branches merge.

CREATE TABLE content_item (
    id                     uuid PRIMARY KEY,                       -- UUID v7, made in Rust
    site_id                uuid NOT NULL REFERENCES site (id),
    type                   text NOT NULL REFERENCES content_type (machine_name) ON UPDATE CASCADE,
    -- Workflow state of the latest revision (see content::workflow). A published item with a
    -- newer draft has status 'draft' and a non-null published_revision_id.
    status                 text NOT NULL DEFAULT 'draft'
                           CHECK (status IN ('draft', 'in_review', 'scheduled', 'published', 'archived')),
    title                  text NOT NULL,                          -- copied from the latest revision, for lists
    path                   text NOT NULL CHECK (path ~ '^/[a-z0-9/-]*$'),
    latest_revision_id     uuid NOT NULL,
    published_revision_id  uuid,                                   -- what visitors see
    scheduled_revision_id  uuid,
    publish_at             timestamptz,
    scheduled_by           uuid,
    published_at           timestamptz,                            -- last time a revision went live
    revision_count         integer NOT NULL DEFAULT 0,
    created_by             uuid NOT NULL,
    updated_by             uuid NOT NULL,
    created_at             timestamptz NOT NULL DEFAULT now(),
    updated_at             timestamptz NOT NULL DEFAULT now(),
    trashed_at             timestamptz,                            -- C15: in the trash for 30 days
    trashed_by             uuid,
    CHECK ((status = 'scheduled') = (scheduled_revision_id IS NOT NULL AND publish_at IS NOT NULL)),
    CHECK (status <> 'published' OR published_revision_id = latest_revision_id)
);

-- Addresses are unique per site (normalised by content::path before they get here).
CREATE UNIQUE INDEX content_item_path ON content_item (site_id, path);

-- Content list (C01): newest first, filtered by status, type or author, keyset-paginated.
CREATE INDEX content_item_list ON content_item (site_id, updated_at DESC, id DESC)
    WHERE trashed_at IS NULL;
CREATE INDEX content_item_list_status ON content_item (site_id, status, updated_at DESC, id DESC)
    WHERE trashed_at IS NULL;
CREATE INDEX content_item_list_type ON content_item (site_id, type, updated_at DESC, id DESC)
    WHERE trashed_at IS NULL;
CREATE INDEX content_item_list_author ON content_item (site_id, created_by, updated_at DESC, id DESC)
    WHERE trashed_at IS NULL;
CREATE INDEX content_item_trash ON content_item (site_id, trashed_at DESC, id DESC)
    WHERE trashed_at IS NOT NULL;
-- Listings (pages chosen by a rule) and the scheduler.
CREATE INDEX content_item_live_by_type ON content_item (site_id, type, published_at DESC)
    WHERE published_revision_id IS NOT NULL AND trashed_at IS NULL;
CREATE INDEX content_item_due ON content_item (publish_at) WHERE status = 'scheduled';

CREATE TABLE content_revision (
    id              uuid PRIMARY KEY,                              -- UUID v7
    item_id         uuid NOT NULL REFERENCES content_item (id) ON DELETE CASCADE,
    number          integer NOT NULL CHECK (number > 0),           -- "Revision 14", per item
    title           text NOT NULL,
    field_values    jsonb NOT NULL CHECK (jsonb_typeof(field_values) = 'object'),
    -- Ordered: [{"id": uuid, "type": "<section type>", "values": {...}}]
    sections        jsonb NOT NULL CHECK (jsonb_typeof(sections) = 'array'),
    author_id       uuid NOT NULL,
    -- Everyone credited besides the author, e.g. the agent whose suggestion was accepted.
    credited_ids    uuid[] NOT NULL DEFAULT '{}',
    message         text NOT NULL DEFAULT '',
    restored_from   uuid,                                          -- revision this one copies
    created_at      timestamptz NOT NULL DEFAULT now(),
    UNIQUE (item_id, number)
);

ALTER TABLE content_item
    ADD CONSTRAINT content_item_latest_fk FOREIGN KEY (latest_revision_id)
        REFERENCES content_revision (id) DEFERRABLE INITIALLY DEFERRED,
    ADD CONSTRAINT content_item_published_fk FOREIGN KEY (published_revision_id)
        REFERENCES content_revision (id) DEFERRABLE INITIALLY DEFERRED,
    ADD CONSTRAINT content_item_scheduled_fk FOREIGN KEY (scheduled_revision_id)
        REFERENCES content_revision (id) DEFERRABLE INITIALLY DEFERRED;

-- Revisions are immutable. Rows go only when their item is deleted for good.
CREATE FUNCTION content_revision_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'content_revision rows are immutable; save a new revision instead'
        USING ERRCODE = 'restrict_violation';
END $$;
CREATE TRIGGER content_revision_no_update BEFORE UPDATE ON content_revision
    FOR EACH ROW EXECUTE FUNCTION content_revision_immutable();

-- Each time a revision went live (C12 labels old revisions "Published").
CREATE TABLE content_publication (
    revision_id   uuid NOT NULL REFERENCES content_revision (id) ON DELETE CASCADE,
    item_id       uuid NOT NULL REFERENCES content_item (id) ON DELETE CASCADE,
    published_by  uuid NOT NULL,
    published_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (revision_id, published_at)
);
CREATE INDEX content_publication_item ON content_publication (item_id);

-- Counts per status for the list filters ("All 1,284"), maintained by statement-level
-- triggers so the list never runs COUNT(*). Buckets: each status, 'all' (not trashed), 'trash'.
CREATE TABLE content_status_count (
    site_id  uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    bucket   text NOT NULL,
    n        bigint NOT NULL DEFAULT 0,
    PRIMARY KEY (site_id, bucket)
);

-- One function per event: each sees only the transition tables its event provides.
CREATE FUNCTION content_count_after_insert() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO content_status_count AS c (site_id, bucket, n)
    SELECT site_id, bucket, count(*) FROM (
        SELECT site_id, CASE WHEN trashed_at IS NULL THEN status ELSE 'trash' END AS bucket FROM new_rows
        UNION ALL
        SELECT site_id, 'all' FROM new_rows WHERE trashed_at IS NULL
    ) x GROUP BY site_id, bucket
    ON CONFLICT (site_id, bucket) DO UPDATE SET n = c.n + excluded.n;
    RETURN NULL;
END $$;

CREATE FUNCTION content_count_after_delete() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO content_status_count AS c (site_id, bucket, n)
    SELECT site_id, bucket, -count(*) FROM (
        SELECT site_id, CASE WHEN trashed_at IS NULL THEN status ELSE 'trash' END AS bucket FROM old_rows
        UNION ALL
        SELECT site_id, 'all' FROM old_rows WHERE trashed_at IS NULL
    ) x GROUP BY site_id, bucket
    ON CONFLICT (site_id, bucket) DO UPDATE SET n = c.n + excluded.n;
    RETURN NULL;
END $$;

CREATE FUNCTION content_count_after_update() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO content_status_count AS c (site_id, bucket, n)
    SELECT site_id, bucket, sum(d) FROM (
        SELECT site_id, CASE WHEN trashed_at IS NULL THEN status ELSE 'trash' END AS bucket, 1 AS d FROM new_rows
        UNION ALL
        SELECT site_id, 'all', 1 FROM new_rows WHERE trashed_at IS NULL
        UNION ALL
        SELECT site_id, CASE WHEN trashed_at IS NULL THEN status ELSE 'trash' END, -1 FROM old_rows
        UNION ALL
        SELECT site_id, 'all', -1 FROM old_rows WHERE trashed_at IS NULL
    ) x GROUP BY site_id, bucket HAVING sum(d) <> 0
    ON CONFLICT (site_id, bucket) DO UPDATE SET n = c.n + excluded.n;
    RETURN NULL;
END $$;

CREATE TRIGGER content_count_ins AFTER INSERT ON content_item
    REFERENCING NEW TABLE AS new_rows FOR EACH STATEMENT EXECUTE FUNCTION content_count_after_insert();
CREATE TRIGGER content_count_del AFTER DELETE ON content_item
    REFERENCING OLD TABLE AS old_rows FOR EACH STATEMENT EXECUTE FUNCTION content_count_after_delete();
CREATE TRIGGER content_count_upd AFTER UPDATE ON content_item
    REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows FOR EACH STATEMENT EXECUTE FUNCTION content_count_after_update();
