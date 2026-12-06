-- More than one site per install (H05). Owned by `sites`. Range 0880–0899.
--
-- Every request is for one site, chosen by its Host (`sites::resolve`). A site's content,
-- media, menus, settings, rendered pages, content types and workflows are its own, and so are
-- the roles people hold on it. People, agents' identities, role definitions and sign-in are the
-- install's.
--
-- New per-site columns follow one rule, so single-site installs and older code keep working:
--   * DEFAULT site_only(): the one site when there is exactly one, else NULL.
--   * site_required(): refuses a NULL once any site exists. With two sites every insert must say
--     which site it is for; nothing lands on a site by accident.
--   * Rows written before the first site exists (the migrations' own seed: content types, the
--     built-in workflow) have NULL, and the first site claims them (site_claim()).

-- The one site when there is exactly one.
CREATE FUNCTION site_only() RETURNS uuid LANGUAGE sql STABLE AS $$
    SELECT CASE WHEN count(*) = 1 THEN (array_agg(id))[1] END FROM site
$$;

CREATE FUNCTION site_required() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.site_id IS NULL AND EXISTS (SELECT 1 FROM site) THEN
        RAISE EXCEPTION 'site_id is required on % once a site exists', TG_TABLE_NAME
            USING ERRCODE = 'not_null_violation';
    END IF;
    RETURN NEW;
END $$;

-- ---- Domains ----------------------------------------------------------------------------
-- Host (lowercase, with the port when not the scheme's default) to site. The site's own
-- address (site.origin) is always its primary domain; site_domain_follow keeps that row.
CREATE TABLE site_domain (
    host        text PRIMARY KEY CHECK (host = lower(host) AND host ~ '^[a-z0-9.-]+(:[0-9]{1,5})?$'),
    site_id     uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    is_primary  boolean NOT NULL DEFAULT false,
    created_at  timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX site_domain_one_primary ON site_domain (site_id) WHERE is_primary;
CREATE INDEX site_domain_site ON site_domain (site_id, host);

-- `https://portalder.gov` → `portalder.gov`; `http://localhost:8090` → `localhost:8090`.
CREATE FUNCTION site_origin_host(origin text) RETURNS text LANGUAGE sql IMMUTABLE AS $$
    SELECT lower(substring(origin FROM '^[a-zA-Z][a-zA-Z0-9+.-]*://([^/?#]+)'))
$$;

CREATE FUNCTION site_domain_follow() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE h text := site_origin_host(NEW.origin);
BEGIN
    IF h IS NULL OR h !~ '^[a-z0-9.-]+(:[0-9]{1,5})?$' THEN
        RETURN NEW;
    END IF;
    IF TG_OP = 'UPDATE' AND OLD.origin IS NOT DISTINCT FROM NEW.origin THEN
        RETURN NEW;
    END IF;
    UPDATE site_domain SET is_primary = false WHERE site_id = NEW.id AND is_primary AND host <> h;
    -- A host another site uses stays that site's.
    INSERT INTO site_domain (host, site_id, is_primary) VALUES (h, NEW.id, true)
        ON CONFLICT (host) DO UPDATE SET is_primary = true WHERE site_domain.site_id = NEW.id;
    RETURN NEW;
END $$;
CREATE TRIGGER site_domain_follow AFTER INSERT OR UPDATE OF origin ON site
    FOR EACH ROW EXECUTE FUNCTION site_domain_follow();

INSERT INTO site_domain (host, site_id, is_primary)
SELECT DISTINCT ON (site_origin_host(origin)) site_origin_host(origin), id, true
  FROM site
 WHERE site_origin_host(origin) ~ '^[a-z0-9.-]+(:[0-9]{1,5})?$'
 ORDER BY site_origin_host(origin), created_at, id;

-- ---- Install administrators ----------------------------------------------------------------
-- May add sites and domains, and change what every site shares (role definitions, sign-in,
-- email, image sizes, single sign-on) once there is more than one site. Whoever administers the
-- install today does.
ALTER TABLE person ADD COLUMN install_admin boolean NOT NULL DEFAULT false;
UPDATE person pe SET install_admin = true
 WHERE EXISTS (SELECT 1 FROM principal_role pr JOIN role r ON r.id = pr.role_id
                WHERE pr.principal_id = pe.id AND '*' = ANY (r.permissions));

-- An agent belongs to the site it was made on.
ALTER TABLE agent ADD COLUMN site_id uuid DEFAULT site_only() REFERENCES site (id) ON DELETE CASCADE;
UPDATE agent SET site_id = site_only();
CREATE INDEX agent_site ON agent (site_id);
CREATE TRIGGER agent_site_required BEFORE INSERT ON agent
    FOR EACH ROW EXECUTE FUNCTION site_required();

-- ---- Roles per site -------------------------------------------------------------------------
ALTER TABLE principal_role ADD COLUMN site_id uuid DEFAULT site_only() REFERENCES site (id) ON DELETE CASCADE;
UPDATE principal_role SET site_id = site_only();
ALTER TABLE principal_role DROP CONSTRAINT principal_role_pkey;
ALTER TABLE principal_role ADD CONSTRAINT principal_role_key
    UNIQUE NULLS NOT DISTINCT (principal_id, role_id, site_id);
CREATE INDEX principal_role_site ON principal_role (site_id, role_id);
CREATE TRIGGER principal_role_site_required BEFORE INSERT ON principal_role
    FOR EACH ROW EXECUTE FUNCTION site_required();

ALTER TABLE oidc_role_rule ADD COLUMN site_id uuid DEFAULT site_only() REFERENCES site (id) ON DELETE CASCADE;
UPDATE oidc_role_rule SET site_id = site_only();
CREATE TRIGGER oidc_role_rule_site_required BEFORE INSERT ON oidc_role_rule
    FOR EACH ROW EXECUTE FUNCTION site_required();

-- ---- Settings per site ------------------------------------------------------------------------
-- NULL site_id: the install's own settings (sign-in, email, privacy), the same on every site.
ALTER TABLE site_setting ADD COLUMN site_id uuid REFERENCES site (id) ON DELETE CASCADE;
UPDATE site_setting SET site_id = site_only() WHERE key NOT IN ('sign_in', 'email', 'privacy');
ALTER TABLE site_setting DROP CONSTRAINT site_setting_pkey;
CREATE UNIQUE INDEX site_setting_site_key ON site_setting (site_id, key) WHERE site_id IS NOT NULL;
CREATE UNIQUE INDEX site_setting_install_key ON site_setting (key) WHERE site_id IS NULL;

-- ---- Workflows per site -----------------------------------------------------------------------
-- No foreign key to site (see site_forget_structure): a site's structure goes with it, but a
-- TRUNCATE of site must not empty every site's workflows and types (the load-test reseed).
ALTER TABLE workflow ADD COLUMN site_id uuid DEFAULT site_only();
UPDATE workflow SET site_id = site_only();
ALTER TABLE workflow DROP CONSTRAINT workflow_name_key;
ALTER TABLE workflow ADD CONSTRAINT workflow_site_name UNIQUE NULLS NOT DISTINCT (site_id, name);
ALTER TABLE workflow ADD CONSTRAINT workflow_site_id UNIQUE (site_id, id);
DROP INDEX workflow_one_built_in;
CREATE UNIQUE INDEX workflow_one_built_in ON workflow (site_id) NULLS NOT DISTINCT WHERE built_in;
CREATE TRIGGER workflow_site_required BEFORE INSERT ON workflow
    FOR EACH ROW EXECUTE FUNCTION site_required();

-- ---- Content types per site -------------------------------------------------------------------
-- (site_id, machine_name) is a type's key; items, listings and allowed sections point at it,
-- and a type's workflow must be on its own site.
ALTER TABLE content_type ADD COLUMN site_id uuid DEFAULT site_only();
UPDATE content_type SET site_id = site_only();
ALTER TABLE content_type_section_type ADD COLUMN site_id uuid DEFAULT site_only();
UPDATE content_type_section_type SET site_id = site_only();

ALTER TABLE content_item DROP CONSTRAINT content_item_type_fkey;
ALTER TABLE listing DROP CONSTRAINT listing_content_type_fkey;
ALTER TABLE content_type_section_type DROP CONSTRAINT content_type_section_type_content_type_fkey;
ALTER TABLE content_type_section_type DROP CONSTRAINT content_type_section_type_pkey;
ALTER TABLE content_type DROP CONSTRAINT content_type_pkey;
ALTER TABLE content_type ADD CONSTRAINT content_type_site_name
    UNIQUE NULLS NOT DISTINCT (site_id, machine_name);
ALTER TABLE content_type_section_type ADD CONSTRAINT content_type_section_type_key
    UNIQUE NULLS NOT DISTINCT (site_id, content_type, section_type);
ALTER TABLE content_type_section_type ADD CONSTRAINT content_type_section_type_type_fkey
    FOREIGN KEY (site_id, content_type) REFERENCES content_type (site_id, machine_name)
    ON UPDATE CASCADE ON DELETE CASCADE;
ALTER TABLE content_item ADD CONSTRAINT content_item_type_fkey
    FOREIGN KEY (site_id, type) REFERENCES content_type (site_id, machine_name) ON UPDATE CASCADE;
-- SET NULL on one column only: the listing keeps its site.
ALTER TABLE listing ADD CONSTRAINT listing_content_type_fkey
    FOREIGN KEY (site_id, content_type) REFERENCES content_type (site_id, machine_name)
    ON UPDATE CASCADE ON DELETE SET NULL (content_type);

ALTER TABLE content_type ALTER COLUMN workflow_id DROP DEFAULT;
ALTER TABLE content_type ADD CONSTRAINT content_type_workflow_site
    FOREIGN KEY (site_id, workflow_id) REFERENCES workflow (site_id, id);

-- A new type without a workflow gets its site's built-in one.
CREATE FUNCTION content_type_defaults() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.site_id IS NULL AND EXISTS (SELECT 1 FROM site) THEN
        RAISE EXCEPTION 'site_id is required on content_type once a site exists'
            USING ERRCODE = 'not_null_violation';
    END IF;
    IF NEW.workflow_id IS NULL THEN
        NEW.workflow_id := (SELECT id FROM workflow
                             WHERE built_in AND site_id IS NOT DISTINCT FROM NEW.site_id);
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER content_type_defaults BEFORE INSERT ON content_type
    FOR EACH ROW EXECUTE FUNCTION content_type_defaults();

CREATE FUNCTION content_type_section_type_site() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.site_id IS NULL THEN
        NEW.site_id := site_only();
    END IF;
    IF NEW.site_id IS NULL AND EXISTS (SELECT 1 FROM site) THEN
        RAISE EXCEPTION 'site_id is required on content_type_section_type once a site exists'
            USING ERRCODE = 'not_null_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER content_type_section_type_site BEFORE INSERT ON content_type_section_type
    FOR EACH ROW EXECUTE FUNCTION content_type_section_type_site();

DROP FUNCTION workflow_item_state(text, text, uuid);
CREATE FUNCTION workflow_item_state(p_site uuid, p_type text, p_status text, p_state uuid) RETURNS uuid
LANGUAGE sql STABLE AS $$
    SELECT s.id FROM content_type ct
      JOIN workflow_state s ON s.workflow_id = ct.workflow_id
     WHERE ct.site_id = p_site AND ct.machine_name = p_type AND s.shape = p_status
     ORDER BY (s.id = p_state) DESC, s.position
     LIMIT 1
$$;

-- A deleted site's types and workflows go with it.
CREATE FUNCTION site_forget_structure() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM content_type WHERE site_id = OLD.id;
    DELETE FROM workflow WHERE site_id = OLD.id;
    RETURN OLD;
END $$;
CREATE TRIGGER site_forget_structure AFTER DELETE ON site
    FOR EACH ROW EXECUTE FUNCTION site_forget_structure();

-- ---- Search, traffic and reports per site -----------------------------------------------------
ALTER TABLE search_word ADD COLUMN site_id uuid DEFAULT site_only() REFERENCES site (id) ON DELETE CASCADE;
UPDATE search_word SET site_id = site_only();
DELETE FROM search_word WHERE site_id IS NULL;
ALTER TABLE search_word DROP CONSTRAINT search_word_pkey;
ALTER TABLE search_word ALTER COLUMN site_id SET NOT NULL;
ALTER TABLE search_word ADD PRIMARY KEY (site_id, word);

ALTER TABLE search_synonym ADD COLUMN site_id uuid DEFAULT site_only() REFERENCES site (id) ON DELETE CASCADE;
UPDATE search_synonym SET site_id = site_only();
ALTER TABLE search_synonym DROP CONSTRAINT search_synonym_term_also_key;
ALTER TABLE search_synonym ADD CONSTRAINT search_synonym_term_also_key
    UNIQUE NULLS NOT DISTINCT (site_id, term, also);
CREATE TRIGGER search_synonym_site_required BEFORE INSERT ON search_synonym
    FOR EACH ROW EXECUTE FUNCTION site_required();

-- Visitors' numbers are per site. Server timings per route are the install's: the nil site.
ALTER TABLE traffic_hour ADD COLUMN site_id uuid NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
UPDATE traffic_hour SET site_id = COALESCE(site_only(), site_id) WHERE kind = 'ttfb';
ALTER TABLE traffic_hour DROP CONSTRAINT traffic_hour_pkey;
ALTER TABLE traffic_hour ADD PRIMARY KEY (kind, site_id, hour, key);
DROP INDEX traffic_hour_key;
CREATE INDEX traffic_hour_key ON traffic_hour (kind, site_id, key, hour);

ALTER TABLE traffic_24h ADD COLUMN site_id uuid NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
UPDATE traffic_24h SET site_id = COALESCE(site_only(), site_id) WHERE kind = 'ttfb';
ALTER TABLE traffic_24h DROP CONSTRAINT traffic_24h_pkey;
ALTER TABLE traffic_24h ADD PRIMARY KEY (kind, site_id, key);
DROP INDEX traffic_24h_slowest;
CREATE INDEX traffic_24h_slowest ON traffic_24h (kind, site_id, mean_us DESC);

ALTER TABLE page_visit_day ADD COLUMN site_id uuid DEFAULT site_only() REFERENCES site (id) ON DELETE CASCADE;
UPDATE page_visit_day SET site_id = site_only();
DELETE FROM page_visit_day WHERE site_id IS NULL;
ALTER TABLE page_visit_day ALTER COLUMN site_id SET NOT NULL;
ALTER TABLE page_visit_day DROP CONSTRAINT page_visit_day_pkey;
ALTER TABLE page_visit_day ADD PRIMARY KEY (site_id, path, day);

ALTER TABLE page_visits ADD COLUMN site_id uuid DEFAULT site_only() REFERENCES site (id) ON DELETE CASCADE;
UPDATE page_visits SET site_id = site_only();
DELETE FROM page_visits WHERE site_id IS NULL;
ALTER TABLE page_visits ALTER COLUMN site_id SET NOT NULL;
ALTER TABLE page_visits DROP CONSTRAINT page_visits_pkey;
ALTER TABLE page_visits ADD PRIMARY KEY (site_id, path);

ALTER TABLE not_found_day ADD COLUMN site_id uuid DEFAULT site_only() REFERENCES site (id) ON DELETE CASCADE;
UPDATE not_found_day SET site_id = site_only();
DELETE FROM not_found_day WHERE site_id IS NULL;
ALTER TABLE not_found_day ALTER COLUMN site_id SET NOT NULL;
ALTER TABLE not_found_day DROP CONSTRAINT not_found_day_pkey;
ALTER TABLE not_found_day ADD PRIMARY KEY (site_id, path, day);

ALTER TABLE not_found_30d ADD COLUMN site_id uuid DEFAULT site_only() REFERENCES site (id) ON DELETE CASCADE;
UPDATE not_found_30d SET site_id = site_only();
DELETE FROM not_found_30d WHERE site_id IS NULL;
ALTER TABLE not_found_30d ALTER COLUMN site_id SET NOT NULL;
ALTER TABLE not_found_30d DROP CONSTRAINT not_found_30d_pkey;
ALTER TABLE not_found_30d ADD PRIMARY KEY (site_id, path);
DROP INDEX not_found_30d_hits;
CREATE INDEX not_found_30d_hits ON not_found_30d (site_id, hits DESC, path);

-- ---- Logs, notifications, jobs and agents' calls ----------------------------------------------
-- NULL: the install's own (sign-in, people, scheduled checks across sites).
ALTER TABLE activity_log ADD COLUMN site_id uuid REFERENCES site (id) ON DELETE CASCADE;
UPDATE activity_log SET site_id = site_only();
CREATE INDEX activity_log_site ON activity_log (site_id, at DESC, id DESC);

-- The audit trail and the agent call log are append-only (no update, no delete), so their
-- site is a plain column: no foreign key that could cascade into them. Existing rows are
-- stamped once, with the append-only trigger lifted for that statement alone.
ALTER TABLE audit_event ADD COLUMN site_id uuid;
ALTER TABLE audit_event DISABLE TRIGGER audit_event_no_update;
UPDATE audit_event SET site_id = site_only() WHERE site_only() IS NOT NULL;
ALTER TABLE audit_event ENABLE TRIGGER audit_event_no_update;
CREATE INDEX audit_event_site ON audit_event (site_id, at DESC);

ALTER TABLE notification ADD COLUMN site_id uuid REFERENCES site (id) ON DELETE CASCADE;
UPDATE notification SET site_id = site_only();

ALTER TABLE job ADD COLUMN site_id uuid REFERENCES site (id) ON DELETE CASCADE;
UPDATE job SET site_id = site_only();

ALTER TABLE agent_approval ADD COLUMN site_id uuid DEFAULT site_only() REFERENCES site (id) ON DELETE CASCADE;
UPDATE agent_approval SET site_id = site_only();
CREATE INDEX agent_approval_site ON agent_approval (site_id);
CREATE TRIGGER agent_approval_site_required BEFORE INSERT ON agent_approval
    FOR EACH ROW EXECUTE FUNCTION site_required();

ALTER TABLE agent_call ADD COLUMN site_id uuid DEFAULT site_only();
ALTER TABLE agent_call DISABLE TRIGGER agent_call_no_update;
UPDATE agent_call SET site_id = site_only() WHERE site_only() IS NOT NULL;
ALTER TABLE agent_call ENABLE TRIGGER agent_call_no_update;
CREATE INDEX agent_call_site ON agent_call (site_id, at DESC);

-- ---- The first site claims what was made before it ---------------------------------------------
CREATE FUNCTION site_claim() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF (SELECT count(*) FROM site) <> 1 THEN
        RETURN NEW;
    END IF;
    UPDATE workflow SET site_id = NEW.id WHERE site_id IS NULL;
    UPDATE content_type SET site_id = NEW.id WHERE site_id IS NULL;
    UPDATE content_type_section_type SET site_id = NEW.id WHERE site_id IS NULL;
    UPDATE principal_role SET site_id = NEW.id WHERE site_id IS NULL;
    UPDATE oidc_role_rule SET site_id = NEW.id WHERE site_id IS NULL;
    UPDATE agent SET site_id = NEW.id WHERE site_id IS NULL;
    UPDATE search_synonym SET site_id = NEW.id WHERE site_id IS NULL;
    UPDATE agent_approval SET site_id = NEW.id WHERE site_id IS NULL;
    UPDATE site_setting SET site_id = NEW.id
     WHERE site_id IS NULL AND key NOT IN ('sign_in', 'email', 'privacy');
    RETURN NEW;
END $$;
CREATE TRIGGER site_claim AFTER INSERT ON site FOR EACH ROW EXECUTE FUNCTION site_claim();

-- ---- A new site's structure -------------------------------------------------------------------
-- Copies a site's workflows, content types and their allowed sections to a new site, with new
-- ids, so the new site starts with the same building blocks and nothing shared.
CREATE FUNCTION site_copy_structure(p_from uuid, p_to uuid) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    CREATE TEMP TABLE IF NOT EXISTS site_copy_map (old uuid PRIMARY KEY, new uuid NOT NULL)
        ON COMMIT DROP;
    DELETE FROM site_copy_map;
    INSERT INTO site_copy_map (old, new)
    SELECT id, gen_random_uuid() FROM workflow WHERE site_id = p_from
    UNION ALL
    SELECT s.id, gen_random_uuid() FROM workflow_state s JOIN workflow w ON w.id = s.workflow_id
     WHERE w.site_id = p_from
    UNION ALL
    SELECT t.id, gen_random_uuid() FROM workflow_transition t JOIN workflow w ON w.id = t.workflow_id
     WHERE w.site_id = p_from;

    -- Every column, whatever later migrations add: through jsonb, with the ids swapped.
    INSERT INTO workflow
    SELECT (jsonb_populate_record(NULL::workflow,
              to_jsonb(w) || jsonb_build_object('id', m.new, 'site_id', p_to))).*
      FROM workflow w JOIN site_copy_map m ON m.old = w.id
     WHERE w.site_id = p_from;
    INSERT INTO workflow_state
    SELECT (jsonb_populate_record(NULL::workflow_state,
              to_jsonb(s) || jsonb_build_object('id', ms.new, 'workflow_id', mw.new))).*
      FROM workflow_state s JOIN workflow w ON w.id = s.workflow_id
      JOIN site_copy_map ms ON ms.old = s.id JOIN site_copy_map mw ON mw.old = w.id
     WHERE w.site_id = p_from;
    INSERT INTO workflow_transition
    SELECT (jsonb_populate_record(NULL::workflow_transition,
              to_jsonb(t) || jsonb_build_object('id', mt.new, 'workflow_id', mw.new,
                                                'from_state', mf.new, 'to_state', mto.new))).*
      FROM workflow_transition t JOIN workflow w ON w.id = t.workflow_id
      JOIN site_copy_map mt ON mt.old = t.id JOIN site_copy_map mw ON mw.old = w.id
      JOIN site_copy_map mf ON mf.old = t.from_state JOIN site_copy_map mto ON mto.old = t.to_state
     WHERE w.site_id = p_from;

    INSERT INTO content_type
    SELECT (jsonb_populate_record(NULL::content_type,
              to_jsonb(ct) || jsonb_build_object('site_id', p_to, 'workflow_id', m.new,
                                                 'created_at', now(), 'updated_at', now()))).*
      FROM content_type ct JOIN site_copy_map m ON m.old = ct.workflow_id
     WHERE ct.site_id = p_from;
    INSERT INTO content_type_section_type
    SELECT (jsonb_populate_record(NULL::content_type_section_type,
              to_jsonb(x) || jsonb_build_object('site_id', p_to))).*
      FROM content_type_section_type x WHERE x.site_id = p_from;
    DELETE FROM site_copy_map;
END $$;
