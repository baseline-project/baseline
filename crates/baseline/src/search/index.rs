//! The content index: two documents per item, and the words of their titles.
//!
//! - `search_doc`: the words of the item's latest revision, drafts included. Signed-in editors
//!   search it.
//! - `search_published`: the words of its published revision, for items visitors can see (a
//!   published revision, not in the trash). Everything a `published_only` search matches comes
//!   from here; a draft's words are never in it.
//! - `search_word`: words in titles, for typos. `published` marks the ones in a published
//!   title, the only ones a visitor's search is corrected to.
//!
//! [`sync`] finds items whose latest or published revision differs from the indexed one and
//! indexes them in batches. It runs as a job every minute (`checks::TASKS`), so a saved draft
//! is findable by its words within a minute, and it is queued whenever what visitors see of an
//! item changes (`content::render::item_changed`: publish, unpublish, trash), so a published
//! page is findable by its new words a moment later. In between, visitors' search matches
//! neither the old words nor the new (it counts a document only while it is of the current
//! published revision), and an unpublished page is gone at once (the search reads
//! `content_item` for that); its document goes at the next run. Items in the trash, or of a
//! type T05 leaves out, are dropped from both.
#[cfg(feature = "manage")]
use crate::checks::activity::{self, Level};
#[cfg(feature = "manage")]
use crate::jobs::Handlers;
use crate::settings::store::{self, SearchSettings};
use serde_json::Value;
use sqlx::PgPool;
use std::time::Instant;
use uuid::Uuid;

pub const SYNC_JOB: &str = "search.sync";
pub const REBUILD_JOB: &str = "search.rebuild";

const BATCH: i64 = 500;

#[cfg(feature = "manage")]
pub fn handlers(h: Handlers) -> Handlers {
    h.on(SYNC_JOB, |db, _| {
        Box::pin(async move {
            sync(&db).await?;
            Ok(())
        })
    })
    .on(REBUILD_JOB, |db, _| {
        Box::pin(async move {
            rebuild(&db).await?;
            Ok(())
        })
    })
}

/// The visible words of a revision's values: every string, tags stripped, uuids and
/// addresses left out, and so are characters nobody sees, which would make another word of one
/// they are in.
pub fn words(v: &Value, out: &mut String) {
    match v {
        Value::String(s) => {
            let s = s.trim();
            if s.is_empty()
                || Uuid::parse_str(s).is_ok()
                || s.starts_with("http://")
                || s.starts_with("https://")
                || s.starts_with('/')
            {
                return;
            }
            if !out.is_empty() {
                out.push(' ');
            }
            strip_tags(s, out);
        }
        Value::Array(a) => a.iter().for_each(|x| words(x, out)),
        // A search box's label and example searches are not what its page is about.
        Value::Object(o)
            if o.get("type").and_then(Value::as_str) == Some(crate::theme::search_box::TYPE) => {}
        Value::Object(o) => {
            for (k, x) in o {
                if k == "id" || k == "type" {
                    continue;
                }
                words(x, out);
            }
        }
        _ => {}
    }
}

fn strip_tags(s: &str, out: &mut String) {
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag && !crate::fmt::is_unseen(c) => out.push(c),
            _ => {}
        }
    }
    for (e, r) in [
        ("&amp;", "&"),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&nbsp;", " "),
    ] {
        if out.contains(e) {
            *out = out.replace(e, r);
        }
    }
}

/// The words of a revision's fields and sections.
fn body(fields: &Value, sections: &Value) -> String {
    let mut out = String::new();
    words(fields, &mut out);
    words(sections, &mut out);
    out
}

/// A revision's title and [`body`], as they are indexed.
fn doc(title: &str, fields: &Value, sections: &Value) -> (String, String) {
    let title = title.chars().filter(|c| !crate::fmt::is_unseen(*c));
    (title.collect(), body(fields, sections))
}

/// An item to index: which of its two documents is out of date, and the revisions to read. The
/// latest revision's words are there when its document is stale or it is also the published
/// one; the published revision's own only when it is another revision.
#[derive(sqlx::FromRow)]
struct Stale {
    id: Uuid,
    site_id: Uuid,
    kind: String,
    latest_revision: Uuid,
    live_revision: Option<Uuid>,
    stale_latest: bool,
    stale_live: bool,
    /// The titles in the index now, to tell whether the list of title words changes.
    had_title: Option<String>,
    had_live_title: Option<String>,
    title: Option<String>,
    fields: Option<Value>,
    sections: Option<Value>,
    live_title: Option<String>,
    live_fields: Option<Value>,
    live_sections: Option<Value>,
}

/// Brings this site's index up to date (the job runs once per site, in its scope). Returns how
/// many items were (re)indexed.
pub async fn sync(db: &PgPool) -> sqlx::Result<i64> {
    let settings: SearchSettings = store::get(db).await;
    let types = settings.types.clone();
    let site = crate::sites::current();
    let mut gone = sqlx::query(
        "DELETE FROM search_doc d USING content_item i
          WHERE i.id = d.item_id AND i.site_id = COALESCE($2::uuid, site_only())
            AND (i.trashed_at IS NOT NULL OR NOT ($1::text[] IS NULL OR i.type = ANY($1)))",
    )
    .bind(&types)
    .bind(site)
    .execute(db)
    .await?
    .rows_affected();
    // What visitors can no longer see: unpublished too.
    gone += sqlx::query(
        "DELETE FROM search_published p USING content_item i
          WHERE i.id = p.item_id AND i.site_id = COALESCE($2::uuid, site_only())
            AND (i.trashed_at IS NOT NULL OR i.published_revision_id IS NULL
                 OR NOT ($1::text[] IS NULL OR i.type = ANY($1)))",
    )
    .bind(&types)
    .bind(site)
    .execute(db)
    .await?
    .rows_affected();
    // A document that left the index took its title's words with it.
    let mut titles_changed = gone > 0;
    let done = index(db, &types, site, &mut titles_changed).await;
    // Also when a batch failed: the ones before it are in the index, and no later run would
    // see that their titles changed.
    if titles_changed {
        title_words(db, site).await?;
    }
    done
}

/// Indexes the items whose latest or published revision is not the indexed one, or whose type is
/// not beside their published words (an earlier release writes none). Sets
/// `titles_changed` when a title in the index is new or different.
async fn index(
    db: &PgPool,
    types: &Option<Vec<String>>,
    site: Option<Uuid>,
    titles_changed: &mut bool,
) -> sqlx::Result<i64> {
    let mut done = 0i64;
    // Bounded per run; the next run carries on.
    for _ in 0..40 {
        let rows: Vec<Stale> = sqlx::query_as(
            "SELECT i.id, i.site_id, i.type AS kind, i.latest_revision_id AS latest_revision,
                    i.published_revision_id AS live_revision,
                    stale.latest AS stale_latest, stale.live AS stale_live,
                    d.title AS had_title, p.title AS had_live_title,
                    r.title, r.field_values AS fields, r.sections,
                    pr.title AS live_title, pr.field_values AS live_fields,
                    pr.sections AS live_sections
               FROM content_item i
               LEFT JOIN search_doc d ON d.item_id = i.id
               LEFT JOIN search_published p ON p.item_id = i.id
              CROSS JOIN LATERAL (
                    SELECT (d.item_id IS NULL OR d.revision_id <> i.latest_revision_id
                            OR d.published <> (i.published_revision_id IS NOT NULL)) AS latest,
                           (i.published_revision_id IS NOT NULL
                            AND (p.item_id IS NULL OR p.revision_id <> i.published_revision_id
                                 OR p.type <> i.type)) AS live
                    ) stale
               LEFT JOIN content_revision r ON r.id = i.latest_revision_id
                    AND (stale.latest OR (stale.live AND i.published_revision_id = i.latest_revision_id))
               LEFT JOIN content_revision pr ON pr.id = i.published_revision_id
                    AND stale.live AND i.published_revision_id <> i.latest_revision_id
              WHERE i.site_id = COALESCE($3::uuid, site_only())
                AND i.trashed_at IS NULL AND ($1::text[] IS NULL OR i.type = ANY($1))
                AND (stale.latest OR stale.live)
              LIMIT $2",
        )
        .bind(types)
        .bind(BATCH)
        .bind(site)
        .fetch_all(db)
        .await?;
        if rows.is_empty() {
            break;
        }
        let found = rows.len() as i64;
        let mut latest = Docs::default();
        let mut live = Docs::default();
        let mut indexed = 0i64;
        for row in rows {
            let before = latest.ids.len() + live.ids.len();
            let of_latest = match (row.title, row.fields, row.sections) {
                (Some(t), Some(f), Some(s)) => Some(doc(&t, &f, &s)),
                _ => None,
            };
            if row.stale_live
                && let Some(rev) = row.live_revision
            {
                let of_live = match (row.live_title, row.live_fields, row.live_sections) {
                    (Some(t), Some(f), Some(s)) => Some(doc(&t, &f, &s)),
                    _ if rev == row.latest_revision => of_latest.clone(),
                    _ => None,
                };
                if let Some((title, body)) = of_live {
                    *titles_changed |= row.had_live_title.as_deref() != Some(title.as_str());
                    live.push(row.id, row.site_id, &row.kind, rev, title, body, true);
                }
            }
            if row.stale_latest
                && let Some((title, body)) = of_latest
            {
                *titles_changed |= row.had_title.as_deref() != Some(title.as_str());
                latest.push(
                    row.id,
                    row.site_id,
                    &row.kind,
                    row.latest_revision,
                    title,
                    body,
                    row.live_revision.is_some(),
                );
            }
            indexed += i64::from(latest.ids.len() + live.ids.len() > before);
        }
        if !latest.ids.is_empty() {
            sqlx::query(
                "INSERT INTO search_doc (item_id, site_id, type, revision_id, title, body, published)
                 SELECT * FROM unnest($1::uuid[], $2::uuid[], $3::text[], $4::uuid[], $5::text[],
                                      $6::text[], $7::bool[])
                 ON CONFLICT (item_id) DO UPDATE SET site_id = excluded.site_id, type = excluded.type,
                    revision_id = excluded.revision_id, title = excluded.title, body = excluded.body,
                    published = excluded.published, indexed_at = now()",
            )
            .bind(&latest.ids)
            .bind(&latest.sites)
            .bind(&latest.kinds)
            .bind(&latest.revs)
            .bind(&latest.titles)
            .bind(&latest.bodies)
            .bind(&latest.published)
            .execute(db)
            .await?;
        }
        if !live.ids.is_empty() {
            sqlx::query(
                "INSERT INTO search_published (item_id, site_id, revision_id, title, body, type)
                 SELECT * FROM unnest($1::uuid[], $2::uuid[], $3::uuid[], $4::text[], $5::text[],
                                      $6::text[])
                 ON CONFLICT (item_id) DO UPDATE SET site_id = excluded.site_id, type = excluded.type,
                    revision_id = excluded.revision_id, title = excluded.title, body = excluded.body,
                    indexed_at = now()",
            )
            .bind(&live.ids)
            .bind(&live.sites)
            .bind(&live.revs)
            .bind(&live.titles)
            .bind(&live.bodies)
            .bind(&live.kinds)
            .execute(db)
            .await?;
        }
        done += indexed;
        // A short batch is the last. So is one that indexed nothing: its items would be found
        // again (a revision that cannot be read; the keys on `content_item` rule it out).
        if found < BATCH || indexed == 0 {
            break;
        }
    }
    Ok(done)
}

/// One batch of documents for one of the two tables, column by column.
#[derive(Default)]
struct Docs {
    ids: Vec<Uuid>,
    sites: Vec<Uuid>,
    kinds: Vec<String>,
    revs: Vec<Uuid>,
    titles: Vec<String>,
    bodies: Vec<String>,
    published: Vec<bool>,
}

impl Docs {
    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        id: Uuid,
        site: Uuid,
        kind: &str,
        rev: Uuid,
        title: String,
        body: String,
        published: bool,
    ) {
        self.ids.push(id);
        self.sites.push(site);
        self.kinds.push(kind.to_owned());
        self.revs.push(rev);
        self.titles.push(title);
        self.bodies.push(body);
        self.published.push(published);
    }
}

/// Makes `search_word` exactly the words in this site's indexed titles: `published` for those in
/// a published title. Words no title uses any more go, so a word that was only ever in a draft,
/// or in a page since unpublished, stops being offered.
///
/// [`sync`] calls this when a title in the index changed or a document left it; most saves
/// change neither. One case it does not see: an item deleted for good takes its documents with
/// it (the keys cascade). An item is in the trash first, and the run after that drops its
/// documents and builds this list, so only an item put in the trash and deleted between two
/// runs leaves its title's words here, until a title next changes. Correcting a typo to such a
/// word finds nothing, as the typo did.
async fn title_words(db: &PgPool, site: Option<Uuid>) -> sqlx::Result<()> {
    sqlx::query(
        "WITH here AS (SELECT COALESCE($1::uuid, site_only()) AS site),
              want AS (
                SELECT x.w, bool_or(x.live) AS published
                  FROM (SELECT regexp_split_to_table(lower(d.title), '[^[:alnum:]]+') AS w, false AS live
                          FROM search_doc d, here WHERE d.site_id = here.site
                        UNION ALL
                        SELECT regexp_split_to_table(lower(p.title), '[^[:alnum:]]+'), true
                          FROM search_published p, here WHERE p.site_id = here.site) x
                 WHERE length(x.w) BETWEEN 3 AND 40
                 GROUP BY x.w),
              gone AS (
                DELETE FROM search_word s USING here
                 WHERE s.site_id = here.site
                   AND NOT EXISTS (SELECT 1 FROM want WHERE want.w = s.word))
         INSERT INTO search_word (site_id, word, published)
         SELECT here.site, want.w, want.published FROM want, here WHERE here.site IS NOT NULL
         ON CONFLICT (site_id, word) DO UPDATE SET published = excluded.published
          WHERE search_word.published <> excluded.published",
    )
    .bind(site)
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(feature = "manage")]
/// Empties this site's index (both documents of every item) and builds it again. Until an item
/// is indexed again, only pinned results find it.
pub async fn rebuild(db: &PgPool) -> anyhow::Result<i64> {
    let start = Instant::now();
    for table in ["search_doc", "search_published"] {
        sqlx::query(&format!(
            "DELETE FROM {table} WHERE site_id = COALESCE($1::uuid, site_only())"
        ))
        .bind(crate::sites::current())
        .execute(db)
        .await?;
    }
    let mut total = 0;
    loop {
        let n = sync(db).await?;
        total += n;
        if n == 0 {
            break;
        }
    }
    let mut s: SearchSettings = store::get(db).await;
    s.last_rebuild_at = Some(chrono::Utc::now());
    s.last_rebuild_count = total;
    store::put(db, &s, Uuid::nil()).await?;
    activity::log(
        db,
        Level::Info,
        "Search",
        &format!(
            "Search index rebuilt. {} in {} seconds.",
            crate::fmt::count(total, "page", "pages"),
            start.elapsed().as_secs().max(1)
        ),
    )
    .await;
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn words_skip_ids_and_tags() {
        let mut out = String::new();
        words(
            &json!({"summary": "<p>Fees &amp; forms</p>", "image": "0193a000-0000-7000-8000-000000000001",
                    "link": "https://x.example", "n": 3}),
            &mut out,
        );
        assert_eq!(
            out.split_whitespace().collect::<Vec<_>>(),
            ["Fees", "&", "forms"]
        );
    }
}
