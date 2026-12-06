-- Extensions, phase 1: runtime and sections (`extensions`, E01 and E02). Range 0940–0959.
--
-- An extension is installed on one site. Its package (the .bext file) is kept on its row, so a
-- site's backup carries it. Its section types are `<extension>.<section>` and live beside the
-- install's own section types (section_type), on the site only.

CREATE TABLE extension (
    site_id        uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    name           text NOT NULL CHECK (name ~ '^[a-z][a-z0-9_]{0,31}$'),
    title          text NOT NULL,
    description    text NOT NULL DEFAULT '',
    version        text NOT NULL,
    api            text NOT NULL,
    publisher      text NOT NULL DEFAULT '',
    licence        text NOT NULL DEFAULT '',
    icon           text NOT NULL DEFAULT 'puzzle',
    -- extension.toml, parsed.
    manifest       jsonb NOT NULL,
    package        bytea NOT NULL,
    package_sha256 text NOT NULL CHECK (package_sha256 ~ '^[0-9a-f]{64}$'),
    -- Signed by a publisher key the registry vouches for. Every file install is unsigned.
    signed         boolean NOT NULL DEFAULT false,
    source         text NOT NULL DEFAULT 'file' CHECK (source IN ('file', 'registry')),
    enabled        boolean NOT NULL DEFAULT true,
    -- Why it is off when Baseline turned it off (three crashes in a row).
    off_reason     text NOT NULL DEFAULT '',
    traps          integer NOT NULL DEFAULT 0,
    installed_at   timestamptz NOT NULL DEFAULT now(),
    installed_by   uuid REFERENCES principal (id) ON DELETE SET NULL,
    updated_at     timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (site_id, name)
);

-- Its section types, as the editor and the page store see them.
CREATE TABLE extension_section (
    site_id      uuid NOT NULL,
    extension    text NOT NULL,
    machine_name text NOT NULL CHECK (machine_name ~ '^[a-z][a-z0-9_]{0,31}\.[a-z][a-z0-9_]{0,62}$'),
    label        text NOT NULL,
    description  text NOT NULL DEFAULT '',
    icon         text NOT NULL DEFAULT 'puzzle',
    fields       jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(fields) = 'array'),
    position     integer NOT NULL DEFAULT 0,
    PRIMARY KEY (site_id, machine_name),
    FOREIGN KEY (site_id, extension) REFERENCES extension (site_id, name) ON DELETE CASCADE
);

-- What a section drew, kept so a page rebuilt later (a listing changed, the theme changed)
-- never runs extension code again: keyed by the section, the extension's version and a hash of
-- the values and language it drew. `dependencies` are the keys of what it read
-- (`item:<id>`, `listing:<type>`); invalidating any of them drops the fragment too.
CREATE TABLE extension_fragment (
    site_id      uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    section_id   uuid NOT NULL,
    extension    text NOT NULL,
    version      text NOT NULL,
    values_hash  text NOT NULL,
    html         text NOT NULL,
    dependencies text[] NOT NULL DEFAULT '{}',
    created_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (site_id, section_id, extension, version, values_hash)
);
CREATE INDEX extension_fragment_deps ON extension_fragment USING gin (dependencies);
CREATE INDEX extension_fragment_ext ON extension_fragment (site_id, extension);
