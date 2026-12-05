-- People and agents screens (P01–P11, R07). Owned by `admin::people` and `admin::agents`.
-- Range 0440–0459.

-- The audit log (P11) groups actions for its "Any action" filter. Immutable, so it can be
-- indexed: a filtered page is one index range scan however rare the group is.
CREATE FUNCTION audit_category(action text) RETURNS text
    LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT CASE
        WHEN action LIKE 'content.%' OR action LIKE 'suggestion.%' THEN 'content'
        WHEN action LIKE 'media.%' THEN 'media'
        WHEN action LIKE 'content_type.%' OR action LIKE 'section_type.%'
          OR action LIKE 'redirect.%' OR action LIKE 'structure.%' THEN 'structure'
        WHEN action LIKE 'agent.%' THEN 'agents'
        WHEN action LIKE 'auth.%' OR action LIKE 'passkey.%' OR action LIKE 'password.%'
          OR action LIKE 'totp.%' OR action LIKE 'recovery_codes.%' THEN 'sign_in'
        WHEN action LIKE 'person.%' OR action LIKE 'role.%' OR action LIKE 'invitation.%' THEN 'people'
        ELSE 'settings'
    END
$$;

-- Pages of the log go newest first by id (UUID v7, so id order is time order); a date range
-- is an id range. These two cover "one person or agent" and "one kind of action".
CREATE INDEX audit_event_actor_id ON audit_event (actor_id, id DESC);
CREATE INDEX audit_event_category ON audit_event (audit_category(action), id DESC);

