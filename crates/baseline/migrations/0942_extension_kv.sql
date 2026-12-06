-- Extensions, phase 4: each extension's key-value store on a site (`extensions::kv`,
-- baseline:ext@1.2 `kv`). Range 0940–0959. Quotas are kept in code: 1 MB and 10,000 keys per
-- extension per site, keys up to 200 characters, values up to 64 KB.
CREATE TABLE extension_kv (
    site_id    uuid NOT NULL,
    extension  text NOT NULL,
    key        text NOT NULL CHECK (length(key) BETWEEN 1 AND 200),
    value      text NOT NULL CHECK (octet_length(value) <= 65536),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (site_id, extension, key),
    FOREIGN KEY (site_id, extension) REFERENCES extension (site_id, name) ON DELETE CASCADE
);
