-- Menu link titles in other languages (S10, with T02's languages). Owned by `menus`.
-- A page in a language shows each link's title in that language, else along the language's
-- fallback chain, else the link's own label (marked with the default language).
CREATE TABLE menu_link_translation (
    link_id  uuid NOT NULL REFERENCES menu_link (id) ON DELETE CASCADE,
    site_id  uuid NOT NULL,
    lang     text NOT NULL,
    label    text NOT NULL CHECK (length(btrim(label)) BETWEEN 1 AND 80),
    PRIMARY KEY (link_id, lang),
    FOREIGN KEY (site_id, lang) REFERENCES site_language (site_id, code) ON DELETE CASCADE
);
