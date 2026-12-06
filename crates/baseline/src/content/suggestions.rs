//! Suggestions (C08): a pending change to one section, usually from an agent.
//!
//! Accepting one saves a new revision with the suggested values in that section. The person
//! who accepts is the revision's author and the suggester is credited. If the section changed
//! since the suggestion was made, accepting is refused (409) so nobody's edit is lost.
//! Dismissing records who dismissed it and why.

use super::actor::Actor;
use super::audit;
use super::error::{FieldError, Problem, Result};
use super::items::{self, NewRevision};
use super::types;
use super::validate::{self, Section, SectionInput};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct Suggestion {
    pub id: Uuid,
    pub item_id: Uuid,
    pub base_revision_id: Uuid,
    pub section_id: Uuid,
    pub proposed_values: Value,
    pub note: String,
    pub suggested_by: Uuid,
    pub created_at: DateTime<Utc>,
    pub status: String,
    pub decided_by: Option<Uuid>,
    pub decided_at: Option<DateTime<Utc>>,
    pub dismiss_reason: Option<String>,
    pub resulting_revision_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct SuggestInput {
    pub section_id: Uuid,
    /// The section's complete new values.
    pub values: Map<String, Value>,
    /// Why, in a sentence ("to match the fee schedule updated Nov 30").
    #[serde(default)]
    pub note: String,
}

/// The suggestion's item is on this site (`$2`): another site's suggestion is a missing one.
const HERE_2: &str = "EXISTS (SELECT 1 FROM content_item i
                       WHERE i.id = s.item_id AND i.site_id = COALESCE($2::uuid, site_only()))";

async fn get(conn: &mut sqlx::PgConnection, id: Uuid, lock: bool) -> Result<Suggestion> {
    let q = if lock {
        crate::timing::db(sqlx::query_as::<_, Suggestion>(&format!("SELECT id, item_id, base_revision_id, section_id, proposed_values, note, suggested_by,
                    created_at, status, decided_by, decided_at, dismiss_reason, resulting_revision_id
               FROM content_suggestion s WHERE id = $1 AND {HERE_2} FOR UPDATE")).bind(id).bind(crate::sites::current()).fetch_optional(conn)).await?
    } else {
        crate::timing::db(sqlx::query_as::<_, Suggestion>(&format!("SELECT id, item_id, base_revision_id, section_id, proposed_values, note, suggested_by,
                    created_at, status, decided_by, decided_at, dismiss_reason, resulting_revision_id
               FROM content_suggestion s WHERE id = $1 AND {HERE_2}")).bind(id).bind(crate::sites::current()).fetch_optional(conn)).await?
    };
    q.ok_or_else(|| Problem::not_found("Suggestion"))
}

pub async fn list(
    db: &PgPool,
    actor: &Actor,
    item_id: Uuid,
    status: Option<&str>,
) -> Result<Vec<Suggestion>> {
    actor.require(crate::auth::permissions::CONTENT_VIEW)?;

    Ok(crate::timing::db(
        sqlx::query_as::<_, Suggestion>(
            "SELECT id, item_id, base_revision_id, section_id, proposed_values, note, suggested_by,
                created_at, status, decided_by, decided_at, dismiss_reason, resulting_revision_id
           FROM content_suggestion s
          WHERE item_id = $1 AND ($2::text IS NULL OR status = $2)
            AND EXISTS (SELECT 1 FROM content_item i
                         WHERE i.id = s.item_id AND i.site_id = COALESCE($3::uuid, site_only()))
          ORDER BY created_at DESC",
        )
        .bind(item_id)
        .bind(status)
        .bind(crate::sites::current())
        .fetch_all(db),
    )
    .await?)
}

fn find_section(sections: &[Section], id: Uuid) -> Option<&Section> {
    sections.iter().find(|s| s.id == id)
}

pub async fn create(
    db: &PgPool,
    actor: &Actor,
    item_id: Uuid,
    input: SuggestInput,
) -> Result<Suggestion> {
    actor.require(crate::auth::permissions::CONTENT_EDIT)?;
    let actor = actor.id;

    let mut tx = db.begin().await?;
    let item = items::view(&mut tx, item_id).await?;
    if item.trashed_at.is_some() {
        return Err(Problem::conflict("trashed", "This item is in the trash."));
    }
    let sections: Vec<Section> = serde_json::from_value(item.latest_revision.sections.clone())?;
    let Some(section) = find_section(&sections, input.section_id) else {
        return Err(Problem::validation(vec![FieldError::new(
            "section_id",
            "unknown_section",
            "The latest revision has no section with that id.",
        )]));
    };
    let sts = types::section_types(&mut tx).await?;
    let st = sts
        .get(&section.section_type)
        .ok_or_else(|| Problem::not_found("Section type"))?;
    let mut errors = Vec::new();
    validate::check_values(
        "values",
        &st.fields,
        &input.values,
        &mut errors,
        validate::Mode::Draft,
    );
    Problem::from_errors(errors)?;
    if input.values == section.values {
        return Err(Problem::validation(vec![FieldError::new(
            "values",
            "no_change",
            "The suggestion does not change anything.",
        )]));
    }
    let id = Uuid::now_v7();
    crate::timing::db(sqlx::query("INSERT INTO content_suggestion (id, item_id, base_revision_id, section_id, proposed_values,
                                         note, suggested_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7)").bind(id).bind(item_id).bind(item.latest_revision.id).bind(input.section_id).bind(Value::Object(input.values)).bind(&input.note).bind(actor).execute(&mut *tx)).await?;
    audit::record(
        &mut tx,
        actor,
        "suggestion.create",
        "content_item",
        item_id,
        None,
        Some(json!({"suggestion_id": id, "section_id": input.section_id,
                    "revision": item.latest_revision.number})),
    )
    .await?;
    let s = get(&mut tx, id, false).await?;
    tx.commit().await?;
    Ok(s)
}

pub async fn accept(db: &PgPool, actor: &Actor, id: Uuid) -> Result<(Suggestion, items::ItemView)> {
    actor.require(crate::auth::permissions::CONTENT_EDIT)?;
    let actor = actor.id;

    let mut tx = db.begin().await?;
    let sug = get(&mut tx, id, true).await?;
    if sug.status != "pending" {
        return Err(Problem::conflict(
            "decided",
            format!("This suggestion was already {}.", sug.status),
        ));
    }
    let base: Vec<Section> = serde_json::from_value(
        crate::timing::db(
            sqlx::query_scalar("SELECT sections FROM content_revision WHERE id = $1")
                .bind(sug.base_revision_id)
                .fetch_one(&mut *tx),
        )
        .await?,
    )?;
    let proposed: Map<String, Value> = serde_json::from_value(sug.proposed_values.clone())?;
    let base_values = find_section(&base, sug.section_id).map(|s| s.values.clone());
    let note = sug.note.clone();
    let rev = items::save_from_suggestion(&mut tx, actor, sug.item_id, |_, latest| {
        let sections: Vec<Section> = serde_json::from_value(latest.sections)?;
        let current = find_section(&sections, sug.section_id).ok_or_else(|| {
            Problem::conflict("stale", "That section has been removed since the suggestion.")
        })?;
        if Some(&current.values) != base_values.as_ref() {
            return Err(Problem::conflict(
                "stale",
                "That section has changed since the suggestion was made. Dismiss it, or ask for a new one.",
            ));
        }
        Ok(NewRevision {
            values: serde_json::from_value(latest.values)?,
            sections: sections
                .into_iter()
                .map(|s| SectionInput {
                    id: Some(s.id),
                    values: if s.id == sug.section_id {
                        proposed.clone()
                    } else {
                        s.values
                    },
                    section_type: s.section_type,
                })
                .collect(),
            message: if note.is_empty() {
                "Accepted a suggestion".into()
            } else {
                format!("Accepted a suggestion: {note}")
            },
            credited: vec![sug.suggested_by],
            restored_from: None,
        })
    })
    .await?;
    crate::timing::db(sqlx::query("UPDATE content_suggestion SET status = 'accepted', decided_by = $2, decided_at = now(),
                resulting_revision_id = $3
          WHERE id = $1").bind(id).bind(actor).bind(rev.id).execute(&mut *tx)).await?;
    audit::record(
        &mut tx,
        actor,
        "suggestion.accept",
        "content_item",
        sug.item_id,
        Some(json!({"suggestion_id": id, "status": "pending"})),
        Some(
            json!({"suggestion_id": id, "status": "accepted", "revision": rev.number,
                    "suggested_by": sug.suggested_by}),
        ),
    )
    .await?;
    let s = get(&mut tx, id, false).await?;
    let v = items::view(&mut tx, s.item_id).await?;
    tx.commit().await?;
    Ok((s, v))
}

#[derive(Debug, Deserialize)]
pub struct DismissInput {
    pub reason: String,
}

pub async fn dismiss(
    db: &PgPool,
    actor: &Actor,
    id: Uuid,
    input: DismissInput,
) -> Result<Suggestion> {
    actor.require(crate::auth::permissions::CONTENT_EDIT)?;
    let actor = actor.id;

    let reason = input.reason.trim();
    if reason.is_empty() {
        return Err(Problem::validation(vec![FieldError::new(
            "reason",
            "required",
            "Say why, so the suggester can learn from it.",
        )]));
    }
    let mut tx = db.begin().await?;
    let sug = get(&mut tx, id, true).await?;
    if sug.status != "pending" {
        return Err(Problem::conflict(
            "decided",
            format!("This suggestion was already {}.", sug.status),
        ));
    }
    crate::timing::db(sqlx::query("UPDATE content_suggestion SET status = 'dismissed', decided_by = $2, decided_at = now(),
                dismiss_reason = $3
          WHERE id = $1").bind(id).bind(actor).bind(reason).execute(&mut *tx)).await?;
    audit::record(
        &mut tx,
        actor,
        "suggestion.dismiss",
        "content_item",
        sug.item_id,
        Some(json!({"suggestion_id": id, "status": "pending"})),
        Some(json!({"suggestion_id": id, "status": "dismissed", "reason": reason})),
    )
    .await?;
    let s = get(&mut tx, id, false).await?;
    tx.commit().await?;
    Ok(s)
}
