//! JSON API for configuration sync (T09), with its operations (`OPS`).
//!
//! | Route | Operation |
//! |---|---|
//! | `GET /api/v1/config` | `config.export`: every configuration file (`kind/key.toml` → TOML text) |
//! | `GET /api/v1/config/diff` | `config.diff`: what differs between this site and the config folder |
//! | `POST /api/v1/config/write` | `config.write`: write this site's configuration into the config folder |
//! | `POST /api/v1/config/import` | `config.import`: make this site match files (sent, or the folder); `dry_run` shows the changes only |
//!
//! `config.import` also takes `content` (items from `configsync::content`), which "Copy to
//! staging" (T10) sends after the configuration.
use super::{Scope, Snapshot};
use crate::AppState;
use crate::auth::{ApiError, CurrentPrincipal, permissions};
use crate::manifest::{Auth, Body, Kind, Method, Route, Routes};
use crate::mcp::registry::{Effect, Op, boolean, obj, object};
use axum::{
    Json,
    extract::{DefaultBodyLimit, State},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const P: Option<&str> = Some(permissions::SETTINGS_CHANGE);

pub fn routes(r: Routes) -> Routes {
    let read = |path: &'static str| Route {
        path,
        auth: Auth::Admin,
        kind: Kind::Json,
        ..Route::GET
    };
    r.add(read("/api/v1/config"), get(export))
        .add(read("/api/v1/config/diff"), get(diff))
        .add(
            Route {
                method: Method::Post,
                path: "/api/v1/config/write",
                auth: Auth::Admin,
                kind: Kind::Json,
                body: Some(Body {
                    content_type: "application/json",
                    data: "{}",
                }),
                load_test: false, // writes files
                ..Route::GET
            },
            post(write),
        )
        .add(
            Route {
                method: Method::Post,
                path: "/api/v1/config/import",
                auth: Auth::Admin,
                kind: Kind::Json,
                body: Some(Body {
                    content_type: "application/json",
                    data: "{\"files\":{\"nonsense/x.toml\":\"\"},\"dry_run\":true}",
                }),
                load_test: false, // changes configuration
                expect_status: 400,
                ..Route::GET
            },
            post(import).layer(DefaultBodyLimit::max(64 << 20)),
        )
}

pub const OPS: &[Op] = &[
    Op {
        name: "config.export",
        title: "Export configuration",
        description: "This site's configuration as TOML files (kind/key.toml → text): content types and fields, section types, workflows, taxonomies, menus, listings, forms, roles and permissions, settings (never secrets), image sizes, text formats and languages. Deterministic: the same configuration gives the same files.",
        path: "/api/v1/config",
        permission: P,
        ..Op::GET
    },
    Op {
        name: "config.diff",
        title: "Compare configuration with files",
        description: "What differs between this site and the files in its config folder: each thing added, changed or removed, which side changed since the last export or import, and the values that differ.",
        path: "/api/v1/config/diff",
        permission: P,
        ..Op::GET
    },
    Op {
        name: "config.write",
        title: "Export configuration to files",
        description: "Writes this site's configuration into its config folder (one TOML file per thing), removing files for things that are gone.",
        method: Method::Post,
        path: "/api/v1/config/write",
        permission: P,
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "config.import",
        title: "Import configuration",
        description: "Makes this site's configuration match files, in one transaction: `files` (kind/key.toml → TOML text, as config.export gives) or, without it, the config folder. With dry_run, only says what would be added, changed and removed. A removal that would lose content (a content type in use, a role people hold) refuses the whole import. `content` (items as Copy to staging sends them) are put in place after the configuration.",
        method: Method::Post,
        path: "/api/v1/config/import",
        permission: P,
        input: || {
            obj(
                json!({"files": object("kind/key.toml → TOML text; leave out to use the config folder"),
                       "dry_run": boolean("Only say what would change"),
                       "content": {"type": "array", "items": {"type": "object"}, "description": "Pages to put in place: {id, type, title, path, status, fields, sections}"}}),
                &[],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
];

fn bad(e: anyhow::Error) -> ApiError {
    match e.downcast_ref::<super::Refused>() {
        Some(r) => ApiError::bad_request("import_refused", r.0.clone()),
        None => ApiError::bad_request("invalid_files", e.to_string()),
    }
}

/// The diff as JSON.
pub fn diff_json(changes: &[super::Diff]) -> Value {
    let here = changes
        .iter()
        .filter(|d| d.side != super::Side::Files)
        .count();
    let files = changes
        .iter()
        .filter(|d| d.side != super::Side::Here)
        .count();
    json!({"changes_here": here, "changes_in_files": files, "changes": changes})
}

async fn export(State(s): State<AppState>, me: CurrentPrincipal) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let mut c = s.db.acquire().await?;
    let site = crate::sites::id(&mut *c).await?;
    let snap = super::snapshot(&mut c, site).await?;
    let files = super::files_of(&snap).map_err(ApiError::internal)?;
    Ok(Json(json!({"files": files})))
}

/// The request's site's config folder.
pub async fn folder_of(db: &sqlx::PgPool) -> anyhow::Result<std::path::PathBuf> {
    let mut c = db.acquire().await?;
    let site = crate::sites::id(&mut *c).await?;
    Ok(super::site_dir(&mut c, site).await?)
}

/// The folder's snapshot, or empty when there is none yet.
async fn folder(db: &sqlx::PgPool) -> Result<Snapshot, ApiError> {
    let dir = folder_of(db).await.map_err(ApiError::internal)?;
    Ok(super::read_dir(&dir).map_err(bad)?.unwrap_or_default())
}

async fn diff(State(s): State<AppState>, me: CurrentPrincipal) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let mut c = s.db.acquire().await?;
    let site = crate::sites::id(&mut *c).await?;
    let here = super::snapshot(&mut c, site).await?;
    let base = super::base(&s.db, site).await?;
    Ok(Json(diff_json(&super::diff(
        &here,
        &folder(&s.db).await?,
        &base,
    ))))
}

/// Writes the folder and remembers it as the last export. Returns the number of files.
pub async fn write_folder(db: &sqlx::PgPool) -> anyhow::Result<usize> {
    let mut tx = db.begin().await?;
    let site = crate::sites::id(&mut *tx).await?;
    let snap = super::snapshot(&mut tx, site).await?;
    let dir = super::site_dir(&mut tx, site).await?;
    let snap2 = snap.clone();
    let n = tokio::task::spawn_blocking(move || super::export_dir(&snap2, &dir)).await??;
    super::set_base(&mut tx, site, &snap).await?;
    tx.commit().await?;
    Ok(n)
}

async fn write(State(s): State<AppState>, me: CurrentPrincipal) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let n = write_folder(&s.db).await.map_err(ApiError::internal)?;
    crate::checks::activity::log(
        &s.db,
        crate::checks::activity::Level::Info,
        "Configuration",
        &format!("{} exported the configuration to files ({n}).", me.name),
    )
    .await;
    Ok(Json(json!({"files": n})))
}

#[derive(Deserialize, Default)]
pub struct ImportBody {
    #[serde(default)]
    files: Option<BTreeMap<String, String>>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    content: Vec<Value>,
}

async fn import(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Json(b): Json<ImportBody>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let files = match &b.files {
        Some(f) => Some(super::read_files(f).map_err(bad)?),
        None if b.content.is_empty() => Some(folder(&s.db).await?),
        None => None,
    };
    if b.dry_run {
        let mut c = s.db.acquire().await?;
        let site = crate::sites::id(&mut *c).await?;
        let here = super::snapshot(&mut c, site).await?;
        let files = files.unwrap_or_default();
        return Ok(Json(diff_json(&super::diff(
            &here,
            &files,
            &Snapshot::new(),
        ))));
    }
    let mut out = json!({});
    if let Some(files) = files {
        let applied = super::apply(&s.db, &files, Scope::All, me.id)
            .await
            .map_err(bad)?;
        crate::checks::activity::log(
            &s.db,
            crate::checks::activity::Level::Info,
            "Configuration",
            &format!(
                "{} imported configuration: {} added, {} changed, {} removed.",
                me.name,
                applied.added.len(),
                applied.changed.len(),
                applied.removed.len()
            ),
        )
        .await;
        out = json!(applied);
    }
    if !b.content.is_empty() {
        let n = super::content::import(&s.db, &b.content, me.id)
            .await
            .map_err(|e| ApiError::bad_request("content_refused", e.to_string()))?;
        super::after_change(&s.db).await;
        out["content_changed"] = json!(n);
    }
    Ok(Json(out))
}
