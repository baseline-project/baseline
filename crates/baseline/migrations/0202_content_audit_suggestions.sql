-- Append-only audit trail for content workflow and editing actions.
CREATE TABLE audit_event (
    id           uuid PRIMARY KEY,                    -- UUID v7, so ids sort by time
    at           timestamptz NOT NULL DEFAULT now(),
    actor_id     uuid NOT NULL,                       -- person or agent principal
    action       text NOT NULL,                       -- e.g. content.publish, redirect.create
    target_type  text NOT NULL,                       -- e.g. content_item, redirect, content_type
    target_id    text NOT NULL,
    before       jsonb,                               -- short summary, not a full copy
    after        jsonb
);
CREATE INDEX audit_event_target ON audit_event (target_type, target_id, at DESC);
CREATE INDEX audit_event_actor ON audit_event (actor_id, at DESC);

-- Append-only. Ordinary roles lose UPDATE, DELETE and TRUNCATE; the trigger also stops the
-- owner and superusers, who are not bound by grants.
REVOKE UPDATE, DELETE, TRUNCATE ON audit_event FROM PUBLIC;
CREATE FUNCTION audit_event_append_only() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'audit_event is append-only' USING ERRCODE = 'insufficient_privilege';
END $$;
CREATE TRIGGER audit_event_no_update BEFORE UPDATE OR DELETE ON audit_event
    FOR EACH ROW EXECUTE FUNCTION audit_event_append_only();
CREATE TRIGGER audit_event_no_truncate BEFORE TRUNCATE ON audit_event
    FOR EACH STATEMENT EXECUTE FUNCTION audit_event_append_only();

-- Agent (or person) suggestions (C08): a pending change to one section of a revision.
CREATE TABLE content_suggestion (
    id                     uuid PRIMARY KEY,
    item_id                uuid NOT NULL REFERENCES content_item (id) ON DELETE CASCADE,
    base_revision_id       uuid NOT NULL REFERENCES content_revision (id) ON DELETE CASCADE,
    section_id             uuid NOT NULL,             -- the section's stable id inside the revision
    proposed_values        jsonb NOT NULL CHECK (jsonb_typeof(proposed_values) = 'object'),
    note                   text NOT NULL DEFAULT '',  -- "suggests 21 days, to match the fee schedule"
    suggested_by           uuid NOT NULL,
    created_at             timestamptz NOT NULL DEFAULT now(),
    status                 text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'accepted', 'dismissed')),
    decided_by             uuid,
    decided_at             timestamptz,
    dismiss_reason         text,
    resulting_revision_id  uuid REFERENCES content_revision (id) ON DELETE SET NULL,
    CHECK ((status = 'pending') = (decided_by IS NULL)),
    CHECK (status <> 'dismissed' OR dismiss_reason IS NOT NULL)
);
CREATE INDEX content_suggestion_pending ON content_suggestion (item_id, created_at) WHERE status = 'pending';
CREATE INDEX content_suggestion_item ON content_suggestion (item_id, created_at DESC);
