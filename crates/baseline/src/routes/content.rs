//! Content JSON API, `/api/v1/...`. Errors are `application/problem+json` (see
//! `content::error`). Every call needs an [`Actor`]; see `content::actor` for the placeholder.
//!
//! | Method and path | What |
//! |---|---|
//! | `GET, POST /api/v1/content-types` | list (with item counts), create |
//! | `GET, PUT /api/v1/content-types/{name}` | one, replace |
//! | `GET, POST /api/v1/section-types` | list, create |
//! | `GET, PUT /api/v1/section-types/{name}` | one, replace |
//! | `GET /api/v1/content?status&type&author&updated_since&cursor&limit` | list, newest change first |
//! | `GET /api/v1/content/counts` | counts per status, plus `all` and `trash` |
//! | `POST /api/v1/content` | create (revision 1, draft) |
//! | `GET /api/v1/content/{id}` | the item with its latest revision |
//! | `PUT /api/v1/content/{id}/draft` | save a new revision |
//! | `GET /api/v1/content/{id}/revisions` | revisions, newest first |
//! | `GET /api/v1/content/{id}/revisions/{n}` | one revision |
//! | `POST /api/v1/content/{id}/revisions/{n}/restore` | copy revision n as the newest |
//! | `GET /api/v1/content/{id}/compare?from&to` | structured diff of two revisions, and of the page's settings since its last publish |
//! | `POST /api/v1/content/{id}/transitions` | `{"action": "publish"}` etc.; `unpublish` also takes down a live page with a newer draft, which stays |
//! | `PUT /api/v1/content/{id}/path` | change the address (makes a redirect); `content.publish` on a live page |
//! | `PATCH /api/v1/content/{id}/settings` | "Unpublish on", title for search, sharing image (`content::page`); `content.publish` on a live page |
//! | `POST /api/v1/content/move` | move pages under another address (`content::page`); `content.publish` for the live ones |
//! | `POST /api/v1/content/{id}/trash`, `.../untrash` | to and from the trash; `content.publish` for a live page |
//! | `DELETE /api/v1/content/{id}` | delete a trashed item for good |
//! | `GET /api/v1/trash` | the trash |
//! | `GET, POST /api/v1/content/{id}/suggestions` | suggestions on an item |
//! | `POST /api/v1/suggestions/{id}/accept`, `.../dismiss` | decide |
//! | `GET, POST /api/v1/redirects?to&after&limit`, `DELETE /api/v1/redirects/{id}` | redirects; `structure.change` to add or remove one |
//! | `GET /api/v1/redirects/conflicts` | addresses that clash |
//! | `GET /`, `GET /{*path}` | the public site, from the rendered-page store |
//!
//! Sample ids come from the reference seed (`baseline-loadtest id <kind> <n>`); the content
//! seeder makes item 0 the published page `/about`. Writes are left out of the load test
//! (`load_test: false`) because repeating them would change the reference site.

use crate::AppState;
use crate::content::{
    Actor, Problem, items, redirects, render,
    schema::{ContentType, SectionType},
    suggestions, types,
};
use crate::manifest::{Auth, Body, Kind, Method, Route, Routes};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post, put},
};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

type ApiResult<T = Response> = Result<T, Problem>;

/// `baseline-loadtest id content 0`: the seeded, published `/about` page.
const ITEM: (&str, &str) = ("id", "1d9dc733-42e5-82ce-b02b-28714b1d0889");
/// `baseline-loadtest id suggestion 0`
const SUGGESTION: (&str, &str) = ("id", "9460f5bb-8585-8033-bd63-14de401dccd1");
/// `baseline-loadtest id redirect 0`
const REDIRECT: (&str, &str) = ("id", "f1e1d608-fcf3-8d08-90cc-ae4f69518730");

const API: Route = Route {
    auth: Auth::Editor,
    kind: Kind::Json,
    ..Route::GET
};
const JSON_BODY: &str = "application/json";

/// A write: sent once by the route check, never by the load test.
const fn write(method: Method, path: &'static str, data: &'static str) -> Route {
    Route {
        method,
        path,
        body: Some(Body {
            content_type: JSON_BODY,
            data,
        }),
        load_test: false, // writes would change the reference site on every run
        expect_status: 200,
        ..API
    }
}

/// Content types and section types are the Structure screens' to change.
const STRUCTURE_CHANGE: &str = crate::permissions::STRUCTURE_CHANGE;

pub fn routes(r: Routes) -> Routes {
    let item = &[ITEM][..];
    r.add(
        Route {
            path: "/",
            templates: &["crates/baseline/templates/theme/default/page.html"],
            ..Route::GET
        },
        get(render::serve),
    )
    .add(
        Route {
            path: "/{*path}",
            params: &[("path", "about")],
            templates: &["crates/baseline/templates/theme/default/page.html"],
            ..Route::GET
        },
        get(render::serve),
    )
    .drawn_on_request()
    .add(
        Route {
            path: "/api/v1/content-types",
            ..API
        },
        get(list_content_types),
    )
    .add(
        Route {
            expect_status: 201,
            ..write(Method::Post, "/api/v1/content-types", "{}")
        },
        post(create_content_type),
    )
    .add(
        Route {
            path: "/api/v1/content-types/{name}",
            params: &[("name", "page")],
            ..API
        },
        get(get_content_type),
    )
    .add(
        Route {
            params: &[("name", "page")],
            ..write(Method::Put, "/api/v1/content-types/{name}", "{}")
        },
        put(put_content_type),
    )
    .add(
        Route {
            path: "/api/v1/section-types",
            ..API
        },
        get(list_section_types),
    )
    .add(
        Route {
            expect_status: 201,
            ..write(Method::Post, "/api/v1/section-types", "{}")
        },
        post(create_section_type),
    )
    .add(
        Route {
            path: "/api/v1/section-types/{name}",
            params: &[("name", "text")],
            ..API
        },
        get(get_section_type),
    )
    .add(
        Route {
            params: &[("name", "text")],
            ..write(Method::Put, "/api/v1/section-types/{name}", "{}")
        },
        put(put_section_type),
    )
    .add(
        Route {
            path: "/api/v1/content",
            ..API
        },
        get(list_content),
    )
    .add(
        Route {
            expect_status: 201,
            ..write(Method::Post, "/api/v1/content", "{}")
        },
        post(create_content),
    )
    .add(
        Route {
            path: "/api/v1/content/counts",
            ..API
        },
        get(content_counts),
    )
    .add(
        Route {
            path: "/api/v1/content/{id}",
            params: item,
            ..API
        },
        get(get_content),
    )
    .add(
        Route {
            params: item,
            body: None,
            expect_status: 204,
            ..write(Method::Delete, "/api/v1/content/{id}", "")
        },
        delete(delete_content),
    )
    .add(
        Route {
            params: item,
            ..write(Method::Put, "/api/v1/content/{id}/draft", "{}")
        },
        put(save_draft),
    )
    .add(
        Route {
            path: "/api/v1/content/{id}/revisions",
            params: item,
            ..API
        },
        get(list_revisions),
    )
    .add(
        Route {
            path: "/api/v1/content/{id}/revisions/{n}",
            params: &[ITEM, ("n", "1")],
            ..API
        },
        get(get_revision),
    )
    .add(
        Route {
            params: &[ITEM, ("n", "1")],
            ..write(
                Method::Post,
                "/api/v1/content/{id}/revisions/{n}/restore",
                "",
            )
        },
        post(restore_revision),
    )
    .add(
        Route {
            path: "/api/v1/content/{id}/compare",
            params: item,
            query: "from=1&to=2",
            ..API
        },
        get(compare),
    )
    .add(
        Route {
            params: item,
            ..write(
                Method::Post,
                "/api/v1/content/{id}/transitions",
                r#"{"action":"submit"}"#,
            )
        },
        post(transition),
    )
    .add(
        Route {
            params: item,
            ..write(
                Method::Put,
                "/api/v1/content/{id}/path",
                r#"{"path":"/about"}"#,
            )
        },
        put(set_path),
    )
    .add(
        Route {
            params: item,
            ..write(
                Method::Patch,
                "/api/v1/content/{id}/settings",
                r#"{"search_title":""}"#,
            )
        },
        patch(page_settings),
    )
    .add(
        Route {
            expect_status: 422,
            ..write(
                Method::Post,
                "/api/v1/content/move",
                r#"{"ids":[],"parent":"/about"}"#,
            )
        },
        post(move_pages),
    )
    .add(
        Route {
            params: item,
            ..write(Method::Post, "/api/v1/content/{id}/trash", "")
        },
        post(trash),
    )
    .add(
        Route {
            params: item,
            ..write(Method::Post, "/api/v1/content/{id}/untrash", "")
        },
        post(untrash),
    )
    .add(
        Route {
            path: "/api/v1/trash",
            ..API
        },
        get(trash_list),
    )
    .add(
        Route {
            path: "/api/v1/content/{id}/suggestions",
            params: item,
            ..API
        },
        get(list_suggestions),
    )
    .add(
        Route {
            params: item,
            expect_status: 201,
            ..write(Method::Post, "/api/v1/content/{id}/suggestions", "{}")
        },
        post(create_suggestion),
    )
    .add(
        Route {
            params: &[SUGGESTION],
            ..write(Method::Post, "/api/v1/suggestions/{id}/accept", "")
        },
        post(accept_suggestion),
    )
    .add(
        Route {
            params: &[SUGGESTION],
            ..write(
                Method::Post,
                "/api/v1/suggestions/{id}/dismiss",
                r#"{"reason":"Not needed"}"#,
            )
        },
        post(dismiss_suggestion),
    )
    .add(
        Route {
            path: "/api/v1/redirects",
            ..API
        },
        get(list_redirects),
    )
    .add(
        Route {
            expect_status: 201,
            ..write(Method::Post, "/api/v1/redirects", "{}")
        },
        post(create_redirect),
    )
    .add(
        Route {
            path: "/api/v1/redirects/conflicts",
            ..API
        },
        get(redirect_conflicts),
    )
    .add(
        Route {
            params: &[REDIRECT],
            body: None,
            expect_status: 204,
            ..write(Method::Delete, "/api/v1/redirects/{id}", "")
        },
        delete(delete_redirect),
    )
}

fn created<T: serde::Serialize>(v: T) -> Response {
    (StatusCode::CREATED, Json(v)).into_response()
}

// --- Content types ------------------------------------------------------------------------

async fn list_content_types(State(s): State<AppState>, _a: Actor) -> ApiResult {
    let mut c = s.db.acquire().await?;
    Ok(Json(json!({"items": types::content_types(&mut c).await?})).into_response())
}

async fn get_content_type(
    State(s): State<AppState>,
    _a: Actor,
    Path(name): Path<String>,
) -> ApiResult {
    let mut c = s.db.acquire().await?;
    let t = types::content_type(&mut c, &name)
        .await?
        .ok_or_else(|| Problem::not_found("Content type"))?;
    Ok(Json(t).into_response())
}

async fn create_content_type(
    State(s): State<AppState>,
    a: Actor,
    Json(t): Json<ContentType>,
) -> ApiResult {
    a.require(STRUCTURE_CHANGE)?;
    let mut tx = s.db.begin().await?;
    let (t, purge) = types::save_content_type(&mut tx, a.id, t, false).await?;
    tx.commit().await?;
    purge.send();
    Ok(created(t))
}

async fn put_content_type(
    State(s): State<AppState>,
    a: Actor,
    Path(name): Path<String>,
    Json(t): Json<ContentType>,
) -> ApiResult {
    if t.machine_name != name {
        return Err(Problem::bad_request(
            "The machine name in the body must match the address.",
        ));
    }
    a.require(STRUCTURE_CHANGE)?;
    let mut tx = s.db.begin().await?;
    let (t, purge) = types::save_content_type(&mut tx, a.id, t, true).await?;
    tx.commit().await?;
    purge.send();
    Ok(Json(t).into_response())
}

// --- Section types ------------------------------------------------------------------------

async fn list_section_types(State(s): State<AppState>, _a: Actor) -> ApiResult {
    let mut c = s.db.acquire().await?;
    let mut all: Vec<SectionType> = types::section_types(&mut c).await?.into_values().collect();
    all.sort_by(|a, b| a.label.cmp(&b.label));
    Ok(Json(json!({"items": all})).into_response())
}

async fn get_section_type(
    State(s): State<AppState>,
    _a: Actor,
    Path(name): Path<String>,
) -> ApiResult {
    let mut c = s.db.acquire().await?;
    let t = types::section_types(&mut c)
        .await?
        .remove(&name)
        .ok_or_else(|| Problem::not_found("Section type"))?;
    Ok(Json(t).into_response())
}

/// Section types are every site's: with several sites only an install administrator changes
/// them (`crate::sites::may_change_shared`).
async fn may_change_shared(s: &AppState, a: &Actor) -> ApiResult<()> {
    a.require(STRUCTURE_CHANGE)?;
    if crate::sites::may_change_shared(&s.db, a.id).await? {
        Ok(())
    } else {
        Err(Problem::new(
            StatusCode::FORBIDDEN,
            "install_admin_only",
            "This is shared by every site. Only an install administrator can change it.",
        ))
    }
}

async fn create_section_type(
    State(s): State<AppState>,
    a: Actor,
    Json(t): Json<SectionType>,
) -> ApiResult {
    may_change_shared(&s, &a).await?;
    let mut tx = s.db.begin().await?;
    let (t, purge) = types::save_section_type(&mut tx, a.id, t, false).await?;
    tx.commit().await?;
    purge.send();
    Ok(created(t))
}

async fn put_section_type(
    State(s): State<AppState>,
    a: Actor,
    Path(name): Path<String>,
    Json(t): Json<SectionType>,
) -> ApiResult {
    if t.machine_name != name {
        return Err(Problem::bad_request(
            "The machine name in the body must match the address.",
        ));
    }
    may_change_shared(&s, &a).await?;
    let mut tx = s.db.begin().await?;
    let (t, purge) = types::save_section_type(&mut tx, a.id, t, true).await?;
    tx.commit().await?;
    purge.send();
    Ok(Json(t).into_response())
}

// --- Items --------------------------------------------------------------------------------

async fn list_content(
    State(s): State<AppState>,
    a: Actor,
    Query(q): Query<items::ListQuery>,
) -> ApiResult {
    Ok(Json(items::list(&s.db, &a, &q).await?).into_response())
}

async fn content_counts(State(s): State<AppState>, a: Actor) -> ApiResult {
    Ok(Json(items::counts(&s.db, &a).await?).into_response())
}

async fn create_content(
    State(s): State<AppState>,
    a: Actor,
    Json(input): Json<items::CreateInput>,
) -> ApiResult {
    Ok(created(items::create(&s.db, &a, input).await?))
}

async fn get_content(State(s): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> ApiResult {
    let mut c = s.db.acquire().await?;
    Ok(Json(items::get(&mut c, &a, id).await?).into_response())
}

async fn save_draft(
    State(s): State<AppState>,
    a: Actor,
    Path(id): Path<Uuid>,
    Json(input): Json<items::SaveInput>,
) -> ApiResult {
    Ok(Json(items::save_draft(&s.db, &a, id, input).await?).into_response())
}

async fn list_revisions(State(s): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> ApiResult {
    Ok(Json(json!({"items": items::revisions(&s.db, &a, id).await?})).into_response())
}

async fn get_revision(
    State(s): State<AppState>,
    a: Actor,
    Path((id, n)): Path<(Uuid, i32)>,
) -> ApiResult {
    let mut c = s.db.acquire().await?;
    Ok(Json(items::revision(&mut c, &a, id, n).await?).into_response())
}

async fn restore_revision(
    State(s): State<AppState>,
    a: Actor,
    Path((id, n)): Path<(Uuid, i32)>,
) -> ApiResult {
    Ok(Json(items::restore(&s.db, &a, id, n).await?).into_response())
}

#[derive(Deserialize)]
struct CompareQuery {
    from: i32,
    to: i32,
}

async fn compare(
    State(s): State<AppState>,
    a: Actor,
    Path(id): Path<Uuid>,
    Query(q): Query<CompareQuery>,
) -> ApiResult {
    Ok(Json(items::compare(&s.db, &a, id, q.from, q.to).await?).into_response())
}

async fn transition(
    State(s): State<AppState>,
    a: Actor,
    Path(id): Path<Uuid>,
    Json(input): Json<items::TransitionInput>,
) -> ApiResult {
    let (v, purge) = items::transition(&s.db, &a, id, input).await?;
    purge.send();
    Ok(Json(v).into_response())
}

#[derive(Deserialize)]
struct PathInput {
    path: String,
}

async fn set_path(
    State(s): State<AppState>,
    a: Actor,
    Path(id): Path<Uuid>,
    Json(input): Json<PathInput>,
) -> ApiResult {
    let (v, purge) = items::set_path(&s.db, &a, id, &input.path).await?;
    purge.send();
    Ok(Json(v).into_response())
}

async fn page_settings(
    State(s): State<AppState>,
    a: Actor,
    Path(id): Path<Uuid>,
    Json(input): Json<crate::content::page::SettingsInput>,
) -> ApiResult {
    let (v, purge) = crate::content::page::update(&s.db, &a, id, input).await?;
    purge.send();
    Ok(Json(v).into_response())
}

#[derive(Deserialize)]
struct MoveInput {
    #[serde(default)]
    ids: Vec<Uuid>,
    #[serde(default)]
    parent: String,
}

async fn move_pages(
    State(s): State<AppState>,
    a: Actor,
    Json(input): Json<MoveInput>,
) -> ApiResult {
    let moved = crate::content::page::move_items(&s.db, &a, &input.ids, &input.parent).await?;
    Ok(Json(json!({ "items": moved })).into_response())
}

async fn trash(State(s): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> ApiResult {
    let (v, purge) = items::trash(&s.db, &a, id).await?;
    purge.send();
    Ok(Json(v).into_response())
}

async fn untrash(State(s): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> ApiResult {
    let (v, purge) = items::untrash(&s.db, &a, id).await?;
    purge.send();
    Ok(Json(v).into_response())
}

async fn delete_content(State(s): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> ApiResult {
    items::delete_for_good(&s.db, &a, id).await?.send();
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn trash_list(State(s): State<AppState>, a: Actor) -> ApiResult {
    Ok(Json(json!({"items": items::trash_list(&s.db, &a).await?})).into_response())
}

// --- Suggestions --------------------------------------------------------------------------

#[derive(Deserialize)]
struct SuggestionQuery {
    status: Option<String>,
}

async fn list_suggestions(
    State(s): State<AppState>,
    a: Actor,
    Path(id): Path<Uuid>,
    Query(q): Query<SuggestionQuery>,
) -> ApiResult {
    let items = suggestions::list(&s.db, &a, id, q.status.as_deref()).await?;
    Ok(Json(json!({"items": items})).into_response())
}

async fn create_suggestion(
    State(s): State<AppState>,
    a: Actor,
    Path(id): Path<Uuid>,
    Json(input): Json<suggestions::SuggestInput>,
) -> ApiResult {
    Ok(created(suggestions::create(&s.db, &a, id, input).await?))
}

async fn accept_suggestion(State(s): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> ApiResult {
    let (sug, item) = suggestions::accept(&s.db, &a, id).await?;
    Ok(Json(json!({"suggestion": sug, "item": item})).into_response())
}

async fn dismiss_suggestion(
    State(s): State<AppState>,
    a: Actor,
    Path(id): Path<Uuid>,
    Json(input): Json<suggestions::DismissInput>,
) -> ApiResult {
    Ok(Json(suggestions::dismiss(&s.db, &a, id, input).await?).into_response())
}

// --- Redirects ----------------------------------------------------------------------------

async fn list_redirects(
    State(s): State<AppState>,
    a: Actor,
    Query(q): Query<redirects::ListQuery>,
) -> ApiResult {
    Ok(Json(redirects::list(&s.db, &a, &q).await?).into_response())
}

async fn create_redirect(
    State(s): State<AppState>,
    a: Actor,
    Json(input): Json<redirects::CreateInput>,
) -> ApiResult {
    Ok(created(redirects::create(&s.db, &a, input).await?))
}

async fn delete_redirect(State(s): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> ApiResult {
    redirects::delete(&s.db, &a, id).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn redirect_conflicts(State(s): State<AppState>, a: Actor) -> ApiResult {
    Ok(Json(json!({"items": redirects::conflicts(&s.db, &a).await?})).into_response())
}
