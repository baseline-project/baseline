//! A page's own settings beyond its revisions (C10), and moving pages (C03 Move).
//!
//! - **Unpublish on.** `unpublish_at` takes the live page off the site at that time. Setting it
//!   queues [`UNPUBLISH_JOB`] on the job queue for that moment; the job checks the time is still
//!   the one stored (so changing or clearing it needs no cancelling) and unpublishes: visitors
//!   stop seeing the page, the editor's latest revision stays. Unpublishing or archiving by hand
//!   clears it. Needs `content.publish`.
//! - **Title for search.** The whole `<title>` of the page when set (at most
//!   [`SEARCH_TITLE_MAX`] characters); the page's title and the site's name otherwise.
//! - **Sharing image.** The picture in `og:image`; the site's default (T01) when not set.
//!   Both need `content.edit`, and a change to a live page rebuilds it at once.
//! - **Move.** Puts pages under another address, keeping the last part of each address
//!   (`/news/permit-fees` under `/services` is `/services/permit-fees`). Each move is an address
//!   change ([`items::set_path`]), so the old address redirects to the new one.

use super::actor::Actor;
use super::audit;
use super::error::{FieldError, Problem, Result};
use super::items::{self, ItemView};
use super::path;
use super::render::{self, Purge};
use crate::auth::permissions::{CONTENT_EDIT, CONTENT_PUBLISH};
use crate::jobs::{self, Job};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

/// Unpublishes a page whose "Unpublish on" time has come (`{"id": uuid}`).
pub const UNPUBLISH_JOB: &str = "content.unpublish";
pub const SEARCH_TITLE_MAX: usize = 60;

/// `Option<Option<T>>` from JSON: left out is `None`, `null` is `Some(None)`.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> std::result::Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

/// What to change; fields left out stay as they are.
#[derive(Debug, Default, Deserialize)]
pub struct SettingsInput {
    /// When the page comes off the site; `null` clears it.
    #[serde(default, deserialize_with = "present")]
    pub unpublish_at: Option<Option<DateTime<Utc>>>,
    #[serde(default)]
    pub search_title: Option<String>,
    /// A media id; `null` goes back to the site's default.
    #[serde(default, deserialize_with = "present")]
    pub share_image: Option<Option<Uuid>>,
}

/// Changes a page's settings. Returns the item and the pages to purge (send after commit).
pub async fn update(
    db: &PgPool,
    actor: &Actor,
    id: Uuid,
    input: SettingsInput,
) -> Result<(ItemView, Purge)> {
    if input.unpublish_at.is_some() {
        actor.require(CONTENT_PUBLISH)?;
    }
    if input.search_title.is_some() || input.share_image.is_some() {
        actor.require(CONTENT_EDIT)?;
    }
    let mut tx = db.begin().await?;
    let item = items::lock(&mut tx, id).await?;
    if item.trashed_at.is_some() {
        return Err(Problem::conflict(
            "trashed",
            "This item is in the trash. Restore it first.",
        ));
    }
    let mut errors = Vec::new();
    let now = Utc::now();
    if let Some(Some(at)) = input.unpublish_at {
        if at <= now {
            errors.push(FieldError::new(
                "unpublish_at",
                "past",
                "Choose a time in the future.",
            ));
        } else if item.status == "scheduled" && item.publish_at.is_some_and(|p| at <= p) {
            errors.push(FieldError::new(
                "unpublish_at",
                "order",
                "Choose a time after it is published.",
            ));
        }
    }
    let search_title = input
        .search_title
        .as_ref()
        .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "));
    if let Some(t) = &search_title
        && t.chars().count() > SEARCH_TITLE_MAX
    {
        errors.push(FieldError::new(
            "search_title",
            "too_long",
            format!(
                "Keep the title for search to {SEARCH_TITLE_MAX} characters or fewer; it has {}.",
                t.chars().count()
            ),
        ));
    }
    if let Some(Some(m)) = input.share_image {
        let kind: Option<String> = crate::timing::db(
            sqlx::query_scalar("SELECT kind FROM media WHERE id = $1 AND site_id = $2")
                .bind(m)
                .bind(item.site_id)
                .fetch_optional(&mut *tx),
        )
        .await?;
        if kind.as_deref() != Some("image") {
            errors.push(FieldError::new(
                "share_image",
                "not_image",
                "Choose an image from the media library.",
            ));
        }
    }
    Problem::from_errors(errors)?;

    let before = json!({
        "unpublish_at": item.unpublish_at,
        "search_title": item.search_title,
        "share_image": item.share_image,
    });
    let unpublish_at = input.unpublish_at.unwrap_or(item.unpublish_at);
    let search_title = search_title.unwrap_or_else(|| item.search_title.clone());
    let share_image = input.share_image.unwrap_or(item.share_image);
    let unpublish_changed = unpublish_at != item.unpublish_at;
    let visible_changed = search_title != item.search_title || share_image != item.share_image;
    if !unpublish_changed && !visible_changed {
        let v = items::view(&mut tx, id).await?;
        tx.commit().await?;
        return Ok((v, Purge::default()));
    }
    crate::timing::db(
        sqlx::query(
            "UPDATE content_item SET unpublish_at = $2,
                unpublish_by = CASE WHEN $2::timestamptz IS NULL THEN NULL ELSE $5 END,
                search_title = $3, share_image = $4, updated_by = $5, updated_at = now()
              WHERE id = $1",
        )
        .bind(id)
        .bind(unpublish_at)
        .bind(&search_title)
        .bind(share_image)
        .bind(actor.id)
        .execute(&mut *tx),
    )
    .await?;
    if unpublish_changed && let Some(at) = unpublish_at {
        jobs::enqueue(
            &mut *tx,
            Job::new(UNPUBLISH_JOB, json!({"id": id}))
                .delay((at - now).to_std().unwrap_or_default())
                .dedupe(format!("{UNPUBLISH_JOB}:{id}:{}", at.timestamp())),
        )
        .await?;
    }
    audit::record(
        &mut tx,
        actor.id,
        "content.settings",
        "content_item",
        id,
        Some(before),
        Some(json!({
            "unpublish_at": unpublish_at,
            "search_title": search_title,
            "share_image": share_image,
        })),
    )
    .await?;
    let mut purge = Purge::default();
    if visible_changed && item.published_revision_id.is_some() {
        purge = render::invalidate(&mut tx, Some(item.site_id), &[format!("item:{id}")]).await?;
        render::render_item(&mut tx, id).await?;
    }
    let v = items::view(&mut tx, id).await?;
    tx.commit().await?;
    Ok((v, purge))
}

/// [`UNPUBLISH_JOB`]: takes the page off the site if its "Unpublish on" time has come. Does
/// nothing when the time was changed or cleared since the job was queued.
pub async fn unpublish_due(db: &PgPool, id: Uuid) -> Result<bool> {
    let mut tx = db.begin().await?;
    let item = match items::lock(&mut tx, id).await {
        Ok(i) => i,
        Err(p) if p.status == axum::http::StatusCode::NOT_FOUND => return Ok(false),
        Err(p) => return Err(p),
    };
    let Some(at) = item.unpublish_at else {
        return Ok(false);
    };
    if at > Utc::now() {
        return Ok(false); // moved later: that time's own job does it
    }
    let by = item.unpublish_by.unwrap_or(item.updated_by);
    let live = item.published_revision_id.is_some() && item.trashed_at.is_none();
    crate::timing::db(
        sqlx::query(
            "UPDATE content_item SET published_revision_id = NULL,
                status = CASE WHEN status = 'published' THEN 'draft' ELSE status END,
                unpublish_at = NULL, unpublish_by = NULL, updated_by = $2, updated_at = now()
              WHERE id = $1",
        )
        .bind(id)
        .bind(by)
        .execute(&mut *tx),
    )
    .await?;
    let mut purge = Purge::default();
    if live {
        audit::record(
            &mut tx,
            by,
            "content.unpublish",
            "content_item",
            id,
            Some(
                json!({"status": item.status, "published_revision_id": item.published_revision_id}),
            ),
            Some(json!({"message": "Unpublished on schedule"})),
        )
        .await?;
        purge = render::item_changed(&mut tx, item.site_id, id, &item.type_name).await?;
    }
    tx.commit().await?;
    purge.send();
    Ok(live)
}

pub fn handlers(h: jobs::Handlers) -> jobs::Handlers {
    h.on(UNPUBLISH_JOB, |db, payload| {
        Box::pin(async move {
            let Some(id) = payload
                .get("id")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok())
            else {
                return Ok(());
            };
            unpublish_due(&db, id)
                .await
                .map_err(|p| anyhow::anyhow!("{}", p.title))?;
            Ok(())
        })
    })
}

/// One page's move.
#[derive(Debug, Serialize)]
pub struct Moved {
    pub id: Uuid,
    pub title: String,
    pub from: String,
    pub to: String,
    /// Why it did not move; empty when it did (or was there already).
    pub error: String,
}

/// The address a page at `from` has under `parent` (both normalised).
pub fn moved_path(from: &str, parent: &str) -> Option<String> {
    let last = from.rsplit('/').next().filter(|s| !s.is_empty())?;
    Some(if parent == "/" {
        format!("/{last}")
    } else {
        format!("{parent}/{last}")
    })
}

/// Moves pages under `parent`, one address change each. A page that cannot move (its new
/// address is taken, it is the home page) is reported and the rest still move.
pub async fn move_items(
    db: &PgPool,
    actor: &Actor,
    ids: &[Uuid],
    parent: &str,
) -> Result<Vec<Moved>> {
    actor.require(CONTENT_EDIT)?;
    let parent = path::normalise(parent)
        .map_err(|m| Problem::validation(vec![FieldError::new("parent", "invalid", m)]))?;
    if ids.is_empty() || ids.len() > 100 {
        return Err(Problem::validation(vec![FieldError::new(
            "ids",
            "count",
            "Choose between 1 and 100 pages to move.",
        )]));
    }
    let mut out = Vec::new();
    for &id in ids {
        let mut c = db.acquire().await?;
        let item = match items::get(&mut c, actor, id).await {
            Ok(i) => i,
            Err(e) => {
                out.push(Moved {
                    id,
                    title: String::new(),
                    from: String::new(),
                    to: String::new(),
                    error: e.title,
                });
                continue;
            }
        };
        drop(c);
        let Some(to) = moved_path(&item.path, &parent) else {
            out.push(Moved {
                id,
                title: item.title,
                from: item.path,
                to: String::new(),
                error: "The home page stays at /.".into(),
            });
            continue;
        };
        if to == item.path {
            out.push(Moved {
                id,
                title: item.title,
                from: item.path,
                to,
                error: String::new(),
            });
            continue;
        }
        let error = match items::set_path(db, actor, id, &to).await {
            Ok((_, purge)) => {
                purge.send();
                String::new()
            }
            Err(e) => e
                .errors
                .first()
                .map(|f| f.message.clone())
                .unwrap_or(e.title),
        };
        out.push(Moved {
            id,
            title: item.title,
            from: item.path,
            to,
            error,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moves_keep_the_last_part() {
        assert_eq!(
            moved_path("/news/permit-fees", "/services").as_deref(),
            Some("/services/permit-fees")
        );
        assert_eq!(moved_path("/a/b", "/").as_deref(), Some("/b"));
        assert_eq!(moved_path("/", "/services"), None);
    }

    #[test]
    fn left_out_differs_from_null() {
        let i: SettingsInput = serde_json::from_str(r#"{"share_image": null}"#).unwrap();
        assert_eq!(i.share_image, Some(None));
        assert_eq!(i.unpublish_at, None);
        let i: SettingsInput =
            serde_json::from_str(r#"{"unpublish_at": "2030-01-01T00:00:00Z"}"#).unwrap();
        assert!(matches!(i.unpublish_at, Some(Some(_))));
    }
}
