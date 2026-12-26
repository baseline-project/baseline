-- Contact gets a heading of its own and an address; a step may have a title. Owned by
-- `content::render`. Range 1200–1219.
--
-- Only Baseline's own section types change, and a field of the same name that a site has
-- added to one is left as it is. Pages keep what they have: both fields are optional.
UPDATE section_type SET fields = '[
  {"name": "heading", "label": "Heading", "kind": "text", "max_length": 80,
   "help": "Leave empty for “Contact”."}
]'::jsonb || fields
 WHERE machine_name = 'contact' AND built_in AND NOT fields @> '[{"name": "heading"}]';

UPDATE section_type t SET fields = (
    SELECT jsonb_agg(x.f ORDER BY x.n)
      FROM (SELECT f, n::numeric AS n FROM jsonb_array_elements(t.fields) WITH ORDINALITY AS e (f, n)
            UNION ALL
            -- After the name, or last when there is none.
            SELECT '{"name": "address", "label": "Address", "kind": "text", "max_length": 300,
                     "help": "The street on one line, the town on the next."}'::jsonb,
                   coalesce((SELECT n + 0.5 FROM jsonb_array_elements(t.fields) WITH ORDINALITY AS e (f, n)
                              WHERE f ->> 'name' = 'name' LIMIT 1), 1000)) AS x)
 WHERE machine_name = 'contact' AND built_in AND NOT fields @> '[{"name": "address"}]';

UPDATE section_type t SET fields = (
    SELECT jsonb_agg(CASE WHEN f ->> 'name' = 'steps' AND f ->> 'help' = 'One step per line, in order.'
                          THEN f || '{"help": "One step per line, in order. A step can have a title: the first line of a step that has a line break in it."}'
                          ELSE f END ORDER BY n)
      FROM jsonb_array_elements(t.fields) WITH ORDINALITY AS e (f, n))
 WHERE machine_name = 'steps' AND built_in;
