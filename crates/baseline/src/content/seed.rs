//! Bulk seeding for tests and load checks: thousands of items in a few round trips.
//!
//! Rows go in through `unnest` in batches, which is as fast as COPY at this size and keeps the
//! counters' statement-level triggers doing one update per batch.

use super::error::Result;
use chrono::{Duration, Utc};
use sqlx::PgPool;
use uuid::Uuid;

/// The install's site, made if there is none yet.
pub async fn ensure_site(db: &PgPool) -> Result<Uuid> {
    if let Some(id) = crate::timing::db(
        sqlx::query_scalar("SELECT id FROM site ORDER BY created_at, id LIMIT 1")
            .fetch_optional(db),
    )
    .await?
    {
        return Ok(id);
    }
    let id = Uuid::now_v7();
    crate::timing::db(sqlx::query("INSERT INTO site (id, name, origin) VALUES ($1, 'Port Alder', 'https://portalder.gov')").bind(&id).execute(db)).await?;
    Ok(id)
}

/// Status mix for seeded items: 60% draft, 10% in review, 25% published, 5% archived.
pub fn seeded_status(i: usize) -> &'static str {
    match i % 20 {
        0..=11 => "draft",
        12..=13 => "in_review",
        14..=18 => "published",
        _ => "archived",
    }
}

/// Inserts `n` items (alternating `page` and `news`), each with one revision, spread over the
/// last `n` minutes and across `authors`. Titles and paths carry `tag` so runs don't collide.
pub async fn seed_items(db: &PgPool, n: usize, authors: &[Uuid], tag: &str) -> Result<()> {
    let site_id = ensure_site(db).await?;
    let now = Utc::now();
    const BATCH: usize = 2_000;
    for start in (0..n).step_by(BATCH) {
        let end = (start + BATCH).min(n);
        let len = end - start;
        let mut ids = Vec::with_capacity(len);
        let mut revs = Vec::with_capacity(len);
        let mut types = Vec::with_capacity(len);
        let mut statuses = Vec::with_capacity(len);
        let mut titles = Vec::with_capacity(len);
        let mut paths = Vec::with_capacity(len);
        let mut published: Vec<Option<Uuid>> = Vec::with_capacity(len);
        let mut by = Vec::with_capacity(len);
        let mut at = Vec::with_capacity(len);
        for i in start..end {
            let rev = Uuid::now_v7();
            let status = seeded_status(i);
            ids.push(Uuid::now_v7());
            revs.push(rev);
            types.push(if i % 2 == 0 { "page" } else { "news" }.to_string());
            statuses.push(status.to_string());
            titles.push(format!("Seeded item {tag} {i}"));
            paths.push(format!("/seed/{tag}/item-{i}"));
            published.push((status == "published").then_some(rev));
            by.push(authors[i % authors.len().max(1)]);
            at.push(now - Duration::minutes(i as i64));
        }
        let mut tx = db.begin().await?;
        crate::timing::db(sqlx::query("INSERT INTO content_item (id, site_id, type, status, title, path, latest_revision_id,
                                       published_revision_id, published_at, revision_count,
                                       created_by, updated_by, created_at, updated_at)
             SELECT id, $1, type, status, title, path, rev, pub,
                    CASE WHEN pub IS NULL THEN NULL ELSE ts END, 1, author, author, ts, ts
               FROM unnest($2::uuid[], $3::text[], $4::text[], $5::text[], $6::text[], $7::uuid[],
                           $8::uuid[], $9::uuid[], $10::timestamptz[])
                    AS t(id, type, status, title, path, rev, pub, author, ts)").bind(&site_id).bind(&ids).bind(&types).bind(&statuses).bind(&titles).bind(&paths).bind(&revs).bind(&published as &[Option<Uuid>]).bind(&by).bind(&at).execute(&mut *tx)).await?;
        crate::timing::db(sqlx::query("INSERT INTO content_revision (id, item_id, number, title, field_values, sections, author_id, created_at)
             SELECT rev, id, 1, title, jsonb_build_object('title', title), '[]'::jsonb, author, ts
               FROM unnest($1::uuid[], $2::uuid[], $3::text[], $4::uuid[], $5::timestamptz[])
                    AS t(rev, id, title, author, ts)").bind(&revs).bind(&ids).bind(&titles).bind(&by).bind(&at).execute(&mut *tx)).await?;
        tx.commit().await?;
    }
    sqlx::query("ANALYZE content_item").execute(db).await?;
    Ok(())
}
