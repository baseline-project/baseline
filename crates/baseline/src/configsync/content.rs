//! Content for "Copy to staging" (T10): each page as it is now (its published revision, else
//! its latest), moved between sites through `POST /api/v1/config/import` with `content`.
//!
//! An item keeps its id, so copying again updates the same page: a new revision when anything
//! changed, nothing when it is the same. Items are never deleted on the target. The type must
//! exist there (configuration is pushed first).
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

/// Items in one push.
pub const BATCH: i64 = 200;

type Row = (Uuid, String, String, String, bool, Value, Value);

/// Up to [`BATCH`] of `site`'s items after `after` (by id), not in the trash.
pub async fn export(db: &PgPool, site: Uuid, after: Option<Uuid>) -> sqlx::Result<Vec<Value>> {
    let rows: Vec<Row> = crate::timing::db(
        sqlx::query_as(
            "SELECT i.id, i.type, r.title, i.path, i.published_revision_id IS NOT NULL,
                    r.field_values, r.sections
               FROM content_item i
               JOIN content_revision r ON r.id = coalesce(i.published_revision_id, i.latest_revision_id)
              WHERE i.site_id = $3 AND i.trashed_at IS NULL AND ($1::uuid IS NULL OR i.id > $1)
              ORDER BY i.id LIMIT $2",
        )
        .bind(after)
        .bind(BATCH)
        .bind(site)
        .fetch_all(db),
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, ty, title, path, live, fields, sections)| {
            json!({"id": id, "type": ty, "title": title, "path": path,
                   "status": if live { "published" } else { "draft" },
                   "fields": fields, "sections": sections})
        })
        .collect())
}

/// Puts each item in place, in one transaction. Returns how many changed.
pub async fn import(db: &PgPool, items: &[Value], by: Uuid) -> anyhow::Result<usize> {
    let mut tx = db.begin().await?;
    let site = crate::sites::id(&mut *tx).await?;
    let mut changed = 0;
    for it in items {
        let id: Uuid = it
            .get("id")
            .and_then(Value::as_str)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| anyhow::anyhow!("every item needs its id"))?;
        let s = |k: &str| it.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let (ty, title, path) = (s("type"), s("title"), s("path"));
        let live = s("status") == "published";
        // A page's address is a path on this site. (What is inside the item is not checked
        // here: formatted text that would not pass the editor's check is shown as text when
        // the page is drawn, `content::html::trusted`.)
        anyhow::ensure!(
            path.starts_with('/') && crate::content::html::safe_href(&path),
            "item {id}: {path:?} is not a path on this site"
        );
        let fields = it
            .get("fields")
            .cloned()
            .filter(Value::is_object)
            .unwrap_or(json!({}));
        let sections = it
            .get("sections")
            .cloned()
            .filter(Value::is_array)
            .unwrap_or(json!([]));
        // An id another site uses is never taken over.
        let elsewhere: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM content_item WHERE id = $1 AND site_id <> $2)",
        )
        .bind(id)
        .bind(site)
        .fetch_one(&mut *tx)
        .await?;
        anyhow::ensure!(
            !elsewhere,
            "item {id} belongs to another site on this install"
        );
        let current: Option<(i32, String, Value, Value, bool, bool)> = sqlx::query_as(
            "SELECT i.revision_count, r.title, r.field_values, r.sections,
                    i.published_revision_id = i.latest_revision_id, i.path = $2
               FROM content_item i JOIN content_revision r ON r.id = i.latest_revision_id
              WHERE i.id = $1 AND i.site_id = $3",
        )
        .bind(id)
        .bind(&path)
        .bind(site)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((_, t, f, sec, was_live, same_path)) = &current
            && *t == title
            && *f == fields
            && *sec == sections
            && *was_live == live
            && *same_path
        {
            continue;
        }
        let number = current.as_ref().map_or(1, |c| c.0 + 1);
        let rev = Uuid::now_v7();
        if current.is_none() {
            sqlx::query(
                "INSERT INTO content_item (id, site_id, type, status, title, path, latest_revision_id,
                                           revision_count, created_by, updated_by)
                 VALUES ($1, $2, $3, 'draft', $4, $5, $6, 0, $7, $7)",
            )
            .bind(id)
            .bind(site)
            .bind(&ty)
            .bind(&title)
            .bind(&path)
            .bind(rev)
            .bind(by)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "INSERT INTO content_revision (id, item_id, number, title, field_values, sections, author_id, message)
             VALUES ($1, $2, $3, $4, $5, $6, $7, 'Copied from production')",
        )
        .bind(rev)
        .bind(id)
        .bind(number)
        .bind(&title)
        .bind(&fields)
        .bind(&sections)
        .bind(by)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE content_item SET title = $2, path = $3, latest_revision_id = $4, revision_count = $5,
                    status = CASE WHEN $6 THEN 'published' ELSE 'draft' END,
                    published_revision_id = CASE WHEN $6 THEN $4 ELSE published_revision_id END,
                    published_at = CASE WHEN $6 THEN now() ELSE published_at END,
                    scheduled_revision_id = NULL, publish_at = NULL, scheduled_by = NULL,
                    state_id = NULL, updated_by = $7, updated_at = now()
              WHERE id = $1",
        )
        .bind(id)
        .bind(&title)
        .bind(&path)
        .bind(rev)
        .bind(number)
        .bind(live)
        .bind(by)
        .execute(&mut *tx)
        .await?;
        if live {
            sqlx::query(
                "INSERT INTO content_publication (revision_id, item_id, published_by) VALUES ($1, $2, $3)",
            )
            .bind(rev)
            .bind(id)
            .bind(by)
            .execute(&mut *tx)
            .await?;
        }
        changed += 1;
    }
    tx.commit().await?;
    Ok(changed)
}
