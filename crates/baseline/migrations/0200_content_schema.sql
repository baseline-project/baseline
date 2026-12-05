-- Content model: content types and section types (Drupal: node types and Paragraphs types).
--
-- Field definitions are JSON documents (an array of field objects) so the schema itself lives
-- in the database; the shape is defined and validated by `content::schema` in Rust.
-- Machine names are the primary keys, as Drupal's bundle names are.

CREATE TABLE content_type (
    machine_name      text PRIMARY KEY CHECK (machine_name ~ '^[a-z][a-z0-9_]{0,63}$'),
    label             text NOT NULL CHECK (length(label) BETWEEN 1 AND 120),
    description       text NOT NULL DEFAULT '',
    icon              text NOT NULL DEFAULT 'file-text',           -- Lucide icon name
    fields            jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(fields) = 'array'),
    -- What a new item starts with: [{"type": "<section type>", "hint": "Summary of the service"}]
    default_sections  jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(default_sections) = 'array'),
    -- Address pattern, e.g. /news/{year}/{title}. NULL means /{title}.
    url_pattern       text,
    created_at        timestamptz NOT NULL DEFAULT now(),
    updated_at        timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE section_type (
    machine_name       text PRIMARY KEY CHECK (machine_name ~ '^[a-z][a-z0-9_]{0,63}$'),
    label              text NOT NULL CHECK (length(label) BETWEEN 1 AND 120),
    description        text NOT NULL DEFAULT '',
    icon               text NOT NULL DEFAULT 'square',
    fields             jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(fields) = 'array'),
    -- "Every content type" (S06). When false, content_type_section_type decides.
    allowed_everywhere boolean NOT NULL DEFAULT false,
    created_at         timestamptz NOT NULL DEFAULT now(),
    updated_at         timestamptz NOT NULL DEFAULT now()
);

-- Which section types may be added to which content types. The same relation is edited from
-- both sides: S02 (a content type's allowed sections) and S06 (where a section can be added).
CREATE TABLE content_type_section_type (
    content_type  text NOT NULL REFERENCES content_type (machine_name) ON UPDATE CASCADE ON DELETE CASCADE,
    section_type  text NOT NULL REFERENCES section_type (machine_name) ON UPDATE CASCADE ON DELETE CASCADE,
    PRIMARY KEY (content_type, section_type)
);
CREATE INDEX content_type_section_type_by_section ON content_type_section_type (section_type);
