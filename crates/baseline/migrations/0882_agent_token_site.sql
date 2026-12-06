-- An agent token is for one site: its site claim. A token used at another site's address is
-- refused like a token that doesn't exist (`agents::tokens::resolve`). Tokens made before this
-- are for their agent's site.
ALTER TABLE agent_token ADD COLUMN site_id uuid REFERENCES site (id) ON DELETE CASCADE;
UPDATE agent_token t SET site_id = COALESCE(a.site_id, site_only())
  FROM agent a WHERE a.id = t.agent_id;
ALTER TABLE agent_token ALTER COLUMN site_id SET DEFAULT site_only();
CREATE TRIGGER agent_token_site_required BEFORE INSERT ON agent_token
    FOR EACH ROW EXECUTE FUNCTION site_required();
-- The first site claims tokens made before install, as it claims everything else (0880).
CREATE OR REPLACE FUNCTION site_claim_tokens() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF (SELECT count(*) FROM site) = 1 THEN
        UPDATE agent_token SET site_id = NEW.id WHERE site_id IS NULL;
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER site_claim_tokens AFTER INSERT ON site FOR EACH ROW EXECUTE FUNCTION site_claim_tokens();
