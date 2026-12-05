//! JSON API for listings. Every call needs `structure.change`.
//!
//! | Method and path | What |
//! |---|---|
//! | `GET, POST /api/v1/listings` | list; create a definition |
//! | `GET, PUT, DELETE /api/v1/listings/{name}` | one; replace; delete |
//! | `GET /api/v1/listings/{name}/results?page` | run it: a page of results with the chosen fields |
//! | `POST /api/v1/listing-preview` | run a definition without saving it |
//!
//! A definition: `{label, machine_name?, content_type?, filters: {status, rules: [...]}, sort,
//! per_page, fields: [...]}`. Rules: `{"kind": "term", "term": uuid}`, `{"kind": "author",
//! "author": uuid}`, `{"kind": "published_after" | "published_before", "date": "YYYY-MM-DD"}`,
//! `{"kind": "date_field", "field": "<date field>", "when": "today_or_later" | "before_today"}`.

use super::{Listing, Status};
use crate::AppState;
use crate::admin::structure::ApiEditor;
use crate::content::Problem;
use crate::manifest::{Method, Route, Routes};
use crate::taxonomy::api::{API, write};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use serde::Deserialize;
use serde_json::json;

type ApiResult = Result<Response, Problem>;

pub fn routes(r: Routes) -> Routes {
    let one = &[("name", "latest_news")][..];
    r.add(
        Route {
            path: "/api/v1/listings",
            ..API
        },
        get(list),
    )
    .add(
        Route {
            expect_status: 201,
            ..write(Method::Post, "/api/v1/listings", "{}")
        },
        post(create),
    )
    .add(
        Route {
            expect_status: 200,
            ..write(
                Method::Post,
                "/api/v1/listing-preview",
                r#"{"label":"Preview","content_type":"news"}"#,
            )
        },
        post(preview),
    )
    .add(
        Route {
            path: "/api/v1/listings/{name}",
            params: one,
            ..API
        },
        get(one_listing),
    )
    .add(
        Route {
            params: one,
            ..write(Method::Put, "/api/v1/listings/{name}", "{}")
        },
        put(update),
    )
    .add(
        Route {
            params: one,
            ..write(Method::Delete, "/api/v1/listings/{name}", "")
        },
        delete(remove),
    )
    .add(
        Route {
            path: "/api/v1/listings/{name}/results",
            params: one,
            ..API
        },
        get(results),
    )
}

async fn list(State(s): State<AppState>, ApiEditor(a): ApiEditor) -> ApiResult {
    a.require(super::PERMISSION)?;
    let mut c = s.db.acquire().await?;
    let site = crate::theme::site_id(&mut c).await?;
    let items = super::list(&s.db, site).await?;
    Ok(Json(json!({ "items": items })).into_response())
}

async fn create(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Json(l): Json<Listing>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let (l, purge) = super::save(&mut tx, site, &a, l, false).await?;
    tx.commit().await?;
    purge.send();
    Ok((StatusCode::CREATED, Json(l)).into_response())
}

async fn one_listing(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(name): Path<String>,
) -> ApiResult {
    a.require(super::PERMISSION)?;
    let mut c = s.db.acquire().await?;
    let site = crate::theme::site_id(&mut c).await?;
    Ok(Json(super::get(&mut c, site, &name).await?).into_response())
}

async fn update(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(name): Path<String>,
    Json(mut l): Json<Listing>,
) -> ApiResult {
    l.machine_name = name;
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let (l, purge) = super::save(&mut tx, site, &a, l, true).await?;
    tx.commit().await?;
    purge.send();
    Ok(Json(l).into_response())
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

#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    page: Option<i64>,
}

async fn results(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(name): Path<String>,
    Query(p): Query<Page>,
) -> ApiResult {
    a.require(super::PERMISSION)?;
    let mut c = s.db.acquire().await?;
    let site = crate::theme::site_id(&mut c).await?;
    let l = super::get(&mut c, site, &name).await?;
    let page = p.page.unwrap_or(1).max(1);
    let per = i64::from(l.per_page);
    let res = super::run(&mut c, site, &l, l.filters.status, per, (page - 1) * per).await?;
    Ok(Json(json!({
        "listing": l.machine_name,
        "page": page,
        "per_page": per,
        "total": res.total,
        "columns": res.columns,
        "items": res.rows,
    }))
    .into_response())
}

async fn preview(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Json(mut l): Json<Listing>,
) -> ApiResult {
    a.require(super::PERMISSION)?;
    let mut c = s.db.acquire().await?;
    let site = crate::theme::site_id(&mut c).await?;
    if l.machine_name.is_empty() {
        l.machine_name = "preview".into();
    }
    super::check(&mut c, site, &l).await?;
    let status: Status = l.filters.status;
    let res = super::run(&mut c, site, &l, status, i64::from(l.per_page), 0).await?;
    Ok(Json(json!({
        "total": res.total,
        "columns": res.columns,
        "items": res.rows,
    }))
    .into_response())
}
