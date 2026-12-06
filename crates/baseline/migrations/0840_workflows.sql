-- Custom workflows (S17, S18). Owned by `content::workflows`. Range 0840–0859.
--
-- A workflow is a set of named states and the moves between them. Every state has one of the
-- five status shapes (draft, in_review, scheduled, published, archived), and content_item.status
-- keeps holding that shape, so "is it public?" stays the same cheap check it always was.
-- content_item.state_id says which named state an item is in when a workflow has more than one
-- state of a shape; NULL means the workflow's first state of the item's shape.

CREATE TABLE workflow (
    id          uuid PRIMARY KEY,
    name        text NOT NULL UNIQUE CHECK (length(btrim(name)) BETWEEN 1 AND 80),
    -- The one Baseline ships with. It cannot be deleted, and new content types use it.
    built_in    boolean NOT NULL DEFAULT false,
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX workflow_one_built_in ON workflow (built_in) WHERE built_in;

CREATE TABLE workflow_state (
    id           uuid PRIMARY KEY,
    workflow_id  uuid NOT NULL REFERENCES workflow (id) ON DELETE CASCADE,
    name         text NOT NULL CHECK (length(btrim(name)) BETWEEN 1 AND 60),
    shape        text NOT NULL
                 CHECK (shape IN ('draft', 'in_review', 'scheduled', 'published', 'archived')),
    -- Left to right on S18.
    position     integer NOT NULL,
    UNIQUE (workflow_id, name)
);
CREATE INDEX workflow_state_by_shape ON workflow_state (workflow_id, shape, position);

-- Who may move content from one state to another.
--   roles   NULL: anyone whose role has the permission the move needs (content.edit,
--           content.review or content.publish), as in v1. Otherwise the roles that may.
--   agents  whether agents may (still within their own role and policy).
CREATE TABLE workflow_transition (
    id           uuid PRIMARY KEY,
    workflow_id  uuid NOT NULL REFERENCES workflow (id) ON DELETE CASCADE,
    name         text NOT NULL CHECK (length(btrim(name)) BETWEEN 1 AND 60),
    from_state   uuid NOT NULL REFERENCES workflow_state (id) ON DELETE CASCADE,
    to_state     uuid NOT NULL REFERENCES workflow_state (id) ON DELETE CASCADE,
    roles        uuid[],
    agents       boolean NOT NULL DEFAULT true,
    position     integer NOT NULL DEFAULT 0,
    UNIQUE (from_state, to_state),
    CHECK (from_state <> to_state)
);
CREATE INDEX workflow_transition_from ON workflow_transition (from_state);
CREATE INDEX workflow_transition_workflow ON workflow_transition (workflow_id, position);

-- The v1 workflow, exactly: same states, same moves, same permissions.
INSERT INTO workflow (id, name, built_in) VALUES
    ('01938a00-0000-7000-8000-0000000f0001', 'Standard', true);
INSERT INTO workflow_state (id, workflow_id, name, shape, position) VALUES
    ('01938a00-0000-7000-8000-0000000f0101', '01938a00-0000-7000-8000-0000000f0001', 'Draft', 'draft', 0),
    ('01938a00-0000-7000-8000-0000000f0102', '01938a00-0000-7000-8000-0000000f0001', 'In review', 'in_review', 1),
    ('01938a00-0000-7000-8000-0000000f0103', '01938a00-0000-7000-8000-0000000f0001', 'Scheduled', 'scheduled', 2),
    ('01938a00-0000-7000-8000-0000000f0104', '01938a00-0000-7000-8000-0000000f0001', 'Published', 'published', 3),
    ('01938a00-0000-7000-8000-0000000f0105', '01938a00-0000-7000-8000-0000000f0001', 'Archived', 'archived', 4);
INSERT INTO workflow_transition (id, workflow_id, name, from_state, to_state, position) VALUES
    ('01938a00-0000-7000-8000-0000000f0201', '01938a00-0000-7000-8000-0000000f0001', 'Send for review',     '01938a00-0000-7000-8000-0000000f0101', '01938a00-0000-7000-8000-0000000f0102', 0),
    ('01938a00-0000-7000-8000-0000000f0202', '01938a00-0000-7000-8000-0000000f0001', 'Approve and publish', '01938a00-0000-7000-8000-0000000f0102', '01938a00-0000-7000-8000-0000000f0104', 1),
    ('01938a00-0000-7000-8000-0000000f0203', '01938a00-0000-7000-8000-0000000f0001', 'Request changes',     '01938a00-0000-7000-8000-0000000f0102', '01938a00-0000-7000-8000-0000000f0101', 2),
    ('01938a00-0000-7000-8000-0000000f0204', '01938a00-0000-7000-8000-0000000f0001', 'Publish',             '01938a00-0000-7000-8000-0000000f0101', '01938a00-0000-7000-8000-0000000f0104', 3),
    ('01938a00-0000-7000-8000-0000000f0205', '01938a00-0000-7000-8000-0000000f0001', 'Schedule',            '01938a00-0000-7000-8000-0000000f0101', '01938a00-0000-7000-8000-0000000f0103', 4),
    ('01938a00-0000-7000-8000-0000000f0206', '01938a00-0000-7000-8000-0000000f0001', 'Schedule',            '01938a00-0000-7000-8000-0000000f0102', '01938a00-0000-7000-8000-0000000f0103', 5),
    ('01938a00-0000-7000-8000-0000000f0207', '01938a00-0000-7000-8000-0000000f0001', 'Publish now',         '01938a00-0000-7000-8000-0000000f0103', '01938a00-0000-7000-8000-0000000f0104', 6),
    ('01938a00-0000-7000-8000-0000000f0208', '01938a00-0000-7000-8000-0000000f0001', 'Unschedule',          '01938a00-0000-7000-8000-0000000f0103', '01938a00-0000-7000-8000-0000000f0101', 7),
    ('01938a00-0000-7000-8000-0000000f0209', '01938a00-0000-7000-8000-0000000f0001', 'Unpublish',           '01938a00-0000-7000-8000-0000000f0104', '01938a00-0000-7000-8000-0000000f0101', 8),
    ('01938a00-0000-7000-8000-0000000f020a', '01938a00-0000-7000-8000-0000000f0001', 'Archive',             '01938a00-0000-7000-8000-0000000f0104', '01938a00-0000-7000-8000-0000000f0105', 9),
    ('01938a00-0000-7000-8000-0000000f020b', '01938a00-0000-7000-8000-0000000f0001', 'Archive',             '01938a00-0000-7000-8000-0000000f0101', '01938a00-0000-7000-8000-0000000f0105', 10),
    ('01938a00-0000-7000-8000-0000000f020c', '01938a00-0000-7000-8000-0000000f0001', 'Archive',             '01938a00-0000-7000-8000-0000000f0102', '01938a00-0000-7000-8000-0000000f0105', 11),
    ('01938a00-0000-7000-8000-0000000f020d', '01938a00-0000-7000-8000-0000000f0001', 'Unarchive',           '01938a00-0000-7000-8000-0000000f0105', '01938a00-0000-7000-8000-0000000f0101', 12);

-- Every content type has a workflow; the built-in one unless chosen otherwise. A workflow a
-- type uses cannot be deleted.
ALTER TABLE content_type
    ADD COLUMN workflow_id uuid NOT NULL DEFAULT '01938a00-0000-7000-8000-0000000f0001'
        REFERENCES workflow (id) ON DELETE RESTRICT;
CREATE INDEX content_type_workflow ON content_type (workflow_id);

ALTER TABLE content_item
    ADD COLUMN state_id uuid REFERENCES workflow_state (id) ON DELETE SET NULL;

-- A status change that does not name a state (saving over a published page, the scheduler,
-- anything older than workflows) puts the item in its workflow's first state of the new shape.
CREATE FUNCTION content_item_state_follows_status() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.status <> OLD.status AND NEW.state_id IS NOT DISTINCT FROM OLD.state_id THEN
        NEW.state_id := NULL;
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER content_item_state_follows_status BEFORE UPDATE OF status ON content_item
    FOR EACH ROW EXECUTE FUNCTION content_item_state_follows_status();

-- The named state an item is in: its own state when that is in its type's workflow and has the
-- item's shape, else the workflow's first state of that shape. NULL when the workflow has no
-- state of that shape (the type moved to a workflow without one).
CREATE FUNCTION workflow_item_state(p_type text, p_status text, p_state uuid) RETURNS uuid
LANGUAGE sql STABLE AS $$
    SELECT s.id FROM content_type ct
      JOIN workflow_state s ON s.workflow_id = ct.workflow_id
     WHERE ct.machine_name = p_type AND s.shape = p_status
     ORDER BY (s.id = p_state) DESC, s.position
     LIMIT 1
$$;
