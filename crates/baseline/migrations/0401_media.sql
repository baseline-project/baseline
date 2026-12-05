-- The media library (crate::media): files, their image derivatives, the upload queue, named
-- image sizes and crops, and the media permissions on the starting roles.

-- Named image sizes (Settings › Image sizes). Every image gets one derivative per size no
-- wider than the original, in AVIF, WebP and its own format.
CREATE TABLE media_image_size (
    name        text PRIMARY KEY CHECK (name ~ '^[a-z][a-z0-9_]{0,31}$'),
    width       integer NOT NULL CHECK (width BETWEEN 16 AND 8000),
    created_at  timestamptz NOT NULL DEFAULT now()
);
INSERT INTO media_image_size (name, width) VALUES ('thumb', 320), ('medium', 960), ('large', 1920);

-- Named crops: a fixed shape cut around the image's focal point (or an editor's rectangle).
CREATE TABLE media_crop_style (
    name        text PRIMARY KEY CHECK (name ~ '^[a-z][a-z0-9_]{0,31}$'),
    label       text NOT NULL,
    width       integer NOT NULL CHECK (width BETWEEN 16 AND 8000),
    height      integer NOT NULL CHECK (height BETWEEN 16 AND 8000),
    -- "4:3", "1.9:1": how people say the shape.
    ratio_label text NOT NULL,
    position    integer NOT NULL DEFAULT 0
);
INSERT INTO media_crop_style (name, label, width, height, ratio_label, position) VALUES
    ('card',   'Card',   800,  600, '4:3',   1),
    ('banner', 'Banner', 1500, 500, '3:1',   2),
    ('square', 'Square', 600,  600, '1:1',   3),
    ('social', 'Social', 1200, 630, '1.9:1', 4);

CREATE TABLE media (
    id            uuid PRIMARY KEY,                        -- UUID v7, made in Rust
    site_id       uuid NOT NULL REFERENCES site (id) ON DELETE CASCADE,
    kind          text NOT NULL CHECK (kind IN ('image', 'document', 'video', 'audio')),
    filename      text NOT NULL CHECK (length(filename) BETWEEN 1 AND 255),
    -- From the sniffed bytes, never the name: 'image/jpeg', 'application/pdf'.
    mime          text NOT NULL,
    ext           text NOT NULL CHECK (ext ~ '^[a-z0-9]{1,5}$'),
    size          bigint NOT NULL CHECK (size >= 0),
    -- Content address: the file is stored once per sha, whatever it is called.
    sha256        text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    width         integer CHECK (width > 0),
    height        integer CHECK (height > 0),
    -- Required for images unless decorative (the service layer enforces it on edit; an upload
    -- without one shows as "Missing alt text" until it is given).
    alt_text      text NOT NULL DEFAULT '',
    decorative    boolean NOT NULL DEFAULT false,
    caption       text NOT NULL DEFAULT '',
    credit        text NOT NULL DEFAULT '',
    focal_x       real NOT NULL DEFAULT 0.5 CHECK (focal_x BETWEEN 0 AND 1),
    focal_y       real NOT NULL DEFAULT 0.5 CHECK (focal_y BETWEEN 0 AND 1),
    -- Editors' own rectangles per crop style, as fractions: {"card": {"x":0,"y":0.1,"w":1,"h":0.75}}.
    -- A style without one is cut around the focal point.
    crops         jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(crops) = 'object'),
    -- Ready derivatives, written by the media.derive job:
    -- [{"name":"medium","format":"avif","width":960,"height":640,"key":"d/…avif","bytes":81234,"sha":"<source sha>"}]
    derivatives   jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(derivatives) = 'array'),
    derive_error  text NOT NULL DEFAULT '',
    -- Items (not in the trash) that use it, kept by the media_usage triggers.
    usage_count   integer NOT NULL DEFAULT 0,
    -- The upload screen's batch (M02) this file came in with.
    upload_batch  uuid,
    uploaded_by   uuid NOT NULL,                           -- principal id
    created_at    timestamptz NOT NULL DEFAULT now(),
    updated_at    timestamptz NOT NULL DEFAULT now()
);

-- The library (M01): newest first, by kind, unused, missing alt text. Keyset or offset pages.
CREATE INDEX media_list ON media (site_id, created_at DESC, id DESC);
CREATE INDEX media_list_kind ON media (site_id, kind, created_at DESC, id DESC);
CREATE INDEX media_unused ON media (site_id, created_at DESC, id DESC) WHERE usage_count = 0;
CREATE INDEX media_no_alt ON media (site_id, created_at DESC, id DESC)
    WHERE kind = 'image' AND alt_text = '' AND NOT decorative;
CREATE INDEX media_sha ON media (sha256);
CREATE INDEX media_batch ON media (upload_batch) WHERE upload_batch IS NOT NULL;

-- The upload queue (M02): one row per file sent, kept a day so the screen can show what was
-- refused ("Too large: 48 MB, limit 25 MB") beside what arrived.
CREATE TABLE media_upload (
    id          uuid PRIMARY KEY,
    batch       uuid NOT NULL,
    principal   uuid NOT NULL,
    filename    text NOT NULL,
    size        bigint NOT NULL DEFAULT 0,
    kind        text NOT NULL DEFAULT 'document',
    media_id    uuid REFERENCES media (id) ON DELETE CASCADE,
    error       text NOT NULL DEFAULT '',
    created_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX media_upload_batch ON media_upload (batch, created_at);

-- Media permissions on the starting roles. Administrators have '*' already; editors and
-- publishers see, upload and change media. Deleting stays with administrators.
UPDATE role SET permissions =
    (SELECT array_agg(DISTINCT p ORDER BY p)
       FROM unnest(permissions || '{media.view,media.upload,media.edit}'::text[]) AS p)
 WHERE slug IN ('editor', 'publisher');
