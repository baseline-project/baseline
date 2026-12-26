-- The Table section: rows and columns pasted from a spreadsheet. Owned by `content::table`.
-- Range 1200–1219: parts of a public page every town can use.
--
-- The rows are kept as lines of text, one line per row and the first the column names
-- (`content::table` reads, checks and draws them). The words under `help` are what an editor
-- sees beside the field and what an agent reads in the section type.

-- The publish log (migration 1020) writes a change to a section type on every site. A new
-- install has none while its database is being made: there is nothing to log then.
CREATE OR REPLACE FUNCTION publish_log_row() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    v jsonb := to_jsonb(CASE WHEN TG_OP = 'DELETE' THEN OLD ELSE NEW END);
    v_site uuid;
    v_sites uuid[];
    v_ref text;
BEGIN
    IF current_setting('baseline.snapshot_import', true) = 'on' THEN
        RETURN NULL;
    END IF;
    IF TG_TABLE_NAME = 'site_setting'
       AND v ->> 'key' NOT IN ('basics', 'text_formats', 'search', 'cache', 'extensions', 'translation') THEN
        RETURN NULL;
    END IF;
    v_site := CASE TG_TABLE_NAME
        WHEN 'site' THEN (v ->> 'id')::uuid
        WHEN 'menu_link' THEN (SELECT site_id FROM menu WHERE id = (v ->> 'menu_id')::uuid)
        WHEN 'term' THEN (SELECT site_id FROM vocabulary WHERE id = (v ->> 'vocabulary_id')::uuid)
        WHEN 'frame_block' THEN (SELECT site_id FROM page_frame WHERE id = (v ->> 'frame_id')::uuid)
        WHEN 'search_pin' THEN (SELECT site_id FROM content_item WHERE id = (v ->> 'item_id')::uuid)
        ELSE (v ->> 'site_id')::uuid
    END;
    IF TG_TABLE_NAME IN ('section_type', 'media_image_size', 'media_crop_style') THEN
        SELECT array_agg(id) INTO v_sites FROM site;
        IF v_sites IS NULL THEN
            RETURN NULL;
        END IF;
    ELSE
        v_sites := ARRAY[v_site];
    END IF;
    v_ref := coalesce(v ->> 'id', v ->> 'link_id', v ->> 'machine_name', v ->> 'key',
                      v ->> 'code', v ->> 'host', v ->> 'name', v ->> 'site_id', '');
    IF TG_TABLE_NAME = 'content_type_section_type' THEN
        v_ref := (v ->> 'content_type') || '/' || (v ->> 'section_type');
    END IF;
    PERFORM publish_log_add(v_sites,
                            array_fill(TG_TABLE_NAME::text, ARRAY[cardinality(v_sites)]),
                            array_fill(v_ref, ARRAY[cardinality(v_sites)]),
                            array_fill(CASE WHEN TG_OP = 'DELETE' THEN 'delete' ELSE 'change' END,
                                       ARRAY[cardinality(v_sites)]));
    RETURN NULL;
END $$;

-- An install that already made a section type called `table` keeps its own, drawn as before:
-- Baseline's is known by its fields, not by its name alone.
INSERT INTO section_type (machine_name, label, description, icon, allowed_everywhere, built_in, fields)
VALUES ('table', 'Table', 'Rows pasted from a spreadsheet', 'table', true, true, '[
  {"name": "heading", "label": "Heading", "kind": "text", "max_length": 80},
  {"name": "intro", "label": "Introduction", "kind": "text", "max_length": 300,
   "help": "A sentence above the table, if it needs one."},
  {"name": "rows", "label": "Rows", "kind": "text", "required": true, "cardinality": 0,
   "help": "Copy the cells in your spreadsheet and paste them here. Each line is a row, and the first line names the columns. To type a table yourself, put | between the cells, like: Annual permit | $75"},
  {"name": "row_headers", "label": "The first column names each row", "kind": "boolean", "default": true,
   "help": "Screen readers say the name with every cell in its row. Turn this off if the first column is a value like the others."},
  {"name": "note", "label": "Note", "kind": "formatted_text", "max_length": 1000,
   "help": "A few words or a link under the table, if it needs them."}
]')
ON CONFLICT (machine_name) DO NOTHING;
