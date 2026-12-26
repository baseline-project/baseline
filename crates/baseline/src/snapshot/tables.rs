//! What a snapshot holds: the rows public pages read, table by table, and the content checksum
//! over them.
//!
//! Every table has one export query (`$1` is the site) that reads the site's public rows and
//! drops or blanks what visitors never see: drafts and the item fields that follow them, who
//! wrote what, revision messages, hit counters, usage counts. The same query run on a public
//! database that holds a snapshot gives back exactly the rows it was loaded with, so one
//! [`project`] serves the management side (what to send), the import (what was applied) and
//! `snapshot verify` (what is there now). Two tables are derived on the management side and read
//! as stored on the public side: the search index visitors read (`search_published`) and the
//! words of its titles.
//!
//! Nothing outside this list is ever read for a snapshot: not people (only the display name of
//! those credited on live content, `public_person`), not sessions, passkeys, TOTP,
//! tokens, drafts, the audit log, notifications, forms, jobs or extensions.
use super::Error;
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

/// When a table's rows are written during an import (see `import::apply`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The site row itself, first: a new site's triggers make defaults the rest replace.
    Site,
    /// What items refer to: types, languages, media, terms.
    Parent,
    /// One item and everything that hangs off it. Deltas carry only the changed items.
    Item,
    /// What refers to items: menus, redirects, pins; and the site's settings.
    Dependent,
}

/// When rows the snapshot does not have are deleted: before the upserts (so a name the snapshot
/// reuses is free), or after the items (for tables items refer to).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prune {
    Early,
    Late,
    /// Item tables: pruned item by item.
    Item,
}

/// The `content_item` row as it goes public, with its title from `$title`: the published
/// revision's on the management side, the row's own on the public side.
macro_rules! content_item {
    ($title:literal) => {
        concat!(
            "SELECT i.id::text, i.id, (to_jsonb(i) || jsonb_build_object(
                'status', 'published', 'title', ",
            $title,
            ",
                'latest_revision_id', i.published_revision_id,
                'scheduled_revision_id', NULL, 'publish_at', NULL, 'scheduled_by', NULL,
                'revision_count', 1, 'updated_by', i.created_by,
                'updated_at', coalesce(i.published_at, i.created_at),
                'trashed_at', NULL, 'trashed_by', NULL, 'unpublish_at', NULL,
                'unpublish_by', NULL, 'state_id', NULL, 'held_by_extension', NULL))::text
               FROM content_item i JOIN content_revision r ON r.id = i.published_revision_id
              WHERE i.site_id = $1 AND ",
            live!("i"),
            " ORDER BY 1"
        )
    };
}

pub struct Table {
    pub name: &'static str,
    pub phase: Phase,
    pub prune: Prune,
    /// The row's key, over alias `t`: unique within the site.
    pub key: &'static str,
    /// Which of a database's rows are this site's, over alias `t` (`$1` is the site).
    pub scope: &'static str,
    /// `ON CONFLICT` target; `None` keeps the row there (`DO NOTHING`).
    pub conflict: &'static str,
    pub update: bool,
    /// `SELECT key, item, row::text ... ORDER BY 1` (`$1` is the site). Empty: built in Rust.
    pub export: &'static str,
    /// Read on the public side instead of `export`, for derived tables.
    pub stored: Option<&'static str>,
}

/// Live: a published revision and not in the trash.
macro_rules! live {
    ($i:literal) => {
        concat!(
            $i,
            ".published_revision_id IS NOT NULL AND ",
            $i,
            ".trashed_at IS NULL"
        )
    };
}

/// Menu links visitors see: to an address or a live page, under a parent they see.
const LIVE_LINKS: &str = "WITH RECURSIVE ok AS (
    SELECT l.* FROM menu_link l JOIN menu m ON m.id = l.menu_id
      LEFT JOIN content_item i ON i.id = l.item_id
     WHERE m.site_id = $1 AND l.parent_id IS NULL
       AND (l.url IS NOT NULL OR (i.published_revision_id IS NOT NULL AND i.trashed_at IS NULL))
    UNION ALL
    SELECT l.* FROM menu_link l JOIN ok ON l.parent_id = ok.id
      LEFT JOIN content_item i ON i.id = l.item_id
     WHERE l.url IS NOT NULL OR (i.published_revision_id IS NOT NULL AND i.trashed_at IS NULL))";

/// Site settings public pages read. Never: sign-in, email, privacy (the install's), MCP,
/// backups.
pub const PUBLIC_SETTINGS: &[&str] = &[
    "basics",
    "text_formats",
    "search",
    "cache",
    "extensions",
    "translation",
];

/// Every table, in the order an import writes them.
pub static TABLES: &[Table] = &[
    Table {
        name: "site",
        phase: Phase::Site,
        prune: Prune::Early,
        key: "t.id::text",
        scope: "t.id = $1",
        conflict: "(id)",
        update: true,
        export: "SELECT t.id::text, NULL::uuid, to_jsonb(t)::text FROM site t WHERE t.id = $1",
        stored: None,
    },
    Table {
        name: "site_domain",
        phase: Phase::Parent,
        prune: Prune::Early,
        key: "t.host",
        scope: "t.site_id = $1",
        conflict: "(host)",
        update: true,
        export: "SELECT t.host, NULL::uuid, to_jsonb(t)::text FROM site_domain t
                  WHERE t.site_id = $1 ORDER BY 1",
        stored: None,
    },
    Table {
        name: "site_language",
        phase: Phase::Parent,
        prune: Prune::Early,
        key: "t.code",
        scope: "t.site_id = $1",
        conflict: "(site_id, code)",
        update: true,
        export: "SELECT t.code, NULL::uuid, to_jsonb(t)::text FROM site_language t
                  WHERE t.site_id = $1 ORDER BY 1",
        stored: None,
    },
    Table {
        name: "workflow",
        phase: Phase::Parent,
        prune: Prune::Late,
        key: "t.id::text",
        scope: "t.site_id = $1",
        conflict: "(id)",
        update: true,
        export: "SELECT t.id::text, NULL::uuid, to_jsonb(t)::text FROM workflow t
                  WHERE t.site_id = $1 ORDER BY 1",
        stored: None,
    },
    Table {
        name: "workflow_state",
        phase: Phase::Parent,
        prune: Prune::Early,
        key: "t.id::text",
        scope: "t.workflow_id IN (SELECT id FROM workflow WHERE site_id = $1)",
        conflict: "(id)",
        update: true,
        export: "SELECT t.id::text, NULL::uuid, to_jsonb(t)::text FROM workflow_state t
                  WHERE t.workflow_id IN (SELECT id FROM workflow WHERE site_id = $1) ORDER BY 1",
        stored: None,
    },
    Table {
        name: "section_type",
        phase: Phase::Parent,
        prune: Prune::Early,
        key: "t.machine_name",
        scope: "true",
        conflict: "(machine_name)",
        update: true,
        export: "SELECT t.machine_name, NULL::uuid, to_jsonb(t)::text FROM section_type t
                  WHERE $1::uuid IS NOT NULL ORDER BY 1",
        stored: None,
    },
    Table {
        name: "content_type",
        phase: Phase::Parent,
        prune: Prune::Late,
        key: "t.machine_name",
        scope: "t.site_id = $1",
        conflict: "ON CONSTRAINT content_type_site_name",
        update: true,
        export: "SELECT t.machine_name, NULL::uuid, to_jsonb(t)::text FROM content_type t
                  WHERE t.site_id = $1 ORDER BY 1",
        stored: None,
    },
    Table {
        name: "content_type_section_type",
        phase: Phase::Parent,
        prune: Prune::Early,
        key: "t.content_type || '/' || t.section_type",
        scope: "t.site_id = $1",
        conflict: "ON CONSTRAINT content_type_section_type_key",
        update: false,
        export: "SELECT t.content_type || '/' || t.section_type, NULL::uuid, to_jsonb(t)::text
                   FROM content_type_section_type t WHERE t.site_id = $1 ORDER BY 1",
        stored: None,
    },
    Table {
        name: "media_image_size",
        phase: Phase::Parent,
        prune: Prune::Early,
        key: "t.name",
        scope: "true",
        conflict: "(name)",
        update: true,
        export: "SELECT t.name, NULL::uuid, to_jsonb(t)::text FROM media_image_size t
                  WHERE $1::uuid IS NOT NULL ORDER BY 1",
        stored: None,
    },
    Table {
        name: "media_crop_style",
        phase: Phase::Parent,
        prune: Prune::Early,
        key: "t.name",
        scope: "true",
        conflict: "(name)",
        update: true,
        export: "SELECT t.name, NULL::uuid, to_jsonb(t)::text FROM media_crop_style t
                  WHERE $1::uuid IS NOT NULL ORDER BY 1",
        stored: None,
    },
    Table {
        name: "vocabulary",
        phase: Phase::Parent,
        prune: Prune::Early,
        key: "t.id::text",
        scope: "t.site_id = $1",
        conflict: "(id)",
        update: true,
        export: "SELECT t.id::text, NULL::uuid, to_jsonb(t)::text FROM vocabulary t
                  WHERE t.site_id = $1 ORDER BY 1",
        stored: None,
    },
    Table {
        name: "term",
        phase: Phase::Parent,
        prune: Prune::Early,
        key: "t.id::text",
        scope: "t.vocabulary_id IN (SELECT id FROM vocabulary WHERE site_id = $1)",
        conflict: "(id)",
        update: true,
        export: "SELECT t.id::text, NULL::uuid, to_jsonb(t)::text FROM term t
                  WHERE t.vocabulary_id IN (SELECT id FROM vocabulary WHERE site_id = $1)
                  ORDER BY 1",
        stored: None,
    },
    // Every file of the site; [`project`] keeps those the other rows refer to, and reads this
    // table last: `$2` is the ids those rows name.
    Table {
        name: "media",
        phase: Phase::Parent,
        prune: Prune::Late,
        key: "t.id::text",
        scope: "t.site_id = $1",
        conflict: "(id)",
        update: true,
        export: "SELECT t.id::text, NULL::uuid,
                        (to_jsonb(t) || jsonb_build_object(
                            'usage_count', 0, 'upload_batch', NULL, 'derive_error', '',
                            -- Never the name it was uploaded under (RT-PUB-12): its id.
                            'filename', t.id::text || '.' || t.ext,
                            -- The words visitors read as the link to a file
                            -- (media::html::file_link): the title of a file that is not a
                            -- picture, when any row sent names the file by its id. Emptied,
                            -- it is the name worked out from the file name, as the page
                            -- draws it. No other file's title is sent.
                            'title', CASE WHEN t.kind <> 'image' AND t.id = ANY ($2::uuid[])
                                          THEN CASE WHEN t.title ~ '\\S' THEN t.title
                                                    ELSE media_title_from_filename(t.filename) END
                                          ELSE '' END,
                            'uploaded_by', '00000000-0000-0000-0000-000000000000'))::text
                   FROM media t WHERE t.site_id = $1 ORDER BY 1",
        stored: None,
    },
    // ---- Items ----
    Table {
        name: "content_item",
        phase: Phase::Item,
        prune: Prune::Item,
        key: "t.id::text",
        scope: "t.site_id = $1",
        conflict: "(id)",
        update: true,
        export: content_item!("r.title"),
        // The title as stored, which search results show (RT-PUB-16): an edit to it is drift.
        stored: Some(content_item!("i.title")),
    },
    Table {
        name: "content_revision",
        phase: Phase::Item,
        prune: Prune::Item,
        key: "t.id::text",
        scope: "t.item_id IN (SELECT id FROM content_item WHERE site_id = $1)",
        conflict: "(id)",
        update: false,
        export: concat!(
            "SELECT r.id::text, r.item_id, (to_jsonb(r) || jsonb_build_object(
                'author_id', '00000000-0000-0000-0000-000000000000',
                'credited_ids', '[]'::jsonb, 'message', '', 'restored_from', NULL))::text
               FROM content_revision r JOIN content_item i ON i.published_revision_id = r.id
              WHERE i.site_id = $1 AND ",
            live!("i"),
            " ORDER BY 1"
        ),
        stored: None,
    },
    Table {
        name: "content_translation",
        phase: Phase::Item,
        prune: Prune::Item,
        key: "t.item_id || '/' || t.lang",
        scope: "t.site_id = $1",
        conflict: "(item_id, lang)",
        update: true,
        export: concat!(
            "SELECT t.item_id || '/' || t.lang, t.item_id, (to_jsonb(t) || jsonb_build_object(
                'status', 'published', 'state_id', NULL, 'title', tr.title,
                'latest_revision_id', t.published_revision_id, 'revision_count', 1,
                'created_by', '00000000-0000-0000-0000-000000000000',
                'updated_by', '00000000-0000-0000-0000-000000000000',
                'updated_at', coalesce(t.published_at, t.created_at)))::text
               FROM content_translation t
               JOIN content_translation_revision tr ON tr.id = t.published_revision_id
               JOIN content_item i ON i.id = t.item_id
              WHERE i.site_id = $1 AND ",
            live!("i"),
            " ORDER BY 1"
        ),
        stored: None,
    },
    Table {
        name: "content_translation_revision",
        phase: Phase::Item,
        prune: Prune::Item,
        key: "t.id::text",
        scope: "t.item_id IN (SELECT id FROM content_item WHERE site_id = $1)",
        conflict: "(id)",
        update: false,
        export: concat!(
            "SELECT tr.id::text, tr.item_id, (to_jsonb(tr) || jsonb_build_object(
                'source_revision_id', i.published_revision_id, 'source', '{}'::jsonb,
                'author_id', '00000000-0000-0000-0000-000000000000',
                'credited_ids', '[]'::jsonb, 'message', ''))::text
               FROM content_translation t
               JOIN content_translation_revision tr ON tr.id = t.published_revision_id
               JOIN content_item i ON i.id = t.item_id
              WHERE i.site_id = $1 AND ",
            live!("i"),
            " ORDER BY 1"
        ),
        stored: None,
    },
    // What visitors' search reads: built here from the published revision, as the index job
    // builds it, so it is exact at this publish sequence whenever the job last ran. `search_doc`
    // (the latest revision, drafts included, for editors) never leaves the management side.
    Table {
        name: "search_published",
        phase: Phase::Item,
        prune: Prune::Item,
        key: "t.item_id::text",
        scope: "t.site_id = $1",
        conflict: "(item_id)",
        update: true,
        export: "",
        stored: Some(
            "SELECT t.item_id::text, t.item_id, (to_jsonb(t) - 'tsv')::text FROM search_published t
              WHERE t.site_id = $1 ORDER BY 1",
        ),
    },
    // ---- What refers to items, and the site's own ----
    Table {
        name: "menu",
        phase: Phase::Dependent,
        prune: Prune::Early,
        key: "t.id::text",
        scope: "t.site_id = $1",
        conflict: "(id)",
        update: true,
        export: "SELECT t.id::text, NULL::uuid,
                        (to_jsonb(t) || jsonb_build_object('updated_by', NULL))::text
                   FROM menu t WHERE t.site_id = $1 ORDER BY 1",
        stored: None,
    },
    Table {
        name: "menu_link",
        phase: Phase::Dependent,
        prune: Prune::Early,
        key: "t.id::text",
        scope: "t.menu_id IN (SELECT id FROM menu WHERE site_id = $1)",
        conflict: "(id)",
        update: true,
        export: "", // LIVE_LINKS, below
        stored: None,
    },
    Table {
        name: "menu_link_translation",
        phase: Phase::Dependent,
        prune: Prune::Early,
        key: "t.link_id || '/' || t.lang",
        scope: "t.site_id = $1",
        conflict: "(link_id, lang)",
        update: true,
        export: "", // LIVE_LINKS, below
        stored: None,
    },
    Table {
        name: "listing",
        phase: Phase::Dependent,
        prune: Prune::Early,
        key: "t.id::text",
        scope: "t.site_id = $1",
        conflict: "(id)",
        update: true,
        export: "SELECT t.id::text, NULL::uuid,
                        (to_jsonb(t) || jsonb_build_object('updated_by', NULL))::text
                   FROM listing t WHERE t.site_id = $1 ORDER BY 1",
        stored: None,
    },
    Table {
        name: "page_frame",
        phase: Phase::Dependent,
        prune: Prune::Early,
        key: "t.id::text",
        scope: "t.site_id = $1",
        conflict: "(id)",
        update: true,
        export: "SELECT t.id::text, NULL::uuid, to_jsonb(t)::text FROM page_frame t
                  WHERE t.site_id = $1 ORDER BY 1",
        stored: None,
    },
    Table {
        name: "frame_block",
        phase: Phase::Dependent,
        prune: Prune::Early,
        key: "t.id::text",
        scope: "t.frame_id IN (SELECT id FROM page_frame WHERE site_id = $1)",
        conflict: "(id)",
        update: true,
        export: "SELECT t.id::text, NULL::uuid, to_jsonb(t)::text FROM frame_block t
                  WHERE t.frame_id IN (SELECT id FROM page_frame WHERE site_id = $1) ORDER BY 1",
        stored: None,
    },
    Table {
        name: "redirect",
        phase: Phase::Dependent,
        prune: Prune::Early,
        key: "t.id::text",
        scope: "t.site_id = $1",
        conflict: "(id)",
        update: true,
        export: concat!(
            "SELECT t.id::text, NULL::uuid, (to_jsonb(t) || jsonb_build_object(
                'item_id', i.id, 'created_by', '00000000-0000-0000-0000-000000000000',
                'hits', 0, 'last_hit_at', NULL))::text
               FROM redirect t
               LEFT JOIN content_item i ON i.id = t.item_id AND ",
            live!("i"),
            " WHERE t.site_id = $1 ORDER BY 1"
        ),
        stored: None,
    },
    Table {
        name: "site_setting",
        phase: Phase::Dependent,
        prune: Prune::Early,
        key: "t.key",
        scope: "t.site_id = $1",
        conflict: "(site_id, key) WHERE site_id IS NOT NULL",
        update: true,
        export: "SELECT t.key, NULL::uuid,
                        (to_jsonb(t) || jsonb_build_object('updated_by', NULL))::text
                   FROM site_setting t WHERE t.site_id = $1 AND t.key = ANY ($2) ORDER BY 1",
        stored: None,
    },
    Table {
        name: "site_alert",
        phase: Phase::Dependent,
        prune: Prune::Early,
        key: "t.site_id::text",
        scope: "t.site_id = $1",
        conflict: "(site_id)",
        update: true,
        export: "SELECT t.site_id::text, NULL::uuid,
                        (to_jsonb(t) || jsonb_build_object('updated_by', NULL))::text
                   FROM site_alert t WHERE t.site_id = $1 ORDER BY 1",
        stored: None,
    },
    Table {
        name: "site_stylesheet",
        phase: Phase::Dependent,
        prune: Prune::Early,
        key: "t.site_id::text",
        scope: "t.site_id = $1",
        conflict: "(site_id)",
        update: true,
        export: "SELECT t.site_id::text, NULL::uuid,
                        (to_jsonb(t) || jsonb_build_object('updated_by', NULL))::text
                   FROM site_stylesheet t WHERE t.site_id = $1 ORDER BY 1",
        stored: None,
    },
    Table {
        name: "site_stylesheet_font",
        phase: Phase::Dependent,
        prune: Prune::Early,
        key: "t.name",
        scope: "t.site_id = $1",
        conflict: "(site_id, name)",
        update: true,
        export: "SELECT t.name, NULL::uuid, to_jsonb(t)::text FROM site_stylesheet_font t
                  WHERE t.site_id = $1 ORDER BY 1",
        stored: None,
    },
    Table {
        name: "search_synonym",
        phase: Phase::Dependent,
        prune: Prune::Early,
        key: "t.id::text",
        scope: "t.site_id = $1",
        conflict: "(id)",
        update: true,
        export: "SELECT t.id::text, NULL::uuid, to_jsonb(t)::text FROM search_synonym t
                  WHERE t.site_id = $1 ORDER BY 1",
        stored: None,
    },
    Table {
        name: "search_pin",
        phase: Phase::Dependent,
        prune: Prune::Early,
        key: "t.id::text",
        scope: "t.item_id IN (SELECT id FROM content_item WHERE site_id = $1)",
        conflict: "(id)",
        update: true,
        export: concat!(
            "SELECT t.id::text, NULL::uuid, to_jsonb(t)::text FROM search_pin t
               JOIN content_item i ON i.id = t.item_id
              WHERE i.site_id = $1 AND ",
            live!("i"),
            " ORDER BY 1"
        ),
        stored: None,
    },
    // Bylines: the display name of each person or agent credited on live content (a page's
    // creator, which listings show as its author). Nothing else about them.
    Table {
        name: "public_person",
        phase: Phase::Dependent,
        prune: Prune::Early,
        key: "t.id::text",
        scope: "t.site_id = $1",
        conflict: "(site_id, id)",
        update: true,
        export: concat!(
            "WITH credited AS (SELECT DISTINCT i.created_by AS id FROM content_item i
                                WHERE i.site_id = $1 AND ",
            live!("i"),
            ")
             SELECT p.id::text, NULL::uuid,
                    jsonb_build_object('site_id', $1::uuid, 'id', p.id, 'name', p.name)::text
               FROM (SELECT DISTINCT ON (x.id) x.id, x.name FROM (
                       SELECT pe.id, btrim(pe.name) AS name, 0 AS o FROM person pe
                        WHERE pe.id IN (SELECT id FROM credited) AND btrim(pe.name) <> ''
                       UNION ALL
                       SELECT a.id, btrim(a.name), 1 FROM agent a
                        WHERE a.id IN (SELECT id FROM credited) AND btrim(a.name) <> ''
                     ) x ORDER BY x.id, x.o) p
              ORDER BY 1"
        ),
        stored: Some(
            "SELECT t.id::text, NULL::uuid, to_jsonb(t)::text FROM public_person t
              WHERE t.site_id = $1 ORDER BY 1",
        ),
    },
    // Words of live titles, for "did you mean": all of them words visitors may be offered.
    Table {
        name: "search_word",
        phase: Phase::Dependent,
        prune: Prune::Early,
        key: "t.word",
        scope: "t.site_id = $1",
        conflict: "(site_id, word)",
        update: false,
        export: concat!(
            "SELECT DISTINCT w, NULL::uuid,
                    jsonb_build_object('word', w, 'site_id', $1::uuid, 'published', true)::text
               FROM content_item i JOIN content_revision r ON r.id = i.published_revision_id,
                    regexp_split_to_table(lower(r.title), '[^[:alnum:]]+') AS w
              WHERE i.site_id = $1 AND ",
            live!("i"),
            " AND length(w) BETWEEN 3 AND 40 ORDER BY 1"
        ),
        stored: Some(
            "SELECT t.word, NULL::uuid, to_jsonb(t)::text FROM search_word t
              WHERE t.site_id = $1 ORDER BY 1",
        ),
    },
];

pub fn table(name: &str) -> Option<&'static Table> {
    TABLES.iter().find(|t| t.name == name)
}

/// Which database a projection reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// The management site: derived tables are built from the published revisions.
    Manage,
    /// A public database: every table as stored.
    Public,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub table: &'static str,
    pub key: String,
    /// The item it belongs to, for item tables.
    pub item: Option<Uuid>,
    /// The row as `to_jsonb(row)::text`.
    pub json: String,
}

impl Row {
    pub fn hash(&self) -> String {
        hex(&Sha256::digest(self.json.as_bytes()))
    }
}

/// A site's public rows, in [`TABLES`] order and by key within a table.
#[derive(Clone, Debug, Default)]
pub struct Projection {
    pub rows: Vec<Row>,
}

impl Projection {
    /// `(table, key) → hash` for every row.
    pub fn hashes(&self) -> BTreeMap<(String, String), String> {
        self.rows
            .iter()
            .map(|r| ((r.table.to_owned(), r.key.clone()), r.hash()))
            .collect()
    }

    /// The content checksum: SHA-256 over every row's table, key and hash, sorted.
    pub fn checksum(&self) -> String {
        checksum_of(&self.hashes())
    }

    /// The live items.
    pub fn items(&self) -> HashSet<Uuid> {
        self.rows
            .iter()
            .filter(|r| r.table == "content_item")
            .filter_map(|r| r.item)
            .collect()
    }
}

pub fn checksum_of(hashes: &BTreeMap<(String, String), String>) -> String {
    let mut h = Sha256::new();
    for ((table, key), hash) in hashes {
        h.update(table.as_bytes());
        h.update(b"\t");
        h.update(key.as_bytes());
        h.update(b"\t");
        h.update(hash.as_bytes());
        h.update(b"\n");
    }
    hex(&h.finalize())
}

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

type Raw = (String, Option<Uuid>, String);

/// Reads the site's public rows. Runs inside the caller's transaction, with the clock and
/// number formats pinned so both sides write every value the same way.
pub async fn project(conn: &mut PgConnection, site: Uuid, side: Side) -> Result<Projection, Error> {
    let (tz, digits): (String, String) =
        sqlx::query_as("SELECT current_setting('TimeZone'), current_setting('extra_float_digits')")
            .fetch_one(&mut *conn)
            .await?;
    sqlx::query(
        "SELECT set_config('TimeZone', 'UTC', true), set_config('extra_float_digits', '1', true)",
    )
    .execute(&mut *conn)
    .await?;
    let out = project_inner(conn, site, side).await;
    sqlx::query(
        "SELECT set_config('TimeZone', $1, true), set_config('extra_float_digits', $2, true)",
    )
    .bind(tz)
    .bind(digits)
    .execute(&mut *conn)
    .await?;
    out
}

async fn project_inner(
    conn: &mut PgConnection,
    site: Uuid,
    side: Side,
) -> Result<Projection, Error> {
    let settings: Vec<String> = PUBLIC_SETTINGS.iter().map(|s| s.to_string()).collect();
    let mut by_table: Vec<(&'static Table, Vec<Raw>)> = Vec::with_capacity(TABLES.len());
    for t in TABLES {
        if t.name == "media" {
            // Read below, once it is known what the other rows refer to.
            by_table.push((t, Vec::new()));
            continue;
        }
        let sql = match (side, t.stored) {
            (Side::Public, Some(stored)) => stored.to_owned(),
            _ => match t.name {
                "search_published" => {
                    by_table.push((t, search_docs(conn, site).await?));
                    continue;
                }
                "menu_link" => format!(
                    "{LIVE_LINKS} SELECT ok.id::text, NULL::uuid, (to_jsonb(ok) || jsonb_build_object(
                        'seen_path', i.path, 'seen_live', i.id IS NOT NULL))::text
                       FROM ok LEFT JOIN content_item i ON i.id = ok.item_id ORDER BY 1"
                ),
                "menu_link_translation" => format!(
                    "{LIVE_LINKS} SELECT t.link_id || '/' || t.lang, NULL::uuid, to_jsonb(t)::text
                       FROM menu_link_translation t WHERE t.link_id IN (SELECT id FROM ok)
                      ORDER BY 1"
                ),
                _ => t.export.to_owned(),
            },
        };
        let q = sqlx::query_as::<_, Raw>(&sql).bind(site);
        let q = if t.name == "site_setting" {
            q.bind(&settings)
        } else {
            q
        };
        let rows = q.fetch_all(&mut *conn).await?;
        by_table.push((t, rows));
    }
    // Media: only files something public refers to, by id or by content hash. A file a row
    // names by its id may be one a page draws as a link, by its title (see the table's export).
    let mut refs = Refs::default();
    for (t, rows) in &by_table {
        if t.name != "media" {
            for r in rows {
                refs.scan(&r.2);
            }
        }
    }
    let named = refs.ids();
    for (t, rows) in &mut by_table {
        if t.name == "media" {
            *rows = sqlx::query_as::<_, Raw>(t.export)
                .bind(site)
                .bind(&named)
                .fetch_all(&mut *conn)
                .await?;
        }
    }
    let mut out = Projection::default();
    for (t, rows) in by_table {
        for (key, item, json) in rows {
            if t.name == "media" && !refs.media(&key, &json) {
                continue;
            }
            if key.contains(['\t', '\n']) {
                return Err(Error::Invalid(format!(
                    "a {} row has a key with a tab or a line break",
                    t.name
                )));
            }
            out.rows.push(Row {
                table: t.name,
                key,
                item,
                json,
            });
        }
    }
    Ok(out)
}

/// The search index for live items, from their published revisions (as `search::index::sync`
/// builds `search_published`), for the content types Settings › Search indexes.
async fn search_docs(conn: &mut PgConnection, site: Uuid) -> Result<Vec<Raw>, Error> {
    let types: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT value -> 'types' FROM site_setting WHERE site_id = $1 AND key = 'search'",
    )
    .bind(site)
    .fetch_optional(&mut *conn)
    .await?
    .flatten();
    let types: Option<Vec<String>> = types.and_then(|v| serde_json::from_value(v).ok());
    type Item = (
        Uuid,
        String,
        Uuid,
        String,
        serde_json::Value,
        serde_json::Value,
        chrono::DateTime<chrono::Utc>,
    );
    let rows: Vec<Item> = sqlx::query_as(concat!(
        "SELECT i.id, i.type, r.id, r.title, r.field_values, r.sections,
                coalesce(i.published_at, i.created_at)
           FROM content_item i JOIN content_revision r ON r.id = i.published_revision_id
          WHERE i.site_id = $1 AND ($2::text[] IS NULL OR i.type = ANY ($2)) AND ",
        live!("i"),
        " ORDER BY i.id"
    ))
    .bind(site)
    .bind(&types)
    .fetch_all(&mut *conn)
    .await?;
    let mut ids = Vec::with_capacity(rows.len());
    let mut kinds = Vec::with_capacity(rows.len());
    let mut revs = Vec::with_capacity(rows.len());
    let mut titles = Vec::with_capacity(rows.len());
    let mut bodies = Vec::with_capacity(rows.len());
    let mut at = Vec::with_capacity(rows.len());
    for (id, kind, rev, title, fields, sections, when) in rows {
        let mut body = String::new();
        crate::search::index::words(&fields, &mut body);
        crate::search::index::words(&sections, &mut body);
        ids.push(id);
        kinds.push(kind);
        revs.push(rev);
        titles.push(title);
        bodies.push(body);
        at.push(when);
    }
    // The columns of `search_published`, less the generated `tsv`.
    Ok(sqlx::query_as(
        "SELECT d.item_id::text, d.item_id, to_jsonb(d)::text
           FROM (SELECT u.item_id, $1::uuid AS site_id, u.revision_id, u.title, u.body,
                        u.indexed_at, u.type
                   FROM unnest($2::uuid[], $3::uuid[], $4::text[], $5::text[], $6::timestamptz[],
                               $7::text[])
                        AS u(item_id, revision_id, title, body, indexed_at, type)) d
          ORDER BY 1",
    )
    .bind(site)
    .bind(&ids)
    .bind(&revs)
    .bind(&titles)
    .bind(&bodies)
    .bind(&at)
    .bind(&kinds)
    .fetch_all(&mut *conn)
    .await?)
}

/// The keys of the `media` rows that `texts` refer to.
pub fn media_referenced<'a>(
    texts: impl IntoIterator<Item = &'a str>,
    media: &[&Row],
) -> HashSet<String> {
    let mut refs = Refs::default();
    for t in texts {
        refs.scan(t);
    }
    media
        .iter()
        .filter(|m| refs.media(&m.key, &m.json))
        .map(|m| m.key.clone())
        .collect()
}

/// Ids and content hashes that rows mention: a media field holds the file's id, a link to a
/// document holds its key (`/media/o/ab/<sha256>.pdf`).
#[derive(Default)]
struct Refs {
    seen: HashSet<String>,
}

impl Refs {
    fn scan(&mut self, text: &str) {
        let b = text.as_bytes();
        let ours = |c: u8| c.is_ascii_hexdigit() || c == b'-';
        let mut i = 0;
        while i < b.len() {
            if !ours(b[i]) {
                i += 1;
                continue;
            }
            let mut j = i;
            while j < b.len() && ours(b[j]) {
                j += 1;
            }
            // Runs of hex digits and hyphens: a hash is one part, a uuid five ("x-<uuid>").
            let parts: Vec<&str> = text[i..j].split('-').collect();
            for p in &parts {
                if p.len() == 64 {
                    self.seen.insert(p.to_ascii_lowercase());
                }
            }
            for w in parts.windows(5) {
                let cand = w.join("-");
                if cand.len() == 36 && Uuid::parse_str(&cand).is_ok() {
                    self.seen.insert(cand.to_ascii_lowercase());
                }
            }
            i = j;
        }
    }

    /// The ids the rows mention.
    fn ids(&self) -> Vec<Uuid> {
        self.seen
            .iter()
            .filter(|s| s.len() == 36)
            .filter_map(|s| Uuid::parse_str(s).ok())
            .collect()
    }

    fn media(&self, id: &str, json: &str) -> bool {
        if self.seen.contains(id) {
            return true;
        }
        serde_json::from_str::<serde_json::Value>(json)
            .ok()
            .and_then(|v| v["sha256"].as_str().map(|s| self.seen.contains(s)))
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_are_found_by_id_and_by_hash() {
        let mut r = Refs::default();
        let id = "0193a000-0000-7000-8000-00000000000a";
        let sha = "ab".repeat(32);
        r.scan(&format!(
            r#"{{"image": "{id}", "body": "<a href=\"/media/o/ab/{sha}.pdf\">x</a>", "s": "section-{id}"}}"#
        ));
        assert!(r.media(id, "{}"));
        assert!(r.media("other", &format!(r#"{{"sha256": "{sha}"}}"#)));
        assert!(!r.media("0193a000-0000-7000-8000-00000000000b", "{}"));
        // The hash is not an id.
        assert_eq!(r.ids(), [Uuid::parse_str(id).unwrap()]);
    }

    #[test]
    fn every_table_has_a_unique_name_and_an_export() {
        let mut names = HashSet::new();
        for t in TABLES {
            assert!(names.insert(t.name), "{} twice", t.name);
            assert!(
                !t.export.is_empty()
                    || matches!(
                        t.name,
                        "search_published" | "menu_link" | "menu_link_translation"
                    ),
                "{}",
                t.name
            );
        }
    }

    #[test]
    fn the_checksum_covers_table_key_and_hash() {
        let mut a = BTreeMap::new();
        a.insert(("content_item".into(), "1".into()), "x".into());
        let one = checksum_of(&a);
        a.insert(("content_item".into(), "1".into()), "y".into());
        assert_ne!(one, checksum_of(&a));
        assert_eq!(checksum_of(&BTreeMap::new()).len(), 64);
    }
}
