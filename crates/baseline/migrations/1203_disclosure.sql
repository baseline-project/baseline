-- The Fold-out section: a line people click to read what is under it. Owned by
-- `content::render`. Range 1200–1219.
--
-- An install that already made a section type called `disclosure` keeps its own.
INSERT INTO section_type (machine_name, label, description, icon, allowed_everywhere, built_in, fields)
VALUES ('disclosure', 'Fold-out', 'A line that opens to more text', 'chevrons-up-down', true, true, '[
  {"name": "heading", "label": "Heading", "kind": "text", "required": true, "max_length": 120,
   "help": "The line people click. Say what is inside, like: Batteries, paint and electronics"},
  {"name": "body", "label": "Text", "kind": "formatted_text", "required": true},
  {"name": "open", "label": "Open when the page loads", "kind": "boolean", "default": false,
   "help": "Leave it closed when most visitors can skip it."}
]')
ON CONFLICT (machine_name) DO NOTHING;
