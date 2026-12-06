-- SCIM 2.0 provisioning (RFC 7643, RFC 7644): an identity provider creates, updates, turns off
-- and groups people over /scim/v2. Owned by `scim`. Range 0920–0939.
--
-- Provisioning is per single sign-on provider and per site: each site makes its own token on
-- T12, and a token reaches only the users and groups provisioned on its own site. People are
-- the install's; what a site's provisioning links to them is the site's.

-- One provider provisioning one site. Its changes are made, and logged, as its own agent
-- ("Town staff accounts provisioning"), so the audit log names who did them.
CREATE TABLE scim_client (
    provider_id     uuid NOT NULL REFERENCES oidc_provider (id) ON DELETE CASCADE,
    site_id         uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    agent_id        uuid NOT NULL REFERENCES agent (id) ON DELETE CASCADE,
    -- The last request with a good token (written at most once a minute for reads).
    last_sync_at    timestamptz,
    -- The last change, in words: "Turned off the account of Sam Lee".
    last_change     text NOT NULL DEFAULT '',
    last_change_at  timestamptz,
    created_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (provider_id, site_id)
);

-- Bearer tokens: `bl_scim_` + 32 base62 characters. Only the SHA-256 is stored. Making a new
-- token revokes the one before.
CREATE TABLE scim_token (
    id            uuid PRIMARY KEY,
    provider_id   uuid NOT NULL,
    site_id       uuid NOT NULL,
    token_hash    bytea NOT NULL UNIQUE,
    hint          text NOT NULL,
    created_by    uuid REFERENCES principal (id) ON DELETE SET NULL,
    created_at    timestamptz NOT NULL DEFAULT now(),
    last_used_at  timestamptz,
    revoked_at    timestamptz,
    FOREIGN KEY (provider_id, site_id) REFERENCES scim_client (provider_id, site_id) ON DELETE CASCADE
);
CREATE INDEX scim_token_client ON scim_token (provider_id, site_id, created_at DESC);

-- A SCIM User: a person as one site's provisioning knows them. `id` is the SCIM id, its own
-- (not the person's), so two sites never share one. DELETE sets `deleted_at` and turns the
-- person off; the person is never deleted.
CREATE TABLE scim_user (
    id           uuid PRIMARY KEY,
    provider_id  uuid NOT NULL,
    site_id      uuid NOT NULL,
    person_id    uuid NOT NULL REFERENCES person (id) ON DELETE CASCADE,
    user_name    text NOT NULL,
    external_id  text,
    active       boolean NOT NULL DEFAULT true,
    -- What the provider sent that has no column: name parts, title, the enterprise extension.
    attrs        jsonb NOT NULL DEFAULT '{}',
    created_at   timestamptz NOT NULL DEFAULT now(),
    updated_at   timestamptz NOT NULL DEFAULT now(),
    deleted_at   timestamptz,
    FOREIGN KEY (provider_id, site_id) REFERENCES scim_client (provider_id, site_id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX scim_user_person ON scim_user (provider_id, site_id, person_id);
CREATE UNIQUE INDEX scim_user_name ON scim_user (provider_id, site_id, lower(user_name))
    WHERE deleted_at IS NULL;
CREATE INDEX scim_user_external ON scim_user (provider_id, site_id, external_id)
    WHERE external_id IS NOT NULL;
CREATE INDEX scim_user_list ON scim_user (provider_id, site_id, id) WHERE deleted_at IS NULL;

-- A SCIM Group. Its display name is matched against the provider's role mapping (P12) on this
-- site; a group no rule names is kept and gives nothing.
CREATE TABLE scim_group (
    id            uuid PRIMARY KEY,
    provider_id   uuid NOT NULL,
    site_id       uuid NOT NULL,
    display_name  text NOT NULL CHECK (display_name <> ''),
    external_id   text,
    created_at    timestamptz NOT NULL DEFAULT now(),
    updated_at    timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (provider_id, site_id) REFERENCES scim_client (provider_id, site_id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX scim_group_name ON scim_group (provider_id, site_id, lower(display_name));
CREATE INDEX scim_group_list ON scim_group (provider_id, site_id, id);

CREATE TABLE scim_member (
    group_id  uuid NOT NULL REFERENCES scim_group (id) ON DELETE CASCADE,
    user_id   uuid NOT NULL REFERENCES scim_user (id) ON DELETE CASCADE,
    PRIMARY KEY (group_id, user_id)
);
CREATE INDEX scim_member_user ON scim_member (user_id);

-- Requests the provisioning refused or failed, for "Recent errors" on T12. The newest 20 per
-- provider and site are kept.
CREATE TABLE scim_error (
    id           uuid PRIMARY KEY,                  -- UUID v7, so ids sort by time
    provider_id  uuid NOT NULL,
    site_id      uuid NOT NULL,
    at           timestamptz NOT NULL DEFAULT now(),
    method       text NOT NULL,
    path         text NOT NULL,
    status       integer NOT NULL,
    scim_type    text,
    detail       text NOT NULL,
    FOREIGN KEY (provider_id, site_id) REFERENCES scim_client (provider_id, site_id) ON DELETE CASCADE
);
CREATE INDEX scim_error_client ON scim_error (provider_id, site_id, id DESC);
