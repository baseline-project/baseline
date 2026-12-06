-- M05 collections: media grouped by topic or department. Owned by `media`. Range 0820–0839.
-- A file can be in any number of collections; deleting a collection keeps its files.

CREATE TABLE media_collection (
    id          uuid PRIMARY KEY,                          -- UUID v7, made in Rust
    site_id     uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    name        text NOT NULL CHECK (length(btrim(name)) BETWEEN 1 AND 80),
    created_by  uuid,                                      -- principal id
    created_at  timestamptz NOT NULL DEFAULT now(),
    -- "Last changed": a rename, or a file added or removed.
    updated_by  uuid,                                      -- principal id
    updated_at  timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX media_collection_name ON media_collection (site_id, lower(name));

CREATE TABLE media_collection_item (
    collection_id  uuid NOT NULL REFERENCES media_collection (id) ON DELETE CASCADE,
    media_id       uuid NOT NULL REFERENCES media (id) ON DELETE CASCADE,
    added_by       uuid,                                   -- principal id
    added_at       timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (collection_id, media_id)
);
-- "Which collections is this file in" (M03) and the library filter's join.
CREATE INDEX media_collection_item_media ON media_collection_item (media_id);

-- Who can add files to (and take them out of) a collection, besides site administrators: roles
-- and single people or agents. None at all reads "Admins only".
CREATE TABLE media_collection_access (
    collection_id  uuid NOT NULL REFERENCES media_collection (id) ON DELETE CASCADE,
    role_id        uuid REFERENCES role (id) ON DELETE CASCADE,
    principal_id   uuid REFERENCES principal (id) ON DELETE CASCADE,
    CHECK ((role_id IS NULL) <> (principal_id IS NULL))
);
CREATE UNIQUE INDEX media_collection_access_role
    ON media_collection_access (collection_id, role_id) WHERE role_id IS NOT NULL;
CREATE UNIQUE INDEX media_collection_access_principal
    ON media_collection_access (collection_id, principal_id) WHERE principal_id IS NOT NULL;
