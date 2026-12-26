-- "Let visitors narrow it by" for the Listing section. Owned by `listings`. Range 1220–1239.
--
-- The name of one field of the listing's content type whose values come from a set (options, or
-- terms). The section then has a link for each value its published items have, and `?type=` in
-- the page's address keeps the items with one (`listings::filter`).
DO $$
BEGIN
    -- As in migration 1220: a new install has no site yet, and no publish to log.
    IF NOT EXISTS (SELECT 1 FROM site) THEN
        PERFORM set_config('baseline.snapshot_import', 'on', true);
    END IF;
    UPDATE section_type SET fields = fields || '[
      {"name": "filter", "label": "Let visitors narrow it by", "kind": "text", "max_length": 64,
       "help": "Links above the list, one for each value of a field. The field is one with options or terms."}
    ]'::jsonb
     WHERE machine_name = 'listing' AND NOT fields @> '[{"name": "filter"}]';
    PERFORM set_config('baseline.snapshot_import', '', true);
END $$;
