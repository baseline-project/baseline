//! JSON API for workflows (S17, S18), over `content::workflows`. Errors are
//! `application/problem+json`. Every call needs `structure.change` ([`super::ApiEditor`]).
//! Moving content through a workflow is `POST /api/v1/content/{id}/transitions`.
//!
//! | Method and path | What |
//! |---|---|
//! | `GET /api/v1/workflows` | every workflow: states, moves and the content types using it |
//! | `POST /api/v1/workflows` | `{"name", "copy_of"?}`: a new one, a copy of `copy_of` or the built-in one |
//! | `GET /api/v1/workflows/{id}` | one |
//! | `PUT /api/v1/workflows/{id}` | `{"name"?, "states"?, "transitions"?}`: rename, replace states and moves |
//! | `DELETE /api/v1/workflows/{id}` | delete one no content type uses (409 `in_use`, `built_in`) |
//! | `PUT /api/v1/content-types/{name}/workflow` | `{"workflow": id}`: the workflow a type uses |

use super::ApiEditor;
use crate::AppState;
use crate::content::Problem;
use crate::content::workflows::{self, CreateInput, WorkflowInput};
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

/// The built-in workflow, for the route check's sample requests.
pub(super) const SAMPLE: &str = "01938a00-0000-7000-8000-0000000f0001";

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
    let one = &[("id", SAMPLE)][..];
    r.add(
        Route {
            path: "/api/v1/workflows",
            ..API
        },
        get(list),
    )
    .add(
        Route {
            expect_status: 201,
            ..write(
                Method::Post,
                "/api/v1/workflows",
                r#"{"name":"Route check"}"#,
            )
        },
        post(create),
    )
    .add(
        Route {
            path: "/api/v1/workflows/{id}",
            params: one,
            ..API
        },
        get(one_workflow),
    )
    .add(
        Route {
            params: one,
            ..write(Method::Put, "/api/v1/workflows/{id}", "{}")
        },
        put(update),
    )
    .add(
        Route {
            params: one,
            // The sample is the built-in workflow, which cannot be deleted.
            expect_status: 409,
            ..write(Method::Delete, "/api/v1/workflows/{id}", "")
        },
        delete(remove),
    )
    .add(
        Route {
            params: &[("name", "page")],
            ..write(
                Method::Put,
                "/api/v1/content-types/{name}/workflow",
                r#"{"workflow":"01938a00-0000-7000-8000-0000000f0001"}"#,
            )
        },
        put(set_type),
    )
}

async fn list(State(s): State<AppState>, ApiEditor(_): ApiEditor) -> ApiResult {
    let mut c = s.db.acquire().await?;
    let all = workflows::list(&mut c).await?;
    Ok(Json(json!({ "workflows": all })).into_response())
}

async fn create(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Json(input): Json<CreateInput>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let w = workflows::create(&mut tx, &a, input).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(w)).into_response())
}

async fn one_workflow(
    State(s): State<AppState>,
    ApiEditor(_): ApiEditor,
    Path(id): Path<Uuid>,
) -> ApiResult {
    let mut c = s.db.acquire().await?;
    Ok(Json(workflows::get(&mut c, id).await?).into_response())
}

async fn update(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(id): Path<Uuid>,
    Json(input): Json<WorkflowInput>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let w = workflows::update(&mut tx, &a, id, input).await?;
    tx.commit().await?;
    Ok(Json(w).into_response())
}

async fn remove(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(id): Path<Uuid>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    workflows::delete(&mut tx, &a, id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Deserialize)]
struct TypeWorkflow {
    workflow: Uuid,
}

async fn set_type(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(name): Path<String>,
    Json(input): Json<TypeWorkflow>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    workflows::set_type_workflow(&mut tx, &a, &name, input.workflow).await?;
    let w = workflows::get(&mut tx, input.workflow).await?;
    tx.commit().await?;
    Ok(
        Json(json!({ "content_type": name, "workflow": { "id": w.id, "name": w.name } }))
            .into_response(),
    )
}
