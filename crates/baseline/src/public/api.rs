//! The read-only content API, `/api/public/v1/…`: published pages only, GET and HEAD, no
//! sign-in and no cookies. JSON; errors are `application/problem+json`.
//!
//! | Path | What |
//! |---|---|
//! | `GET /api/public/v1/pages?cursor&limit` | published pages by address: path, title, type, summary, published at |
//! | `GET /api/public/v1/page?path=/about` | one page: those, plus its main content as HTML and as text |
//! | `GET /api/public/v1/sections?path=/about` | a page's sections, each as drawn |
//! | `GET /api/public/v1/media?cursor&limit` | files shown on published pages |
//! | `GET /api/public/v1/search?q&type&page` | the site search: 20 results a page, each with its type and date; `type` keeps one content type, or `document`: files on published pages, by title |
//!
//! `limit` is 1 to 50 (default 20). Every route is held to the API's rate per address, and
//! search to the search rate as well (`limits`). Each takes one of the database connections
//! the API shares with MCP and the site search (`limits::Shared`).
use super::limits::{self, Limits};
use super::read;
use crate::AppState;
use crate::content::Problem;
use crate::manifest::{Kind, Route, Routes};
use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::from_fn_with_state;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::Deserialize;
use serde_json::json;

/// The API's path prefix.
pub const PREFIX: &str = "/api/public/v1";

const API: Route = Route {
    kind: Kind::Json,
    templates: &[],
    ..Route::GET
};

pub fn routes(r: Routes, limits: &Limits) -> Routes {
    let api = || from_fn_with_state(limits.api.clone(), limits::rate);
    let shared = || from_fn_with_state(limits.shared.clone(), limits::share);
    r.add(
        Route {
            path: "/api/public/v1/pages",
            ..API
        },
        get(pages).layer(shared()).layer(api()),
    )
    .add(
        Route {
            path: "/api/public/v1/page",
            query: "path=/about",
            ..API
        },
        get(page).layer(shared()).layer(api()),
    )
    .add(
        Route {
            path: "/api/public/v1/sections",
            query: "path=/about",
            ..API
        },
        get(sections).layer(shared()).layer(api()),
    )
    .add(
        Route {
            path: "/api/public/v1/media",
            ..API
        },
        get(media).layer(shared()).layer(api()),
    )
    .add(
        Route {
            path: "/api/public/v1/search",
            query: "q=permit",
            ..API
        },
        get(search)
            .layer(shared())
            .layer(axum::middleware::from_fn(limits::cap_query))
            .layer(from_fn_with_state(limits.search.clone(), limits::rate))
            .layer(api()),
    )
}

fn ok(v: serde_json::Value) -> Response {
    let mut r = Json(v).into_response();
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=60"),
    );
    r
}

fn bad(detail: &str) -> Problem {
    Problem::new(StatusCode::BAD_REQUEST, "bad_request", "Bad request").detail(detail)
}

#[derive(Deserialize, Default)]
pub struct ListQ {
    cursor: Option<String>,
    limit: Option<i64>,
}

#[derive(Deserialize, Default)]
pub struct PathQ {
    path: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct SearchQ {
    #[serde(default)]
    q: String,
    page: Option<i64>,
    #[serde(rename = "type")]
    type_name: Option<String>,
}

fn path_of(q: &PathQ) -> Result<&str, Problem> {
    let p = q.path.as_deref().unwrap_or("").trim();
    if p.is_empty() || !p.starts_with('/') || p.len() > 2048 {
        return Err(bad("Give the page's address as path, starting with /."));
    }
    Ok(p)
}

async fn pages(State(s): State<AppState>, Query(q): Query<ListQ>) -> Result<Response, Problem> {
    let cursor = q.cursor.as_deref().filter(|c| c.len() <= 2048);
    Ok(ok(json!(read::pages(&s.db, cursor, q.limit).await?)))
}

async fn page(State(s): State<AppState>, Query(q): Query<PathQ>) -> Result<Response, Problem> {
    match read::page(&s.db, path_of(&q)?).await? {
        Some(p) => Ok(ok(json!(p))),
        None => Err(Problem::not_found("Page")),
    }
}

async fn sections(State(s): State<AppState>, Query(q): Query<PathQ>) -> Result<Response, Problem> {
    match read::sections(&s.db, path_of(&q)?).await? {
        Some(list) => Ok(ok(json!({ "items": list }))),
        None => Err(Problem::not_found("Page")),
    }
}

async fn media(State(s): State<AppState>, Query(q): Query<ListQ>) -> Result<Response, Problem> {
    let cursor = match q.cursor.as_deref() {
        None | Some("") => None,
        Some(c) => Some(uuid::Uuid::parse_str(c).map_err(|_| bad("cursor is not one we gave"))?),
    };
    Ok(ok(json!(read::media(&s.db, cursor, q.limit).await?)))
}

async fn search(State(s): State<AppState>, Query(q): Query<SearchQ>) -> Result<Response, Problem> {
    let page = q.page.unwrap_or(1);
    let found = read::search(&s.db, &q.q, q.type_name.as_deref(), page).await;
    let (items, total) = found.map_err(|e| {
        tracing::warn!(error = %e, "public: API search failed");
        Problem::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "search_failed",
            "Search failed",
        )
    })?;
    Ok(ok(
        json!({ "items": items, "total": total, "page": page.clamp(1, 50) }),
    ))
}
