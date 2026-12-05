-- OAuth 2.1 for MCP clients (authorization code with PKCE, dynamic client registration,
-- refresh token rotation). A person approves each grant and picks the agent it acts as.
-- Owned by `mcp::oauth`. Range 0360–0379.

-- Registered clients (RFC 7591). Public clients only: no client secrets.
CREATE TABLE oauth_client (
    id             text PRIMARY KEY,                  -- `blc_` + random
    name           text NOT NULL,
    uri            text NOT NULL DEFAULT '',
    redirect_uris  text[] NOT NULL CHECK (cardinality(redirect_uris) > 0),
    created_at     timestamptz NOT NULL DEFAULT now(),
    last_used_at   timestamptz
);

-- One authorization request, from /oauth/authorize to the code being exchanged.
CREATE TABLE oauth_grant (
    id              uuid PRIMARY KEY,
    client_id       text NOT NULL REFERENCES oauth_client (id) ON DELETE CASCADE,
    redirect_uri    text NOT NULL,
    code_challenge  text NOT NULL,                    -- S256 only
    state           text,
    scope           text NOT NULL DEFAULT '',
    resource        text,
    status          text NOT NULL DEFAULT 'pending'
                    CHECK (status IN ('pending', 'approved', 'denied', 'used')),
    agent_id        uuid REFERENCES agent (id) ON DELETE CASCADE,
    decided_by      uuid REFERENCES principal (id) ON DELETE SET NULL,
    decided_at      timestamptz,
    code_hash       bytea UNIQUE,
    created_at      timestamptz NOT NULL DEFAULT now(),
    -- The request expires 10 minutes after it starts; the code 10 minutes after approval.
    expires_at      timestamptz NOT NULL
);
CREATE INDEX oauth_grant_expires_idx ON oauth_grant (expires_at);

-- Refresh tokens (`bl_agr_` + random), rotated on every use. Reusing a spent one revokes
-- everything issued from the same grant.
CREATE TABLE oauth_refresh (
    token_hash  bytea PRIMARY KEY,
    id          uuid NOT NULL UNIQUE,
    grant_id    uuid NOT NULL REFERENCES oauth_grant (id) ON DELETE CASCADE,
    agent_id    uuid NOT NULL REFERENCES agent (id) ON DELETE CASCADE,
    client_id   text NOT NULL REFERENCES oauth_client (id) ON DELETE CASCADE,
    created_at  timestamptz NOT NULL DEFAULT now(),
    expires_at  timestamptz NOT NULL,
    used_at     timestamptz,
    revoked_at  timestamptz
);
CREATE INDEX oauth_refresh_grant_idx ON oauth_refresh (grant_id);
CREATE INDEX oauth_refresh_agent_idx ON oauth_refresh (agent_id);

ALTER TABLE agent_token
    ADD CONSTRAINT agent_token_client_fk FOREIGN KEY (oauth_client_id)
        REFERENCES oauth_client (id) ON DELETE CASCADE,
    ADD CONSTRAINT agent_token_grant_fk FOREIGN KEY (oauth_grant_id)
        REFERENCES oauth_grant (id) ON DELETE CASCADE;
