-- "Show only the first items" for the Listing section. Owned by `listings`. Range 1220–1239.
--
-- A home page that shows the next three meetings is not the place to page through all of them.
-- With this on, the section draws the listing's first page and no pager under it.
DO $$
BEGIN
    -- As in migration 1220: a new install has no site yet, and no publish to log.
    IF NOT EXISTS (SELECT 1 FROM site) THEN
        PERFORM set_config('baseline.snapshot_import', 'on', true);
    END IF;
    UPDATE section_type SET fields = fields || '[
      {"name": "first_only", "label": "Show only the first items", "kind": "boolean",
       "help": "Leaves out the links to more pages of the list."}
    ]'::jsonb
     WHERE machine_name = 'listing' AND NOT fields @> '[{"name": "first_only"}]';
    PERFORM set_config('baseline.snapshot_import', '', true);
END $$;
