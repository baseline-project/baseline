//! Who else is on the page (X05): a heartbeat every 15 seconds from each open editor (or an
//! agent on the API), saying which section it is editing. A row not seen for 45 seconds is
//! gone. "Take over" marks the other session; its next heartbeat hears who took over, and its
//! editor lets go of the section and says so.

use super::JsonResult;
use crate::AppState;
use crate::admin::content::Editor;
use crate::auth::permissions as perm;
use crate::content::{Actor, Problem};
use crate::timing;
use axum::{Json, response::IntoResponse};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

/// Seconds without a heartbeat before someone counts as gone.
const GONE_AFTER: i32 = 45;

#[derive(Debug, Deserialize)]
pub struct Beat {
    pub session: Uuid,
    /// The section being edited (`null` for none, or for the page head).
    #[serde(default)]
    pub section: Option<Uuid>,
    /// The page is being left: forget this session now rather than in 45 seconds.
    #[serde(default)]
    pub gone: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Other {
    pub session: Uuid,
    pub name: String,
    pub kind: String,
    pub section: Option<Uuid>,
}

/// Everyone on the page but `me` (a session).
pub async fn others(
    conn: &mut PgConnection,
    item: Uuid,
    me: Option<Uuid>,
) -> Result<Vec<Other>, Problem> {
    Ok(timing::db(
        sqlx::query_as::<_, Other>(
            "SELECT session_id AS session, name, kind, section_id AS section FROM editor_presence
              WHERE item_id = $1 AND seen_at > now() - make_interval(secs => $2)
                AND session_id IS DISTINCT FROM $3
              ORDER BY seen_at DESC LIMIT 10",
        )
        .bind(item)
        .bind(f64::from(GONE_AFTER))
        .bind(me)
        .fetch_all(&mut *conn),
    )
    .await?)
}

pub async fn beat(
    s: &AppState,
    who: Uuid,
    name: &str,
    actor: &Actor,
    item: Uuid,
    b: Beat,
) -> JsonResult {
    actor.require(perm::CONTENT_VIEW)?;
    let mut c = s.db.acquire().await?;
    if b.gone {
        timing::db(
            sqlx::query("DELETE FROM editor_presence WHERE item_id = $1 AND session_id = $2 AND principal_id = $3")
                .bind(item)
                .bind(b.session)
                .bind(who)
                .execute(&mut *c),
        )
        .await?;
        return Ok(Json(json!({ "others": [] })).into_response());
    }
    // A heartbeat that changes nothing, inside 5 seconds of the last, writes nothing.
    let fresh: Option<(Uuid, i32)> = timing::db(
        sqlx::query_as(
            "SELECT i.latest_revision_id, i.revision_count FROM editor_presence p
               JOIN content_item i ON i.id = p.item_id
              WHERE p.item_id = $1 AND p.session_id = $2 AND p.taken_over_by IS NULL
                AND p.section_id IS NOT DISTINCT FROM $3 AND p.seen_at > now() - interval '5 seconds'
                AND i.site_id = COALESCE($4::uuid, site_only())",
        )
        .bind(item)
        .bind(b.session)
        .bind(b.section)
        .bind(crate::sites::current())
        .fetch_optional(&mut *c),
    )
    .await?;
    if let Some((latest, count)) = fresh {
        let others = others(&mut c, item, Some(b.session)).await?;
        return Ok(Json(json!({
            "others": others,
            "taken_over_by": null,
            "latest_revision_id": latest,
            "next_revision": count + 1,
        }))
        .into_response());
    }
    // One round trip: upsert this session, clear and return any take-over, the latest
    // revision, and everyone else.
    let row: Option<(Option<String>, uuid::Uuid, i32)> = timing::db(
        sqlx::query_as(
            "WITH it AS (
               -- This site's item only: another site's is a missing one.
               SELECT id, latest_revision_id, revision_count FROM content_item
                WHERE id = $1 AND site_id = COALESCE($6::uuid, site_only())
             ), me AS (
               INSERT INTO editor_presence (item_id, session_id, principal_id, name, kind, section_id)
               SELECT it.id, $2, $3, $4,
                      COALESCE((SELECT kind FROM principal WHERE id = $3), 'person'), $5
                 FROM it
               ON CONFLICT (item_id, session_id) DO UPDATE SET
                 seen_at = now(), name = excluded.name,
                 section_id = CASE WHEN editor_presence.taken_over_by IS NULL
                                   THEN excluded.section_id END,
                 taken_over_by = NULL
               -- A subquery here reads the row as it was before this statement.
               RETURNING (SELECT taken_over_by FROM editor_presence
                           WHERE item_id = $1 AND session_id = $2) AS taken
             )
             SELECT me.taken, it.latest_revision_id, it.revision_count FROM me, it",
        )
        .bind(item)
        .bind(b.session)
        .bind(who)
        .bind(name)
        .bind(b.section)
        .bind(crate::sites::current())
        .fetch_optional(&mut *c),
    )
    .await?;
    let Some((taken, latest, count)) = row else {
        return Err(Problem::not_found("Content item"));
    };
    let others = others(&mut c, item, Some(b.session)).await?;
    Ok(Json(json!({
        "others": others,
        "taken_over_by": taken,
        "latest_revision_id": latest,
        "next_revision": count + 1,
    }))
    .into_response())
}

/// Ends whoever is editing `section` and tells them who took over.
pub async fn take_over(s: &AppState, me: &Editor, item: Uuid, b: Beat) -> JsonResult {
    me.actor.require(perm::CONTENT_EDIT)?;
    let Some(section) = b.section else {
        return Err(Problem::bad_request("Say which section to take over."));
    };
    let n = timing::db(
        sqlx::query(
            "UPDATE editor_presence SET taken_over_by = $4, section_id = NULL
              WHERE item_id = $1 AND section_id = $2 AND session_id <> $3
                AND seen_at > now() - make_interval(secs => $5)
                AND EXISTS (SELECT 1 FROM content_item i
                             WHERE i.id = $1 AND i.site_id = COALESCE($6::uuid, site_only()))",
        )
        .bind(item)
        .bind(section)
        .bind(b.session)
        .bind(&me.name)
        .bind(f64::from(GONE_AFTER))
        .bind(crate::sites::current())
        .execute(&s.db),
    )
    .await?
    .rows_affected();
    Ok(Json(json!({ "ended": n })).into_response())
}
