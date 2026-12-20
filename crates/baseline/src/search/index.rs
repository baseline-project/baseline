//! The content index: `search_doc`, one row per item, the words of its latest revision.
//!
//! [`sync`] finds items whose latest revision (or published state) differs from the indexed
//! one and indexes them in batches; it runs as a job every minute (`checks::TASKS`), so a save
//! is findable by its words within a minute (titles are found at once, from `content_item`).
//! Items in the trash, or of a type T05 leaves out, are dropped from the index.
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
/// addresses left out.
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
            _ if !in_tag => out.push(c),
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

type Row = (Uuid, Uuid, String, Uuid, String, Value, Value, bool);

/// Brings this site's index up to date (the job runs once per site, in its scope). Returns how
/// many items were (re)indexed.
pub async fn sync(db: &PgPool) -> sqlx::Result<i64> {
    let settings: SearchSettings = store::get(db).await;
    let types = settings.types.clone();
    let site = crate::sites::current();
    sqlx::query(
        "DELETE FROM search_doc d USING content_item i
          WHERE i.id = d.item_id AND i.site_id = COALESCE($2::uuid, site_only())
            AND (i.trashed_at IS NOT NULL OR NOT ($1::text[] IS NULL OR i.type = ANY($1)))",
    )
    .bind(&types)
    .bind(site)
    .execute(db)
    .await?;
    let mut done = 0i64;
    // Bounded per run; the next run carries on.
    for _ in 0..40 {
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT i.id, i.site_id, i.type, i.latest_revision_id, r.title, r.field_values,
                    r.sections, i.published_revision_id IS NOT NULL
               FROM content_item i
               JOIN content_revision r ON r.id = i.latest_revision_id
               LEFT JOIN search_doc d ON d.item_id = i.id
              WHERE i.site_id = COALESCE($3::uuid, site_only())
                AND i.trashed_at IS NULL AND ($1::text[] IS NULL OR i.type = ANY($1))
                AND (d.item_id IS NULL OR d.revision_id <> i.latest_revision_id
                     OR d.published <> (i.published_revision_id IS NOT NULL))
              LIMIT $2",
        )
        .bind(&types)
        .bind(BATCH)
        .bind(site)
        .fetch_all(db)
        .await?;
        if rows.is_empty() {
            break;
        }
        let n = rows.len() as i64;
        let mut ids = Vec::with_capacity(rows.len());
        let mut sites = Vec::with_capacity(rows.len());
        let mut kinds = Vec::with_capacity(rows.len());
        let mut revs = Vec::with_capacity(rows.len());
        let mut titles = Vec::with_capacity(rows.len());
        let mut bodies = Vec::with_capacity(rows.len());
        let mut published = Vec::with_capacity(rows.len());
        for (id, site, kind, rev, title, fields, sections, live) in rows {
            let mut body = String::new();
            words(&fields, &mut body);
            words(&sections, &mut body);
            ids.push(id);
            sites.push(site);
            kinds.push(kind);
            revs.push(rev);
            titles.push(title);
            bodies.push(body);
            published.push(live);
        }
        sqlx::query(
            "INSERT INTO search_doc (item_id, site_id, type, revision_id, title, body, published)
             SELECT * FROM unnest($1::uuid[], $2::uuid[], $3::text[], $4::uuid[], $5::text[],
                                  $6::text[], $7::bool[])
             ON CONFLICT (item_id) DO UPDATE SET site_id = excluded.site_id, type = excluded.type,
                revision_id = excluded.revision_id, title = excluded.title, body = excluded.body,
                published = excluded.published, indexed_at = now()",
        )
        .bind(&ids)
        .bind(&sites)
        .bind(&kinds)
        .bind(&revs)
        .bind(&titles)
        .bind(&bodies)
        .bind(&published)
        .execute(db)
        .await?;
        sqlx::query(
            "INSERT INTO search_word (site_id, word)
             SELECT DISTINCT t.site, w FROM unnest($1::text[], $2::uuid[]) AS t(title, site),
                    regexp_split_to_table(lower(t.title), '[^[:alnum:]]+') AS w
              WHERE length(w) BETWEEN 3 AND 40
             ON CONFLICT DO NOTHING",
        )
        .bind(&titles)
        .bind(&sites)
        .execute(db)
        .await?;
        done += n;
        if n < BATCH {
            break;
        }
    }
    Ok(done)
}

#[cfg(feature = "manage")]
/// Empties this site's index and builds it again; search keeps working from titles meanwhile.
pub async fn rebuild(db: &PgPool) -> anyhow::Result<i64> {
    let start = Instant::now();
    sqlx::query("DELETE FROM search_doc WHERE site_id = COALESCE($1::uuid, site_only())")
        .bind(crate::sites::current())
        .execute(db)
        .await?;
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
