//! JSON API for the Drupal import. Every call needs `settings.change`.
//!
//! | Method and path | What |
//! |---|---|
//! | `GET /api/v1/import` | the source (no secret), the newest run and the newest finished plan |
//! | `POST /api/v1/import/source` | `{url, username?, password?, token?, keep?}`: set the source and start a plan |
//! | `POST /api/v1/import/plan` | `{password?, token?}`: make the plan again |
//! | `POST /api/v1/import/run` | `{password?, token?}`: import (or import again: changed things are updated) |
//!
//! The sign-in is kept (encrypted) only with `keep: true`. Otherwise it is wiped when the plan
//! it started ends, and `plan` and `run` need the `password` (or `token`) again: without it
//! they answer 422 with an error on that field.
//! | `POST /api/v1/import/cancel` | stop the running plan or import after its current page |
//! | `GET /api/v1/import/runs/{id}/problems?page=` | what could not be brought across, 50 a page |

use super::{PERMISSION, SourceInput};
use crate::AppState;
use crate::auth::permissions::SETTINGS_CHANGE;
use crate::content::{Actor, Problem};
use crate::manifest::{Auth, Body, Kind, Method, Route, Routes};
use crate::mcp::registry::{Effect, Op, integer, obj, string, uuid};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

type ApiResult = Result<Response, Problem>;

const API: Route = Route {
    auth: Auth::Editor,
    kind: Kind::Json,
    ..Route::GET
};

/// A write: sent once by the route check, never by the load test (it would start an import).
const fn write(path: &'static str, data: &'static str, expect: u16) -> Route {
    Route {
        method: Method::Post,
        path,
        body: Some(Body {
            content_type: "application/json",
            data,
        }),
        load_test: false,
        expect_status: expect,
        ..API
    }
}

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/api/v1/import",
            ..API
        },
        crate::extensions::builtin::import_gate(get(status)),
    )
    .add(
        write("/api/v1/import/source", "{}", 422),
        crate::extensions::builtin::import_gate(post(source)),
    )
    .add(
        write("/api/v1/import/plan", "{}", 409),
        crate::extensions::builtin::import_gate(post(plan)),
    )
    .add(
        write("/api/v1/import/run", "{}", 409),
        crate::extensions::builtin::import_gate(post(run)),
    )
    .add(
        write("/api/v1/import/cancel", "{}", 200),
        crate::extensions::builtin::import_gate(post(cancel)),
    )
    .add(
        Route {
            path: "/api/v1/import/runs/{id}/problems",
            params: &[("id", "01938a00-0000-7000-8000-0000000000ff")],
            ..API
        },
        crate::extensions::builtin::import_gate(get(problems)),
    )
}

async fn status(State(s): State<AppState>, actor: Actor) -> ApiResult {
    Ok(Json(super::status(&s.db, &actor).await?).into_response())
}

async fn source(
    State(s): State<AppState>,
    actor: Actor,
    Json(input): Json<SourceInput>,
) -> ApiResult {
    let secrets = s.auth.secrets().ok();
    let (source, run) = super::save_source(&s.db, &actor, secrets, input).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"source": source, "run": run})),
    )
        .into_response())
}

/// The sign-in for a source whose sign-in was not kept.
#[derive(Deserialize, Default)]
struct SignIn {
    #[serde(default)]
    password: String,
    #[serde(default)]
    token: String,
}

fn sign_in(body: &[u8]) -> String {
    let s: SignIn = serde_json::from_slice(body).unwrap_or_default();
    if s.token.trim().is_empty() {
        s.password
    } else {
        s.token.trim().to_owned()
    }
}

async fn plan(State(s): State<AppState>, actor: Actor, body: axum::body::Bytes) -> ApiResult {
    let secrets = s.auth.secrets().ok();
    let run = super::start_signed_in(&s.db, &actor, secrets, "plan", &sign_in(&body)).await?;
    Ok((StatusCode::ACCEPTED, Json(run)).into_response())
}

async fn run(State(s): State<AppState>, actor: Actor, body: axum::body::Bytes) -> ApiResult {
    let secrets = s.auth.secrets().ok();
    let run = super::start_signed_in(&s.db, &actor, secrets, "import", &sign_in(&body)).await?;
    Ok((StatusCode::ACCEPTED, Json(run)).into_response())
}

async fn cancel(State(s): State<AppState>, actor: Actor) -> ApiResult {
    let stopped = super::cancel(&s.db, &actor).await?;
    Ok(Json(json!({"cancelled": stopped})).into_response())
}

#[derive(Deserialize)]
struct PageQ {
    #[serde(default)]
    page: Option<i64>,
    /// One kind only (`links`, `table`, `alt`, …).
    #[serde(default)]
    kind: Option<String>,
}

async fn problems(
    State(s): State<AppState>,
    actor: Actor,
    Path(id): Path<Uuid>,
    Query(q): Query<PageQ>,
) -> ApiResult {
    let page = q.page.unwrap_or(1).max(1);
    let (items, total) = super::problems(&s.db, &actor, id, q.kind.as_deref(), page, 50).await?;
    Ok(Json(json!({"items": items, "total": total, "page": page})).into_response())
}

/// Operations for agents (`crate::mcp::registry`).
pub const OPS: &[Op] = &[
    Op {
        name: "import.status",
        title: "See the Drupal import",
        description: "The Drupal site being imported from, the newest plan or import (status, progress, counts, the mapping) and the newest finished plan.",
        path: "/api/v1/import",
        permission: Some(PERMISSION),
        ..Op::GET
    },
    Op {
        name: "import.source",
        title: "Set the Drupal site to import from",
        description: "Saves the Drupal site's address (its core JSON:API module must be on) and starts a read-only plan. Optionally a Drupal account (username and password) or an OAuth token, so field settings and email addresses can be read. They are kept (encrypted) for importing again only with keep: true; otherwise they are used for this plan and wiped, and import.plan and import.run ask for them again.",
        path: "/api/v1/import/source",
        permission: Some(SETTINGS_CHANGE),
        input: || {
            obj(
                json!({
                    "url": string("The Drupal site's address, e.g. https://old.portalder.gov"),
                    "username": string("A Drupal account to read as (optional)"),
                    "password": string("Its password"),
                    "token": string("Or an OAuth access token"),
                    "keep": {"type": "boolean", "description": "Keep this sign-in for importing again (stored encrypted). Default false: you sign in again each time."},
                }),
                &["url"],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "import.plan",
        title: "Plan the Drupal import",
        description: "Reads the Drupal site again and works out what would be made and what cannot be brought across. Writes nothing but the plan. When the source signs in and its sign-in was not kept, send the password (or token) again.",
        path: "/api/v1/import/plan",
        permission: Some(SETTINGS_CHANGE),
        input: || {
            obj(
                json!({
                    "password": string("The Drupal password, when the sign-in was not kept"),
                    "token": string("Or the access token, when it was not kept"),
                }),
                &[],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "import.run",
        title: "Import from Drupal",
        description: "Starts the import in the background: types, people, terms, media, pages, menus and redirects. Running it again updates what changed in Drupal and makes no copies. When the source signs in and its sign-in was not kept, send the password (or token) again.",
        path: "/api/v1/import/run",
        permission: Some(SETTINGS_CHANGE),
        input: || {
            obj(
                json!({
                    "password": string("The Drupal password, when the sign-in was not kept"),
                    "token": string("Or the access token, when it was not kept"),
                }),
                &[],
            )
        },
        ..Op::write(Effect::Admin, "create")
    },
    Op {
        name: "import.cancel",
        title: "Stop the Drupal import",
        description: "Stops the running plan or import after the page it is on. What was written stays.",
        path: "/api/v1/import/cancel",
        permission: Some(SETTINGS_CHANGE),
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "import.problems",
        title: "List import problems",
        description: "What a plan or import could not bring across, or changed on the way, in plain words, 50 a page.",
        path: "/api/v1/import/runs/{id}/problems",
        permission: Some(PERMISSION),
        input: || {
            obj(
                json!({"id": uuid("The run"), "page": integer("Page, from 1"),
                       "kind": string("Only this kind: field, links, table, embed, alt, people, …")}),
                &["id"],
            )
        },
        ..Op::GET
    },
];
