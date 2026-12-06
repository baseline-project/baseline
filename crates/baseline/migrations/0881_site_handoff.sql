-- H05: switching site keeps you signed in. Each site answers at its own address and a browser
-- keeps a session cookie per address, so the switch hands the session over: a one-time code,
-- good for a minute, that the other address trades for a session of its own (same person,
-- same sign-in method, same absolute expiry). Owned by `sites::handoff`.
CREATE TABLE site_handoff (
    token_hash  bytea PRIMARY KEY,
    session_id  uuid NOT NULL REFERENCES auth_session (id) ON DELETE CASCADE,
    site_id     uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    expires_at  timestamptz NOT NULL
);
CREATE INDEX site_handoff_expires ON site_handoff (expires_at);
