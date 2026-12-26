-- The search box: a section of a page, and a block in the page frame's header. Owned by
-- `theme::search_box`. Range 1200–1219.
--
-- A block of the kind `search` keeps its label in `heading` and its hint, plain text, in
-- `body`; both may be empty (the label is then "Search this site", in the page's language).
--
-- An install that already made a section type called `search_box` keeps its own.
INSERT INTO section_type (machine_name, label, description, icon, allowed_everywhere, built_in, fields)
VALUES ('search_box', 'Search box', 'Searches this site', 'search', true, true, '[
  {"name": "heading", "label": "Heading", "kind": "text", "max_length": 80},
  {"name": "label", "label": "Label", "kind": "text", "max_length": 80,
   "help": "The words above the box, like: Search services and information. Leave empty for “Search this site”."},
  {"name": "hint", "label": "Hint", "kind": "text", "max_length": 200,
   "help": "An example under the label, like: For example: mooring permit"}
]')
ON CONFLICT (machine_name) DO NOTHING;

ALTER TABLE frame_block DROP CONSTRAINT frame_block_kind_check;
ALTER TABLE frame_block ADD CONSTRAINT frame_block_kind_check
    CHECK (kind IN ('menu', 'text', 'listing', 'search'));
ALTER TABLE frame_block ADD CONSTRAINT frame_block_search_in_header
    CHECK (kind <> 'search' OR region = 'header');
