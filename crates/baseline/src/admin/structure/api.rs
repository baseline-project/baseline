//! JSON API for the structure changes the content API did not have: deleting content and
//! section types, one field at a time (add, update, delete, change kind, reorder, impact), and
//! reading and editing one redirect. Errors are `application/problem+json`. Every call needs
//! the `structure.change` permission ([`super::ApiEditor`]).
//!
//! | Method and path | What |
//! |---|---|
//! | `DELETE /api/v1/content-types/{name}` | delete a type no item uses (409 `in_use`) |
//! | `DELETE /api/v1/section-types/{name}` | delete a section type no page uses |
//! | `POST …/{name}/fields` | add a field |
//! | `PUT …/{name}/fields/{field}?confirm` | replace a field's settings; a new `kind` changes it (409 `confirm_needed` without `confirm=true` when values would be lost) |
//! | `DELETE …/{name}/fields/{field}?confirm` | delete a field (same confirm rule) |
//! | `GET …/{name}/fields/{field}/impact` | what deleting or re-kinding it would lose |
//! | `PUT …/{name}/field-order` | `{"names": [...]}`, every field once |
//! | `GET, PUT /api/v1/redirects/{id}` | one redirect; change it |
//!
//! `…` is `/api/v1/content-types` or `/api/v1/section-types`.

use super::ApiEditor;
use super::form::Query;
use crate::AppState;
use crate::content::Problem;
use crate::content::fields::{self, Owner};
use crate::content::redirects::{self, CreateInput};
use crate::content::schema::FieldDef;
use crate::content::types;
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

macro_rules! owner_routes {
    ($r:expr, $base:literal, $of:expr, $owner:literal, $field:literal) => {{
        let one = &[("name", $owner)][..];
        let both = &[("name", $owner), ("field", $field)][..];
        $r.add(
            Route {
                params: one,
                expect_status: 201,
                ..write(Method::Post, concat!($base, "/{name}/fields"), "{}")
            },
            post(
                |s: State<AppState>, a: ApiEditor, p: Path<String>, b: Json<FieldDef>| {
                    add_field($of, s, a, p, b)
                },
            ),
        )
        .add(
            Route {
                params: both,
                ..write(Method::Put, concat!($base, "/{name}/fields/{field}"), "{}")
            },
            put(
                |s: State<AppState>,
                 a: ApiEditor,
                 p: Path<(String, String)>,
                 q: Query,
                 b: Json<FieldDef>| { put_field($of, s, a, p, q, b) },
            ),
        )
        .add(
            Route {
                params: both,
                ..write(Method::Delete, concat!($base, "/{name}/fields/{field}"), "")
            },
            delete(
                |s: State<AppState>, a: ApiEditor, p: Path<(String, String)>, q: Query| {
                    delete_field($of, s, a, p, q)
                },
            ),
        )
        .add(
            Route {
                path: concat!($base, "/{name}/fields/{field}/impact"),
                params: both,
                ..API
            },
            get(|s: State<AppState>, a: ApiEditor, p: Path<(String, String)>| impact($of, s, a, p)),
        )
        .add(
            Route {
                params: one,
                ..write(
                    Method::Put,
                    concat!($base, "/{name}/field-order"),
                    r#"{"names":[]}"#,
                )
            },
            put(
                |s: State<AppState>, a: ApiEditor, p: Path<String>, b: Json<Order>| {
                    reorder($of, s, a, p, b)
                },
            ),
        )
    }};
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Of {
    Type,
    Section,
}

impl Of {
    fn owner(self, name: String) -> Owner {
        match self {
            Of::Type => Owner::ContentType(name),
            Of::Section => Owner::SectionType(name),
        }
    }
}

pub fn routes(r: Routes) -> Routes {
    let r = r
        .add(
            Route {
                params: &[("name", "page")],
                expect_status: 204,
                ..write(Method::Delete, "/api/v1/content-types/{name}", "")
            },
            delete(delete_content_type),
        )
        .add(
            Route {
                params: &[("name", "callout")],
                expect_status: 204,
                ..write(Method::Delete, "/api/v1/section-types/{name}", "")
            },
            delete(delete_section_type),
        )
        .add(
            Route {
                path: "/api/v1/redirects/{id}",
                params: &[("id", super::REDIRECT)],
                ..API
            },
            get(get_redirect),
        )
        .add(
            Route {
                params: &[("id", super::REDIRECT)],
                ..write(
                    Method::Put,
                    "/api/v1/redirects/{id}",
                    r#"{"from_path":"/about-us","to_path":"/about"}"#,
                )
            },
            put(put_redirect),
        );
    let r = owner_routes!(r, "/api/v1/content-types", Of::Type, "page", "summary");
    owner_routes!(
        r,
        "/api/v1/section-types",
        Of::Section,
        "callout",
        "heading"
    )
}

fn confirmed(q: &super::Form) -> bool {
    matches!(q.get("confirm"), "true" | "1" | "yes")
}

async fn delete_content_type(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(name): Path<String>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let purge = types::delete_content_type(&mut tx, a.id, &name).await?;
    tx.commit().await?;
    purge.send();
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn delete_section_type(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(name): Path<String>,
) -> ApiResult {
    super::shared_api(&s, a.id).await?;
    let mut tx = s.db.begin().await?;
    let purge = types::delete_section_type(&mut tx, a.id, &name).await?;
    tx.commit().await?;
    purge.send();
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn add_field(
    of: Of,
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(name): Path<String>,
    Json(f): Json<FieldDef>,
) -> ApiResult {
    if of == Of::Section {
        super::shared_api(&s, a.id).await?;
    }
    let mut tx = s.db.begin().await?;
    let (f, purge) = fields::add(&mut tx, a.id, &of.owner(name), f).await?;
    tx.commit().await?;
    purge.send();
    Ok((StatusCode::CREATED, Json(f)).into_response())
}

async fn put_field(
    of: Of,
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path((name, field)): Path<(String, String)>,
    Query(q): Query,
    Json(f): Json<FieldDef>,
) -> ApiResult {
    if of == Of::Section {
        super::shared_api(&s, a.id).await?;
    }
    let owner = of.owner(name);
    let mut tx = s.db.begin().await?;
    let def = fields::load(&mut tx, &owner).await?;
    let old = def
        .field(&field)
        .ok_or_else(|| Problem::not_found("Field"))?;
    let (saved, purge) = if old.kind.name() == f.kind.name() {
        fields::update(&mut tx, a.id, &owner, &field, f).await?
    } else {
        let (saved, _, purge) =
            fields::change_kind(&mut tx, a.id, &owner, &field, f, confirmed(&q)).await?;
        (saved, purge)
    };
    tx.commit().await?;
    purge.send();
    Ok(Json(saved).into_response())
}

async fn delete_field(
    of: Of,
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path((name, field)): Path<(String, String)>,
    Query(q): Query,
) -> ApiResult {
    if of == Of::Section {
        super::shared_api(&s, a.id).await?;
    }
    let mut tx = s.db.begin().await?;
    let (impact, purge) =
        fields::delete(&mut tx, a.id, &of.owner(name), &field, confirmed(&q)).await?;
    tx.commit().await?;
    purge.send();
    Ok(Json(json!({"deleted": impact})).into_response())
}

async fn impact(
    of: Of,
    State(s): State<AppState>,
    _a: ApiEditor,
    Path((name, field)): Path<(String, String)>,
) -> ApiResult {
    let mut c = s.db.acquire().await?;
    let i = fields::impact(&mut c, &of.owner(name), &field).await?;
    let summary = i.summary();
    Ok(Json(json!({"impact": i, "summary": summary})).into_response())
}

#[derive(Deserialize)]
struct Order {
    names: Vec<String>,
}

async fn reorder(
    of: Of,
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(name): Path<String>,
    Json(o): Json<Order>,
) -> ApiResult {
    if of == Of::Section {
        super::shared_api(&s, a.id).await?;
    }
    let owner = of.owner(name);
    let mut tx = s.db.begin().await?;
    let purge = fields::reorder(&mut tx, a.id, &owner, &o.names).await?;
    let def = fields::load(&mut tx, &owner).await?;
    tx.commit().await?;
    purge.send();
    Ok(Json(json!({"fields": def.fields()})).into_response())
}

async fn get_redirect(State(s): State<AppState>, _a: ApiEditor, Path(id): Path<Uuid>) -> ApiResult {
    let mut c = s.db.acquire().await?;
    crate::admin::content::redirect_on_this_site(&mut *c, id).await?;
    Ok(Json(redirects::get(&mut c, id).await?).into_response())
}

async fn put_redirect(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(id): Path<Uuid>,
    Json(input): Json<CreateInput>,
) -> ApiResult {
    crate::admin::content::redirect_on_this_site(&s.db, id).await?;
    Ok(Json(redirects::update(&s.db, &a, id, input).await?).into_response())
}
