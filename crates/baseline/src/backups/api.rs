//! JSON API for backups and environments (T10), with its operations (`OPS`).
//!
//! | Route | Operation |
//! |---|---|
//! | `GET /api/v1/backups` | `backups.list`: schedule, backups newest first, environments |
//! | `PATCH /api/v1/backups/schedule` | `backups.schedule`: when backups run and how long they are kept |
//! | `POST /api/v1/backups` | `backups.create`: back up now |
//! | `POST /api/v1/backups/{id}/restore` | `backups.restore`: replace the site with a backup (people only; type the site name) |
//! | `PUT /api/v1/environments/{name}` | `environments.set`: a target's address and token |
//! | `POST /api/v1/environments/{name}/copy` | `environments.copy`: push configuration (and content) there |
//!
//! Downloads are `GET /admin/settings/backups-and-environments/{id}/download` (a file, not JSON).
use super::{KEEP, SCHEDULES, Schedule};
use crate::AppState;
use crate::admin::settings::store;
use crate::auth::{ApiError, CurrentPrincipal, permissions};
use crate::manifest::{Auth, Body, Kind, Method, Route, Routes};
use crate::mcp::registry::{Effect, Op, boolean, integer, obj, one_of, string, uuid};
use axum::{
    Json,
    extract::{Path, State},
    routing::{get, patch, post, put},
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

const P: Option<&str> = Some(permissions::SETTINGS_CHANGE);
const NO_SUCH: &[(&str, &str)] = &[("id", "01938a00-0000-7000-8000-0000000000ff")];

fn json_route(method: Method, path: &'static str, data: &'static str, status: u16) -> Route {
    Route {
        method,
        path,
        auth: Auth::Admin,
        kind: Kind::Json,
        body: Some(Body {
            content_type: "application/json",
            data,
        }),
        load_test: false, // changes backups or environments
        expect_status: status,
        ..Route::GET
    }
}

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/api/v1/backups",
            auth: Auth::Admin,
            kind: Kind::Json,
            ..Route::GET
        },
        get(list),
    )
    .add(
        json_route(
            Method::Patch,
            "/api/v1/backups/schedule",
            "{\"schedule\":\"hourly\"}",
            400,
        ),
        patch(schedule),
    )
    .add(
        json_route(Method::Post, "/api/v1/backups", "{}", 200),
        post(create),
    )
    .add(
        Route {
            params: NO_SUCH,
            ..json_route(
                Method::Post,
                "/api/v1/backups/{id}/restore",
                "{\"confirm\":\"\"}",
                404,
            )
        },
        post(restore),
    )
    .add(
        Route {
            params: &[("name", "staging")],
            ..json_route(
                Method::Put,
                "/api/v1/environments/{name}",
                "{\"url\":\"ftp://nowhere\"}",
                400,
            )
        },
        put(set_environment),
    )
    .add(
        Route {
            params: &[("name", "nowhere")],
            ..json_route(Method::Post, "/api/v1/environments/{name}/copy", "{}", 404)
        },
        post(copy),
    )
}

pub const OPS: &[Op] = &[
    Op {
        name: "backups.list",
        title: "List backups",
        description: "When backups run and how long they are kept, every backup (newest first: when, size, complete or failed and why), where they are kept, and the environments configuration can be copied to.",
        path: "/api/v1/backups",
        permission: P,
        ..Op::GET
    },
    Op {
        name: "backups.schedule",
        title: "Change the backup schedule",
        description: "Sets when backups run (daily, twice_daily, weekly or off; at 2:00 am on the site's clock) and how long they are kept (keep_days: 7, 14, 30, 90 or 365). Send only what changes.",
        method: Method::Patch,
        path: "/api/v1/backups/schedule",
        permission: P,
        input: || {
            obj(
                json!({"schedule": one_of("When backups run", &["daily", "twice_daily", "weekly", "off"]),
                       "keep_days": integer("Days to keep each backup: 7, 14, 30, 90 or 365")}),
                &[],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "backups.create",
        title: "Back up now",
        description: "Starts a backup in the background: every table and every media file, into the backup store. backups.list shows when it is complete.",
        method: Method::Post,
        path: "/api/v1/backups",
        permission: P,
        ..Op::write(Effect::Admin, "create")
    },
    Op {
        name: "backups.restore",
        title: "Restore a backup",
        description: "Replaces everything on this site with a complete backup, in the background. Anything changed since is lost. confirm must be the site's name exactly.",
        method: Method::Post,
        path: "/api/v1/backups/{id}/restore",
        permission: P,
        input: || {
            obj(
                json!({"id": uuid("The backup"), "confirm": string("The site's name, typed to confirm")}),
                &["id", "confirm"],
            )
        },
        people_only: true,
        ..Op::write(Effect::Delete, "delete")
    },
    Op {
        name: "environments.set",
        title: "Set an environment",
        description: "Sets the address of another copy of this site (name: staging) and an API token made on it (an agent with the Site administrator role that may act alone). The token is kept encrypted and never shown; leave it out to keep the current one.",
        method: Method::Put,
        path: "/api/v1/environments/{name}",
        permission: P,
        input: || {
            obj(
                json!({"name": string("The environment, e.g. staging"),
                       "url": string("Its address, e.g. https://staging.example.org"),
                       "token": string("An API token made on it")}),
                &["name", "url"],
            )
        },
        people_only: true,
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "environments.copy",
        title: "Copy to an environment",
        description: "Pushes this site's configuration (the config.export files) to the environment through its API, in the background, then its pages too unless content is false. Replaces the configuration there.",
        method: Method::Post,
        path: "/api/v1/environments/{name}/copy",
        permission: P,
        input: || {
            obj(
                json!({"name": string("The environment, e.g. staging"),
                       "content": boolean("Also copy pages (default true)")}),
                &["name"],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
];

async fn list(State(s): State<AppState>, me: CurrentPrincipal) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let sched: Schedule = store::get(&s.db).await;
    let site = crate::sites::id(&s.db).await?;
    let (backups, envs) = tokio::try_join!(
        super::list(&s.db, site, 100),
        super::environments(&s.db, site)
    )?;
    Ok(Json(json!({
        "schedule": sched.schedule,
        "keep_days": sched.keep_days,
        "store": super::store().describe(),
        "backups": backups,
        "environments": envs.iter().map(|e| json!({
            "name": e.name, "url": e.url, "has_token": e.has_token,
            "last_copied_at": e.last_copied_at, "last_status": e.last_status, "last_error": e.last_error,
        })).collect::<Vec<_>>(),
    })))
}

async fn schedule(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Json(change): Json<Map<String, Value>>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let mut v: Schedule = store::get(&s.db).await;
    for (k, x) in change {
        match (k.as_str(), x) {
            ("schedule", Value::String(x)) => v.schedule = x,
            ("keep_days", Value::Number(n)) => v.keep_days = n.as_i64().unwrap_or(0),
            _ => {
                return Err(ApiError::bad_request(
                    "invalid_value",
                    "Send schedule (a word) and keep_days (a number).",
                ));
            }
        }
    }
    v.check()
        .map_err(|m| ApiError::bad_request("invalid_value", m))?;
    store::put(&s.db, &v, me.id).await?;
    Ok(Json(json!(v)))
}

async fn create(State(s): State<AppState>, me: CurrentPrincipal) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let site = crate::sites::id(&s.db).await?;
    let id = super::start(&s.db, site, "manual", Some(me.id)).await?;
    Ok(Json(json!({"id": id, "status": "running"})))
}

#[derive(Deserialize, Default)]
pub struct RestoreBody {
    #[serde(default)]
    confirm: String,
}

/// Checks a restore request: the backup is complete and `confirm` is the site's name.
pub async fn check_restore(s: &AppState, id: Uuid, confirm: &str) -> Result<(), ApiError> {
    let status: Option<String> = crate::timing::db(
        sqlx::query_scalar(
            "SELECT status FROM backup WHERE id = $1 AND site_id = COALESCE($2::uuid, site_only())",
        )
        .bind(id)
        .bind(crate::sites::current())
        .fetch_optional(&s.db),
    )
    .await?;
    match status.as_deref() {
        None => return Err(ApiError::not_found("Backup")),
        Some("complete") => {}
        Some(_) => {
            return Err(ApiError::bad_request(
                "not_complete",
                "Only a complete backup can be restored.",
            ));
        }
    }
    let name = crate::admin::gate::site(s).await.name;
    if confirm.trim() != name.trim() {
        return Err(ApiError::bad_request(
            "confirm_mismatch",
            format!("Type the site's name, {name}, exactly to confirm."),
        ));
    }
    Ok(())
}

async fn restore(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
    Json(b): Json<RestoreBody>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    check_restore(&s, id, &b.confirm).await?;
    super::start_restore(&s.db, crate::sites::id(&s.db).await?, id, me.id).await?;
    Ok(Json(json!({"restoring": id})))
}

#[derive(Deserialize, Default)]
pub struct EnvBody {
    #[serde(default)]
    url: String,
    #[serde(default)]
    token: Option<String>,
}

fn env_name(name: &str) -> Result<(), ApiError> {
    let ok = name.len() <= 32
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_');
    if ok {
        Ok(())
    } else {
        Err(ApiError::bad_request(
            "invalid_name",
            "name is lower-case letters, digits and _, like staging.",
        ))
    }
}

async fn set_environment(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Path(name): Path<String>,
    Json(b): Json<EnvBody>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    env_name(&name)?;
    super::set_environment(
        &s.db,
        crate::sites::id(&s.db).await?,
        s.auth.config.secret_key,
        &name,
        &b.url,
        b.token.as_deref(),
    )
    .await
    .map_err(|m| ApiError::bad_request("invalid_value", m))?;
    Ok(Json(json!({"name": name, "url": super::clean_url(&b.url)})))
}

#[derive(Deserialize)]
pub struct CopyBody {
    #[serde(default = "yes")]
    content: bool,
}

fn yes() -> bool {
    true
}

async fn copy(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Path(name): Path<String>,
    Json(b): Json<CopyBody>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let ready: Option<bool> = crate::timing::db(
        sqlx::query_scalar(
            "SELECT token_enc IS NOT NULL FROM environment
              WHERE name = $1 AND site_id = COALESCE($2::uuid, site_only())",
        )
        .bind(&name)
        .bind(crate::sites::current())
        .fetch_optional(&s.db),
    )
    .await?;
    match ready {
        None => return Err(ApiError::not_found("Environment")),
        Some(false) => {
            return Err(ApiError::bad_request(
                "no_token",
                "Set an API token for that environment first.",
            ));
        }
        Some(true) => {}
    }
    super::start_copy(&s.db, crate::sites::id(&s.db).await?, &name, b.content).await?;
    Ok(Json(json!({"copying": name, "content": b.content})))
}

/// Choices for the T10 selects.
pub fn schedule_choices(current: &str) -> Vec<baseline_ui::Choice> {
    SCHEDULES
        .iter()
        .map(|(v, l)| baseline_ui::Choice::new(v, l, "", *v == current))
        .collect()
}

pub fn keep_choices(current: i64) -> Vec<baseline_ui::Choice> {
    KEEP.iter()
        .map(|(v, l)| baseline_ui::Choice::new(&v.to_string(), l, "", *v == current))
        .collect()
}
