-- Core section types (the ones the admin frames show) and two starter content types.
-- Field shape: see content::schema::FieldDef.

INSERT INTO section_type (machine_name, label, description, icon, allowed_everywhere, fields) VALUES
('page_head', 'Page head', 'The title and summary at the top of the page', 'heading', true, '[]'),
('text', 'Text', 'Paragraphs, headings and lists', 'type', true, '[
  {"name": "body", "label": "Text", "kind": "formatted_text", "required": true}
]'),
('steps', 'Steps', 'A numbered how-to', 'list-ordered', true, '[
  {"name": "heading", "label": "Heading", "kind": "text", "max_length": 80},
  {"name": "steps", "label": "Steps", "kind": "text", "required": true, "cardinality": 0, "max_length": 300,
   "help": "One step per line, in order."}
]'),
('image', 'Image', 'One image with a caption', 'image', true, '[
  {"name": "image", "label": "Image", "kind": "media", "required": true},
  {"name": "caption", "label": "Caption", "kind": "text", "max_length": 300}
]'),
('callout', 'Callout', 'A notice that stands out', 'megaphone', true, '[
  {"name": "heading", "label": "Heading", "kind": "text", "required": true, "max_length": 80},
  {"name": "message", "label": "Message", "kind": "formatted_text", "required": true},
  {"name": "tone", "label": "Tone", "kind": "list", "default": "notice", "options": [
     {"value": "notice", "label": "Notice"},
     {"value": "warning", "label": "Warning"},
     {"value": "good_news", "label": "Good news"}]},
  {"name": "link", "label": "Link", "kind": "link"}
]'),
('contact', 'Contact', 'A person or office', 'contact', true, '[
  {"name": "name", "label": "Name", "kind": "text", "required": true, "max_length": 120},
  {"name": "email", "label": "Email", "kind": "email"},
  {"name": "phone", "label": "Phone", "kind": "text", "max_length": 40},
  {"name": "hours", "label": "Hours", "kind": "text", "max_length": 200}
]'),
('listing', 'Listing', 'Pages chosen by a rule', 'layout-list', true, '[
  {"name": "heading", "label": "Heading", "kind": "text", "max_length": 80},
  {"name": "content_type", "label": "Content type", "kind": "text", "required": true, "max_length": 64,
   "help": "Machine name of the content type to list, e.g. news."},
  {"name": "limit", "label": "How many", "kind": "number", "min": 1, "max": 50, "decimals": 0, "default": 5}
]'),
('related_links', 'Related links', 'A short list of links', 'link', true, '[
  {"name": "heading", "label": "Heading", "kind": "text", "max_length": 80, "default": "Related"},
  {"name": "links", "label": "Links", "kind": "link", "required": true, "cardinality": 0}
]');

INSERT INTO content_type (machine_name, label, description, icon, url_pattern, fields, default_sections) VALUES
('page', 'Page', 'A plain page of information', 'file-text', NULL, '[
  {"name": "title", "label": "Title", "kind": "text", "required": true, "max_length": 80},
  {"name": "summary", "label": "Summary", "kind": "formatted_text", "max_length": 300}
]', '[{"type": "page_head"}, {"type": "text"}]'),
('news', 'News', 'A dated announcement', 'newspaper', '/news/{year}/{title}', '[
  {"name": "title", "label": "Title", "kind": "text", "required": true, "max_length": 80},
  {"name": "summary", "label": "Summary", "kind": "formatted_text", "required": true, "max_length": 300},
  {"name": "lead_image", "label": "Lead image", "kind": "media"}
]', '[{"type": "page_head"}, {"type": "text"}, {"type": "related_links"}]');
