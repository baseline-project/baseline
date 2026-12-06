-- C02 saved views: a named filter set on the content list (C01), kept by one person or agent
-- and optionally shared with everyone in a role. Owned by `content::views`. Range 0800–0819.
--   filters: {"status": "draft", "type": "service", "author": "me", "updated": "month"}
--            "author": "me" means whoever opens the view, not the person who saved it.
CREATE TABLE saved_view (
    id          uuid PRIMARY KEY,
    site_id     uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    -- A principal (person or agent). Not a foreign key: views are kept for audit when
    -- the principal goes, and only the owner (or an administrator) can change them.
    owner_id    uuid NOT NULL,
    name        text NOT NULL CHECK (length(btrim(name)) BETWEEN 1 AND 80),
    filters     jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(filters) = 'object'),
    -- Everyone holding this role sees the view; NULL keeps it to the owner.
    role_id     uuid REFERENCES role (id) ON DELETE SET NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX saved_view_owner ON saved_view (site_id, owner_id);
CREATE INDEX saved_view_role ON saved_view (role_id) WHERE role_id IS NOT NULL;
