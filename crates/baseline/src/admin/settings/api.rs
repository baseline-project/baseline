//! JSON API for settings, with their operations (`OPS`).
//!
//! | Route | Operation |
//! |---|---|
//! | `GET /api/v1/settings` | `settings.get`: every page's values |
//! | `PATCH /api/v1/settings/{page}` | `settings.update`: change one page's values (`formats`, `search`, `cache`, `mcp`, `privacy`, `basics`, `sign_in`) |
//! | `POST /api/v1/settings/cache/clear` | `settings.clear_cache` |
//! | `POST /api/v1/settings/search/rebuild` | `settings.rebuild_search` |
//!
//! Updates merge: send only the fields to change. Values are checked as the pages check them.
use super::pages::{ACTIVITY_DAYS, AUDIT_DAYS, LANGUAGES, POLICIES, REVISIONS, TRASH_DAYS, TTLS};
use super::runtime;
use super::store::{self, Basics, Cache, Formats, Mcp, Privacy, SearchSettings, Setting, SignIn};
use crate::AppState;
use crate::auth::{ApiError, CurrentPrincipal, permissions};
use crate::jobs::{self, Job};
use crate::manifest::{Auth, Body, Kind, Method, Route, Routes};
use crate::mcp::registry::{Effect, Op, obj, object, one_of};
use axum::{
    Json,
    extract::{Path, State},
    routing::{get, patch, post},
};
use serde_json::{Map, Value, json};

const JSON: &str = "application/json";

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/api/v1/settings",
            auth: Auth::Admin,
            kind: Kind::Json,
            ..Route::GET
        },
        get(read),
    )
    .add(
        Route {
            method: Method::Patch,
            path: "/api/v1/settings/{page}",
            params: &[("page", "no_such_page")],
            auth: Auth::Admin,
            kind: Kind::Json,
            body: Some(Body {
                content_type: JSON,
                data: "{}",
            }),
            expect_status: 404,
            ..Route::GET
        },
        patch(update),
    )
    .add(
        Route {
            method: Method::Post,
            path: "/api/v1/settings/cache/clear",
            auth: Auth::Admin,
            kind: Kind::Json,
            body: Some(Body {
                content_type: JSON,
                data: "{}",
            }),
            load_test: false, // empties the page store
            expect_status: 200,
            ..Route::GET
        },
        post(clear_cache),
    )
    .add(
        Route {
            method: Method::Post,
            path: "/api/v1/settings/search/rebuild",
            auth: Auth::Admin,
            kind: Kind::Json,
            body: Some(Body {
                content_type: JSON,
                data: "{}",
            }),
            load_test: false, // rebuilds the index
            expect_status: 200,
            ..Route::GET
        },
        post(rebuild),
    )
}

const PAGES: &[&str] = &[
    "basics", "formats", "search", "cache", "mcp", "privacy", "sign_in",
];

pub const OPS: &[Op] = &[
    Op {
        name: "settings.get",
        title: "Read site settings",
        description: "Every settings page's values: basics (language, who can see the site), text formats, search, cache rules, MCP and API, privacy and retention, sign-in rules.",
        path: "/api/v1/settings",
        permission: Some(permissions::SETTINGS_CHANGE),
        ..Op::GET
    },
    Op {
        name: "settings.update",
        title: "Change site settings",
        description: "Changes some values on one settings page; send only what changes. Pages: basics {language, visibility: open|signed_in, share_image: an image's media id or null (shown when a page with no picture of its own is shared)}, formats {headings, bold, links, lists, quotes}, search {types: [content types] or null for all}, cache {enabled, ttl_secs}, mcp {enabled, default_policy, rate_limit}, privacy {activity_days, audit_days (at least 365), submissions_days, revisions_keep, trash_days (at most 30)}, sign_in {require_second_step: every password account must add an authenticator app at sign-in; off by default, when people may set it up later}.",
        method: Method::Patch,
        path: "/api/v1/settings/{page}",
        permission: Some(permissions::SETTINGS_CHANGE),
        input: || {
            obj(
                json!({"page": one_of("Which page", PAGES), "values": object("The values to change")}),
                &["page", "values"],
            )
        },
        body: Some("values"),
        people_only: true,
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "settings.clear_cache",
        title: "Clear the page cache",
        description: "Removes every saved copy of every page and tells the CDN to drop them. The next visitor to each page waits a little longer.",
        path: "/api/v1/settings/cache/clear",
        permission: Some(permissions::SETTINGS_CHANGE),
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "settings.rebuild_search",
        title: "Rebuild the search index",
        description: "Empties the search index and builds it again in the background. Search keeps working from titles meanwhile.",
        path: "/api/v1/settings/search/rebuild",
        permission: Some(permissions::SETTINGS_CHANGE),
        ..Op::write(Effect::Admin, "change")
    },
];

async fn read(State(s): State<AppState>, me: CurrentPrincipal) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let site: Option<(String, String, String)> = crate::timing::db(
        sqlx::query_as(
            "SELECT name, origin, time_zone FROM site WHERE id = COALESCE($1::uuid, site_only())",
        )
        .bind(crate::sites::current())
        .fetch_optional(&s.db),
    )
    .await?;
    let (name, origin, tz) = site.unwrap_or_default();
    Ok(Json(json!({
        "site": {"name": name, "origin": origin, "time_zone": tz},
        "basics": store::get::<Basics>(&s.db).await,
        "formats": store::get::<Formats>(&s.db).await,
        "search": store::get::<SearchSettings>(&s.db).await,
        "cache": store::get::<Cache>(&s.db).await,
        "mcp": store::get::<Mcp>(&s.db).await,
        "privacy": store::get::<Privacy>(&s.db).await,
        "sign_in": store::get::<SignIn>(&s.db).await,
    })))
}

fn merge<T: Setting>(current: &T, change: &Map<String, Value>) -> Result<T, ApiError> {
    let mut v = serde_json::to_value(current).map_err(ApiError::internal)?;
    let o = v
        .as_object_mut()
        .ok_or_else(|| ApiError::internal("not an object"))?;
    for (k, x) in change {
        if !o.contains_key(k) {
            return Err(ApiError::bad_request(
                "unknown_field",
                format!("{k} is not a setting on this page."),
            ));
        }
        o.insert(k.clone(), x.clone());
    }
    serde_json::from_value(v).map_err(|e| ApiError::bad_request("invalid_value", e.to_string()))
}

fn one_of_list(list: &[(&str, &str)], v: i64, what: &str) -> Result<(), ApiError> {
    if list.iter().any(|(x, _)| *x == v.to_string()) {
        Ok(())
    } else {
        Err(ApiError::bad_request(
            "invalid_value",
            format!(
                "{what} must be one of {}.",
                list.iter().map(|(x, _)| *x).collect::<Vec<_>>().join(", ")
            ),
        ))
    }
}

async fn update(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Path(page): Path<String>,
    Json(change): Json<Map<String, Value>>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let db = &s.db;
    // Privacy and sign-in are the install's, the same on every site.
    if matches!(page.as_str(), "privacy" | "sign_in")
        && !crate::sites::may_change_shared(db, me.id).await?
    {
        return Err(crate::sites::shared_forbidden());
    }
    let out = match page.as_str() {
        "basics" => {
            let before: Basics = store::get(db).await;
            let v: Basics = merge(&before, &change)?;
            if let Some(id) = v.share_image {
                let kind: Option<String> = crate::timing::db(
                    sqlx::query_scalar(
                        "SELECT kind FROM media WHERE id = $1 AND site_id = COALESCE($2::uuid, site_only())",
                    )
                    .bind(id)
                    .bind(crate::sites::current())
                    .fetch_optional(db),
                )
                .await?;
                if kind.as_deref() != Some("image") {
                    return Err(ApiError::bad_request(
                        "invalid_value",
                        "share_image is the id of an image in the media library.",
                    ));
                }
            }
            if !LANGUAGES.iter().any(|(l, _)| *l == v.language) {
                return Err(ApiError::bad_request("invalid_value", "Unknown language."));
            }
            if !matches!(v.visibility.as_str(), "open" | "signed_in") {
                return Err(ApiError::bad_request(
                    "invalid_value",
                    "visibility is open or signed_in.",
                ));
            }
            store::put(db, &v, me.id).await?;
            runtime::apply_basics(&v);
            if before.share_image != v.share_image {
                // Pages without their own sharing image show the site's.
                let mut c = db.acquire().await?;
                crate::content::render::invalidate(
                    &mut c,
                    None,
                    &[crate::theme::SITE_SHARE_KEY.to_owned()],
                )
                .await
                .map_err(|p| ApiError::bad_request("internal", p.title))?
                .send();
            }
            json!(v)
        }
        "formats" => {
            let v: Formats = merge(&store::get::<Formats>(db).await, &change)?;
            store::put(db, &v, me.id).await?;
            runtime::apply_formats(&v);
            json!(v)
        }
        "search" => {
            let v: SearchSettings = merge(&store::get::<SearchSettings>(db).await, &change)?;
            store::put(db, &v, me.id).await?;
            jobs::enqueue(
                db,
                Job::new(crate::search::SYNC_JOB, json!({})).dedupe(crate::search::SYNC_JOB),
            )
            .await?;
            json!(v)
        }
        "cache" => {
            let v: Cache = merge(&store::get::<Cache>(db).await, &change)?;
            one_of_list(TTLS, v.ttl_secs, "ttl_secs")?;
            store::put(db, &v, me.id).await?;
            runtime::apply_cache(&v, true);
            json!(v)
        }
        "mcp" => {
            let v: Mcp = merge(&store::get::<Mcp>(db).await, &change)?;
            if !POLICIES.iter().any(|(p, ..)| *p == v.default_policy) {
                return Err(ApiError::bad_request(
                    "invalid_value",
                    "default_policy is read_only, suggest, draft or act_alone.",
                ));
            }
            store::put(db, &v, me.id).await?;
            runtime::apply_mcp(&v);
            json!(v)
        }
        "privacy" => {
            let v: Privacy = merge(&store::get::<Privacy>(db).await, &change)?;
            one_of_list(ACTIVITY_DAYS, v.activity_days, "activity_days")?;
            one_of_list(AUDIT_DAYS, v.audit_days, "audit_days")?;
            one_of_list(REVISIONS, v.revisions_keep, "revisions_keep")?;
            one_of_list(TRASH_DAYS, v.trash_days, "trash_days")?;
            store::put(db, &v, me.id).await?;
            json!(v)
        }
        "sign_in" => {
            let v: SignIn = merge(&store::get::<SignIn>(db).await, &change)?;
            store::put(db, &v, me.id).await?;
            json!(v)
        }
        _ => return Err(ApiError::not_found("Settings page")),
    };
    crate::checks::activity::log(
        db,
        crate::checks::activity::Level::Info,
        "Settings",
        &format!("{} changed settings ({page}) through the API.", me.name),
    )
    .await;
    Ok(Json(out))
}

async fn clear_cache(
    State(s): State<AppState>,
    me: CurrentPrincipal,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let n = super::pages::purge_all(&s, &me).await?;
    Ok(Json(json!({"cleared_pages": n})))
}

async fn rebuild(State(s): State<AppState>, me: CurrentPrincipal) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let job = crate::search::index::REBUILD_JOB;
    jobs::enqueue(&s.db, Job::new(job, json!({})).dedupe(job)).await?;
    Ok(Json(json!({"started": true})))
}
