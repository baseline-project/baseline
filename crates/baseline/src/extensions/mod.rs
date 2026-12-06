//! Extensions (E01, E02), phase 1: install from a file, section types, turn on and off, remove.
//!
//! The runtime (WebAssembly, the precompile cache, limits, the sanitiser) is the
//! `baseline-ext` crate; this module keeps extensions per site and puts what they draw in the
//! page store. See docs/extensions.md.
//!
//! - **Per site.** An extension is installed on one site (`extension`, keyed by site and name).
//!   Its section types (`<name>.<section>`, `extension_section`) exist on that site only:
//!   [`SECTION_TYPES_SQL`] adds them to `content::types::section_types` while it is on.
//! - **Unsigned.** Every install from a file is unsigned. It is refused unless the server runs
//!   with `BASELINE_EXT_ALLOW_UNSIGNED=1` (`Config::allow_unsigned_extensions`), and it carries
//!   "Unsigned" for good.
//! - **Rendered at publish, never on a visitor's request.** `content::render::render_section`
//!   hands `<ext>.<section>` sections to [`render_section`], which draws them in a fresh sandbox
//!   when a page is rendered for the store (publish, or the re-render job), sanitises the
//!   result and keeps it in `extension_fragment`, keyed by section, version and a hash of the
//!   values and language. A page rebuilt later reuses the fragment. A visitor's request that
//!   finds no fragment ([`on_request_path`]) draws the section empty, does not store the page
//!   and queues [`RENDER_JOB`] to draw it properly.
//! - **Dependencies.** Every page with an extension's section depends on `ext:<name>`; reads
//!   add `item:<id>` and `listing:<type>` (to the page and the fragment). Installing, turning on
//!   or off and removing drop the pages with `ext:<name>` or its section types and queue them
//!   to be drawn again at once.
//! - **Crashes.** A section that traps (time, memory, output, too many reads) draws nothing.
//!   Three in a row turn the extension off, with the reason on E02.
//! - **Accessibility.** Sample values in the package are drawn and checked at install; a
//!   blocking problem refuses it. Every fragment then goes through the same checks as core
//!   sections in the editor (C16) and at publish.
pub mod admin;
pub mod api;
pub mod builtin;
#[cfg(test)]
mod tests;

use crate::auth::ApiError;
use crate::content::error::Result as CResult;
use crate::content::render::Purge;
use crate::content::schema::FieldDef;
use crate::content::validate::Section;
use crate::jobs::{self, Handlers, Job};
use crate::timing;
use axum::http::StatusCode;
use baseline_ext::{
    ContentRead, ExtError, Grants, Item, Limits, Manifest, Package, RenderInput, Runtime,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

/// Draws pages again after an extension changed, or after a visitor's request found a section
/// not yet drawn. Payload: `{"pages": [[item_id, lang], …]}` (`lang` empty for the default).
pub const RENDER_JOB: &str = "extensions.render";

/// Consecutive crashes that turn an extension off.
const TRAPS_OFF: i32 = 3;

/// The extension section types on this site, while on, in the shape of `section_type` rows
/// (`machine_name, label, description, icon, fields, allowed_everywhere, allowed_on`). `$1` is
/// `sites::current()`.
pub const SECTION_TYPES_SQL: &str = "
    SELECT es.machine_name, es.label, es.description, es.icon, es.fields,
           true AS allowed_everywhere, ARRAY[]::text[] AS allowed_on
      FROM extension_section es
      JOIN extension e ON e.site_id = es.site_id AND e.name = es.extension
     WHERE e.enabled AND es.site_id = COALESCE($1::uuid, site_only())";

/// For a content type's allowed sections: its site's extension section types, while on
/// (correlated on `c.site_id`).
pub const ALLOWED_SQL: &str = "ARRAY(SELECT es.machine_name FROM extension_section es
            JOIN extension e ON e.site_id = es.site_id AND e.name = es.extension
           WHERE e.enabled AND es.site_id = c.site_id ORDER BY es.machine_name)";

// ---- What E01, E02 and the API show ------------------------------------------------------------

/// One line of "What it adds".
#[derive(Clone, Debug, Serialize)]
pub struct Adds {
    /// `section` for an extension's section type; `feature` for a first-party module's part.
    pub kind: &'static str,
    /// The section type's machine name (`hello.greeting`), empty for a feature.
    pub name: String,
    /// "Greeting"; for a feature, the bold part ("Structure › Forms").
    pub label: String,
    /// For a feature, the words before it ("A page: ").
    pub lead: String,
    /// Where it is, while the extension is on (E02 links it); empty otherwise.
    pub href: String,
}

/// One line of "What it can access".
#[derive(Clone, Debug, Serialize)]
pub struct AccessLine {
    pub icon: &'static str,
    pub words: String,
}

/// An extension as E01, E02, `extensions.list` and `extensions.get` show it.
#[derive(Clone, Debug, Serialize)]
pub struct View {
    pub name: String,
    pub title: String,
    pub description: String,
    pub version: String,
    pub icon: String,
    pub enabled: bool,
    /// Why Baseline turned it off (three crashes in a row); empty otherwise.
    pub off_reason: String,
    /// Part of Baseline (Forms, Search, …): it can be turned off, not removed.
    pub built_in: bool,
    /// Installed from a file no registry has signed. Shown as "Unsigned" for good.
    pub unsigned: bool,
    pub publisher: String,
    pub licence: String,
    pub api: String,
    pub installed_at: Option<DateTime<Utc>>,
    pub installed_by: Option<String>,
    pub adds: Vec<Adds>,
    pub access: Vec<AccessLine>,
    /// Content types it may read (`content-read`); `*` for any.
    pub reads: Vec<String>,
}

impl View {
    pub fn status(&self) -> &'static str {
        if self.enabled { "on" } else { "off" }
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    name: String,
    title: String,
    description: String,
    version: String,
    api: String,
    publisher: String,
    licence: String,
    icon: String,
    manifest: Value,
    signed: bool,
    enabled: bool,
    off_reason: String,
    installed_at: DateTime<Utc>,
    installed_by: Option<String>,
}

const ROW_SQL: &str = "SELECT e.name, e.title, e.description, e.version, e.api, e.publisher,
        e.licence, e.icon, e.manifest, e.signed, e.enabled, e.off_reason, e.installed_at,
        COALESCE(NULLIF(pe.name, ''), pe.email, a.name) AS installed_by
   FROM extension e
   LEFT JOIN person pe ON pe.id = e.installed_by
   LEFT JOIN agent a ON a.id = e.installed_by
  WHERE e.site_id = $1";

fn icon_or_puzzle(name: &str) -> String {
    if baseline_ui::icon_body(name).is_some() {
        name.to_owned()
    } else {
        "puzzle".to_owned()
    }
}

async fn type_labels(db: &PgPool, site: Uuid, names: &[String]) -> sqlx::Result<Vec<String>> {
    let rows: Vec<(String, String)> = timing::db(
        sqlx::query_as(
            "SELECT machine_name, label FROM content_type
              WHERE site_id = $1 AND machine_name = ANY ($2)",
        )
        .bind(site)
        .bind(names)
        .fetch_all(db),
    )
    .await?;
    Ok(names
        .iter()
        .map(|n| {
            rows.iter()
                .find(|(m, _)| m == n)
                .map(|(_, l)| plural(l))
                .unwrap_or_else(|| n.clone())
        })
        .collect())
}

/// "Event" → "Events", for "Reads Events".
fn plural(label: &str) -> String {
    if label.ends_with('s') {
        label.to_owned()
    } else if let Some(stem) = label.strip_suffix('y')
        && !stem.ends_with(['a', 'e', 'o', 'u'])
    {
        format!("{stem}ies")
    } else {
        format!("{label}s")
    }
}

/// "A", "A and B", "A, B and C".
pub fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

async fn view_of(db: &PgPool, site: Uuid, r: Row) -> sqlx::Result<View> {
    let m: Option<Manifest> = serde_json::from_value(r.manifest).ok();
    let (adds, reads) = match &m {
        Some(m) => (
            m.sections
                .iter()
                .map(|s| Adds {
                    kind: "section",
                    name: m.section_type(&s.name),
                    label: s.label.clone(),
                    lead: String::new(),
                    href: String::new(),
                })
                .collect(),
            m.access.read.clone(),
        ),
        None => (Vec::new(), Vec::new()),
    };
    let mut access = Vec::new();
    if reads.iter().any(|r| r == "*") {
        access.push(AccessLine {
            icon: "eye",
            words: "Reads all published content".into(),
        });
    } else if !reads.is_empty() {
        let labels = type_labels(db, site, &reads).await?;
        access.push(AccessLine {
            icon: "eye",
            words: format!("Reads {}", and_list(&labels)),
        });
    } else {
        access.push(AccessLine {
            icon: "eye",
            words: "Reads no content".into(),
        });
    }
    access.push(AccessLine {
        icon: "pencil",
        words: "Changes no content".into(),
    });
    access.push(AccessLine {
        icon: "shield-check",
        words: "Sends no data off the site".into(),
    });
    Ok(View {
        name: r.name,
        title: r.title,
        description: r.description,
        version: r.version,
        icon: icon_or_puzzle(&r.icon),
        enabled: r.enabled,
        off_reason: r.off_reason,
        built_in: false,
        unsigned: !r.signed,
        publisher: r.publisher,
        licence: r.licence,
        api: r.api,
        installed_at: Some(r.installed_at),
        installed_by: r.installed_by,
        adds,
        access,
        reads,
    })
}

fn builtin_view(b: &builtin::Builtin, off: &builtin::Off) -> View {
    let enabled = !off.off.iter().any(|n| n == b.name);
    View {
        name: b.name.into(),
        title: b.title.into(),
        description: b.description.into(),
        version: env!("CARGO_PKG_VERSION").into(),
        icon: b.icon.into(),
        enabled,
        off_reason: String::new(),
        built_in: true,
        unsigned: false,
        publisher: "Baseline project".into(),
        licence: env!("CARGO_PKG_LICENSE").into(),
        api: format!("{}.{}", baseline_ext::API_MAJOR, baseline_ext::API_MINOR),
        installed_at: None,
        installed_by: None,
        adds: b
            .adds
            .iter()
            .map(|(lead, label, href)| Adds {
                kind: "feature",
                name: String::new(),
                label: (*label).into(),
                lead: (*lead).into(),
                href: if enabled {
                    (*href).into()
                } else {
                    String::new()
                },
            })
            .collect(),
        access: b
            .access
            .iter()
            .map(|(icon, words)| AccessLine {
                icon,
                words: (*words).into(),
            })
            .collect(),
        reads: Vec::new(),
    }
}

/// Every extension on `site`: installed ones newest first, then Baseline's own.
pub async fn list(db: &PgPool, site: Uuid) -> sqlx::Result<Vec<View>> {
    let rows: Vec<Row> = timing::db(
        sqlx::query_as(&format!("{ROW_SQL} ORDER BY e.installed_at DESC, e.name"))
            .bind(site)
            .fetch_all(db),
    )
    .await?;
    let off: builtin::Off = crate::admin::settings::store::get(db).await;
    let mut out = Vec::with_capacity(rows.len() + builtin::BUILTINS.len());
    for r in rows {
        out.push(view_of(db, site, r).await?);
    }
    out.extend(builtin::BUILTINS.iter().map(|b| builtin_view(b, &off)));
    Ok(out)
}

/// One extension on `site`, or one of Baseline's own.
pub async fn get(db: &PgPool, site: Uuid, name: &str) -> sqlx::Result<Option<View>> {
    if let Some(b) = builtin::find(name) {
        let off: builtin::Off = crate::admin::settings::store::get(db).await;
        return Ok(Some(builtin_view(b, &off)));
    }
    let row: Option<Row> = timing::db(
        sqlx::query_as(&format!("{ROW_SQL} AND e.name = $2"))
            .bind(site)
            .bind(name)
            .fetch_optional(db),
    )
    .await?;
    match row {
        Some(r) => Ok(Some(view_of(db, site, r).await?)),
        None => Ok(None),
    }
}

/// How many sections of an extension's types the site's current revisions hold, and on how
/// many pages (E03-style wording for Remove).
pub async fn usage(db: &PgPool, site: Uuid, name: &str) -> sqlx::Result<i64> {
    timing::db(
        sqlx::query_scalar(
            "SELECT count(DISTINCT i.id) FROM content_item i
               JOIN content_revision r ON r.id = COALESCE(i.published_revision_id, i.latest_revision_id)
              WHERE i.site_id = $1 AND i.trashed_at IS NULL
                AND EXISTS (SELECT 1 FROM jsonb_array_elements(r.sections) s
                             WHERE starts_with(s ->> 'type', $2))",
        )
        .bind(site)
        .bind(format!("{name}."))
        .fetch_one(db),
    )
    .await
}

/// Pages on `site` whose current revision has a section of one of `types`.
async fn pages_using(db: &PgPool, site: Uuid, types: &[String]) -> sqlx::Result<i64> {
    timing::db(
        sqlx::query_scalar(
            "SELECT count(DISTINCT i.id) FROM content_item i
               JOIN content_revision r ON r.id = COALESCE(i.published_revision_id, i.latest_revision_id)
              WHERE i.site_id = $1 AND i.trashed_at IS NULL
                AND EXISTS (SELECT 1 FROM jsonb_array_elements(r.sections) s
                             WHERE s ->> 'type' = ANY ($2))",
        )
        .bind(site)
        .bind(types)
        .fetch_one(db),
    )
    .await
}

/// What stops when `v` is turned off, in words for the confirm dialog (E01): empty when
/// nothing in use stops, so the switch acts at once.
pub async fn stops(db: &PgPool, site: Uuid, v: &View) -> sqlx::Result<Vec<String>> {
    let pages = |n: i64| crate::admin::content::fmt::count(n, "page", "pages");
    let mut out = Vec::new();
    let sections: Vec<&Adds> = v.adds.iter().filter(|a| a.kind == "section").collect();
    let mut used = Vec::new();
    for a in &sections {
        if pages_using(db, site, std::slice::from_ref(&a.name)).await? > 0 {
            used.push(*a);
        }
    }
    if !used.is_empty() {
        let types: Vec<String> = used.iter().map(|a| a.name.clone()).collect();
        let n = pages_using(db, site, &types).await?;
        if n > 0 {
            let labels: Vec<String> = used.iter().map(|a| a.label.clone()).collect();
            let (what, verb) = if labels.len() == 1 {
                (format!("the {} section", labels[0]), "stops")
            } else {
                (format!("the {} sections", and_list(&labels)), "stop")
            };
            out.push(format!(
                "{}: {what} {verb} showing on {}.",
                v.title,
                pages(n)
            ));
        }
    }
    match v.name.as_str() {
        builtin::FORMS => {
            let n = pages_using(db, site, &["form".to_owned()]).await?;
            if n > 0 {
                out.push(format!(
                    "Forms: the Form section stops showing on {}, and visitors can't send forms.",
                    pages(n)
                ));
            }
        }
        builtin::SEARCH => {
            out.push("Search: the search page for visitors (/search) stops answering.".into())
        }
        builtin::REDIRECTS => {
            let n: i64 = timing::db(
                sqlx::query_scalar("SELECT count(*) FROM redirect WHERE site_id = $1")
                    .bind(site)
                    .fetch_one(db),
            )
            .await?;
            if n > 0 {
                out.push(format!(
                    "Redirects: {} {} sending visitors on to the new page.",
                    crate::admin::content::fmt::count(n, "old address", "old addresses"),
                    if n == 1 { "stops" } else { "stop" }
                ));
            }
        }
        builtin::IMPORT => out.push("Drupal importer: Content › Import stops answering.".into()),
        _ => {}
    }
    Ok(out)
}

// ---- Install, turn on or off, remove --------------------------------------------------------

fn bad(code: &'static str, msg: impl Into<String>) -> ApiError {
    ApiError::bad_request(code, msg)
}

/// A section type to install: its machine name (`hello.greeting`), definition and fields.
type SectionToAdd<'a> = (String, &'a baseline_ext::SectionDef, Vec<FieldDef>);

/// Section types checked against the content schema, with the extension's prefix.
fn section_defs(m: &Manifest) -> Result<Vec<SectionToAdd<'_>>, ApiError> {
    let mut out = Vec::new();
    for s in &m.sections {
        let fields: Vec<FieldDef> = serde_json::from_value(Value::Array(s.fields.clone()))
            .map_err(|e| {
                bad(
                    "invalid_manifest",
                    format!(
                        "The fields of the section {} are not Baseline fields: {e}.",
                        s.name
                    ),
                )
            })?;
        let mut errors = Vec::new();
        crate::content::schema::check_fields("fields", &fields, &mut errors);
        if let Some(e) = errors.first() {
            return Err(bad(
                "invalid_manifest",
                format!("The section {} has a field problem: {}", s.name, e.message),
            ));
        }
        out.push((m.section_type(&s.name), s, fields));
    }
    Ok(out)
}

/// Draws each section's sample values (no content) and runs the accessibility checker over
/// them. `Err` lists the first blocking problems.
async fn check_samples(pkg: &Package, loaded: &baseline_ext::Loaded) -> Result<(), ApiError> {
    for (name, values) in &pkg.samples {
        let id = Uuid::now_v7();
        let out = Runtime::global()
            .render(
                loaded,
                RenderInput {
                    section_type: name.clone(),
                    section_id: id.to_string(),
                    values: values.to_string(),
                    lang: crate::content::languages::default_cached(),
                },
                Box::new(baseline_ext::NoContent),
                Limits::RENDER,
            )
            .await
            .map_err(|e| {
                bad(
                    "sample_failed",
                    format!("Its sample {name} section failed: {e}"),
                )
            })?;
        let html = baseline_ext::sanitize::sanitize(&out, &id_prefix(id));
        let report = baseline_a11y::check(&html, &baseline_a11y::Context::fragment());
        let problems: Vec<String> = report
            .issues
            .iter()
            .filter(|i| i.severity == baseline_a11y::Severity::Error)
            .take(3)
            .map(|i| i.message.clone())
            .collect();
        if !problems.is_empty() {
            return Err(bad(
                "inaccessible",
                format!(
                    "Its sample {name} section has accessibility problems that block some visitors: {}",
                    problems.join(" ")
                ),
            ));
        }
    }
    Ok(())
}

/// Installs a package on this request's site. Phase 1 installs only from a file, so the
/// package is unsigned: refused unless `allow_unsigned`.
pub async fn install(
    db: &PgPool,
    allow_unsigned: bool,
    actor: Uuid,
    bytes: &[u8],
) -> Result<View, ApiError> {
    if !allow_unsigned {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "unsigned_off",
            "This extension is not signed, and installing unsigned extensions is turned off. A server administrator can allow it by starting Baseline with BASELINE_EXT_ALLOW_UNSIGNED=1.",
        ));
    }
    let site = crate::sites::id(db).await?;
    let pkg = Package::read(bytes).map_err(|e| bad("invalid_package", e.to_string()))?;
    let m = &pkg.manifest;
    let name = m.extension.name.clone();
    if builtin::find(&name).is_some() || RESERVED.contains(&name.as_str()) {
        return Err(bad(
            "reserved_name",
            format!("{name} is the name of a part of Baseline. Rename the extension."),
        ));
    }
    let sections = section_defs(m)?;
    let grants = Grants {
        content_read: !m.access.read.is_empty(),
    };
    let loaded = Runtime::global()
        .load(&pkg.sha256, &pkg.wasm, grants)
        .map_err(|e| bad("invalid_component", format!("It can't be installed. {e}")))?;
    check_samples(&pkg, &loaded).await?;

    let mut tx = db.begin().await?;
    let exists: bool = timing::db(
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM extension WHERE site_id = $1 AND name = $2)",
        )
        .bind(site)
        .bind(&name)
        .fetch_one(&mut *tx),
    )
    .await?;
    if exists {
        return Err(ApiError::conflict(
            "installed",
            format!(
                "{} is already installed. Remove it first to install another copy.",
                m.extension.title
            ),
        ));
    }
    timing::db(
        sqlx::query(
            "INSERT INTO extension (site_id, name, title, description, version, api, publisher,
                                    licence, icon, manifest, package, package_sha256, signed,
                                    source, installed_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, false, 'file', $13)",
        )
        .bind(site)
        .bind(&name)
        .bind(m.extension.title.trim())
        .bind(m.extension.description.trim())
        .bind(&m.extension.version)
        .bind(&m.extension.api)
        .bind(m.extension.publisher.trim())
        .bind(m.extension.licence.trim())
        .bind(icon_or_puzzle(&m.extension.icon))
        .bind(serde_json::to_value(m).map_err(|e| ApiError::internal(e.to_string()))?)
        .bind(bytes)
        .bind(&pkg.sha256)
        .bind(actor)
        .execute(&mut *tx),
    )
    .await?;
    for (i, (machine, s, fields)) in sections.iter().enumerate() {
        timing::db(
            sqlx::query(
                "INSERT INTO extension_section (site_id, extension, machine_name, label, description,
                                                icon, fields, position)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(site)
            .bind(&name)
            .bind(machine)
            .bind(s.label.trim())
            .bind(s.description.trim())
            .bind(icon_or_puzzle(&s.icon))
            .bind(serde_json::to_value(fields).map_err(|e| ApiError::internal(e.to_string()))?)
            .bind(i as i32)
            .execute(&mut *tx),
        )
        .await?;
    }
    crate::auth::audit::record(
        &mut *tx,
        actor,
        "extension.install",
        "extension",
        &name,
        Some(json!({"version": m.extension.version, "sha256": pkg.sha256, "signed": false})),
    )
    .await?;
    let purge = changed(&mut tx, site, &name, &section_names(m)).await?;
    tx.commit().await?;
    purge.send();
    get(db, site, &name)
        .await?
        .ok_or_else(|| ApiError::internal("installed extension vanished"))
}

/// Names no extension may take: Extend's own pages.
const RESERVED: &[&str] = &[
    "updates",
    "available",
    "installed",
    "new",
    "x",
    "baseline",
    "core",
];

fn section_names(m: &Manifest) -> Vec<String> {
    m.sections.iter().map(|s| m.section_type(&s.name)).collect()
}

async fn manifest_of(
    conn: &mut PgConnection,
    site: Uuid,
    name: &str,
) -> sqlx::Result<Option<Manifest>> {
    let v: Option<Value> = timing::db(
        sqlx::query_scalar("SELECT manifest FROM extension WHERE site_id = $1 AND name = $2")
            .bind(site)
            .bind(name)
            .fetch_optional(&mut *conn),
    )
    .await?;
    Ok(v.and_then(|v| serde_json::from_value(v).ok()))
}

/// Turns an extension, or one of Baseline's own modules, on or off on this request's site.
pub async fn set_enabled(db: &PgPool, actor: Uuid, name: &str, on: bool) -> Result<View, ApiError> {
    let site = crate::sites::id(db).await?;
    if let Some(b) = builtin::find(name) {
        let mut off: builtin::Off = crate::admin::settings::store::get(db).await;
        off.off.retain(|n| n != name);
        if !on {
            off.off.push(name.to_owned());
        }
        off.off.sort();
        let mut tx = db.begin().await?;
        crate::admin::settings::store::put(&mut *tx, &off, actor).await?;
        let keys: Vec<String> = b.keys.iter().map(|k| (*k).to_owned()).collect();
        let purge = rerender(&mut tx, site, &keys).await?;
        crate::auth::audit::record(
            &mut *tx,
            actor,
            if on {
                "extension.enable"
            } else {
                "extension.disable"
            },
            "extension",
            name,
            None,
        )
        .await?;
        tx.commit().await?;
        crate::admin::settings::runtime::apply_builtins(&off);
        purge.send();
        return get(db, site, name)
            .await?
            .ok_or_else(|| ApiError::not_found("Extension"));
    }
    let mut tx = db.begin().await?;
    let Some(m) = manifest_of(&mut tx, site, name).await? else {
        return Err(ApiError::not_found("Extension"));
    };
    timing::db(
        sqlx::query(
            "UPDATE extension SET enabled = $3, traps = 0, off_reason = '', updated_at = now()
              WHERE site_id = $1 AND name = $2",
        )
        .bind(site)
        .bind(name)
        .bind(on)
        .execute(&mut *tx),
    )
    .await?;
    crate::auth::audit::record(
        &mut *tx,
        actor,
        if on {
            "extension.enable"
        } else {
            "extension.disable"
        },
        "extension",
        name,
        None,
    )
    .await?;
    let purge = changed(&mut tx, site, name, &section_names(&m)).await?;
    tx.commit().await?;
    purge.send();
    get(db, site, name)
        .await?
        .ok_or_else(|| ApiError::not_found("Extension"))
}

/// Removes an extension from this request's site. Its sections stay in pages, drawn as
/// nothing; installing it again brings them back.
pub async fn remove(db: &PgPool, actor: Uuid, name: &str) -> Result<(), ApiError> {
    let site = crate::sites::id(db).await?;
    if builtin::find(name).is_some() {
        return Err(bad(
            "built_in",
            "This is part of Baseline, so it can't be removed. Turn it off instead.",
        ));
    }
    let mut tx = db.begin().await?;
    let Some(m) = manifest_of(&mut tx, site, name).await? else {
        return Err(ApiError::not_found("Extension"));
    };
    let sha: Option<String> = timing::db(
        sqlx::query_scalar(
            "DELETE FROM extension WHERE site_id = $1 AND name = $2 RETURNING package_sha256",
        )
        .bind(site)
        .bind(name)
        .fetch_optional(&mut *tx),
    )
    .await?;
    timing::db(
        sqlx::query("DELETE FROM extension_fragment WHERE site_id = $1 AND extension = $2")
            .bind(site)
            .bind(name)
            .execute(&mut *tx),
    )
    .await?;
    crate::auth::audit::record(
        &mut *tx,
        actor,
        "extension.remove",
        "extension",
        name,
        Some(json!({"version": m.extension.version})),
    )
    .await?;
    let purge = changed(&mut tx, site, name, &section_names(&m)).await?;
    tx.commit().await?;
    purge.send();
    if let Some(sha) = sha {
        let still: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM extension WHERE package_sha256 = $1)")
                .bind(&sha)
                .fetch_one(db)
                .await
                .unwrap_or(true);
        if !still {
            Runtime::global().forget(&sha);
        }
    }
    Ok(())
}

/// After an extension changed on `site`: drop the pages that show it or its section types and
/// queue them to be drawn again now.
async fn changed(
    conn: &mut PgConnection,
    site: Uuid,
    name: &str,
    sections: &[String],
) -> sqlx::Result<Purge> {
    let mut keys = vec![format!("ext:{name}")];
    keys.extend(sections.iter().map(|s| format!("section_type:{s}")));
    rerender(conn, site, &keys).await
}

async fn rerender(conn: &mut PgConnection, site: Uuid, keys: &[String]) -> sqlx::Result<Purge> {
    if keys.is_empty() {
        return Ok(Purge::default());
    }
    let pages: Vec<(Uuid, String)> = timing::db(
        sqlx::query_as(
            "SELECT DISTINCT item_id, lang FROM rendered_page
              WHERE site_id = $1 AND dependencies && $2::text[] AND item_id IS NOT NULL",
        )
        .bind(site)
        .bind(keys)
        .fetch_all(&mut *conn),
    )
    .await?;
    let purge = crate::content::render::invalidate(conn, Some(site), keys)
        .await
        .map_err(|p| sqlx::Error::Protocol(p.title))?;
    if !pages.is_empty() {
        jobs::enqueue(
            &mut *conn,
            Job::new(RENDER_JOB, json!({ "pages": pages })).site(Some(site)),
        )
        .await?;
    }
    Ok(purge)
}

// ---- The re-render job --------------------------------------------------------------------

pub fn handlers(h: Handlers) -> Handlers {
    h.on(RENDER_JOB, |db, payload| {
        Box::pin(async move {
            let pages: Vec<(Uuid, String)> =
                serde_json::from_value(payload["pages"].clone()).unwrap_or_default();
            for (item, lang) in pages {
                let mut tx = db.begin().await?;
                if lang.is_empty() {
                    crate::content::render::render_item(&mut tx, item)
                        .await
                        .map_err(|p| anyhow::anyhow!("{}", p.title))?;
                } else {
                    crate::content::render::render_translated(&mut tx, item, &lang)
                        .await
                        .map_err(|p| anyhow::anyhow!("{}", p.title))?;
                }
                tx.commit().await?;
            }
            Ok(())
        })
    })
}

/// Queues a page whose extension sections a visitor's request could not draw.
pub async fn queue_page(
    conn: &mut PgConnection,
    site: Uuid,
    item: Uuid,
    lang: &str,
) -> sqlx::Result<()> {
    jobs::enqueue(
        &mut *conn,
        Job::new(RENDER_JOB, json!({ "pages": [[item, lang]] }))
            .site(Some(site))
            .dedupe(format!("{RENDER_JOB}:{item}:{lang}")),
    )
    .await
    .map(|_| ())
}

// ---- The request path ----------------------------------------------------------------------

tokio::task_local! {
    /// Set while a visitor's request is being answered: extension code must not run. True once
    /// a section had no stored fragment.
    static REQUEST_PATH: Arc<AtomicBool>;
}

/// Runs `f` as a visitor's request: extension sections come only from stored fragments.
pub async fn on_request_path<F: std::future::Future>(f: F) -> F::Output {
    REQUEST_PATH
        .scope(Arc::new(AtomicBool::new(false)), f)
        .await
}

/// Whether this is a visitor's request.
pub fn request_path() -> bool {
    REQUEST_PATH.try_with(|_| ()).is_ok()
}

/// Whether a section on the page being drawn for a visitor had no stored fragment, so the page
/// must not be stored.
pub fn missed() -> bool {
    REQUEST_PATH
        .try_with(|m| m.load(Ordering::Relaxed))
        .unwrap_or(false)
}

fn mark_missed() {
    let _ = REQUEST_PATH.try_with(|m| m.store(true, Ordering::Relaxed));
}

// ---- Drawing a section ---------------------------------------------------------------------

/// `s-1a2b3c4d5e6f`: the id prefix the core sections use, for this section.
pub fn id_prefix(id: Uuid) -> String {
    format!("s-{}", &id.simple().to_string()[20..])
}

#[derive(sqlx::FromRow)]
struct LiveExt {
    version: String,
    manifest: Value,
    package_sha256: String,
    traps: i32,
}

/// Draws an extension's section (`<ext>.<section>`): from its stored fragment, or (not on a
/// visitor's request) in the sandbox. Anything that goes wrong draws nothing.
pub async fn render_section(
    conn: &mut PgConnection,
    site_id: Uuid,
    s: &Section,
    deps: &mut BTreeSet<String>,
) -> CResult<String> {
    let Some((ext, local)) = s.section_type.split_once('.') else {
        return Ok(String::new());
    };
    deps.insert(format!("ext:{ext}"));
    let live: Option<LiveExt> = timing::db(
        sqlx::query_as(
            "SELECT version, manifest, package_sha256, traps FROM extension
              WHERE site_id = $1 AND name = $2 AND enabled",
        )
        .bind(site_id)
        .bind(ext)
        .fetch_optional(&mut *conn),
    )
    .await?;
    let Some(live) = live else {
        return Ok(String::new());
    };
    let lang = crate::theme::page_lang()
        .map(|p| p.lang.clone())
        .unwrap_or_else(crate::content::languages::default_cached);
    let values = serde_json::to_string(&s.values)?;
    let hash = baseline_ext::sha256_hex(format!("{local}\n{lang}\n{values}").as_bytes());
    let hit: Option<(String, Vec<String>)> = timing::db(
        sqlx::query_as(
            "SELECT html, dependencies FROM extension_fragment
              WHERE site_id = $1 AND section_id = $2 AND extension = $3 AND version = $4
                AND values_hash = $5",
        )
        .bind(site_id)
        .bind(s.id)
        .bind(ext)
        .bind(&live.version)
        .bind(&hash)
        .fetch_optional(&mut *conn),
    )
    .await?;
    if let Some((html, fdeps)) = hit {
        deps.extend(fdeps);
        return Ok(html);
    }
    if request_path() {
        // Never run extension code while a visitor waits.
        mark_missed();
        return Ok(String::new());
    }
    let Ok(manifest) = serde_json::from_value::<Manifest>(live.manifest) else {
        return Ok(String::new());
    };
    let grants = Grants {
        content_read: !manifest.access.read.is_empty(),
    };
    let loaded = match Runtime::global().cached(&live.package_sha256, grants) {
        Some(l) => Ok(l),
        None => {
            let bytes: Vec<u8> = timing::db(
                sqlx::query_scalar(
                    "SELECT package FROM extension WHERE site_id = $1 AND name = $2",
                )
                .bind(site_id)
                .bind(ext)
                .fetch_one(&mut *conn),
            )
            .await?;
            Package::read(&bytes)
                .map_err(|e| ExtError::Invalid(e.to_string()))
                .and_then(|p| Runtime::global().load(&live.package_sha256, &p.wasm, grants))
        }
    };
    let input = RenderInput {
        section_type: local.to_owned(),
        section_id: s.id.to_string(),
        values,
        lang,
    };
    let mut read = BTreeSet::new();
    let out = match loaded {
        Ok(loaded) => {
            draw(
                conn,
                site_id,
                &manifest.access.read,
                &loaded,
                input,
                &mut read,
            )
            .await
        }
        Err(e) => Err(e),
    };
    match out {
        Ok(raw) => {
            let clean = baseline_ext::sanitize::sanitize(&raw, &id_prefix(s.id));
            let html = format!(
                "<div class=\"section-{}-{}\">\n{clean}</div>\n",
                ext.replace('_', "-"),
                local.replace('_', "-")
            );
            let read: Vec<String> = read.into_iter().collect();
            timing::db(
                sqlx::query(
                    "INSERT INTO extension_fragment (site_id, section_id, extension, version,
                                                     values_hash, html, dependencies)
                     VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT DO NOTHING",
                )
                .bind(site_id)
                .bind(s.id)
                .bind(ext)
                .bind(&live.version)
                .bind(&hash)
                .bind(&html)
                .bind(&read)
                .execute(&mut *conn),
            )
            .await?;
            deps.extend(read);
            if live.traps > 0 {
                timing::db(
                    sqlx::query("UPDATE extension SET traps = 0 WHERE site_id = $1 AND name = $2")
                        .bind(site_id)
                        .bind(ext)
                        .execute(&mut *conn),
                )
                .await?;
            }
            Ok(html)
        }
        Err(e) => {
            tracing::error!(extension = ext, section = %s.id, error = %e, "extensions: a section failed to draw");
            deps.extend(read);
            if e.is_trap() {
                trapped(conn, site_id, ext, &e.to_string()).await?;
            }
            Ok(String::new())
        }
    }
}

/// Counts a crash; the third in a row turns the extension off.
async fn trapped(conn: &mut PgConnection, site: Uuid, name: &str, why: &str) -> CResult<()> {
    let off: Option<bool> = timing::db(
        sqlx::query_scalar(
            "UPDATE extension SET traps = traps + 1,
                    enabled = enabled AND traps + 1 < $3,
                    off_reason = CASE WHEN traps + 1 >= $3
                                      THEN 'Baseline turned it off after it failed three times in a row. ' || $4
                                      ELSE off_reason END,
                    updated_at = now()
              WHERE site_id = $1 AND name = $2
          RETURNING NOT enabled",
        )
        .bind(site)
        .bind(name)
        .bind(TRAPS_OFF)
        .bind(why)
        .fetch_optional(&mut *conn),
    )
    .await?;
    if off == Some(true) {
        tracing::warn!(
            extension = name,
            "extensions: turned off after repeated failures"
        );
        let m = manifest_of(conn, site, name).await?;
        let sections = m.as_ref().map(section_names).unwrap_or_default();
        // The pages are sent to the edge purge when the job draws them again.
        let _ = changed(conn, site, name, &sections).await?;
    }
    Ok(())
}

// ---- Content reads -------------------------------------------------------------------------

enum Req {
    Get(String, oneshot::Sender<Option<Item>>),
    List(String, u32, oneshot::Sender<Vec<Item>>),
}

/// The guest's reads, sent to [`draw`]'s loop, which answers them on the page's own connection
/// (inside its transaction).
struct Proxy(mpsc::Sender<Req>);

impl ContentRead for Proxy {
    fn get(&mut self, id: String) -> baseline_ext::runtime::BoxFuture<'_, Option<Item>> {
        let tx = self.0.clone();
        Box::pin(async move {
            let (r, rx) = oneshot::channel();
            if tx.send(Req::Get(id, r)).await.is_err() {
                return None;
            }
            rx.await.unwrap_or(None)
        })
    }
    fn list(&mut self, t: String, limit: u32) -> baseline_ext::runtime::BoxFuture<'_, Vec<Item>> {
        let tx = self.0.clone();
        Box::pin(async move {
            let (r, rx) = oneshot::channel();
            if tx.send(Req::List(t, limit, r)).await.is_err() {
                return Vec::new();
            }
            rx.await.unwrap_or_default()
        })
    }
}

async fn draw(
    conn: &mut PgConnection,
    site: Uuid,
    may_read: &[String],
    loaded: &baseline_ext::Loaded,
    input: RenderInput,
    read: &mut BTreeSet<String>,
) -> Result<String, ExtError> {
    let (tx, mut rx) = mpsc::channel::<Req>(1);
    let fut = Runtime::global().render(loaded, input, Box::new(Proxy(tx)), Limits::RENDER);
    tokio::pin!(fut);
    loop {
        tokio::select! {
            biased;
            out = &mut fut => return out,
            Some(req) = rx.recv() => answer(conn, site, may_read, req, read).await,
        }
    }
}

#[derive(sqlx::FromRow)]
struct ItemRow {
    id: Uuid,
    type_name: String,
    title: String,
    path: String,
    field_values: Value,
    published_at: Option<DateTime<Utc>>,
}

impl From<ItemRow> for Item {
    fn from(r: ItemRow) -> Item {
        Item {
            id: r.id.to_string(),
            type_name: r.type_name,
            title: r.title,
            path: r.path,
            values: r.field_values.to_string(),
            published_at: r.published_at.map(|t| t.to_rfc3339()).unwrap_or_default(),
        }
    }
}

const ITEM_SQL: &str = "SELECT i.id, i.type AS type_name, r.title, i.path, r.field_values,
        i.published_at
   FROM content_item i
   JOIN content_revision r ON r.id = i.published_revision_id
  WHERE i.site_id = $1 AND i.trashed_at IS NULL";

fn may(may_read: &[String], type_name: &str) -> bool {
    may_read.iter().any(|t| t == "*" || t == type_name)
}

async fn answer(
    conn: &mut PgConnection,
    site: Uuid,
    may_read: &[String],
    req: Req,
    read: &mut BTreeSet<String>,
) {
    match req {
        Req::Get(id, reply) => {
            let Ok(id) = Uuid::parse_str(id.trim()) else {
                let _ = reply.send(None);
                return;
            };
            read.insert(format!("item:{id}"));
            let row: Option<ItemRow> = sqlx::query_as(&format!("{ITEM_SQL} AND i.id = $2"))
                .bind(site)
                .bind(id)
                .fetch_optional(&mut *conn)
                .await
                .ok()
                .flatten();
            let _ = reply.send(row.filter(|r| may(may_read, &r.type_name)).map(Into::into));
        }
        Req::List(t, limit, reply) => {
            if !may(may_read, &t) {
                let _ = reply.send(Vec::new());
                return;
            }
            read.insert(format!("listing:{t}"));
            let rows: Vec<ItemRow> = sqlx::query_as(&format!(
                "{ITEM_SQL} AND i.type = $2 ORDER BY i.published_at DESC NULLS LAST, i.id LIMIT $3"
            ))
            .bind(site)
            .bind(&t)
            .bind(i64::from(limit.clamp(1, 50)))
            .fetch_all(&mut *conn)
            .await
            .unwrap_or_default();
            let _ = reply.send(rows.into_iter().map(Into::into).collect());
        }
    }
}
