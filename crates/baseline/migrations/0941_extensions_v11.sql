-- Extensions, phase 2: content types, listings, tools, hooks, field types and settings
-- (`extensions`, API baseline:ext@1.1). Range 0940–0959.

-- Content types and listings an extension declares are ordinary rows, named
-- `<extension>.<name>` and marked with the extension that owns them. Structure can't change or
-- delete them; removing the extension does (when no item uses them).
ALTER TABLE content_type ADD COLUMN extension text;
ALTER TABLE content_type DROP CONSTRAINT content_type_machine_name_check;
ALTER TABLE content_type ADD CONSTRAINT content_type_machine_name_check
    CHECK (machine_name ~ '^([a-z][a-z0-9_]{0,31}\.)?[a-z][a-z0-9_]{0,63}$');

ALTER TABLE listing ADD COLUMN extension text;
ALTER TABLE listing DROP CONSTRAINT listing_machine_name_check;
ALTER TABLE listing ADD CONSTRAINT listing_machine_name_check
    CHECK (machine_name ~ '^([a-z][a-z0-9_]{0,31}\.)?[a-z][a-z0-9_]{0,63}$');

-- The settings form's values (E02), a JSON object.
ALTER TABLE extension ADD COLUMN settings jsonb NOT NULL DEFAULT '{}'
    CHECK (jsonb_typeof(settings) = 'object');

-- Its tools: MCP tools and POST /api/v1/x/<extension>/<tool>.
CREATE TABLE extension_tool (
    site_id     uuid NOT NULL,
    extension   text NOT NULL,
    name        text NOT NULL CHECK (name ~ '^[a-z][a-z0-9_]{0,47}$'),
    title       text NOT NULL,
    description text NOT NULL,
    effect      text NOT NULL CHECK (effect IN ('read', 'draft', 'publish', 'delete', 'admin')),
    permission  text,
    -- JSON Schema of the arguments (an object).
    input       jsonb NOT NULL,
    PRIMARY KEY (site_id, extension, name),
    FOREIGN KEY (site_id, extension) REFERENCES extension (site_id, name) ON DELETE CASCADE
);
