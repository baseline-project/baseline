//! JSON API for taxonomies and terms. Every call needs `structure.change`.
//!
//! | Method and path | What |
//! |---|---|
//! | `GET, POST /api/v1/vocabularies` | list; create `{label, machine_name?, description?}` |
//! | `GET, PUT, DELETE /api/v1/vocabularies/{name}` | one, with its terms in tree order; rename; delete |
//! | `POST /api/v1/vocabularies/{name}/terms` | add `{name, parent_id?}` at the end of its siblings |
//! | `PUT /api/v1/vocabularies/{name}/term-order` | `{"placements": [{id, parent_id, position}]}` |
//! | `PUT, DELETE /api/v1/terms/{id}` | rename and/or move `{name?, parent?: "" or uuid}`; delete (children move up) |

use super::{Placement, TermInput, VocabularyInput};
use crate::AppState;
use crate::admin::structure::ApiEditor;
use crate::content::Problem;
use crate::manifest::{Auth, Body, Kind, Method, Route, Routes};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

type ApiResult = Result<Response, Problem>;

/// `baseline-loadtest id term 0`: "Permits and licenses" in Topics.
pub const SAMPLE_TERM: &str = "75f9e7a6-82b9-804c-b86a-0dff0a5ae600";

pub(crate) const API: Route = Route {
    auth: Auth::Editor,
    kind: Kind::Json,
    ..Route::GET
};

/// A write: sent once by the route check, never by the load test.
pub(crate) const fn write(method: Method, path: &'static str, data: &'static str) -> Route {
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
    let one = &[("name", "topics")][..];
    let term = &[("id", SAMPLE_TERM)][..];
    r.add(
        Route {
            path: "/api/v1/vocabularies",
            ..API
        },
        get(list),
    )
    .add(
        Route {
            expect_status: 201,
            ..write(Method::Post, "/api/v1/vocabularies", "{}")
        },
        post(create),
    )
    .add(
        Route {
            path: "/api/v1/vocabularies/{name}",
            params: one,
            ..API
        },
        get(one_vocab),
    )
    .add(
        Route {
            params: one,
            ..write(Method::Put, "/api/v1/vocabularies/{name}", "{}")
        },
        put(update),
    )
    .add(
        Route {
            params: one,
            ..write(Method::Delete, "/api/v1/vocabularies/{name}", "")
        },
        delete(remove),
    )
    .add(
        Route {
            params: one,
            expect_status: 201,
            ..write(Method::Post, "/api/v1/vocabularies/{name}/terms", "{}")
        },
        post(add_term),
    )
    .add(
        Route {
            params: one,
            ..write(
                Method::Put,
                "/api/v1/vocabularies/{name}/term-order",
                r#"{"placements":[]}"#,
            )
        },
        put(order),
    )
    .add(
        Route {
            params: term,
            ..write(Method::Put, "/api/v1/terms/{id}", "{}")
        },
        put(update_term),
    )
    .add(
        Route {
            params: term,
            ..write(Method::Delete, "/api/v1/terms/{id}", "")
        },
        delete(delete_term),
    )
}

async fn list(State(s): State<AppState>, ApiEditor(a): ApiEditor) -> ApiResult {
    a.require(super::PERMISSION)?;
    let mut c = s.db.acquire().await?;
    let site = crate::theme::site_id(&mut c).await?;
    let items = super::list(&mut c, site).await?;
    Ok(Json(json!({ "items": items })).into_response())
}

async fn create(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Json(input): Json<VocabularyInput>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let v = super::create(&mut tx, site, &a, input).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(v)).into_response())
}

async fn one_vocab(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(name): Path<String>,
) -> ApiResult {
    a.require(super::PERMISSION)?;
    let mut c = s.db.acquire().await?;
    let site = crate::theme::site_id(&mut c).await?;
    let v = super::get(&mut c, site, &name).await?;
    let terms = super::tree(&mut c, v.id).await?;
    Ok(Json(json!({
        "machine_name": v.machine_name,
        "label": v.label,
        "description": v.description,
        "terms": terms,
    }))
    .into_response())
}

async fn update(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(name): Path<String>,
    Json(input): Json<VocabularyInput>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let v = super::update(&mut tx, site, &a, &name, input).await?;
    tx.commit().await?;
    Ok(Json(v).into_response())
}

async fn remove(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(name): Path<String>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let purge = super::delete(&mut tx, site, &a, &name).await?;
    tx.commit().await?;
    purge.send();
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn add_term(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(name): Path<String>,
    Json(input): Json<TermInput>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let (t, purge) = super::add_term(&mut tx, site, &a, &name, input).await?;
    tx.commit().await?;
    purge.send();
    Ok((StatusCode::CREATED, Json(t)).into_response())
}

#[derive(Deserialize)]
struct Order {
    placements: Vec<Placement>,
}

async fn order(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(name): Path<String>,
    Json(o): Json<Order>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let purge = super::arrange_terms(&mut tx, site, &a, &name, &o.placements, &[]).await?;
    let v = super::get(&mut tx, site, &name).await?;
    let terms = super::tree(&mut tx, v.id).await?;
    tx.commit().await?;
    purge.send();
    Ok(Json(json!({ "terms": terms })).into_response())
}

#[derive(Deserialize)]
struct TermChange {
    #[serde(default)]
    name: Option<String>,
    /// "" for the top level, a term's id to go under it; leave out to stay put.
    #[serde(default)]
    parent: Option<String>,
}

async fn update_term(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(id): Path<Uuid>,
    Json(ch): Json<TermChange>,
) -> ApiResult {
    let move_to = match ch.parent.as_deref() {
        None => None,
        Some("") => Some(None),
        Some(p) => Some(Some(Uuid::parse_str(p).map_err(|_| {
            Problem::bad_request("parent must be \"\" or a term's id")
        })?)),
    };
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let purge = super::update_term(&mut tx, site, &a, id, ch.name.as_deref(), move_to).await?;
    tx.commit().await?;
    purge.send();
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn delete_term(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(id): Path<Uuid>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let purge = super::delete_term(&mut tx, site, &a, id).await?;
    tx.commit().await?;
    purge.send();
    Ok(StatusCode::NO_CONTENT.into_response())
}
