//! The search visitors use: the site search page, the public content API and MCP tools, and an
//! agent's search for published content only.
//!
//! It reads the published revision for everything (`super`, Which revision): what it matches and
//! ranks by, what it shows, how many of each type it says there are, and the words a typo is
//! corrected to. Files are found by the title pages show them under, and only files on published
//! pages (`published_media`, migration 1140) of a type that is searched.
//!
//! **One connection.** Every query of a search runs on the caller's connection, one after
//! another. The public edition counts on it: the content API, MCP and the search page share a
//! number of its connections, one each (`public::limits::Shared`).
//!
//! **Speed.** At most [`CANDIDATES`] pages and as many files are ranked, so a word on every page
//! costs the same as a rare one. Counting each type reads at most [`COUNTED`] matches at once.

use super::{CANDIDATES, corrected, tsquery_text};
use crate::media::Media;
use serde_json::{Map, Value};
use sqlx::PgConnection;
use uuid::Uuid;

/// The type of a file, in `?type=` and the API. A site's own content type of this name is
/// counted and shown with the files: both are documents to a visitor.
pub const DOCUMENT: &str = "document";

/// The most matches read at once to count each type. A search with more counts the types that
/// are not past [`SHOWN`] by then on their own ([`REST`]).
const COUNTED: i64 = 500;

/// The most results of a type that can be paged through, so the most a count says.
pub const SHOWN: i64 = CANDIDATES;

#[derive(Clone, Debug, Default)]
pub struct VisitorQuery<'a> {
    pub q: &'a str,
    /// Only this content type, by machine name ([`DOCUMENT`] for files).
    pub type_name: Option<&'a str>,
    /// Files on published pages too.
    pub documents: bool,
    /// Count what there is of each type.
    pub counts: bool,
    /// By date, the newest first and those without one last, not best first.
    pub newest: bool,
    pub limit: i64,
    pub offset: i64,
}

/// One result.
#[derive(Clone, Debug)]
pub struct Found {
    /// The item, or the file.
    pub id: Uuid,
    pub title: String,
    pub type_name: String,
    /// The content type's label; empty for a file.
    pub type_label: String,
    /// The page's address, or the file's.
    pub path: String,
    pub pinned: bool,
    pub score: f32,
    /// The type's date field as the published revision holds it (`content::dates`).
    pub date: Option<String>,
    /// The published revision's values; empty for a file.
    pub values: Map<String, Value>,
    pub file: Option<Media>,
}

impl Found {
    /// The published summary (HTML).
    pub fn summary(&self) -> Option<&str> {
        self.values.get("summary").and_then(Value::as_str)
    }
}

/// How many results there are of one type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeCount {
    pub type_name: String,
    pub label: String,
    pub count: i64,
}

#[derive(Clone, Debug, Default)]
pub struct Results {
    pub hits: Vec<Found>,
    /// How many can be paged through.
    pub total: i64,
    /// When asked for: every type found, whatever type was asked for, by name.
    pub types: Vec<TypeCount>,
    /// Whether any of the results has a date to sort by.
    pub dated: bool,
}

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    file: bool,
    type_name: String,
    label: String,
    path: String,
    pinned: bool,
    s: f32,
    total: i64,
    date: Option<String>,
    title: Option<String>,
    fields: Option<Value>,
    dated: bool,
    more: bool,
    types: Option<Value>,
}

/// A file's title as pages show it, over alias `m` (the index of migration 1221 is on this
/// expression).
macro_rules! file_title {
    () => {
        "CASE WHEN m.title ~ '\\S' THEN m.title ELSE media_title_from_filename(m.filename) END"
    };
}

/// Files whose title matches `tq.tq`, on a published page that visitors can search for.
macro_rules! files_matching {
    () => {
        concat!(
            "m.site_id = COALESCE($1::uuid, site_only()) AND m.kind <> 'image'
             AND to_tsvector('english', ",
            file_title!(),
            ") @@ tq.tq
             AND EXISTS (SELECT 1 FROM published_media pm
                           JOIN search_published sp ON sp.item_id = pm.item_id
                          WHERE pm.site_id = m.site_id AND pm.media_id = m.id)"
        )
    };
}

/// The type of each page visitors would see among the matches `m`, and of each pinned one
/// (`$3`) that is not among them. `m` has each match's page beside it, looked up
/// once for the counts and the results: its `type`, `site_id` and `trashed_at`, and `live`, its
/// published revision.
macro_rules! hits {
    () => {
        "SELECT m.type FROM m
          WHERE m.live = m.revision_id AND m.trashed_at IS NULL
            AND m.site_id = COALESCE($1::uuid, site_only())
         UNION ALL
         SELECT i.type FROM (SELECT DISTINCT id FROM unnest($3::uuid[]) AS u(id)) u
           JOIN content_item i ON i.id = u.id
          WHERE i.trashed_at IS NULL AND i.published_revision_id IS NOT NULL
            AND i.site_id = COALESCE($1::uuid, site_only())
            AND NOT EXISTS (SELECT 1 FROM m WHERE m.item_id = i.id
                               AND m.revision_id = i.published_revision_id)"
    };
}

/// Pages by their published revision's words (`search_published`), with their title and values
/// read from that revision; nothing here reads `search_doc`, `content_item.title` or
/// `content_item.status`, which follow the latest one.
///
/// An indexed document counts only while it is of the item's current published revision. After
/// a publish and until the index job has run (it is queued with the publish,
/// `content::render::item_changed`), the page matches no words at all, rather than the words
/// of the revision it replaced. A pin still shows it, with its published title. Equal scores
/// are ordered by the indexed published title (shortest first, as for editors); a pinned page
/// with no current document comes after those. An unpublished or trashed page is gone at once
/// (the join on `content_item`), whatever the index still holds.
///
/// Every file found has all the words typed in its title, so files all score the same: as a page
/// does with one word typed that is in its title and nowhere else.
///
/// `$1` site, `$2` the tsquery text, `$3` pinned ids, `$4` limit, `$5` offset, `$6` candidates,
/// `$7` the type or null, `$8` whether files count.
///
/// With `$9` it counts each type too, in the same pass: `types` is `[type, label, n]` for each,
/// among the first `$10` matches, and `more` says there are others ([`COUNTS`] is the same
/// count alone, for a search of one type). Without, `$10` is `$6`: no more is read than ranked.
macro_rules! ranked {
    ($order:literal, $outer:literal) => {
        concat!(
    "WITH tq AS (SELECT CASE WHEN $2 = '' THEN NULL ELSE to_tsquery('english', $2) END AS tq),
         m AS MATERIALIZED (
         SELECT x.*, i.type, i.path, i.calendar_date AS date, i.site_id, i.trashed_at,
                i.published_revision_id AS live
           FROM (SELECT y.*, row_number() OVER () AS nth
                   FROM (SELECT item_id, tsv, title, revision_id FROM search_published, tq
                          WHERE tsv @@ tq.tq AND site_id = COALESCE($1::uuid, site_only())
                            AND ($7::text IS NULL OR type = $7)
                          LIMIT $10) y) x
           LEFT JOIN content_item i ON i.id = x.item_id),
         f AS (SELECT m.item_id AS id, (1 + ts_rank(m.tsv, tq.tq))::real AS s, m.title,
                      m.revision_id AS rev, m.type, m.path, m.date, m.site_id, m.trashed_at, m.live
                 FROM m, tq WHERE m.nth <= $6),
         p AS (SELECT DISTINCT u.id, d.title, d.revision_id AS rev, i.type, i.path,
                      i.calendar_date AS date, i.site_id, i.trashed_at,
                      i.published_revision_id AS live
                 FROM unnest($3::uuid[]) AS u(id) JOIN content_item i ON i.id = u.id
                 LEFT JOIN search_published d ON d.item_id = u.id),
         c AS (SELECT coalesce(f.id, p.id) AS id, f.s AS matched, p.id IS NOT NULL AS pinned,
                      coalesce(f.title, p.title) AS title, coalesce(f.rev, p.rev) AS rev,
                      coalesce(f.type, p.type) AS type, coalesce(f.path, p.path) AS path,
                      coalesce(f.date, p.date) AS date, coalesce(f.site_id, p.site_id) AS site_id,
                      coalesce(f.trashed_at, p.trashed_at) AS trashed_at,
                      coalesce(f.live, p.live) AS live
                 FROM f FULL JOIN p ON p.id = f.id),
         files AS (SELECT m.id, ",
    file_title!(),
    " AS title, 1.6::real AS s
                     FROM media m, tq
                    WHERE $8 AND ",
    files_matching!(),
    " LIMIT $6 + 1),
         hits AS (",
    hits!(),
    "),
         found AS (
         SELECT c.id, false AS file, c.type AS type_name, c.path, c.pinned,
                (CASE WHEN c.pinned THEN 100 ELSE 0 END
                 + CASE WHEN c.rev = c.live THEN coalesce(c.matched, 0) ELSE 0 END)::real AS s,
                CASE WHEN c.rev = c.live THEN c.title END AS indexed, c.live, c.date
           FROM c
          WHERE c.site_id = COALESCE($1::uuid, site_only())
            AND c.trashed_at IS NULL AND c.live IS NOT NULL
            AND ($7::text IS NULL OR c.type = $7)
            AND (c.pinned OR c.rev = c.live)
         UNION ALL
         SELECT id, true, 'document', '', false, s, title, NULL, NULL FROM files),
         page AS (
         SELECT found.*, count(*) OVER () AS total,
                bool_or(date IS NOT NULL) OVER () AS dated FROM found
          ORDER BY ",
    $order,
    "
          LIMIT $4 OFFSET $5)
         SELECT p.id, p.file, p.type_name,
                coalesce(t.label, CASE WHEN p.file THEN '' ELSE p.type_name END) AS label,
                p.path, p.pinned, p.s, p.total, p.date,
                p.dated, r.title, r.field_values AS fields,
                (SELECT count(*) FROM m) >= $10 AS more,
                CASE WHEN $9 THEN coalesce((
                    SELECT jsonb_agg(jsonb_build_array(h.type, coalesce(ct.label, h.type), h.n))
                      FROM (SELECT type, count(*) AS n FROM hits GROUP BY type) h
                      LEFT JOIN content_type ct ON ct.machine_name = h.type
                                               AND ct.site_id = COALESCE($1::uuid, site_only())),
                    '[]'::jsonb) || CASE WHEN EXISTS (SELECT 1 FROM files)
                            THEN jsonb_build_array(jsonb_build_array('document', '',
                                                   (SELECT count(*) FROM files)))
                            ELSE '[]' END
                END AS types
           FROM page p LEFT JOIN content_revision r ON r.id = p.live
           LEFT JOIN content_type t ON NOT p.file AND t.machine_name = p.type_name
                                   AND t.site_id = COALESCE($1::uuid, site_only())
          ORDER BY ",
    $outer
        )
    };
}

/// Best first.
const RANKED: &str = ranked!(
    "s DESC, length(indexed), indexed, id",
    "p.s DESC, length(p.indexed), p.indexed, p.id"
);

/// The newest first, of a search whose every match is read (`$6` is [`COUNTED`]).
const NEWEST: &str = ranked!(
    "date DESC NULLS LAST, s DESC, length(indexed), indexed, id",
    "p.date DESC NULLS LAST, p.s DESC, length(p.indexed), p.indexed, p.id"
);

/// The newest first, of a search with more matches than that: the pages with a date, from the
/// newest on, until `$6` match (`content_item_live_by_date`, migration 1224, reads them in
/// order; each is looked up in turn, so the first `$6` are the newest). With fewer, the pages without a date follow, and the files. The same rules,
/// and the same parameters up to `$8`, as [`RANKED`].
const NEWEST_OF_MANY: &str = concat!(
    "WITH tq AS (SELECT CASE WHEN $2 = '' THEN NULL ELSE to_tsquery('english', $2) END AS tq),
         dated AS MATERIALIZED (
         SELECT i.id, i.type AS type_name, i.path, i.published_revision_id AS live,
                i.calendar_date AS date
           FROM (SELECT * FROM content_item
                  WHERE site_id = COALESCE($1::uuid, site_only()) AND trashed_at IS NULL
                    AND published_revision_id IS NOT NULL AND calendar_date IS NOT NULL
                    AND ($7::text IS NULL OR type = $7)
                  ORDER BY calendar_date DESC, id OFFSET 0) i
          CROSS JOIN LATERAL (
                SELECT 1 FROM search_published p
                 WHERE p.item_id = i.id AND p.revision_id = i.published_revision_id
                   AND p.tsv @@ (SELECT tq FROM tq) OFFSET 0) matching
          LIMIT $6),
         undated AS (
         SELECT i.id, i.type AS type_name, i.path, i.published_revision_id AS live
           FROM search_published p
           JOIN tq ON p.tsv @@ tq.tq
           JOIN content_item i ON i.id = p.item_id AND i.published_revision_id = p.revision_id
          WHERE (SELECT count(*) FROM dated) < $6
            AND p.site_id = COALESCE($1::uuid, site_only()) AND i.trashed_at IS NULL
            AND i.calendar_date IS NULL AND ($7::text IS NULL OR p.type = $7)
          LIMIT $6),
         files AS (SELECT m.id FROM media m, tq
                    WHERE $8 AND (SELECT count(*) FROM dated) < $6 AND ",
    files_matching!(),
    " LIMIT $6),
         found AS (
         SELECT id, false AS file, type_name, path, live, date FROM dated
         UNION ALL SELECT id, false, type_name, path, live, NULL FROM undated
         UNION ALL SELECT id, true, 'document', '', NULL, NULL FROM files),
         page AS (
         SELECT found.*, count(*) OVER () AS total,
                bool_or(date IS NOT NULL) OVER () AS dated FROM found
          ORDER BY date DESC NULLS LAST, file, id
          LIMIT $4 OFFSET $5)
         SELECT p.id, p.file, p.type_name, coalesce(ct.label, CASE WHEN p.file THEN '' ELSE p.type_name END) AS label,
                p.path, coalesce(p.id = ANY ($3), false) AS pinned, 1::real AS s, p.total, p.date,
                p.dated, r.title, r.field_values AS fields, true AS more, NULL::jsonb AS types
           FROM page p LEFT JOIN content_revision r ON r.id = p.live
           LEFT JOIN content_type ct ON NOT p.file AND ct.machine_name = p.type_name
                                    AND ct.site_id = COALESCE($1::uuid, site_only())
          ORDER BY p.date DESC NULLS LAST, p.file, p.id"
);

/// How many live pages and files match, by type, among the first `$4` matches read; and whether
/// there may be more than those. A pinned page counts whether it matches or not, as it is
/// shown. The same rules as [`RANKED`]. `$1` to `$3` as there, `$5` whether files count, `$6`
/// the most files counted.
const COUNTS: &str = concat!(
    "WITH tq AS (SELECT CASE WHEN $2 = '' THEN NULL ELSE to_tsquery('english', $2) END AS tq),
         m AS MATERIALIZED (
         SELECT x.*, i.type, i.site_id, i.trashed_at, i.published_revision_id AS live
           FROM (SELECT p.item_id, p.revision_id FROM search_published p, tq
                  WHERE p.tsv @@ tq.tq AND p.site_id = COALESCE($1::uuid, site_only())
                  LIMIT $4) x
           LEFT JOIN content_item i ON i.id = x.item_id),
         hits AS (",
    hits!(),
    ")
     SELECT h.type, coalesce(ct.label, h.type), h.n, (SELECT count(*) FROM m) >= $4
       FROM (SELECT type, count(*) AS n FROM hits GROUP BY type) h
       LEFT JOIN content_type ct
         ON ct.machine_name = h.type AND ct.site_id = COALESCE($1::uuid, site_only())
     UNION ALL
     SELECT 'document', '', n, false FROM (
         SELECT count(*) AS n FROM (SELECT 1 FROM media m, tq WHERE $5 AND ",
    files_matching!(),
    " LIMIT $6) x) y WHERE n > 0"
);

/// For a search that matches more than were read: each type whose number is not settled yet
/// (all but `$3`), counted from its own documents, up to `$4`. A type with a few of the matches
/// has few documents, and a type with many of them reaches `$4` soon. `OFFSET 0` keeps Postgres
/// reading a type's documents one after another until then, not every match of every type: which
/// they are from the index of migration 1228 alone, then each by its key.
const REST: &str =
    "WITH tq AS (SELECT CASE WHEN $2 = '' THEN NULL ELSE to_tsquery('english', $2) END AS tq)
     SELECT ct.machine_name, ct.label, c.n
       FROM content_type ct
      CROSS JOIN LATERAL (
            SELECT count(*) AS n FROM (
                SELECT 1
                  FROM (SELECT item_id FROM search_published
                         WHERE site_id = ct.site_id AND type = ct.machine_name OFFSET 0) d
                 CROSS JOIN LATERAL (
                       SELECT 1 FROM search_published p
                         JOIN content_item i
                           ON i.id = p.item_id AND i.published_revision_id = p.revision_id
                        WHERE p.item_id = d.item_id AND p.tsv @@ (SELECT tq FROM tq)
                          AND i.trashed_at IS NULL OFFSET 0) live
                 LIMIT $4) x) c
      WHERE ct.site_id = COALESCE($1::uuid, site_only()) AND ct.machine_name <> ALL ($3)
        AND c.n > 0";

/// The query widened by the site's synonyms, and the pinned items for it.
pub(super) async fn widen(conn: &mut PgConnection, q: &str) -> sqlx::Result<(String, Vec<Uuid>)> {
    let (also, pins): (Vec<String>, Vec<Uuid>) = crate::timing::db(
        sqlx::query_as(
            "SELECT ARRAY(SELECT also FROM search_synonym
                           WHERE term = $1 AND site_id = COALESCE($2::uuid, site_only())
                          UNION SELECT term FROM search_synonym
                           WHERE lower(also) = $1 AND site_id = COALESCE($2::uuid, site_only())
                          LIMIT 10),
                    ARRAY(SELECT p.item_id FROM search_pin p JOIN content_item i ON i.id = p.item_id
                           WHERE p.term = $1 AND i.site_id = COALESCE($2::uuid, site_only()))",
        )
        .bind(q.to_lowercase())
        .bind(crate::sites::current())
        .fetch_one(conn),
    )
    .await?;
    Ok((tsquery_text(q, &also), pins))
}

/// A search as Postgres takes it.
struct Asked {
    tsq: String,
    pins: Vec<Uuid>,
}

async fn asked(conn: &mut PgConnection, q: &str) -> sqlx::Result<Asked> {
    let (tsq, pins) = widen(conn, q).await?;
    Ok(Asked { tsq, pins })
}

async fn ranked(
    conn: &mut PgConnection,
    a: &Asked,
    type_name: Option<&str>,
    documents: bool,
    count: bool,
    (limit, offset): (i64, i64),
) -> sqlx::Result<Vec<Row>> {
    let types = type_name.is_none_or(|t| t == DOCUMENT);
    crate::timing::db(
        sqlx::query_as(RANKED)
            .bind(crate::sites::current())
            .bind(&a.tsq)
            .bind(&a.pins)
            .bind(limit)
            .bind(offset)
            .bind(CANDIDATES)
            .bind(type_name)
            .bind(documents && types)
            .bind(count)
            .bind(if count { COUNTED } else { CANDIDATES })
            .fetch_all(conn),
    )
    .await
}

/// One page of the results by date. `more`: there are more matches than [`COUNTED`].
async fn newest(
    conn: &mut PgConnection,
    a: &Asked,
    vq: &VisitorQuery<'_>,
    more: bool,
) -> sqlx::Result<Vec<Row>> {
    let documents = vq.documents && vq.type_name.is_none_or(|t| t == DOCUMENT);
    let q = sqlx::query_as(if more { NEWEST_OF_MANY } else { NEWEST })
        .bind(crate::sites::current())
        .bind(&a.tsq)
        .bind(&a.pins)
        .bind(vq.limit)
        .bind(vq.offset)
        .bind(if more { CANDIDATES } else { COUNTED })
        .bind(vq.type_name)
        .bind(documents);
    let q = if more { q } else { q.bind(false).bind(COUNTED) };
    crate::timing::db(q.fetch_all(conn)).await
}

/// One page of what a visitor's search finds, in the order it asks for, and what there is of
/// each type when that is to be known.
async fn run(
    conn: &mut PgConnection,
    a: &Asked,
    vq: &VisitorQuery<'_>,
) -> sqlx::Result<(Vec<Row>, Vec<TypeCount>)> {
    if vq.newest {
        // How many there are says how to find the newest of them.
        let (counted, more) = count(conn, a, vq.documents).await?;
        if counted.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let types = settled(conn, a, counted, more).await?;
        return Ok((newest(conn, a, vq, more).await?, types));
    }
    // A search of every type counts them as it reads them.
    let along = vq.counts && vq.type_name.is_none();
    let page = (vq.limit, vq.offset);
    let rows = ranked(conn, a, vq.type_name, vq.documents, along, page).await?;
    // Nothing on the first page of a search of every type is nothing of any.
    let types =
        if (vq.counts || vq.type_name.is_some()) && !(along && rows.is_empty() && vq.offset == 0) {
            counts(conn, a, vq.documents, &rows).await?
        } else {
            Vec::new()
        };
    Ok((rows, types))
}

/// What there is of each type, whatever type was asked for: `rows`' own count when they have
/// one ([`ranked`] with `count`, and at least one result), else counted now.
async fn counts(
    conn: &mut PgConnection,
    a: &Asked,
    documents: bool,
    rows: &[Row],
) -> sqlx::Result<Vec<TypeCount>> {
    if let Some(Row {
        types: Some(t),
        more,
        ..
    }) = rows.first()
    {
        let counted: Vec<(String, String, i64)> =
            serde_json::from_value(t.clone()).unwrap_or_default();
        return settled(conn, a, counted, *more).await;
    }
    let (counted, more) = count(conn, a, documents).await?;
    settled(conn, a, counted, more).await
}

/// How many there are of each type among the first [`COUNTED`] matches, and whether there are
/// more of those.
async fn count(
    conn: &mut PgConnection,
    a: &Asked,
    documents: bool,
) -> sqlx::Result<(Vec<(String, String, i64)>, bool)> {
    let site = crate::sites::current();
    let rows: Vec<(String, String, i64, bool)> = crate::timing::db(
        sqlx::query_as(COUNTS)
            .bind(site)
            .bind(&a.tsq)
            .bind(&a.pins)
            .bind(COUNTED)
            .bind(documents)
            .bind(SHOWN + 1)
            .fetch_all(&mut *conn),
    )
    .await?;
    let more = rows.iter().any(|r| r.3);
    Ok((
        rows.into_iter().map(|(t, l, n, _)| (t, l, n)).collect(),
        more,
    ))
}

/// `counted`, of all there is or (`more`) of the first [`COUNTED`] matches. Past [`SHOWN`] a
/// number says no more than that; the other types are then counted to the end ([`REST`]). Files
/// are counted already.
async fn settled(
    conn: &mut PgConnection,
    a: &Asked,
    counted: Vec<(String, String, i64)>,
    more: bool,
) -> sqlx::Result<Vec<TypeCount>> {
    if !more {
        return Ok(tally(counted));
    }
    let is_files = |t: &str, l: &str| t == DOCUMENT && l.is_empty();
    let known: Vec<(String, String, i64)> = counted
        .into_iter()
        .filter(|(t, l, n)| *n > SHOWN || is_files(t, l))
        .collect();
    let names: Vec<&str> = known
        .iter()
        .filter(|(t, l, _)| !is_files(t, l))
        .map(|(t, ..)| t.as_str())
        .collect();
    let rest: Vec<(String, String, i64)> = crate::timing::db(
        sqlx::query_as(REST)
            .bind(crate::sites::current())
            .bind(&a.tsq)
            .bind(&names)
            .bind(SHOWN + 1)
            .fetch_all(conn),
    )
    .await?;
    Ok(tally(known.into_iter().chain(rest)))
}

/// One count per type: a site's own `document` type with the files.
fn tally(rows: impl IntoIterator<Item = (String, String, i64)>) -> Vec<TypeCount> {
    let mut out: Vec<TypeCount> = Vec::new();
    for (type_name, label, count) in rows {
        match out.iter_mut().find(|t| t.type_name == type_name) {
            Some(t) => {
                t.count += count;
                if t.label.is_empty() {
                    t.label = label;
                }
            }
            None => out.push(TypeCount {
                type_name,
                label,
                count,
            }),
        }
    }
    out.sort_by(|a, b| (&a.label, &a.type_name).cmp(&(&b.label, &b.type_name)));
    out
}

/// Runs a visitor's search: the results from `offset`, best first, how many there are, and how
/// many of each type.
///
/// When nothing at all is found, the words typed are corrected to the nearest words in
/// published titles and the search is that one instead, for typos ("permt"). When one or two
/// things are found, what the corrected words find follows them. A word that finds a file is
/// spelled right.
pub async fn search(conn: &mut PgConnection, vq: &VisitorQuery<'_>) -> sqlx::Result<Results> {
    let q = super::clean(vq.q);
    if q.is_empty() {
        return Ok(Results::default());
    }
    let a = asked(conn, &q).await?;
    let (mut rows, mut types) = run(conn, &a, vq).await?;
    // How many of any type: what a typo is told by.
    let any = if vq.counts || vq.type_name.is_some() || vq.newest {
        types.iter().map(|t| t.count).sum()
    } else {
        rows.first().map_or(0, |r| r.total)
    };
    if any < 3
        && (any == 0 || vq.offset == 0)
        && q.chars().count() >= 3
        && !rows.iter().any(|r| r.file)
        && !types
            .iter()
            .any(|t| t.type_name == DOCUMENT && t.label.is_empty())
        && let Some(fixed) = corrected(conn, &q, true).await?
    {
        let first = (vq.limit, 0);
        let few = if any == 0 {
            Vec::new()
        } else {
            ranked(conn, &a, None, vq.documents, false, first).await?
        };
        let a = asked(conn, &fixed).await?;
        if few.is_empty() {
            (rows, types) = run(conn, &a, vq).await?;
        } else {
            // One page of both, the exact ones first.
            let have: Vec<Uuid> = few.iter().map(|r| r.id).collect();
            rows = few;
            rows.extend(
                ranked(conn, &a, None, vq.documents, false, first)
                    .await?
                    .into_iter()
                    .filter(|r| !have.contains(&r.id)),
            );
            rows.truncate(vq.limit.max(0) as usize);
            types = tally(
                rows.iter()
                    .map(|r| (r.type_name.clone(), r.label.clone(), 1)),
            );
            rows.retain(|r| vq.type_name.is_none_or(|t| t == r.type_name));
            if vq.newest {
                // The newest first; `None` is before any date, so last.
                rows.sort_by(|a, b| b.date.cmp(&a.date));
            }
            let n = rows.len() as i64;
            let dated = rows.iter().any(|r| r.date.is_some());
            for r in &mut rows {
                r.total = n;
                r.dated = dated;
            }
        }
    }
    let total = rows.first().map_or(0, |r| r.total);
    let dated = rows.first().is_some_and(|r| r.dated);
    if !vq.counts {
        types.clear();
    }
    let mut files = files(conn, &rows).await?;
    let hits = rows
        .into_iter()
        .filter_map(|r| {
            let file = if r.file {
                // Deleted since: nothing to show.
                Some(files.remove(files.iter().position(|m| m.id == r.id)?))
            } else {
                None
            };
            Some(Found {
                id: r.id,
                title: match &file {
                    Some(m) => m.title(),
                    None => r.title.unwrap_or_default(),
                },
                type_name: r.type_name,
                type_label: r.label,
                path: file.as_ref().map_or(r.path, Media::url),
                pinned: r.pinned,
                score: r.s,
                date: r.date,
                values: match r.fields {
                    Some(Value::Object(m)) => m,
                    _ => Map::new(),
                },
                file,
            })
        })
        .collect();
    Ok(Results {
        hits,
        total,
        types,
        dated,
    })
}

/// The files among the results, as their links show them.
async fn files(conn: &mut PgConnection, rows: &[Row]) -> sqlx::Result<Vec<Media>> {
    let ids: Vec<Uuid> = rows.iter().filter(|r| r.file).map(|r| r.id).collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT {} FROM media WHERE id = ANY ($1)",
        crate::media::COLUMNS
    );
    crate::timing::db(sqlx::query_as(&sql).bind(&ids).fetch_all(conn)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sites_own_document_type_is_counted_with_the_files() {
        let t = |n: &str, l: &str, c: i64| (n.to_owned(), l.to_owned(), c);
        let all = tally([
            t("page", "Page", 3),
            t("document", "Document", 2),
            t("meeting", "Meeting", 1),
            t("document", "", 4),
        ]);
        let short: Vec<(&str, &str, i64)> = all
            .iter()
            .map(|t| (t.type_name.as_str(), t.label.as_str(), t.count))
            .collect();
        assert_eq!(
            short,
            [
                ("document", "Document", 6),
                ("meeting", "Meeting", 1),
                ("page", "Page", 3)
            ]
        );
    }
}
