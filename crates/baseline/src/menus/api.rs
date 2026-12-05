//! JSON API for menus. Every call needs `structure.change`.
//!
//! | Method and path | What |
//! |---|---|
//! | `GET, POST /api/v1/menus` | list; create `{label, machine_name?, description?}` |
//! | `GET, PUT, DELETE /api/v1/menus/{name}` | one, with its links in tree order; rename; delete |
//! | `POST /api/v1/menus/{name}/links` | add `{label, item_id | url, parent_id?}` |
//! | `PUT /api/v1/menus/{name}/link-order` | `{"placements": [{id, parent_id, position}]}` |
//! | `PUT, DELETE /api/v1/menu-links/{id}` | change `{label, item_id | url, parent_id?}`; remove |

use super::{LinkInput, MenuInput};
use crate::AppState;
use crate::admin::structure::ApiEditor;
use crate::content::Problem;
use crate::manifest::{Method, Route, Routes};
use crate::taxonomy::Placement;
use crate::taxonomy::api::{API, write};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

type ApiResult = Result<Response, Problem>;

/// `baseline-loadtest id menu_link 0`: "Services" in the main menu.
pub const SAMPLE_LINK: &str = "ea95ada3-da52-8199-9a9a-663e2c8f46c0";

pub fn routes(r: Routes) -> Routes {
    let one = &[("name", "main")][..];
    let link = &[("id", SAMPLE_LINK)][..];
    r.add(
        Route {
            path: "/api/v1/menus",
            ..API
        },
        get(list),
    )
    .add(
        Route {
            expect_status: 201,
            ..write(Method::Post, "/api/v1/menus", "{}")
        },
        post(create),
    )
    .add(
        Route {
            path: "/api/v1/menus/{name}",
            params: one,
            ..API
        },
        get(one_menu),
    )
    .add(
        Route {
            params: one,
            ..write(Method::Put, "/api/v1/menus/{name}", "{}")
        },
        put(update),
    )
    .add(
        Route {
            params: one,
            ..write(Method::Delete, "/api/v1/menus/{name}", "")
        },
        delete(remove),
    )
    .add(
        Route {
            params: one,
            expect_status: 201,
            ..write(Method::Post, "/api/v1/menus/{name}/links", "{}")
        },
        post(add_link),
    )
    .add(
        Route {
            params: one,
            ..write(
                Method::Put,
                "/api/v1/menus/{name}/link-order",
                r#"{"placements":[]}"#,
            )
        },
        put(order),
    )
    .add(
        Route {
            params: link,
            ..write(Method::Put, "/api/v1/menu-links/{id}", "{}")
        },
        put(update_link),
    )
    .add(
        Route {
            params: link,
            ..write(Method::Delete, "/api/v1/menu-links/{id}", "")
        },
        delete(delete_link),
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
    Json(input): Json<MenuInput>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let m = super::create(&mut tx, site, &a, input).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(m)).into_response())
}

async fn menu_json(
    c: &mut sqlx::PgConnection,
    site: Uuid,
    name: &str,
) -> Result<serde_json::Value, Problem> {
    let m = super::get(c, site, name).await?;
    let links = super::links(c, m.id).await?;
    Ok(json!({
        "machine_name": m.machine_name,
        "label": m.label,
        "description": m.description,
        "updated_at": m.updated_at,
        "links": links,
    }))
}

async fn one_menu(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(name): Path<String>,
) -> ApiResult {
    a.require(super::PERMISSION)?;
    let mut c = s.db.acquire().await?;
    let site = crate::theme::site_id(&mut c).await?;
    Ok(Json(menu_json(&mut c, site, &name).await?).into_response())
}

async fn update(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(name): Path<String>,
    Json(input): Json<MenuInput>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let (m, purge) = super::update(&mut tx, site, &a, &name, input).await?;
    tx.commit().await?;
    purge.send();
    Ok(Json(m).into_response())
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

async fn add_link(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(name): Path<String>,
    Json(input): Json<LinkInput>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let (l, purge) = super::add_link(&mut tx, site, &a, &name, input).await?;
    tx.commit().await?;
    purge.send();
    Ok((StatusCode::CREATED, Json(l)).into_response())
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
    let purge = super::arrange_links(&mut tx, site, &a, &name, &o.placements, &[]).await?;
    let out = menu_json(&mut tx, site, &name).await?;
    tx.commit().await?;
    purge.send();
    Ok(Json(out).into_response())
}

async fn update_link(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(id): Path<Uuid>,
    Json(input): Json<LinkInput>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let purge = super::update_link(&mut tx, site, &a, id, input).await?;
    tx.commit().await?;
    purge.send();
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn delete_link(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(id): Path<Uuid>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let purge = super::delete_link(&mut tx, site, &a, id).await?;
    tx.commit().await?;
    purge.send();
    Ok(StatusCode::NO_CONTENT.into_response())
}
