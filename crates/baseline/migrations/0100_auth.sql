-- Identity and sign-in: principals (people and agents), roles, sessions,
-- passkeys, password + TOTP, invitations and resets, OIDC single sign-on.
-- Owned by `auth`. Range 0100–0199.

-- A principal is anyone who can act: a person or an agent. Authorship and the
-- audit log point here, so they can name either.
CREATE TABLE principal (
    id          uuid PRIMARY KEY,
    kind        text NOT NULL CHECK (kind IN ('person', 'agent')),
    created_at  timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE role (
    id           uuid PRIMARY KEY,
    slug         text NOT NULL UNIQUE CHECK (slug ~ '^[a-z0-9_]+$'),
    name         text NOT NULL,
    description  text NOT NULL DEFAULT '',
    -- Permission strings, e.g. 'people.view'. '*' grants everything.
    permissions  text[] NOT NULL DEFAULT '{}',
    created_at   timestamptz NOT NULL DEFAULT now(),
    updated_at   timestamptz NOT NULL DEFAULT now()
);

INSERT INTO role (id, slug, name, description, permissions) VALUES
    ('01938a00-0000-7000-8000-000000000001', 'administrator', 'Site administrator',
     'Can do everything, including people, structure and settings.', '{*}');

CREATE TABLE oidc_provider (
    id                  uuid PRIMARY KEY,
    name                text NOT NULL,
    -- Shown under the name, e.g. 'Microsoft Entra ID'.
    vendor              text NOT NULL DEFAULT '',
    issuer_url          text NOT NULL,
    client_id           text NOT NULL,
    -- AES-256-GCM with BASELINE_SECRET_KEY: 12-byte nonce, then ciphertext.
    client_secret_enc   bytea,
    -- Last four characters, for "ends in 4f2a".
    client_secret_hint  text NOT NULL DEFAULT '',
    redirect_url        text NOT NULL,
    enabled             boolean NOT NULL DEFAULT true,
    sso_only            boolean NOT NULL DEFAULT false,
    jit_create          boolean NOT NULL DEFAULT false,
    single_logout       boolean NOT NULL DEFAULT false,
    scopes              text[] NOT NULL DEFAULT '{openid,email,profile}',
    groups_claim        text NOT NULL DEFAULT 'groups',
    default_role_id     uuid REFERENCES role (id) ON DELETE SET NULL,
    remove_stale_roles  boolean NOT NULL DEFAULT true,
    last_test_ok        boolean,
    last_test_at        timestamptz,
    last_test_message   text NOT NULL DEFAULT '',
    created_at          timestamptz NOT NULL DEFAULT now(),
    updated_at          timestamptz NOT NULL DEFAULT now()
);

-- One provider per domain; lookup by domain on every sign-in start.
CREATE TABLE oidc_domain (
    domain       text PRIMARY KEY CHECK (domain = lower(domain)),
    provider_id  uuid NOT NULL REFERENCES oidc_provider (id) ON DELETE CASCADE
);
CREATE INDEX oidc_domain_provider_idx ON oidc_domain (provider_id);

CREATE TABLE oidc_role_rule (
    id           uuid PRIMARY KEY,
    provider_id  uuid NOT NULL REFERENCES oidc_provider (id) ON DELETE CASCADE,
    position     integer NOT NULL,
    group_name   text NOT NULL,
    role_id      uuid NOT NULL REFERENCES role (id) ON DELETE CASCADE,
    -- Empty means all departments.
    departments  text[] NOT NULL DEFAULT '{}'
);
CREATE INDEX oidc_role_rule_provider_idx ON oidc_role_rule (provider_id, position);

CREATE TABLE person (
    id                   uuid PRIMARY KEY REFERENCES principal (id) ON DELETE CASCADE,
    name                 text NOT NULL DEFAULT '',
    email                text NOT NULL,
    status               text NOT NULL DEFAULT 'invited'
                         CHECK (status IN ('active', 'invited', 'suspended')),
    -- Break-glass: may always sign in with a passkey, even on an SSO-only domain.
    emergency_access     boolean NOT NULL DEFAULT false,
    -- Argon2id PHC string.
    password_hash        text,
    sso_provider_id      uuid REFERENCES oidc_provider (id) ON DELETE SET NULL,
    sso_subject          text,
    sso_groups           text[] NOT NULL DEFAULT '{}',
    last_sign_in_at      timestamptz,
    last_sign_in_method  text,
    created_at           timestamptz NOT NULL DEFAULT now(),
    updated_at           timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX person_email_key ON person (lower(email));
CREATE UNIQUE INDEX person_sso_subject_key ON person (sso_provider_id, sso_subject)
    WHERE sso_subject IS NOT NULL;

-- Agents are principals too. Kept minimal for now; MCP comes later.
CREATE TABLE agent (
    id          uuid PRIMARY KEY REFERENCES principal (id) ON DELETE CASCADE,
    name        text NOT NULL,
    status      text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'suspended')),
    created_by  uuid REFERENCES principal (id) ON DELETE SET NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now()
);

-- Role grants. Keyed by principal because agents hold roles too.
-- source 'sso' rows come from role mapping and are re-applied at every SSO sign-in.
CREATE TABLE principal_role (
    principal_id  uuid NOT NULL REFERENCES principal (id) ON DELETE CASCADE,
    role_id       uuid NOT NULL REFERENCES role (id) ON DELETE CASCADE,
    source        text NOT NULL DEFAULT 'manual' CHECK (source IN ('manual', 'sso')),
    provider_id   uuid REFERENCES oidc_provider (id) ON DELETE CASCADE,
    -- Empty means all departments.
    departments   text[] NOT NULL DEFAULT '{}',
    created_at    timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (principal_id, role_id)
);
CREATE INDEX principal_role_role_idx ON principal_role (role_id);

CREATE TABLE auth_session (
    id            uuid PRIMARY KEY,
    principal_id  uuid NOT NULL REFERENCES principal (id) ON DELETE CASCADE,
    -- SHA-256 of the cookie token; the token itself is never stored.
    token_hash    bytea NOT NULL UNIQUE,
    method        text NOT NULL CHECK (method IN ('passkey', 'password', 'sso')),
    provider_id   uuid REFERENCES oidc_provider (id) ON DELETE SET NULL,
    user_agent    text NOT NULL DEFAULT '',
    ip            text,
    created_at    timestamptz NOT NULL DEFAULT now(),
    last_seen_at  timestamptz NOT NULL DEFAULT now(),
    -- Absolute expiry. Idle expiry is last_seen_at + the configured idle time.
    expires_at    timestamptz NOT NULL
);
CREATE INDEX auth_session_principal_idx ON auth_session (principal_id);

CREATE TABLE passkey (
    id             uuid PRIMARY KEY,
    person_id      uuid NOT NULL REFERENCES person (id) ON DELETE CASCADE,
    credential_id  bytea NOT NULL UNIQUE,
    name           text NOT NULL,
    -- webauthn_rs::Passkey, serialised. Holds the public key and counter.
    passkey        jsonb NOT NULL,
    created_at     timestamptz NOT NULL DEFAULT now(),
    last_used_at   timestamptz
);
CREATE INDEX passkey_person_idx ON passkey (person_id);

CREATE TABLE totp (
    person_id     uuid PRIMARY KEY REFERENCES person (id) ON DELETE CASCADE,
    -- AES-256-GCM with BASELINE_SECRET_KEY.
    secret_enc    bytea NOT NULL,
    -- Last accepted time step, so a code cannot be replayed.
    last_step     bigint NOT NULL DEFAULT 0,
    created_at    timestamptz NOT NULL DEFAULT now(),
    last_used_at  timestamptz
);

CREATE TABLE recovery_code (
    id          uuid PRIMARY KEY,
    person_id   uuid NOT NULL REFERENCES person (id) ON DELETE CASCADE,
    -- SHA-256 of an 80-bit random code.
    code_hash   bytea NOT NULL,
    used_at     timestamptz,
    created_at  timestamptz NOT NULL DEFAULT now(),
    UNIQUE (person_id, code_hash)
);

-- Short-lived, single-use ceremony state: passkey challenges, OIDC state,
-- the step between password and second step, TOTP setup.
CREATE TABLE auth_challenge (
    token_hash    bytea PRIMARY KEY,
    kind          text NOT NULL,
    principal_id  uuid REFERENCES principal (id) ON DELETE CASCADE,
    data          jsonb NOT NULL DEFAULT '{}',
    expires_at    timestamptz NOT NULL,
    created_at    timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX auth_challenge_expires_idx ON auth_challenge (expires_at);

CREATE TABLE invitation (
    id           uuid PRIMARY KEY,
    person_id    uuid NOT NULL REFERENCES person (id) ON DELETE CASCADE,
    token_hash   bytea NOT NULL UNIQUE,
    invited_by   uuid REFERENCES principal (id) ON DELETE SET NULL,
    expires_at   timestamptz NOT NULL,
    accepted_at  timestamptz,
    created_at   timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX invitation_person_idx ON invitation (person_id);

CREATE TABLE access_reset (
    id          uuid PRIMARY KEY,
    person_id   uuid NOT NULL REFERENCES person (id) ON DELETE CASCADE,
    token_hash  bytea NOT NULL UNIQUE,
    expires_at  timestamptz NOT NULL,
    used_at     timestamptz,
    created_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX access_reset_person_idx ON access_reset (person_id);

-- Sign-in rate limits, per account and per IP. Unlogged: losing it in a crash is fine.
CREATE UNLOGGED TABLE auth_throttle (
    key           text PRIMARY KEY,
    window_start  timestamptz NOT NULL,
    failures      integer NOT NULL
);
