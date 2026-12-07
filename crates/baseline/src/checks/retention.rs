//! Privacy and retention (T11), enforced nightly.
//!
//! | Kept | Rule |
//! |---|---|
//! | Activity log, read notifications, site search term counts (R06) | `activity_days` |
//! | Live traffic | 35 days of hourly rows; visits and not-found days for 90 |
//! | Old revisions | the last `revisions_keep` per page; never the latest, the published, the scheduled or any that was ever published |
//! | Trash | `trash_days` (at most 30: the content module empties it at 30 regardless) |
//! | Audit log | append-only by design (a database trigger refuses deletes); `audit_days` is a floor, never less than a year |
//! | Form submissions | `submissions_days`, the most any form keeps them: `forms::work::retention`, nightly |
use crate::admin::settings::store::{self, Privacy};
use crate::checks::activity::{self, Level};
use crate::jobs::Handlers;
use sqlx::PgPool;

pub const JOB: &str = "retention.enforce";

pub fn handlers(h: Handlers) -> Handlers {
    h.on(JOB, |db, _| {
        Box::pin(async move {
            enforce(&db).await?;
            Ok(())
        })
    })
}

/// What one run removed.
#[derive(Debug, Default, PartialEq)]
pub struct Removed {
    pub activity: u64,
    pub notifications: u64,
    pub traffic: u64,
    pub revisions: u64,
    pub trashed: u64,
}

pub async fn enforce(db: &PgPool) -> anyhow::Result<Removed> {
    let p: Privacy = store::get(db).await;
    let mut r = Removed::default();
    let days = p.activity_days.max(1) as i32;
    r.activity =
        sqlx::query("DELETE FROM activity_log WHERE at < now() - make_interval(days => $1)")
            .bind(days)
            .execute(db)
            .await?
            .rows_affected();
    crate::search::terms::forget_older_than(db, days as i64).await?;
    r.notifications = sqlx::query(
        "DELETE FROM notification WHERE read_at IS NOT NULL AND created_at < now() - make_interval(days => $1)",
    )
    .bind(days)
    .execute(db)
    .await?
    .rows_affected();
    r.traffic = sqlx::query("DELETE FROM traffic_hour WHERE hour < now() - interval '35 days'")
        .execute(db)
        .await?
        .rows_affected()
        + sqlx::query("DELETE FROM page_visit_day WHERE day < current_date - 90")
            .execute(db)
            .await?
            .rows_affected()
        + sqlx::query("DELETE FROM not_found_day WHERE day < current_date - 90")
            .execute(db)
            .await?
            .rows_affected();
    if p.revisions_keep > 0 {
        // In batches, so a first run on a big site doesn't hold locks for long.
        for _ in 0..100 {
            let n = sqlx::query(
                "DELETE FROM content_revision WHERE id IN (
                     SELECT r.id FROM content_revision r
                       JOIN content_item i ON i.id = r.item_id
                      WHERE r.number <= i.revision_count - $1
                        AND r.id <> i.latest_revision_id
                        AND r.id IS DISTINCT FROM i.published_revision_id
                        AND r.id IS DISTINCT FROM i.scheduled_revision_id
                        AND NOT EXISTS (SELECT 1 FROM content_publication cp WHERE cp.revision_id = r.id)
                        AND NOT EXISTS (SELECT 1 FROM editor_working_copy w WHERE w.base_revision_id = r.id)
                        AND NOT EXISTS (SELECT 1 FROM content_suggestion s
                                         WHERE s.base_revision_id = r.id AND s.status = 'pending')
                      LIMIT 1000)",
            )
            .bind(p.revisions_keep as i32)
            .execute(db)
            .await?
            .rows_affected();
            r.revisions += n;
            if n < 1000 {
                break;
            }
        }
    }
    let trash_days = p.trash_days.clamp(1, 30) as i32;
    if trash_days < 30 {
        let old: Vec<(uuid::Uuid, uuid::Uuid, uuid::Uuid)> = sqlx::query_as(
            "SELECT id, coalesce(trashed_by, updated_by), site_id FROM content_item
              WHERE trashed_at < now() - make_interval(days => $1) AND held_by_extension IS NULL
              LIMIT 500",
        )
        .bind(trash_days)
        .fetch_all(db)
        .await?;
        for (id, by, site) in old {
            // Across sites (retention is the install's), each in its own site's scope.
            let gone = crate::sites::scope(
                site,
                crate::content::items::delete_for_good(db, &crate::content::Actor::system(by), id),
            )
            .await;
            match gone {
                Ok(purge) => {
                    purge.send();
                    r.trashed += 1;
                }
                Err(e) => tracing::warn!(error = %e, %id, "retention: could not empty the trash"),
            }
        }
    }
    if r != Removed::default() {
        activity::log(
            db,
            Level::Info,
            "Retention",
            &format!(
                "Removed {} log lines, {} old notifications, {} old revisions and {} items from the trash.",
                r.activity, r.notifications, r.revisions, r.trashed
            ),
        )
        .await;
    }
    Ok(r)
}
