//! C02 saved views: a named filter set on the content list (C01).
//!
//! - **Who sees one.** The person or agent who saved it, and, when it is shared, everyone
//!   holding its role. "Author: me" in a view means whoever opens it.
//! - **Who changes one.** Its owner, or someone with `people.manage` (to tidy up shared views
//!   left by people who have gone). Saving a view needs `content.view` only: it changes
//!   nothing visitors see.
//! - **Filters** are the list's own: `status`, `type`, `author` (`me`) and `updated` (`day`,
//!   `week`, `month`). Anything else is refused, so a view always opens the list it names.
//!
//! | Method and path | What |
//! |---|---|
//! | `GET, POST /api/v1/content/views` | the views you can see; save `{name, filters, role_id?}` |
//! | `GET, PUT, DELETE /api/v1/content/views/{id}` | one; rename, reshare or refilter; delete |

use super::actor::Actor;
use super::audit;
use super::error::{FieldError, Problem, Result};
use crate::AppState;
use crate::manifest::{Auth, Body, Kind, Method, Route, Routes};
use crate::mcp::registry::{Effect, Op, obj, string, uuid};
use crate::permissions::{CONTENT_VIEW, PEOPLE_MANAGE};
use crate::timing;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

pub const NAME_MAX: usize = 80;
/// What a view's `status` may be.
pub const STATUSES: &[&str] = &["draft", "in_review", "scheduled", "published", "archived"];
/// What a view's `updated` may be.
pub const UPDATED: &[&str] = &["day", "week", "month"];

/// The list's filters, as a view keeps them. Empty means "any".
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filters {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub status: String,
    #[serde(default, rename = "type", skip_serializing_if = "String::is_empty")]
    pub type_name: String,
    /// `me` or empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub author: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub updated: String,
}

impl Filters {
    pub fn is_empty(&self) -> bool {
        *self == Filters::default()
    }

    fn check(&self, errors: &mut Vec<FieldError>) {
        let bad = |what: &str, allowed: &str| {
            FieldError::new(
                format!("filters.{what}"),
                "invalid",
                format!("{what} must be {allowed}, or left out."),
            )
        };
        if !self.status.is_empty() && !STATUSES.contains(&self.status.as_str()) {
            errors.push(bad("status", &STATUSES.join(", ")));
        }
        if !self.type_name.is_empty() && !super::schema::valid_type_name(&self.type_name) {
            errors.push(bad("type", "a content type's machine name"));
        }
        if !self.author.is_empty() && self.author != "me" {
            errors.push(bad("author", "me"));
        }
        if !self.updated.is_empty() && !UPDATED.contains(&self.updated.as_str()) {
            errors.push(bad("updated", &UPDATED.join(", ")));
        }
    }
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct View {
    pub id: Uuid,
    pub name: String,
    #[sqlx(json)]
    pub filters: Filters,
    pub role_id: Option<Uuid>,
    /// The role's name, when shared.
    pub role_name: Option<String>,
    pub owner_id: Uuid,
    /// The one asking owns it (and so may rename or delete it).
    pub mine: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ViewInput {
    pub name: String,
    #[serde(default)]
    pub filters: Filters,
    /// Share with everyone in this role; `null` or left out keeps it to you.
    #[serde(default)]
    pub role_id: Option<Uuid>,
}

/// A change; fields left out stay as they are.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ViewChange {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub filters: Option<Filters>,
    /// `null` stops sharing; left out keeps it.
    #[serde(default, deserialize_with = "present")]
    pub role_id: Option<Option<Uuid>>,
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> std::result::Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

const SELECT: &str = "SELECT v.id, v.name, v.filters, v.role_id, r.name AS role_name, v.owner_id,
                             v.owner_id = $1 AS mine, v.created_at, v.updated_at
                        FROM saved_view v LEFT JOIN role r ON r.id = v.role_id";

/// Visible to `$1`: theirs, or shared with a role they hold on the view's site.
const VISIBLE: &str = "(v.owner_id = $1 OR v.role_id IN
                           (SELECT role_id FROM principal_role
                             WHERE principal_id = $1 AND site_id = v.site_id))";

/// This site's views (`$3`): another site's is a missing one.
const HERE_3: &str = "v.site_id = COALESCE($3::uuid, site_only())";

/// The views `actor` can see, theirs first, then by name.
pub async fn list(conn: &mut PgConnection, actor: &Actor) -> Result<Vec<View>> {
    actor.require(CONTENT_VIEW)?;
    let site = super::items::current_site(conn).await?;
    Ok(timing::db(
        sqlx::query_as(&format!(
            "{SELECT} WHERE v.site_id = $2 AND {VISIBLE} ORDER BY (v.owner_id <> $1), lower(v.name), v.id"
        ))
        .bind(actor.id)
        .bind(site)
        .fetch_all(conn),
    )
    .await?)
}

/// One view `actor` can see.
pub async fn get(conn: &mut PgConnection, actor: &Actor, id: Uuid) -> Result<View> {
    actor.require(CONTENT_VIEW)?;
    timing::db(
        sqlx::query_as(&format!(
            "{SELECT} WHERE v.id = $2 AND {HERE_3} AND {VISIBLE}"
        ))
        .bind(actor.id)
        .bind(id)
        .bind(crate::sites::current())
        .fetch_optional(conn),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Saved view"))
}

fn check_name(name: &str, errors: &mut Vec<FieldError>) {
    let n = name.trim();
    if n.is_empty() {
        errors.push(FieldError::new(
            "name",
            "required",
            "Name the view, like \u{201c}Draft services\u{201d}.",
        ));
    } else if n.chars().count() > NAME_MAX {
        errors.push(FieldError::new(
            "name",
            "max_length",
            format!("Keep the name to {NAME_MAX} characters or fewer."),
        ));
    }
}

/// One owner's views have different names (case and outer spaces aside).
async fn check_taken(
    conn: &mut PgConnection,
    owner: Uuid,
    name: &str,
    except: Option<Uuid>,
    errors: &mut Vec<FieldError>,
) -> Result<()> {
    let n = name.trim();
    if n.is_empty() {
        return Ok(());
    }
    let taken: bool = timing::db(
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM saved_view WHERE owner_id = $1
                AND lower(btrim(name)) = lower($2) AND id IS DISTINCT FROM $3)",
        )
        .bind(owner)
        .bind(n)
        .bind(except)
        .fetch_one(conn),
    )
    .await?;
    if taken {
        errors.push(FieldError::new(
            "name",
            "taken",
            format!("You already have a view called \u{201c}{n}\u{201d}. Use another name."),
        ));
    }
    Ok(())
}

async fn check_role(conn: &mut PgConnection, role: Option<Uuid>, errors: &mut Vec<FieldError>) {
    if let Some(r) = role {
        let ok: bool = timing::db(
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM role WHERE id = $1)")
                .bind(r)
                .fetch_one(conn),
        )
        .await
        .unwrap_or(false);
        if !ok {
            errors.push(FieldError::new(
                "role_id",
                "unknown",
                "That role is not there any more. Choose another, or keep the view to yourself.",
            ));
        }
    }
}

/// Saves the filters as a view.
pub async fn create(conn: &mut PgConnection, actor: &Actor, input: ViewInput) -> Result<View> {
    actor.require(CONTENT_VIEW)?;
    let mut errors = Vec::new();
    check_name(&input.name, &mut errors);
    check_taken(conn, actor.id, &input.name, None, &mut errors).await?;
    input.filters.check(&mut errors);
    check_role(conn, input.role_id, &mut errors).await;
    Problem::from_errors(errors)?;
    let site = super::items::current_site(conn).await?;
    let id = Uuid::now_v7();
    timing::db(
        sqlx::query(
            "INSERT INTO saved_view (id, site_id, owner_id, name, filters, role_id)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(id)
        .bind(site)
        .bind(actor.id)
        .bind(input.name.trim())
        .bind(sqlx::types::Json(&input.filters))
        .bind(input.role_id)
        .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "content.view.create",
        "saved_view",
        id,
        None,
        Some(
            json!({"name": input.name.trim(), "filters": input.filters, "role_id": input.role_id}),
        ),
    )
    .await?;
    get(conn, actor, id).await
}

/// A view `actor` may change: their own, or any with `people.manage`.
async fn owned(conn: &mut PgConnection, actor: &Actor, id: Uuid) -> Result<View> {
    let v = get(conn, actor, id).await?;
    if !v.mine && !actor.can(PEOPLE_MANAGE) {
        return Err(Problem::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Only the person who saved this view can change it",
        )
        .detail("Save these filters as a view of your own instead."));
    }
    Ok(v)
}

/// Renames a view, shares it with another role (or stops sharing), or changes its filters.
pub async fn update(
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    change: ViewChange,
) -> Result<View> {
    let old = owned(conn, actor, id).await?;
    let name = change.name.unwrap_or_else(|| old.name.clone());
    let filters = change.filters.unwrap_or_else(|| old.filters.clone());
    let role = change.role_id.unwrap_or(old.role_id);
    let mut errors = Vec::new();
    check_name(&name, &mut errors);
    check_taken(conn, old.owner_id, &name, Some(id), &mut errors).await?;
    filters.check(&mut errors);
    if role != old.role_id {
        check_role(conn, role, &mut errors).await;
    }
    Problem::from_errors(errors)?;
    timing::db(
        sqlx::query(
            "UPDATE saved_view SET name = $2, filters = $3, role_id = $4, updated_at = now()
              WHERE id = $1 AND site_id = COALESCE($5::uuid, site_only())",
        )
        .bind(id)
        .bind(name.trim())
        .bind(sqlx::types::Json(&filters))
        .bind(role)
        .bind(crate::sites::current())
        .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "content.view.update",
        "saved_view",
        id,
        Some(json!({"name": old.name, "filters": old.filters, "role_id": old.role_id})),
        Some(json!({"name": name.trim(), "filters": filters, "role_id": role})),
    )
    .await?;
    get(conn, actor, id).await
}

pub async fn delete(conn: &mut PgConnection, actor: &Actor, id: Uuid) -> Result<()> {
    let old = owned(conn, actor, id).await?;
    timing::db(
        sqlx::query(
            "DELETE FROM saved_view WHERE id = $1 AND site_id = COALESCE($2::uuid, site_only())",
        )
        .bind(id)
        .bind(crate::sites::current())
        .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "content.view.delete",
        "saved_view",
        id,
        Some(json!({"name": old.name, "filters": old.filters, "role_id": old.role_id})),
        None,
    )
    .await?;
    Ok(())
}

/// Roles a view can be shared with: (id, name), by name.
pub async fn roles(conn: &mut PgConnection) -> Result<Vec<(Uuid, String)>> {
    Ok(timing::db(
        sqlx::query_as("SELECT id, name FROM role ORDER BY lower(name), id").fetch_all(conn),
    )
    .await?)
}

// ---------------------------------------------------------------------------------------------
// JSON API

type ApiResult = std::result::Result<Response, Problem>;

/// No view is in the reference seed: the sample id answers 404 (still a mounted route).
const SAMPLE: (&str, &str) = ("id", "01938a00-0000-7000-8000-0000000000c2");

const API: Route = Route {
    auth: Auth::Editor,
    kind: Kind::Json,
    ..Route::GET
};

/// A write: sent once by the route check, never by the load test.
const fn write(method: Method, path: &'static str, data: &'static str) -> Route {
    Route {
        method,
        path,
        body: if data.is_empty() {
            None
        } else {
            Some(Body {
                content_type: "application/json",
                data,
            })
        },
        load_test: false, // writes would change the reference site on every run
        ..API
    }
}

pub fn routes(r: Routes) -> Routes {
    let one = &[SAMPLE][..];
    r.add(
        Route {
            path: "/api/v1/content/views",
            ..API
        },
        routing::get(api_list),
    )
    .add(
        Route {
            expect_status: 422,
            ..write(Method::Post, "/api/v1/content/views", r#"{"name":""}"#)
        },
        routing::post(api_create),
    )
    .add(
        Route {
            path: "/api/v1/content/views/{id}",
            params: one,
            // Not in the reference seed; the load test would only time a 404.
            load_test: false,
            expect_status: 404,
            ..API
        },
        routing::get(api_get),
    )
    .add(
        Route {
            params: one,
            expect_status: 404,
            ..write(Method::Put, "/api/v1/content/views/{id}", "{}")
        },
        routing::put(api_update),
    )
    .add(
        Route {
            params: one,
            expect_status: 404,
            ..write(Method::Delete, "/api/v1/content/views/{id}", "")
        },
        routing::delete(api_delete),
    )
}

async fn api_list(State(s): State<AppState>, a: Actor) -> ApiResult {
    let mut c = s.db.acquire().await?;
    let items = list(&mut c, &a).await?;
    Ok(Json(json!({ "items": items })).into_response())
}

async fn api_create(
    State(s): State<AppState>,
    a: Actor,
    Json(input): Json<ViewInput>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let v = create(&mut tx, &a, input).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(v)).into_response())
}

async fn api_get(State(s): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> ApiResult {
    let mut c = s.db.acquire().await?;
    Ok(Json(get(&mut c, &a, id).await?).into_response())
}

async fn api_update(
    State(s): State<AppState>,
    a: Actor,
    Path(id): Path<Uuid>,
    Json(change): Json<ViewChange>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let v = update(&mut tx, &a, id, change).await?;
    tx.commit().await?;
    Ok(Json(v).into_response())
}

async fn api_delete(State(s): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> ApiResult {
    let mut tx = s.db.begin().await?;
    delete(&mut tx, &a, id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

// ---------------------------------------------------------------------------------------------
// Operations (MCP tools)

fn filters_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "description": "The content list's filters. Leave a filter out for any.",
        "properties": {
            "status": {"type": "string", "enum": STATUSES},
            "type": string("A content type's machine name, e.g. service"),
            "author": {"type": "string", "enum": ["me"], "description": "me: whoever opens the view"},
            "updated": {"type": "string", "enum": UPDATED, "description": "Changed in the last day, week or month (30 days)"},
        },
    })
}

pub const OPS: &[Op] = &[
    Op {
        name: "content.views.list",
        title: "List saved views",
        description: "The content list's saved views you can see: yours and those shared with a role you hold. Each has its filters (status, type, author, updated); pass them to content.list to open it. In the admin's list a view's `published` shows every page visitors can see, also one with a newer draft over it; content.list goes by the item's own status.",
        path: "/api/v1/content/views",
        permission: Some(CONTENT_VIEW),
        ..Op::GET
    },
    Op {
        name: "content.views.create",
        title: "Save a view",
        description: "Saves a filter set on the content list as a named view. Give role_id to share it with everyone in that role (people.roles.list has the ids); leave it out to keep it to yourself.",
        path: "/api/v1/content/views",
        permission: Some(CONTENT_VIEW),
        input: || {
            obj(
                json!({
                    "name": string("What people see on the chip, at most 80 characters"),
                    "filters": filters_schema(),
                    "role_id": uuid("Share with everyone in this role; leave out to keep it to yourself"),
                }),
                &["name"],
            )
        },
        ..Op::write(Effect::Draft, "create")
    },
    Op {
        name: "content.views.get",
        title: "Get a saved view",
        description: "One saved view you can see, with its filters and the role it is shared with.",
        path: "/api/v1/content/views/{id}",
        permission: Some(CONTENT_VIEW),
        input: || obj(json!({"id": uuid("The view's id")}), &["id"]),
        ..Op::GET
    },
    Op {
        name: "content.views.update",
        title: "Change a saved view",
        description: "Renames a view you saved, changes its filters, or shares it with another role (role_id null keeps it to you). Send only what changes.",
        method: Method::Put,
        path: "/api/v1/content/views/{id}",
        permission: Some(CONTENT_VIEW),
        input: || {
            obj(
                json!({
                    "id": uuid("The view's id"),
                    "name": string("The new name"),
                    "filters": filters_schema(),
                    "role_id": uuid("Share with everyone in this role; null to keep it to yourself"),
                }),
                &["id"],
            )
        },
        ..Op::write(Effect::Draft, "change")
    },
    Op {
        name: "content.views.delete",
        title: "Delete a saved view",
        description: "Deletes a view you saved. If it was shared, everyone in the role loses it too.",
        method: Method::Delete,
        path: "/api/v1/content/views/{id}",
        permission: Some(CONTENT_VIEW),
        input: || obj(json!({"id": uuid("The view's id")}), &["id"]),
        ..Op::write(Effect::Delete, "delete")
    },
];
