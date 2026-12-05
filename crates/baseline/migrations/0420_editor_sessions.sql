-- The inline editor (C05–C08, C16, X05, X06): working copies and presence.
--
-- Revisions are immutable, and a revision per autosave would bury the history. So the editor
-- autosaves into a working copy, one per editing session, and turns it into one revision when
-- the session ends: Send for review, accepting a suggestion, leaving the page, or 10 minutes
-- without an edit (`admin::editor::session`). A working copy is always valid draft content.

CREATE TABLE editor_working_copy (
    session_id        uuid PRIMARY KEY,                -- made by the editor page, one per visit
    item_id           uuid NOT NULL REFERENCES content_item (id) ON DELETE CASCADE,
    author_id         uuid NOT NULL,
    -- The revision this session started from. The commit is checked against it.
    base_revision_id  uuid NOT NULL REFERENCES content_revision (id) ON DELETE CASCADE,
    title             text NOT NULL,
    field_values      jsonb NOT NULL CHECK (jsonb_typeof(field_values) = 'object'),
    sections          jsonb NOT NULL CHECK (jsonb_typeof(sections) = 'array'),
    -- Bumped on every autosave; the client sends the one it last saw.
    version           integer NOT NULL DEFAULT 1,
    created_at        timestamptz NOT NULL DEFAULT now(),
    updated_at        timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX editor_working_copy_item ON editor_working_copy (item_id, author_id, updated_at DESC);
CREATE INDEX editor_working_copy_idle ON editor_working_copy (updated_at);

-- Who has the editor open (X05). A heartbeat every 15 seconds; rows older than a minute are
-- ignored and swept.
CREATE TABLE editor_presence (
    item_id       uuid NOT NULL REFERENCES content_item (id) ON DELETE CASCADE,
    session_id    uuid NOT NULL,
    principal_id  uuid NOT NULL,
    name          text NOT NULL,
    kind          text NOT NULL DEFAULT 'person' CHECK (kind IN ('person', 'agent')),
    -- The section being edited, if any.
    section_id    uuid,
    -- Set when someone takes over this session's section: who, so the editor can say so.
    taken_over_by text,
    seen_at       timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (item_id, session_id)
);
CREATE INDEX editor_presence_seen ON editor_presence (seen_at);
