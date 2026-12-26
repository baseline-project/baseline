-- The Details section: an item's own fields (a meeting's date, time and place) where an editor
-- puts them, in place of the list at the end of the page. Owned by `content::details`.
-- Range 1200–1219.
--
-- An install that already made a section type called `details` keeps its own.
INSERT INTO section_type (machine_name, label, description, icon, allowed_everywhere, built_in, fields)
VALUES ('details', 'Details', 'The page''s own fields, like its date and place', 'info', true, true, '[
  {"name": "heading", "label": "Heading", "kind": "text", "max_length": 80,
   "help": "Like: Attend the meeting. The fields themselves are filled in with the page''s other settings."}
]')
ON CONFLICT (machine_name) DO NOTHING;
