-- Agents: credentials, policy and limits, approval requests and the call log (P07–P10, R07).
-- Owned by `agents` and `mcp`. Range 0360–0379.

-- How much an agent may do alone (P08 step 3). Everything it does is still limited by its role.
--   act_alone  writes go through, within its role
--   draft      drafts go through; publishing, deleting and structure or people changes wait for a person
--   suggest    edits to sections become suggestions (C08); every other write waits for a person
--   read_only  reads only; writes are refused
ALTER TABLE agent
    ADD COLUMN description       text NOT NULL DEFAULT '',
    -- Shown under the name: "Claude, over MCP", "Scheduled job, API token".
    ADD COLUMN connects_as       text NOT NULL DEFAULT '',
    ADD COLUMN policy            text NOT NULL DEFAULT 'suggest'
                                 CHECK (policy IN ('act_alone', 'draft', 'suggest', 'read_only')),
    -- Limits (P08 step 4). Empty means no limit.
    ADD COLUMN departments       text[] NOT NULL DEFAULT '{}',
    ADD COLUMN content_types     text[] NOT NULL DEFAULT '{}',
    -- Writes per rolling hour; 0 means no limit.
    ADD COLUMN actions_per_hour  integer NOT NULL DEFAULT 0 CHECK (actions_per_hour >= 0);

-- Bearer tokens: `bl_agt_` + 32 base62 characters. Only the SHA-256 is stored.
CREATE TABLE agent_token (
    id               uuid PRIMARY KEY,
    agent_id         uuid NOT NULL REFERENCES agent (id) ON DELETE CASCADE,
    token_hash       bytea NOT NULL UNIQUE,
    -- Last four characters, for "Ends in …Fe6J".
    hint             text NOT NULL,
    -- 'api': made on the agent's page. 'oauth': issued to an MCP client by /oauth/token.
    kind             text NOT NULL DEFAULT 'api' CHECK (kind IN ('api', 'oauth')),
    oauth_client_id  text,
    oauth_grant_id   uuid,
    created_by       uuid REFERENCES principal (id) ON DELETE SET NULL,
    created_at       timestamptz NOT NULL DEFAULT now(),
    expires_at       timestamptz NOT NULL,
    -- Written at most once a minute.
    last_used_at     timestamptz,
    revoked_at       timestamptz,
    revoked_by       uuid REFERENCES principal (id) ON DELETE SET NULL
);
CREATE INDEX agent_token_agent_idx ON agent_token (agent_id, created_at DESC);
CREATE INDEX agent_token_grant_idx ON agent_token (oauth_grant_id) WHERE oauth_grant_id IS NOT NULL;

-- A write the agent's policy did not let it make alone (P10). Holds the exact request, so
-- approving replays it as the agent.
CREATE TABLE agent_approval (
    id              uuid PRIMARY KEY,                 -- UUID v7
    agent_id        uuid NOT NULL REFERENCES agent (id) ON DELETE CASCADE,
    operation       text NOT NULL,                    -- registry name, e.g. content.transition
    -- For the filter chips: publish, create, delete, change.
    verb            text NOT NULL,
    method          text NOT NULL,
    uri             text NOT NULL,                    -- path and query, as the agent sent it
    body            jsonb,                            -- the exact payload
    args            jsonb NOT NULL DEFAULT '{}',
    target_type     text,
    target_id       text,
    target_label    text NOT NULL DEFAULT '',         -- "Transfer station holiday hours"
    summary         text NOT NULL DEFAULT '',         -- "News, 84 words changed"
    note            text NOT NULL DEFAULT '',         -- the agent's own words, if it gave any
    preview         jsonb,                            -- a diff, where one can be made
    status          text NOT NULL DEFAULT 'pending'
                    CHECK (status IN ('pending', 'approved', 'declined', 'failed')),
    created_at      timestamptz NOT NULL DEFAULT now(),
    decided_by      uuid REFERENCES principal (id) ON DELETE SET NULL,
    decided_at      timestamptz,
    decline_reason  text,
    result_status   integer,
    result          jsonb,
    CHECK ((status = 'pending') = (decided_by IS NULL)),
    CHECK (status <> 'declined' OR decline_reason IS NOT NULL)
);
CREATE INDEX agent_approval_pending_idx ON agent_approval (created_at) WHERE status = 'pending';
CREATE INDEX agent_approval_agent_idx ON agent_approval (agent_id, created_at DESC);

-- Every call an agent makes, over MCP or plain HTTP (R07, P09). Append-only, like audit_event.
CREATE TABLE agent_call (
    id             uuid PRIMARY KEY,                  -- UUID v7, so ids sort by time
    at             timestamptz NOT NULL DEFAULT now(),
    agent_id       uuid NOT NULL,
    via            text NOT NULL CHECK (via IN ('mcp', 'http', 'approval')),
    tool           text NOT NULL,                     -- registry name
    write          boolean NOT NULL,
    args           jsonb,                             -- a short summary, never secrets
    target_type    text,
    target_id      text,
    -- done, waiting (for approval), suggested, declined (by a person), denied (by policy,
    -- permission or limit), error.
    result         text NOT NULL CHECK (result IN ('done', 'waiting', 'suggested', 'declined', 'denied', 'error')),
    status_code    integer NOT NULL,
    error          text,
    duration_us    integer NOT NULL,
    approval_id    uuid,
    approved_by    uuid
);
-- Lists page by id (time-ordered); "today" counts by agent and time.
CREATE INDEX agent_call_agent_idx ON agent_call (agent_id, id DESC);
CREATE INDEX agent_call_tool_idx ON agent_call (tool, id DESC);
CREATE INDEX agent_call_result_idx ON agent_call (result, id DESC);
CREATE INDEX agent_call_agent_at_idx ON agent_call (agent_id, at);
CREATE INDEX agent_call_at_idx ON agent_call (at);

REVOKE UPDATE, DELETE, TRUNCATE ON agent_call FROM PUBLIC;
CREATE TRIGGER agent_call_no_update BEFORE UPDATE OR DELETE ON agent_call
    FOR EACH ROW EXECUTE FUNCTION audit_event_append_only();
CREATE TRIGGER agent_call_no_truncate BEFORE TRUNCATE ON agent_call
    FOR EACH STATEMENT EXECUTE FUNCTION audit_event_append_only();
