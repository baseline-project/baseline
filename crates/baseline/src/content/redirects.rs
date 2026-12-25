//! Redirects (S14). Items' own address changes make redirects automatically (see
//! `items::set_path`); this module is the manual list, and the conflict check.
//!
//! Reading them needs `content.view`; adding, changing and removing one needs
//! `structure.change`, wherever the request comes from (the Structure screen, page settings,
//! the Not found report, `/api/v1`, MCP). The redirect an address change makes is part of
//! that change and needs only what the change needs.

use super::actor::Actor;
use super::audit;
use super::error::{FieldError, Problem, Result};
use super::html::safe_href;
use super::items::{Page, current_site};
use super::path;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct Redirect {
    pub id: Uuid,
    pub from_path: String,
    pub to_path: String,
    pub status_code: i16,
    /// Set when the redirect was made by an item's address change.
    pub item_id: Option<Uuid>,
    pub created_by: Uuid,
    pub created_at: DateTime<Utc>,
    pub hits: i64,
    pub last_hit_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    /// Show redirects older than this id (ids are time-ordered).
    pub after: Option<Uuid>,
    /// Only redirects to this address (C10 "Addresses that used to point here").
    pub to: Option<String>,
    pub limit: Option<i64>,
}

pub async fn list(db: &PgPool, actor: &Actor, q: &ListQuery) -> Result<Page<Redirect>> {
    actor.require(crate::permissions::CONTENT_VIEW)?;

    let mut conn = db.acquire().await?;
    let site_id = current_site(&mut conn).await?;
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let mut rows = crate::timing::db(sqlx::query_as::<_, Redirect>("SELECT id, from_path, to_path, status_code, item_id, created_by, created_at, hits, last_hit_at
           FROM redirect WHERE site_id = $1 AND ($2::uuid IS NULL OR id < $2)
            AND ($4::text IS NULL OR to_path = $4)
          ORDER BY id DESC LIMIT $3").bind(site_id).bind(q.after).bind(limit + 1).bind(q.to.as_deref()).fetch_all(&mut *conn)).await?;
    let next_cursor = if rows.len() as i64 > limit {
        rows.truncate(limit as usize);
        rows.last().map(|r| r.id.to_string())
    } else {
        None
    };
    Ok(Page {
        first_cursor: None,
        items: rows,
        next_cursor,
    })
}

#[derive(Debug, Deserialize)]
pub struct CreateInput {
    pub from_path: String,
    /// An address on this site (`/services/permits`) or a full `https://` address.
    pub to_path: String,
    #[serde(default = "permanent")]
    pub status_code: i16,
}

fn permanent() -> i16 {
    301
}

/// Checks and normalises a redirect's addresses: `(from, to)`.
fn check_input(input: &CreateInput) -> Result<(String, String)> {
    let mut errors = Vec::new();
    let from = path::normalise_legacy(&input.from_path)
        .map_err(|m| errors.push(FieldError::new("from_path", "path", m)))
        .unwrap_or_default();
    let to = if input.to_path.starts_with('/') {
        path::normalise_legacy(&input.to_path)
            .map_err(|m| errors.push(FieldError::new("to_path", "path", m)))
            .unwrap_or_default()
    } else if safe_href(&input.to_path)
        && (input.to_path.starts_with("https://") || input.to_path.starts_with("http://"))
    {
        input.to_path.trim().to_string()
    } else {
        errors.push(FieldError::new(
            "to_path",
            "path",
            "Send visitors to an address on this site (starting with /) or a full https:// address.",
        ));
        String::new()
    };
    if input.status_code != 301 && input.status_code != 302 {
        errors.push(FieldError::new(
            "status_code",
            "status_code",
            "Use 301 (permanent) or 302 (temporary).",
        ));
    }
    if errors.is_empty() && from == to {
        errors.push(FieldError::new(
            "to_path",
            "loop",
            "A redirect cannot point to itself.",
        ));
    }
    Problem::from_errors(errors)?;
    Ok((from, to))
}

/// Refuses a redirect whose from-address is a page's, or that would loop. `except` is the
/// redirect being edited.
async fn check_target(
    conn: &mut sqlx::PgConnection,
    site_id: Uuid,
    from: &str,
    to: &str,
    except: Option<Uuid>,
) -> Result<()> {
    // "/permits points to two pages": an address that is a live page cannot also redirect.
    if let Some(title) = crate::timing::db(
        sqlx::query_scalar::<_, String>(
            "SELECT title FROM content_item WHERE site_id = $1 AND path = $2",
        )
        .bind(site_id)
        .bind(from)
        .fetch_optional(&mut *conn),
    )
    .await?
    {
        return Err(Problem::conflict(
            "path_taken",
            format!("{from} is the address of \"{title}\". Change that page's address first."),
        ));
    }
    // A redirect back to where this one starts would loop.
    let loops = crate::timing::db(sqlx::query_scalar(r#"SELECT EXISTS (SELECT 1 FROM redirect WHERE site_id = $1 AND from_path = $2 AND to_path = $3 AND id IS DISTINCT FROM $4) AS x"#).bind(site_id).bind(to).bind(from).bind(except).fetch_one(&mut *conn)).await?;
    if loops {
        return Err(Problem::conflict(
            "loop",
            format!("{to} already redirects to {from}, so this would loop."),
        ));
    }
    Ok(())
}

/// Adds a redirect. Needs `structure.change`.
pub async fn create(db: &PgPool, actor: &Actor, input: CreateInput) -> Result<Redirect> {
    actor.require(crate::permissions::STRUCTURE_CHANGE)?;
    let actor = actor.id;
    let (from, to) = check_input(&input)?;
    let mut tx = db.begin().await?;
    let site_id = current_site(&mut tx).await?;
    check_target(&mut tx, site_id, &from, &to, None).await?;
    let id = Uuid::now_v7();
    crate::timing::db(
        sqlx::query(
            "INSERT INTO redirect (id, site_id, from_path, to_path, status_code, created_by)
         VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(id)
        .bind(site_id)
        .bind(&from)
        .bind(&to)
        .bind(input.status_code)
        .bind(actor)
        .execute(&mut *tx),
    )
    .await
    .map_err(|e| match Problem::from(e) {
        p if p.kind == "conflict" => {
            Problem::conflict("exists", format!("{from} already redirects somewhere."))
        }
        p => p,
    })?;
    audit::record(
        &mut tx,
        actor,
        "redirect.create",
        "redirect",
        id,
        None,
        Some(json!({"from": from, "to": to, "status": input.status_code})),
    )
    .await?;
    let r = crate::timing::db(sqlx::query_as::<_, Redirect>("SELECT id, from_path, to_path, status_code, item_id, created_by, created_at, hits, last_hit_at
           FROM redirect WHERE id = $1").bind(id).fetch_one(&mut *tx)).await?;
    tx.commit().await?;
    Ok(r)
}

const COLUMNS: &str =
    "id, from_path, to_path, status_code, item_id, created_by, created_at, hits, last_hit_at";

/// This site's redirects only: another site's answers like a missing one.
const HERE_2: &str = "site_id = COALESCE($2::uuid, site_only())";

pub async fn get(conn: &mut sqlx::PgConnection, id: Uuid) -> Result<Redirect> {
    crate::timing::db(
        sqlx::query_as::<_, Redirect>(&format!(
            "SELECT {COLUMNS} FROM redirect WHERE id = $1 AND {HERE_2}"
        ))
        .bind(id)
        .bind(crate::sites::current())
        .fetch_optional(&mut *conn),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Redirect"))
}

/// Changes a redirect's addresses or kind, with the same checks (and permission) as [`create`].
pub async fn update(db: &PgPool, actor: &Actor, id: Uuid, input: CreateInput) -> Result<Redirect> {
    actor.require(crate::permissions::STRUCTURE_CHANGE)?;
    let actor = actor.id;
    let (from, to) = check_input(&input)?;
    let mut tx = db.begin().await?;
    let old = crate::timing::db(
        sqlx::query_as::<_, Redirect>(&format!(
            "SELECT {COLUMNS} FROM redirect WHERE id = $1 AND {HERE_2} FOR UPDATE"
        ))
        .bind(id)
        .bind(crate::sites::current())
        .fetch_optional(&mut *tx),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Redirect"))?;
    let site_id = current_site(&mut tx).await?;
    check_target(&mut tx, site_id, &from, &to, Some(id)).await?;
    crate::timing::db(
        sqlx::query(
            "UPDATE redirect SET from_path = $2, to_path = $3, status_code = $4 WHERE id = $1",
        )
        .bind(id)
        .bind(&from)
        .bind(&to)
        .bind(input.status_code)
        .execute(&mut *tx),
    )
    .await
    .map_err(|e| match Problem::from(e) {
        p if p.kind == "conflict" => {
            Problem::conflict("exists", format!("{from} already redirects somewhere."))
        }
        p => p,
    })?;
    audit::record(
        &mut tx,
        actor,
        "redirect.update",
        "redirect",
        id,
        Some(json!({"from": old.from_path, "to": old.to_path, "status": old.status_code})),
        Some(json!({"from": from, "to": to, "status": input.status_code})),
    )
    .await?;
    let r = get(&mut tx, id).await?;
    tx.commit().await?;
    Ok(r)
}

/// Removes a redirect. Needs `structure.change`.
pub async fn delete(db: &PgPool, actor: &Actor, id: Uuid) -> Result<()> {
    actor.require(crate::permissions::STRUCTURE_CHANGE)?;
    let actor = actor.id;

    let mut tx = db.begin().await?;
    let (from, to): (String, String) = crate::timing::db(
        sqlx::query_as(&format!(
            "DELETE FROM redirect WHERE id = $1 AND {HERE_2} RETURNING from_path, to_path"
        ))
        .bind(id)
        .bind(crate::sites::current())
        .fetch_optional(&mut *tx),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Redirect"))?;
    audit::record(
        &mut tx,
        actor,
        "redirect.delete",
        "redirect",
        id,
        Some(json!({"from": from, "to": to})),
        None,
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct Conflict {
    /// `shadowed`: the redirect's from-address is also a page's address.
    /// `chain`: the redirect leads to another redirect.
    pub kind: String,
    pub redirect_id: Uuid,
    pub from_path: String,
    pub to_path: String,
    pub detail: String,
}

pub async fn conflicts(db: &PgPool, actor: &Actor) -> Result<Vec<Conflict>> {
    actor.require(crate::permissions::CONTENT_VIEW)?;

    let mut conn = db.acquire().await?;
    let site_id = current_site(&mut conn).await?;
    Ok(crate::timing::db(sqlx::query_as::<_, Conflict>(r#"SELECT 'shadowed' AS kind, r.id AS redirect_id, r.from_path, r.to_path,
                  r.from_path || ' points to two pages: "' || i.title || '" and ' || r.to_path AS detail
             FROM redirect r JOIN content_item i ON i.site_id = r.site_id AND i.path = r.from_path
            WHERE r.site_id = $1
           UNION ALL
           SELECT 'chain', r.id, r.from_path, r.to_path,
                  r.from_path || ' redirects to ' || r.to_path || ', which redirects to ' || r2.to_path
             FROM redirect r JOIN redirect r2 ON r2.site_id = r.site_id AND r2.from_path = r.to_path
            WHERE r.site_id = $1
            ORDER BY 3"#).bind(site_id).fetch_all(&mut *conn)).await?)
}
