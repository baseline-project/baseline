//! JSON API for extensions (E01, E02), with its operations (`OPS`).
//!
//! | Route | Operation |
//! |---|---|
//! | `GET /api/v1/extensions` | `extensions.list`: installed extensions, then Baseline's own modules |
//! | `GET /api/v1/extensions/{name}` | `extensions.get`: one, with what it adds and what it can access |
//! | `POST /api/v1/extensions` | `extensions.install`: install a package (`.bext`, base64) |
//! | `POST /api/v1/extensions/{name}/enable` | `extensions.enable`: turn it on |
//! | `POST /api/v1/extensions/{name}/disable` | `extensions.disable`: turn it off |
//! | `DELETE /api/v1/extensions/{name}` | `extensions.remove`: remove it |
//! | `POST /api/v1/extensions/{name}/jobs/{job}/run` | `extensions.jobs.run`: run a scheduled job now |
//! | `GET /api/v1/extensions/available` | `extensions.available`: the registry's extensions not installed here |
//! | `POST /api/v1/extensions/{name}/install` | `extensions.registry.install`: install one from the registry |
//! | `GET /api/v1/extensions/updates` | `extensions.updates`: updates waiting, with what changes and access changes |
//! | `POST /api/v1/extensions/{name}/update` | `extensions.update`: back up, then update one |
//! | `POST /api/v1/extensions/update-all` | `extensions.update_all`: back up, then update all that may go now |
use crate::AppState;
use crate::auth::{ApiError, CurrentPrincipal, permissions};
use crate::manifest::{Auth, Body, Kind, Method, Route, Routes};
use crate::mcp::registry::{Effect, Op, obj, string};
use axum::{
    Json,
    extract::{DefaultBodyLimit, Path, State},
    routing::{delete, get, post},
};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};

const P: Option<&str> = Some(permissions::SETTINGS_CHANGE);
const NO_SUCH: &[(&str, &str)] = &[("name", "nosuch")];

fn write_route(method: Method, path: &'static str, data: &'static str, status: u16) -> Route {
    Route {
        method,
        path,
        auth: Auth::Admin,
        kind: Kind::Json,
        body: Some(Body {
            content_type: "application/json",
            data,
        }),
        load_test: false, // installs, turns off or removes extensions
        expect_status: status,
        ..Route::GET
    }
}

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/api/v1/extensions",
            auth: Auth::Admin,
            kind: Kind::Json,
            ..Route::GET
        },
        get(list),
    )
    .add(
        Route {
            path: "/api/v1/extensions/{name}",
            params: &[("name", "forms")],
            auth: Auth::Admin,
            kind: Kind::Json,
            ..Route::GET
        },
        get(one),
    )
    .add(
        write_route(
            Method::Post,
            "/api/v1/extensions",
            "{\"package\":\"\"}",
            400,
        ),
        // A package may be up to 16 MB, a third more as base64.
        post(install).layer(DefaultBodyLimit::max(24 << 20)),
    )
    .add(
        Route {
            params: NO_SUCH,
            ..write_route(Method::Post, "/api/v1/extensions/{name}/enable", "{}", 404)
        },
        post(enable),
    )
    .add(
        Route {
            params: NO_SUCH,
            ..write_route(Method::Post, "/api/v1/extensions/{name}/disable", "{}", 404)
        },
        post(disable),
    )
    .add(
        Route {
            params: &[("name", "nosuch"), ("job", "nothing")],
            ..write_route(
                Method::Post,
                "/api/v1/extensions/{name}/jobs/{job}/run",
                "{}",
                404,
            )
        },
        post(run_job),
    )
    .add(
        Route {
            params: NO_SUCH,
            body: None,
            ..write_route(Method::Delete, "/api/v1/extensions/{name}", "", 404)
        },
        delete(remove),
    )
    .add(
        Route {
            path: "/api/v1/extensions/available",
            auth: Auth::Admin,
            kind: Kind::Json,
            ..Route::GET
        },
        get(available),
    )
    .add(
        Route {
            path: "/api/v1/extensions/updates",
            auth: Auth::Admin,
            kind: Kind::Json,
            ..Route::GET
        },
        get(updates),
    )
    .add(
        Route {
            params: NO_SUCH,
            ..write_route(
                Method::Post,
                "/api/v1/extensions/{name}/install",
                "{\"read_access\":true}",
                503,
            )
        },
        post(install_listed),
    )
    .add(
        Route {
            params: NO_SUCH,
            ..write_route(
                Method::Post,
                "/api/v1/extensions/{name}/update",
                "{\"read_access\":true}",
                503,
            )
        },
        post(update),
    )
    .add(
        write_route(
            Method::Post,
            "/api/v1/extensions/update-all",
            "{\"read_access\":[]}",
            503,
        ),
        post(update_all),
    )
}

fn name_arg() -> Value {
    string(
        "The extension's name, e.g. meetings, or one of Baseline's own: forms, search, redirects, link_checker, import",
    )
}

pub const OPS: &[Op] = &[
    Op {
        name: "extensions.available",
        title: "List extensions in the registry",
        description: "The registry's extensions that aren't installed on this site, newest release this Baseline can run: name, title, version, its verified publisher, what it adds and what it can access (show the person what it can access before installing). held is true for one removed in the last 30 days: installing it brings its content back.",
        path: "/api/v1/extensions/available",
        permission: P,
        ..Op::GET
    },
    Op {
        name: "extensions.registry.install",
        title: "Install an extension from the registry",
        description: "Installs an extension from the registry on this site, after checking the registry's signature and its publisher's. read_access must be true: the person has read what it can access (extensions.available). Pass version, the one they were shown, so a newer release with other access isn't installed by mistake.",
        method: Method::Post,
        path: "/api/v1/extensions/{name}/install",
        permission: P,
        input: || {
            obj(
                json!({"name": string("The extension's name in the registry, e.g. maps"),
                       "read_access": {"type": "boolean", "description": "The person has read what it can access"},
                       "version": string("The version they were shown, e.g. 2.0.1")}),
                &["name", "read_access"],
            )
        },
        ..Op::write(Effect::Admin, "create")
    },
    Op {
        name: "extensions.updates",
        title: "List updates",
        description: "Updates waiting on this site: Baseline itself (core) and each extension from the registry with a newer release, with from and to versions, a security-fix flag, what changes, access added or removed, whether it asks for more access (adds_access: it needs read_access to update) and why it is blocked, if it is. running is the latest update and how it went.",
        path: "/api/v1/extensions/updates",
        permission: P,
        ..Op::GET
    },
    Op {
        name: "extensions.update",
        title: "Update an extension",
        description: "Takes a backup of the whole site, then updates one extension to the release extensions.updates shows. Baseline itself (core) can't be updated this way: whoever runs the server installs it, after a backup (backups.create). An update that asks for more access needs read_access true. One that removes a section type still on pages is refused. Runs in the background: extensions.updates shows how it went.",
        method: Method::Post,
        path: "/api/v1/extensions/{name}/update",
        permission: P,
        input: || {
            obj(
                json!({"name": string("The extension's name, or core"),
                       "read_access": {"type": "boolean", "description": "The person has read what this update can access"}}),
                &["name"],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "extensions.update_all",
        title: "Update everything that can go now",
        description: "Takes one backup of the whole site, then applies every extension update waiting that isn't blocked (never Baseline itself). Updates that ask for more access are left out unless named in read_access (the person has read what each can access). Returns what it will update and what waits.",
        method: Method::Post,
        path: "/api/v1/extensions/update-all",
        permission: P,
        input: || {
            obj(
                json!({"read_access": {"type": "array", "items": {"type": "string"},
                                       "description": "Names of updates asking for more access whose access the person has read"}}),
                &[],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "extensions.jobs.run",
        title: "Run an extension's job now",
        description: "Queues one of an extension's scheduled jobs to run now, once (asking again while it waits does nothing). extensions.get shows how it went: when it last ran, its note, or why it failed.",
        method: Method::Post,
        path: "/api/v1/extensions/{name}/jobs/{job}/run",
        permission: P,
        input: || {
            obj(
                json!({"name": name_arg(), "job": string("The job's name, e.g. holidays")}),
                &["name", "job"],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "extensions.list",
        title: "List extensions",
        description: "Every extension on this site, newest first, then Baseline's own modules (Forms, Search, Redirects, Link checker, Drupal importer): name, title, version, on or off, whether it is unsigned, what it adds and what it can access.",
        path: "/api/v1/extensions",
        permission: P,
        ..Op::GET
    },
    Op {
        name: "extensions.get",
        title: "Get an extension",
        description: "One extension: its version, publisher, licence, who installed it and when, on or off (and why Baseline turned it off), the section types it adds and what it can read.",
        path: "/api/v1/extensions/{name}",
        permission: P,
        input: || obj(json!({"name": name_arg()}), &["name"]),
        ..Op::GET
    },
    Op {
        name: "extensions.install",
        title: "Install an extension",
        description: "Installs an extension package (a .bext file, as base64 in package) on this site. Packages from a file are unsigned: the server must allow unsigned extensions (BASELINE_EXT_ALLOW_UNSIGNED=1), and the extension is labelled Unsigned for good. Its section types can be added to pages at once.",
        method: Method::Post,
        path: "/api/v1/extensions",
        permission: P,
        input: || {
            obj(
                json!({"package": string("The .bext file, base64-encoded")}),
                &["package"],
            )
        },
        ..Op::write(Effect::Admin, "create")
    },
    Op {
        name: "extensions.enable",
        title: "Turn an extension on",
        description: "Turns an extension (or one of Baseline's own modules) on for this site. Pages with its sections are drawn again.",
        method: Method::Post,
        path: "/api/v1/extensions/{name}/enable",
        permission: P,
        input: || obj(json!({"name": name_arg()}), &["name"]),
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "extensions.disable",
        title: "Turn an extension off",
        description: "Turns an extension (or one of Baseline's own modules) off for this site. Its sections stop showing on pages but stay in them; nothing is removed.",
        method: Method::Post,
        path: "/api/v1/extensions/{name}/disable",
        permission: P,
        input: || obj(json!({"name": name_arg()}), &["name"]),
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "extensions.remove",
        title: "Remove an extension",
        description: "Removes an installed extension from this site, keeping everything for 30 days: items of its content types come off the site and are held (not in the trash), its sections stop showing, its listings and tools go. Installing it again within 30 days brings it all back; after that the held items are deleted for good. Baseline's own modules can't be removed; turn them off instead.",
        method: Method::Delete,
        path: "/api/v1/extensions/{name}",
        permission: P,
        input: || obj(json!({"name": name_arg()}), &["name"]),
        ..Op::write(Effect::Delete, "delete")
    },
];

async fn list(State(s): State<AppState>, me: CurrentPrincipal) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let site = crate::sites::id(&s.db).await?;
    let all = super::list(&s.db, site).await?;
    Ok(Json(json!({ "extensions": all })))
}

async fn one(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let site = crate::sites::id(&s.db).await?;
    match super::get(&s.db, site, &name).await? {
        Some(v) => Ok(Json(json!(v))),
        None => Err(ApiError::not_found("Extension")),
    }
}

#[derive(Deserialize)]
pub struct InstallBody {
    #[serde(default)]
    package: String,
}

async fn install(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Json(b): Json<InstallBody>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let clean: String = b.package.split_ascii_whitespace().collect();
    if clean.is_empty() {
        return Err(ApiError::bad_request(
            "invalid_package",
            "Send the .bext file, base64-encoded, as package.",
        ));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(clean.as_bytes())
        .map_err(|_| ApiError::bad_request("invalid_package", "package is not base64."))?;
    let v = super::install(&s.db, s.config.allow_unsigned_extensions, me.id, &bytes).await?;
    Ok(Json(json!(v)))
}

async fn enable(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    Ok(Json(json!(
        super::set_enabled(&s.db, me.id, &name, true).await?
    )))
}

async fn disable(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    Ok(Json(json!(
        super::set_enabled(&s.db, me.id, &name, false).await?
    )))
}

async fn remove(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    super::remove(&s.db, me.id, &name).await?;
    Ok(Json(json!({ "removed": name })))
}

async fn run_job(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Path((name, job)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let site = crate::sites::id(&s.db).await?;
    let queued = super::cron::run_now(&s.db, site, &name, &job).await?;
    Ok(Json(
        json!({ "job": job, "queued": queued, "already_waiting": !queued }),
    ))
}

fn registry_json(k: &super::registry::Kept) -> Value {
    json!({
        "set_up": !k.none,
        "checked_at": k.fetched_at,
        "error": k.error,
    })
}

async fn available(
    State(s): State<AppState>,
    me: CurrentPrincipal,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let site = crate::sites::id(&s.db).await?;
    let (all, kept) = super::updates::available(&s.db, site, true).await?;
    Ok(Json(
        json!({ "extensions": all, "registry": registry_json(&kept) }),
    ))
}

async fn updates(State(s): State<AppState>, me: CurrentPrincipal) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let site = crate::sites::id(&s.db).await?;
    let (rows, kept) = super::updates::updates(&s.db, site).await?;
    let running = super::updates::latest_run(&s.db, site).await?;
    Ok(Json(json!({
        "updates": rows,
        "running": running,
        "registry": registry_json(&kept),
    })))
}

#[derive(Deserialize)]
pub struct InstallListed {
    #[serde(default)]
    read_access: bool,
    #[serde(default)]
    version: Option<String>,
}

async fn install_listed(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Path(name): Path<String>,
    Json(b): Json<InstallListed>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let v =
        super::updates::install_listed(&s.db, me.id, &name, b.read_access, b.version.as_deref())
            .await?;
    Ok(Json(json!(v)))
}

#[derive(Deserialize)]
pub struct UpdateOne {
    #[serde(default)]
    read_access: bool,
}

async fn update(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Path(name): Path<String>,
    Json(b): Json<UpdateOne>,
) -> Result<(axum::http::StatusCode, Json<Value>), ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let ticked = if b.read_access {
        vec![name.clone()]
    } else {
        Vec::new()
    };
    let (id, go, _) =
        super::updates::start(&s.db, me.id, std::slice::from_ref(&name), false, &ticked).await?;
    Ok((
        axum::http::StatusCode::ACCEPTED,
        Json(json!({ "id": id, "updating": go, "waiting": [] })),
    ))
}

#[derive(Deserialize)]
pub struct UpdateAll {
    #[serde(default)]
    read_access: Vec<String>,
}

async fn update_all(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Json(b): Json<UpdateAll>,
) -> Result<(axum::http::StatusCode, Json<Value>), ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let (id, go, waiting) = super::updates::start(&s.db, me.id, &[], true, &b.read_access).await?;
    Ok((
        axum::http::StatusCode::ACCEPTED,
        Json(json!({ "id": id, "updating": go, "waiting": waiting })),
    ))
}
