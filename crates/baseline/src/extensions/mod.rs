//! Extensions (E01 to E04): install from a file or the registry, section types, turn on and off,
//! update, remove.
//!
//! The runtime (WebAssembly, the precompile cache, limits, the sanitiser) is the
//! `baseline-ext` crate; this module keeps extensions per site and puts what they draw in the
//! page store. See docs/extensions.md.
//!
//! - **Per site.** An extension is installed on one site (`extension`, keyed by site and name).
//!   Its section types (`<name>.<section>`, `extension_section`) exist on that site only:
//!   [`SECTION_TYPES_SQL`] adds them to `content::types::section_types` while it is on.
//! - **Signed or unsigned.** An install from the registry is signed (checked against the root
//!   and publisher keys: [`registry`], [`updates`]). Every install from a file is unsigned. It is
//!   refused unless the server runs with `BASELINE_EXT_ALLOW_UNSIGNED=1`
//!   (`Config::allow_unsigned_extensions`), and it carries "Unsigned" for good.
//! - **Remove keeps everything for 30 days** ([`remove`], [`HOLD_DAYS`]): its items are held out
//!   of sight, installing it again brings them back, and [`sweep`] deletes them after.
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
//! - **Pages and permissions** (API 1.3, [`pages`]): admin pages Baseline draws from the
//!   manifest, with the extension's data, in the menu of the section they name; and permissions
//!   that get their own group on People › Roles.
pub mod admin;
pub mod admin_registry;
pub mod api;
pub mod builtin;
pub mod cron;
pub mod hooks;
pub mod kv;
pub mod net;
pub mod pages;
#[cfg(test)]
mod phase2_tests;
#[cfg(test)]
mod phase3_tests;
#[cfg(test)]
mod phase4_tests;
#[cfg(test)]
mod phase5_tests;
pub mod registry;
pub mod settings;
#[cfg(test)]
pub(crate) mod tests;
pub mod tools;
pub mod updates;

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

/// For a content type `c`: not one of a removed extension's, held for 30 days (hidden from
/// Structure, listings and the New content picker).
pub const NOT_HELD_TYPE: &str = "NOT EXISTS (SELECT 1 FROM extension x WHERE x.site_id = c.site_id
    AND x.name = c.extension AND x.removed_at IS NOT NULL)";

/// Deletes for good what was removed more than [`HOLD_DAYS`] ago ([`sweep`]); hourly.
pub const SWEEP_JOB: &str = "extensions.sweep";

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
    /// Installed from the registry (signed), not from a file.
    pub from_registry: bool,
    pub adds: Vec<Adds>,
    pub access: Vec<AccessLine>,
    /// Content types it may read (`content-read`); `*` for any.
    pub reads: Vec<String>,
    /// What it sends off the site, and where: "Sends … to date.nager.at" (E01, E02). Empty
    /// when it names no hosts.
    pub sends: String,
    /// Hosts it may send requests to.
    pub hosts: Vec<String>,
    /// Its scheduled jobs and how they last went (API 1.2). Filled by [`get`].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub jobs: Vec<cron::JobView>,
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
    source: String,
    installed_at: DateTime<Utc>,
    installed_by: Option<String>,
}

const ROW_SQL: &str = "SELECT e.name, e.title, e.description, e.version, e.api, e.publisher,
        e.licence, e.icon, e.manifest, e.signed, e.enabled, e.off_reason, e.source, e.installed_at,
        COALESCE(NULLIF(pe.name, ''), pe.email, a.name) AS installed_by
   FROM extension e
   LEFT JOIN person pe ON pe.id = e.installed_by
   LEFT JOIN agent a ON a.id = e.installed_by
  WHERE e.site_id = $1 AND e.removed_at IS NULL";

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
pub(crate) fn plural(label: &str) -> String {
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

/// What a manifest adds and can reach, in E02's words.
pub(crate) struct Described {
    pub adds: Vec<Adds>,
    pub access: Vec<AccessLine>,
    pub reads: Vec<String>,
    pub sends: String,
    pub hosts: Vec<String>,
}

/// Content type names as people know them, plural ("Events"): its own from the manifest (it
/// may not be installed yet), the site's from the site.
pub(crate) async fn labels(
    db: &PgPool,
    site: Uuid,
    m: &Manifest,
    names: &[String],
) -> sqlx::Result<Vec<String>> {
    let found = type_labels(db, site, names).await?;
    Ok(names
        .iter()
        .zip(found)
        .map(|(n, l)| {
            m.content_types
                .iter()
                .find(|t| m.content_type(&t.name) == *n)
                .map(|t| plural(&t.label))
                .unwrap_or(l)
        })
        .collect())
}

/// Its own content types by full name (`hello.event`); others as written.
pub(crate) fn full_types(m: &Manifest, list: &[String]) -> Vec<String> {
    list.iter()
        .map(|t| {
            if t != "*" && m.content_types.iter().any(|c| &c.name == t) {
                m.content_type(t)
            } else {
                t.clone()
            }
        })
        .collect()
}

/// Every content type's (machine name, label) on `site` among `names`.
async fn site_type_labels(
    db: &PgPool,
    site: Uuid,
    names: &[String],
) -> sqlx::Result<Vec<(String, String)>> {
    timing::db(
        sqlx::query_as(
            "SELECT machine_name, label FROM content_type
              WHERE site_id = $1 AND machine_name = ANY ($2)",
        )
        .bind(site)
        .bind(names)
        .fetch_all(db),
    )
    .await
}

/// [`describe`], with the site's content type labels already read (`known`), for lists.
pub(crate) async fn describe_in(
    db: &PgPool,
    site: Uuid,
    m: Option<&Manifest>,
    known: Option<&[(String, String)]>,
) -> sqlx::Result<Described> {
    let Some(m) = m else {
        return Ok(Described {
            adds: Vec::new(),
            access: vec![
                AccessLine {
                    icon: "eye",
                    words: "Reads no content".into(),
                },
                AccessLine {
                    icon: "pencil",
                    words: "Changes no content".into(),
                },
                AccessLine {
                    icon: "shield-check",
                    words: "Sends no data off the site".into(),
                },
            ],
            reads: Vec::new(),
            sends: String::new(),
            hosts: Vec::new(),
        });
    };
    let add = |kind: &'static str, name: String, label: &str| Adds {
        kind,
        name,
        label: label.to_owned(),
        lead: String::new(),
        href: String::new(),
    };
    let mut adds: Vec<Adds> = m
        .content_types
        .iter()
        .map(|t| add("content_type", m.content_type(&t.name), &t.label))
        .collect();
    adds.extend(
        m.sections
            .iter()
            .map(|s| add("section", m.section_type(&s.name), &s.label)),
    );
    adds.extend(m.listings.iter().map(|l| {
        add(
            "listing",
            format!("{}.{}", m.extension.name, l.name),
            &l.label,
        )
    }));
    adds.extend(
        m.tools
            .iter()
            .map(|t| add("tool", format!("{}.{}", m.extension.name, t.name), &t.title)),
    );
    adds.extend(m.field_types.iter().map(|f| {
        add(
            "field_type",
            format!("{}.{}", m.extension.name, f.name),
            &f.label,
        )
    }));
    // Pages in the menu (API 1.3): "Two pages under Content: …". Sub-pages hang off them.
    adds.extend(m.pages.iter().filter(|p| p.in_menu()).map(|p| {
        Adds {
            kind: "page",
            name: format!("{}/{}", m.extension.name, p.name),
            label: p.title.clone(),
            lead: baseline_ui::Section::from_slug(&p.section)
                .map(|s| s.label().to_owned())
                .unwrap_or_default(),
            href: String::new(),
        }
    }));
    let reads = full_types(m, &m.access.read);
    let writes = full_types(m, &m.access.write);
    // The site's labels for the types it names, in one query (or from the caller's list).
    let site_labels: Vec<(String, String)> = match known {
        Some(k) => k.to_vec(),
        None => {
            let mut need: Vec<String> = reads
                .iter()
                .chain(&writes)
                .filter(|t| {
                    *t != "*"
                        && !m
                            .content_types
                            .iter()
                            .any(|c| m.content_type(&c.name) == **t)
                })
                .cloned()
                .collect();
            need.sort();
            need.dedup();
            if need.is_empty() {
                Vec::new()
            } else {
                site_type_labels(db, site, &need).await?
            }
        }
    };
    let name_of = |list: &[String]| -> Vec<String> {
        list.iter()
            .map(|n| {
                m.content_types
                    .iter()
                    .find(|t| m.content_type(&t.name) == *n)
                    .map(|t| plural(&t.label))
                    .or_else(|| {
                        site_labels
                            .iter()
                            .find(|(k, _)| k == n)
                            .map(|(_, l)| plural(l))
                    })
                    .unwrap_or_else(|| n.clone())
            })
            .collect()
    };
    let mut access = Vec::new();
    if reads.iter().any(|r| r == "*") {
        access.push(AccessLine {
            icon: "eye",
            words: "Reads all published content".into(),
        });
    } else if !reads.is_empty() {
        access.push(AccessLine {
            icon: "eye",
            words: format!("Reads {}", and_list(&name_of(&reads))),
        });
    } else {
        access.push(AccessLine {
            icon: "eye",
            words: "Reads no content".into(),
        });
    }
    if writes.is_empty() {
        access.push(AccessLine {
            icon: "pencil",
            words: "Changes no content".into(),
        });
    } else {
        access.push(AccessLine {
            icon: "pencil",
            words: format!("Makes drafts of {}", and_list(&name_of(&writes))),
        });
    }
    let sends = sends_words(Some(m));
    if sends.is_empty() {
        access.push(AccessLine {
            icon: "shield-check",
            words: "Sends no data off the site".into(),
        });
    } else {
        access.push(AccessLine {
            icon: "globe",
            words: sends.clone(),
        });
    }
    Ok(Described {
        adds,
        access,
        reads,
        sends,
        hosts: m.access.http.clone(),
    })
}

async fn view_of(
    db: &PgPool,
    site: Uuid,
    r: Row,
    known: Option<&[(String, String)]>,
) -> sqlx::Result<View> {
    let m: Option<Manifest> = serde_json::from_value(r.manifest).ok();
    let d = describe_in(db, site, m.as_ref(), known).await?;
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
        from_registry: r.source == "registry",
        adds: d.adds,
        access: d.access,
        reads: d.reads,
        sends: d.sends,
        hosts: d.hosts,
        jobs: Vec::new(),
    })
}

/// "Sends the country code in its settings to date.nager.at": the manifest's own sentence when
/// it names its hosts, else "Sends data to" them.
fn sends_words(m: Option<&Manifest>) -> String {
    let Some(m) = m.filter(|m| !m.access.http.is_empty()) else {
        return String::new();
    };
    let purpose = m.access.http_purpose.trim().trim_end_matches('.');
    if !purpose.is_empty() && m.access.http.iter().all(|h| purpose.contains(h.as_str())) {
        format!("{purpose}.")
    } else if !purpose.is_empty() {
        format!("{purpose}, to {}.", and_list(&m.access.http))
    } else {
        format!("Sends data to {}.", and_list(&m.access.http))
    }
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
        from_registry: false,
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
        sends: String::new(),
        hosts: Vec::new(),
        jobs: Vec::new(),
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
    // Every content type label once, for all of them.
    let known: Vec<(String, String)> = if rows.is_empty() {
        Vec::new()
    } else {
        timing::db(
            sqlx::query_as("SELECT machine_name, label FROM content_type WHERE site_id = $1")
                .bind(site)
                .fetch_all(db),
        )
        .await?
    };
    for r in rows {
        out.push(view_of(db, site, r, Some(&known)).await?);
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
        Some(r) => {
            let mut v = view_of(db, site, r, None).await?;
            v.jobs = cron::list(db, site, &v.name).await?;
            Ok(Some(v))
        }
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

/// A content error as an API error.
pub(crate) fn api(p: crate::content::error::Problem) -> ApiError {
    ApiError::new(p.status, p.kind, p.detail.unwrap_or(p.title))
}

/// Fields from the manifest, with each of its own field types (`kind = "location"`) spread into
/// its parts (`place__address`, …), marked with their group.
pub(crate) fn expand_fields(
    m: &Manifest,
    raw: &[Value],
    whose: &str,
) -> Result<Vec<FieldDef>, ApiError> {
    let mut out = Vec::new();
    for f in raw {
        let kind = f.get("kind").and_then(Value::as_str).unwrap_or("");
        if let Some(ft) = m.field_types.iter().find(|t| t.name == kind) {
            let name = f.get("name").and_then(Value::as_str).unwrap_or("");
            let label = f.get("label").and_then(Value::as_str).unwrap_or(name);
            let required = f.get("required").and_then(Value::as_bool).unwrap_or(false);
            for part in &ft.parts {
                let mut p = part.clone();
                let pname = part.get("name").and_then(Value::as_str).unwrap_or("");
                let plabel = part.get("label").and_then(Value::as_str).unwrap_or(pname);
                p["name"] = json!(format!("{name}__{pname}"));
                p["label"] = json!(format!("{label}: {plabel}"));
                p["required"] = json!(
                    required
                        && part
                            .get("required")
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                );
                p["group"] = json!({"field": name, "label": label,
                                    "field_type": format!("{}.{}", m.extension.name, ft.name)});
                out.push(p);
            }
        } else {
            out.push(f.clone());
        }
    }
    let fields: Vec<FieldDef> = serde_json::from_value(Value::Array(out)).map_err(|e| {
        bad(
            "invalid_manifest",
            format!("The fields of {whose} are not Baseline fields: {e}."),
        )
    })?;
    let mut errors = Vec::new();
    crate::content::schema::check_fields("fields", &fields, &mut errors);
    if let Some(e) = errors.first() {
        return Err(bad(
            "invalid_manifest",
            format!("{whose} has a field problem: {}", e.message),
        ));
    }
    Ok(fields)
}

/// Section types checked against the content schema, with the extension's prefix.
fn section_defs(m: &Manifest) -> Result<Vec<SectionToAdd<'_>>, ApiError> {
    let mut out = Vec::new();
    for s in &m.sections {
        let fields = expand_fields(m, &s.fields, &format!("the section {}", s.name))?;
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

/// Who vouched for a package: a publisher the registry lists, whose key signed it.
#[derive(Clone, Debug)]
pub struct Signer {
    /// The publisher's name as the registry gives it (shown as the Publisher on E02).
    pub publisher: String,
    /// Its key's id.
    pub key_id: String,
}

/// A manifest's parts, checked against Baseline's schema, ready to write.
pub(crate) struct Prepared {
    sections: Vec<(String, baseline_ext::SectionDef, Vec<FieldDef>)>,
    types: Vec<(baseline_ext::manifest::ContentTypeDef, Vec<FieldDef>)>,
}

/// Checks what a manifest adds against Baseline's own schema and permissions.
pub(crate) fn prepare(m: &Manifest) -> Result<Prepared, ApiError> {
    let sections = section_defs(m)?
        .into_iter()
        .map(|(n, s, f)| (n, s.clone(), f))
        .collect();
    let mut types = Vec::new();
    for t in &m.content_types {
        // Every content type has a title, first; the manifest lists the rest.
        let mut raw = vec![json!({"name": "title", "label": "Title", "kind": "text",
                                  "required": true, "max_length": 80})];
        raw.extend(
            t.fields
                .iter()
                .filter(|f| f.get("name").and_then(Value::as_str) != Some("title"))
                .cloned(),
        );
        types.push((
            t.clone(),
            expand_fields(m, &raw, &format!("the content type {}", t.name))?,
        ));
    }
    settings::fields_of(m)?;
    for t in &m.tools {
        if let Some(p) = &t.permission
            && p.contains('.')
            && tools::permission(p).is_none()
        {
            return Err(bad(
                "invalid_manifest",
                format!(
                    "The tool {} needs the permission {p:?}, which Baseline doesn't have.",
                    t.name
                ),
            ));
        }
    }
    for p in &m.pages {
        if p.permission.contains('.') && tools::permission(&p.permission).is_none() {
            return Err(bad(
                "invalid_manifest",
                format!(
                    "The page {} needs the permission {:?}, which Baseline doesn't have.",
                    p.name, p.permission
                ),
            ));
        }
        for f in &p.filters {
            if pages::RESERVED_QUERY.contains(&f.name.as_str()) {
                return Err(bad(
                    "invalid_manifest",
                    format!(
                        "The page {} has a filter called {}: pick another name.",
                        p.name, f.name
                    ),
                ));
            }
        }
    }
    Ok(Prepared { sections, types })
}

/// Compiles the component with what the manifest grants and checks its samples.
pub(crate) async fn load_checked(pkg: &Package) -> Result<(), ApiError> {
    let loaded = Runtime::global()
        .load(&pkg.sha256, &pkg.wasm, Grants::of(&pkg.manifest))
        .map_err(|e| bad("invalid_component", format!("It can't be installed. {e}")))?;
    if !pkg.manifest.pages.is_empty() && !loaded.exports().contains(&"pages") {
        return Err(bad(
            "invalid_component",
            "It can't be installed. Its manifest adds pages, but its component has no data for them: export pages (API 1.3).",
        ));
    }
    check_samples(pkg, &loaded).await
}

/// Installs a package from a file on this request's site. Unsigned: refused unless
/// `allow_unsigned`.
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
    let pkg = Package::read(bytes).map_err(|e| bad("invalid_package", e.to_string()))?;
    install_package(db, actor, &pkg, bytes, None).await
}

/// Installs a checked package on this request's site: signed by `signer` (from the
/// registry), or unsigned (from a file). One removed in the last 30 days comes back, with its
/// content, as this version.
pub(crate) async fn install_package(
    db: &PgPool,
    actor: Uuid,
    pkg: &Package,
    bytes: &[u8],
    signer: Option<Signer>,
) -> Result<View, ApiError> {
    let site = crate::sites::id(db).await?;
    let m = &pkg.manifest;
    let name = m.extension.name.clone();
    if is_lab(m) && !lab_allowed() {
        return Err(bad(
            "test_only",
            "This is Lab, an extension that misbehaves on purpose for Baseline's own tests. It can't be installed on a site. (A test server can allow it with BASELINE_EXT_ALLOW_LAB=1.)",
        ));
    }
    if builtin::find(&name).is_some() || RESERVED.contains(&name.as_str()) {
        return Err(bad(
            "reserved_name",
            format!("{name} is the name of a part of Baseline. Rename the extension."),
        ));
    }
    let prepared = prepare(m)?;
    load_checked(pkg).await?;

    let held: Option<Option<DateTime<Utc>>> = timing::db(
        sqlx::query_scalar("SELECT removed_at FROM extension WHERE site_id = $1 AND name = $2")
            .bind(site)
            .bind(&name)
            .fetch_optional(db),
    )
    .await?;
    match held {
        Some(None) => {
            return Err(ApiError::conflict(
                "installed",
                format!(
                    "{} is already installed. Remove it first to install another copy.",
                    m.extension.title
                ),
            ));
        }
        Some(Some(_)) => {
            // Removed in the last 30 days: it comes back.
            updates::apply(db, site, actor, pkg, bytes, signer, &prepared, true).await?;
            return get(db, site, &name)
                .await?
                .ok_or_else(|| ApiError::internal("installed extension vanished"));
        }
        None => {}
    }
    let mut tx = db.begin().await?;
    let (publisher, key_id, source) = match &signer {
        Some(s) => (s.publisher.as_str(), s.key_id.as_str(), "registry"),
        None => (m.extension.publisher.trim(), "", "file"),
    };
    timing::db(
        sqlx::query(
            "INSERT INTO extension (site_id, name, title, description, version, api, publisher,
                                    licence, icon, manifest, package, package_sha256, signed,
                                    source, installed_by, publisher_key)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)
             ON CONFLICT (site_id, name) DO NOTHING",
        )
        .bind(site)
        .bind(&name)
        .bind(m.extension.title.trim())
        .bind(m.extension.description.trim())
        .bind(&m.extension.version)
        .bind(&m.extension.api)
        .bind(publisher)
        .bind(m.extension.licence.trim())
        .bind(icon_or_puzzle(&m.extension.icon))
        .bind(serde_json::to_value(m).map_err(|e| ApiError::internal(e.to_string()))?)
        .bind(bytes)
        .bind(&pkg.sha256)
        .bind(signer.is_some())
        .bind(source)
        .bind(actor)
        .bind(key_id)
        .execute(&mut *tx),
    )
    .await?;
    write_parts(&mut tx, site, &name, m, &prepared, None).await?;
    crate::auth::audit::record(
        &mut *tx,
        actor,
        "extension.install",
        "extension",
        &name,
        Some(json!({"version": m.extension.version, "sha256": pkg.sha256,
                    "signed": signer.is_some(), "publisher_key": key_id})),
    )
    .await?;
    let purge = changed(&mut tx, site, &name, &section_names(m)).await?;
    tx.commit().await?;
    purge.send();
    tools::refresh_site(db).await;
    get(db, site, &name)
        .await?
        .ok_or_else(|| ApiError::internal("installed extension vanished"))
}

/// Writes what a manifest adds (content types, listings, tools, section types, jobs) for
/// extension `name` on `site`. With `old`, the installed manifest, it brings them up to date:
/// what the new one drops goes, what it keeps is changed in place (a job keeps how it last
/// went). The caller has checked that nothing dropped is in use.
pub(crate) async fn write_parts(
    conn: &mut PgConnection,
    site: Uuid,
    name: &str,
    m: &Manifest,
    p: &Prepared,
    old: Option<&Manifest>,
) -> Result<(), ApiError> {
    if let Some(old) = old {
        let keep: Vec<String> = m
            .listings
            .iter()
            .map(|l| format!("{name}.{}", l.name))
            .collect();
        timing::db(
            sqlx::query(
                "DELETE FROM listing WHERE site_id = $1 AND extension = $2
                   AND machine_name <> ALL ($3)",
            )
            .bind(site)
            .bind(name)
            .bind(&keep)
            .execute(&mut *conn),
        )
        .await?;
        let dropped: Vec<String> = old
            .content_types
            .iter()
            .filter(|t| !m.content_types.iter().any(|n| n.name == t.name))
            .map(|t| old.content_type(&t.name))
            .collect();
        if !dropped.is_empty() {
            timing::db(
                sqlx::query(
                    "DELETE FROM content_type WHERE site_id = $1 AND extension = $2
                       AND machine_name = ANY ($3)",
                )
                .bind(site)
                .bind(name)
                .bind(&dropped)
                .execute(&mut *conn),
            )
            .await?;
        }
        for q in [
            "DELETE FROM extension_tool WHERE site_id = $1 AND extension = $2",
            "DELETE FROM extension_section WHERE site_id = $1 AND extension = $2",
        ] {
            timing::db(sqlx::query(q).bind(site).bind(name).execute(&mut *conn)).await?;
        }
    }
    for (t, fields) in &p.types {
        let machine = m.content_type(&t.name);
        let owner: Option<Option<String>> = timing::db(
            sqlx::query_scalar(
                "SELECT extension FROM content_type WHERE site_id = $1 AND machine_name = $2",
            )
            .bind(site)
            .bind(&machine)
            .fetch_optional(&mut *conn),
        )
        .await?;
        let fields = serde_json::to_value(fields).map_err(|e| ApiError::internal(e.to_string()))?;
        match owner {
            Some(Some(o)) if o == name => {
                timing::db(
                    sqlx::query(
                        "UPDATE content_type SET label = $3, description = $4, icon = $5,
                                fields = $6, url_pattern = $7
                          WHERE site_id = $1 AND machine_name = $2",
                    )
                    .bind(site)
                    .bind(&machine)
                    .bind(t.label.trim())
                    .bind(t.description.trim())
                    .bind(icon_or_puzzle(&t.icon))
                    .bind(&fields)
                    .bind(t.url_pattern.as_deref())
                    .execute(&mut *conn),
                )
                .await?;
            }
            Some(_) => {
                return Err(ApiError::conflict(
                    "type_taken",
                    format!("This site already has a content type called {machine}."),
                ));
            }
            None => {
                timing::db(
                    sqlx::query(
                        "INSERT INTO content_type (site_id, machine_name, label, description, icon,
                                                   fields, url_pattern, extension)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
                    )
                    .bind(site)
                    .bind(&machine)
                    .bind(t.label.trim())
                    .bind(t.description.trim())
                    .bind(icon_or_puzzle(&t.icon))
                    .bind(&fields)
                    .bind(t.url_pattern.as_deref())
                    .bind(name)
                    .execute(&mut *conn),
                )
                .await?;
            }
        }
    }
    for l in &m.listings {
        let machine = format!("{name}.{}", l.name);
        let changed = timing::db(
            sqlx::query(
                "UPDATE listing SET label = $4, content_type = $5, sort = $6, per_page = $7,
                        updated_at = now()
                  WHERE site_id = $1 AND machine_name = $2 AND extension = $3",
            )
            .bind(site)
            .bind(&machine)
            .bind(name)
            .bind(l.label.trim())
            .bind(m.content_type(&l.content_type))
            .bind(&l.sort)
            .bind(l.per_page)
            .execute(&mut *conn),
        )
        .await?
        .rows_affected();
        if changed == 0 {
            timing::db(
                sqlx::query(
                    "INSERT INTO listing (id, site_id, machine_name, label, content_type, sort,
                                          per_page, extension)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
                )
                .bind(Uuid::now_v7())
                .bind(site)
                .bind(&machine)
                .bind(l.label.trim())
                .bind(m.content_type(&l.content_type))
                .bind(&l.sort)
                .bind(l.per_page)
                .bind(name)
                .execute(&mut *conn),
            )
            .await?;
        }
    }
    for t in &m.tools {
        let props: serde_json::Map<String, Value> = t
            .input
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        timing::db(
            sqlx::query(
                "INSERT INTO extension_tool (site_id, extension, name, title, description, effect,
                                             permission, input)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(site)
            .bind(name)
            .bind(&t.name)
            .bind(t.title.trim())
            .bind(t.description.trim())
            .bind(&t.effect)
            .bind(t.permission.as_deref().map(|p| m.permission_key(p)))
            .bind(
                json!({"type": "object", "properties": props, "required": t.required,
                         "additionalProperties": false}),
            )
            .execute(&mut *conn),
        )
        .await?;
    }
    for (i, (machine, s, fields)) in p.sections.iter().enumerate() {
        timing::db(
            sqlx::query(
                "INSERT INTO extension_section (site_id, extension, machine_name, label, description,
                                                icon, fields, position)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(site)
            .bind(name)
            .bind(machine)
            .bind(s.label.trim())
            .bind(s.description.trim())
            .bind(icon_or_puzzle(&s.icon))
            .bind(serde_json::to_value(fields).map_err(|e| ApiError::internal(e.to_string()))?)
            .bind(i as i32)
            .execute(&mut *conn),
        )
        .await?;
    }
    if old.is_some() {
        cron::sync(conn, site, name, &m.jobs).await?;
    } else {
        cron::install(conn, site, name, &m.jobs).await?;
    }
    Ok(())
}

/// Lab (examples/ext-lab), the test fixture that fails on purpose.
fn is_lab(m: &Manifest) -> bool {
    m.extension.name == "lab" && m.extension.publisher.trim() == "Baseline project"
}

/// Lab installs only in tests, or on a server started with `BASELINE_EXT_ALLOW_LAB=1`.
fn lab_allowed() -> bool {
    cfg!(test) || std::env::var("BASELINE_EXT_ALLOW_LAB").is_ok_and(|v| v == "1")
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
        sqlx::query_scalar(
            "SELECT manifest FROM extension
              WHERE site_id = $1 AND name = $2 AND removed_at IS NULL",
        )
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
    tools::refresh_site(db).await;
    get(db, site, name)
        .await?
        .ok_or_else(|| ApiError::not_found("Extension"))
}

/// How long a removed extension and its content are kept, so installing it again brings them
/// back (E03-remove).
pub const HOLD_DAYS: i64 = 30;

/// Removes an extension from this request's site, keeping everything for [`HOLD_DAYS`]:
///
/// - it is turned off and leaves E01 and the API;
/// - items of its content types come off the site, held out of sight (not in the trash);
/// - its sections stop showing, its tools and jobs stop, its listings show nothing.
///
/// Installing it again within that time brings it all back. After that [`sweep`] deletes the
/// items and the extension for good.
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
    let types: Vec<String> = m
        .content_types
        .iter()
        .map(|t| m.content_type(&t.name))
        .collect();
    let held: Vec<(Uuid, String)> = timing::db(
        sqlx::query_as(
            "UPDATE content_item SET trashed_at = now(), trashed_by = $3, held_by_extension = $4
              WHERE site_id = $1 AND type = ANY ($2) AND trashed_at IS NULL
          RETURNING id, type",
        )
        .bind(site)
        .bind(&types)
        .bind(actor)
        .bind(name)
        .fetch_all(&mut *tx),
    )
    .await?;
    let mut purge = Purge::default();
    for (id, t) in &held {
        let p = crate::content::render::item_changed(&mut tx, site, *id, t)
            .await
            .map_err(api)?;
        purge.0.extend(p.0);
    }
    timing::db(
        sqlx::query(
            "UPDATE extension SET removed_at = now(), removed_by = $3, enabled = false,
                    updated_at = now()
              WHERE site_id = $1 AND name = $2",
        )
        .bind(site)
        .bind(name)
        .bind(actor)
        .execute(&mut *tx),
    )
    .await?;
    crate::auth::audit::record(
        &mut *tx,
        actor,
        "extension.remove",
        "extension",
        name,
        Some(
            json!({"version": m.extension.version, "items_held": held.len(),
                    "hold_days": HOLD_DAYS}),
        ),
    )
    .await?;
    let more = changed(&mut tx, site, name, &section_names(&m)).await?;
    purge.0.extend(more.0);
    tx.commit().await?;
    purge.send();
    tools::refresh_site(db).await;
    Ok(())
}

/// Puts back what [`remove`] held, when the extension is installed again.
pub(crate) async fn unhold(
    conn: &mut PgConnection,
    site: Uuid,
    name: &str,
) -> Result<Purge, ApiError> {
    let back: Vec<(Uuid, String)> = timing::db(
        sqlx::query_as(
            "UPDATE content_item SET trashed_at = NULL, trashed_by = NULL, held_by_extension = NULL
              WHERE site_id = $1 AND held_by_extension = $2
          RETURNING id, type",
        )
        .bind(site)
        .bind(name)
        .fetch_all(&mut *conn),
    )
    .await?;
    let mut purge = Purge::default();
    for (id, t) in &back {
        let p = crate::content::render::item_changed(&mut *conn, site, *id, t)
            .await
            .map_err(api)?;
        purge.0.extend(p.0);
    }
    Ok(purge)
}

/// Deletes for good each extension removed more than [`HOLD_DAYS`] ago, on every site: its
/// held items (and any of its types' items left in the trash), its content types and listings,
/// its store, jobs and fragments. The `extensions.sweep` task, hourly.
pub async fn sweep(db: &PgPool) -> anyhow::Result<usize> {
    type Due = (Uuid, String, Option<Uuid>, Option<Uuid>, Value);
    let due: Vec<Due> = sqlx::query_as(
        "SELECT site_id, name, removed_by, installed_by, manifest FROM extension
          WHERE removed_at < now() - make_interval(days => $1::int)
          ORDER BY removed_at LIMIT 20",
    )
    .bind(HOLD_DAYS as i32)
    .fetch_all(db)
    .await?;
    let n = due.len();
    for (site, name, removed_by, installed_by, manifest) in due {
        let by = removed_by.or(installed_by).unwrap_or(Uuid::nil());
        let m: Option<Manifest> = serde_json::from_value(manifest).ok();
        let types: Vec<String> = m
            .as_ref()
            .map(|m| {
                m.content_types
                    .iter()
                    .map(|t| m.content_type(&t.name))
                    .collect()
            })
            .unwrap_or_default();
        let items: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM content_item WHERE site_id = $1 AND type = ANY ($2)
                AND trashed_at IS NOT NULL",
        )
        .bind(site)
        .bind(&types)
        .fetch_all(db)
        .await?;
        for id in items {
            crate::sites::scope(
                site,
                crate::content::items::delete_for_good(db, &crate::content::Actor::system(by), id),
            )
            .await
            .map_err(|p| anyhow::anyhow!("{}", p.title))?
            .send();
        }
        let left: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM content_item WHERE site_id = $1 AND type = ANY ($2)",
        )
        .bind(site)
        .bind(&types)
        .fetch_one(db)
        .await?;
        if left > 0 {
            // Someone took an item out of the hold by hand; keep the types it needs.
            tracing::warn!(%site, name, left, "extensions: removed extension still has items");
            continue;
        }
        let mut tx = db.begin().await?;
        for q in [
            "DELETE FROM listing WHERE site_id = $1 AND extension = $2",
            "DELETE FROM content_type WHERE site_id = $1 AND extension = $2",
            "DELETE FROM extension_fragment WHERE site_id = $1 AND extension = $2",
        ] {
            sqlx::query(q)
                .bind(site)
                .bind(&name)
                .execute(&mut *tx)
                .await?;
        }
        let sha: Option<String> = sqlx::query_scalar(
            "DELETE FROM extension WHERE site_id = $1 AND name = $2 RETURNING package_sha256",
        )
        .bind(site)
        .bind(&name)
        .fetch_optional(&mut *tx)
        .await?;
        // Gone for good: its permissions come off every role (unless another site has it).
        let keys: Vec<String> = m
            .as_ref()
            .map(|m| {
                m.permissions
                    .iter()
                    .map(|p| m.permission_key(&p.name))
                    .collect()
            })
            .unwrap_or_default();
        pages::drop_ticks(&mut tx, &keys).await?;
        crate::auth::audit::record(
            &mut *tx,
            by,
            "extension.delete",
            "extension",
            &name,
            Some(json!({"after_days": HOLD_DAYS})),
        )
        .await
        .map_err(|e| anyhow::anyhow!("{}", e.message))?;
        tx.commit().await?;
        if let Some(sha) = sha {
            forget_if_unused(db, &sha).await;
        }
    }
    Ok(n)
}

/// Drops a compiled component from memory once no extension on any site uses it.
pub(crate) async fn forget_if_unused(db: &PgPool, sha: &str) {
    let still: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM extension WHERE package_sha256 = $1)")
            .bind(sha)
            .fetch_one(db)
            .await
            .unwrap_or(true);
    if !still {
        Runtime::global().forget(sha);
    }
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

pub(crate) async fn rerender(
    conn: &mut PgConnection,
    site: Uuid,
    keys: &[String],
) -> sqlx::Result<Purge> {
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
    let h = updates::handlers(registry::handlers(h)).on(SWEEP_JOB, |db, _| {
        Box::pin(async move {
            sweep(&db).await?;
            Ok(())
        })
    });
    cron::handlers(hooks::handlers(h)).on(RENDER_JOB, |db, payload| {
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
struct LiveRow {
    version: String,
    manifest: Value,
    package_sha256: String,
    traps: i32,
    settings: Value,
}

/// An extension that is on, ready to run.
pub(crate) struct Live {
    pub name: String,
    pub version: String,
    pub manifest: Manifest,
    pub sha256: String,
    pub traps: i32,
    pub settings: Value,
}

impl Live {
    pub fn grants(&self) -> Grants {
        Grants::of(&self.manifest)
    }

    /// What it may read and write, with its own content types' full names.
    pub fn scope(&self) -> Scope {
        Scope {
            ext: self.name.clone(),
            read: self.manifest.access.read.clone(),
            write: self.manifest.access.write.clone(),
            own: self
                .manifest
                .content_types
                .iter()
                .map(|t| t.name.clone())
                .collect(),
            http: self.manifest.access.http.clone(),
        }
    }

    /// The compiled component: from memory, else from its package.
    pub async fn loaded(
        &self,
        conn: &mut PgConnection,
        site: Uuid,
    ) -> CResult<Result<Arc<baseline_ext::Loaded>, ExtError>> {
        if let Some(l) = Runtime::global().cached(&self.sha256, self.grants()) {
            return Ok(Ok(l));
        }
        let bytes: Vec<u8> = timing::db(
            sqlx::query_scalar("SELECT package FROM extension WHERE site_id = $1 AND name = $2")
                .bind(site)
                .bind(&self.name)
                .fetch_one(&mut *conn),
        )
        .await?;
        Ok(Package::read(&bytes)
            .map_err(|e| ExtError::Invalid(e.to_string()))
            .and_then(|p| Runtime::global().load(&self.sha256, &p.wasm, self.grants())))
    }
}

/// The extension `name` on `site`, when it is on.
pub(crate) async fn live(conn: &mut PgConnection, site: Uuid, name: &str) -> CResult<Option<Live>> {
    let row: Option<LiveRow> = timing::db(
        sqlx::query_as(
            "SELECT version, manifest, package_sha256, traps, settings FROM extension
              WHERE site_id = $1 AND name = $2 AND enabled",
        )
        .bind(site)
        .bind(name)
        .fetch_optional(&mut *conn),
    )
    .await?;
    Ok(row.and_then(|r| {
        Some(Live {
            name: name.to_owned(),
            version: r.version,
            manifest: serde_json::from_value(r.manifest).ok()?,
            sha256: r.package_sha256,
            traps: r.traps,
            settings: r.settings,
        })
    }))
}

/// What an extension's code may read and write (`[access]`), its own types by full name too.
#[derive(Clone, Debug)]
pub struct Scope {
    pub ext: String,
    pub read: Vec<String>,
    pub write: Vec<String>,
    /// Its own content types' short names (`event`).
    pub own: Vec<String>,
    /// Hosts it may send requests to (`http = [...]`).
    pub http: Vec<String>,
}

impl Scope {
    /// `event` (one of its own) → `hello.event`; anything else as it is.
    pub fn full(&self, t: &str) -> String {
        if !t.contains('.') && self.own.iter().any(|o| o == t) {
            format!("{}.{t}", self.ext)
        } else {
            t.to_owned()
        }
    }
    fn allows(&self, list: &[String], type_name: &str) -> bool {
        list.iter()
            .any(|t| t == "*" || t == type_name || self.full(t) == type_name)
    }
    pub fn may_read(&self, type_name: &str) -> bool {
        self.allows(&self.read, type_name)
    }
    pub fn may_write(&self, type_name: &str) -> bool {
        self.allows(&self.write, type_name)
    }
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
    let Some(live) = live(conn, site_id, ext).await? else {
        return Ok(String::new());
    };
    let lang = crate::theme::page_lang()
        .map(|p| p.lang.clone())
        .unwrap_or_else(crate::content::languages::default_cached);
    let values = serde_json::to_string(&s.values)?;
    let hash = baseline_ext::sha256_hex(format!("{local}\n{lang}\n{values}").as_bytes());
    if let Some(html) = fragment(conn, site_id, s.id, &live, &hash, deps).await? {
        return Ok(html);
    }
    if request_path() {
        // Never run extension code while a visitor waits.
        mark_missed();
        return Ok(String::new());
    }
    let input = RenderInput {
        section_type: local.to_owned(),
        section_id: s.id.to_string(),
        values,
        lang,
    };
    let mut read = BTreeSet::new();
    let out = match live.loaded(conn, site_id).await? {
        Ok(loaded) => draw(conn, site_id, &live, &loaded, input, &mut read).await,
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
            keep_fragment(conn, site_id, s.id, &live, &hash, &html, read, deps).await?;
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

/// A fragment drawn before for `key` (a section, or an item's field) at this version and hash.
async fn fragment(
    conn: &mut PgConnection,
    site: Uuid,
    key: Uuid,
    live: &Live,
    hash: &str,
    deps: &mut BTreeSet<String>,
) -> CResult<Option<String>> {
    let hit: Option<(String, Vec<String>)> = timing::db(
        sqlx::query_as(
            "SELECT html, dependencies FROM extension_fragment
              WHERE site_id = $1 AND section_id = $2 AND extension = $3 AND version = $4
                AND values_hash = $5",
        )
        .bind(site)
        .bind(key)
        .bind(&live.name)
        .bind(&live.version)
        .bind(hash)
        .fetch_optional(&mut *conn),
    )
    .await?;
    Ok(hit.map(|(html, fdeps)| {
        deps.extend(fdeps);
        html
    }))
}

/// Keeps what was drawn, with what it read, and clears the crash count.
#[allow(clippy::too_many_arguments)]
async fn keep_fragment(
    conn: &mut PgConnection,
    site: Uuid,
    key: Uuid,
    live: &Live,
    hash: &str,
    html: &str,
    read: BTreeSet<String>,
    deps: &mut BTreeSet<String>,
) -> CResult<()> {
    let read: Vec<String> = read.into_iter().collect();
    timing::db(
        sqlx::query(
            "INSERT INTO extension_fragment (site_id, section_id, extension, version,
                                             values_hash, html, dependencies)
             VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT DO NOTHING",
        )
        .bind(site)
        .bind(key)
        .bind(&live.name)
        .bind(&live.version)
        .bind(hash)
        .bind(html)
        .bind(&read)
        .execute(&mut *conn),
    )
    .await?;
    deps.extend(read);
    if live.traps > 0 {
        timing::db(
            sqlx::query("UPDATE extension SET traps = 0 WHERE site_id = $1 AND name = $2")
                .bind(site)
                .bind(&live.name)
                .execute(&mut *conn),
        )
        .await?;
    }
    Ok(())
}

/// An extension field type's value on an item's page (`place`, made of `place__address`, …):
/// drawn by the extension at publish and kept like a section's fragment; plain words while the
/// extension is off, or on a visitor's request with nothing kept.
pub async fn display_group(
    conn: &mut PgConnection,
    site: Uuid,
    item: Uuid,
    group: &crate::content::schema::FieldGroup,
    value: &serde_json::Map<String, Value>,
    deps: &mut BTreeSet<String>,
) -> CResult<String> {
    let plain = || {
        let parts: Vec<String> = value
            .values()
            .filter(|v| !v.is_null())
            .map(|v| match v {
                Value::String(s) => crate::content::html::escape(s),
                other => crate::content::html::escape(&other.to_string()),
            })
            .collect();
        parts.join(", ")
    };
    let Some((ext, local)) = group.field_type.split_once('.') else {
        return Ok(plain());
    };
    deps.insert(format!("ext:{ext}"));
    let Some(live) = live(conn, site, ext).await? else {
        return Ok(plain());
    };
    let lang = crate::theme::page_lang()
        .map(|p| p.lang.clone())
        .unwrap_or_else(crate::content::languages::default_cached);
    let json = Value::Object(value.clone()).to_string();
    let hash = baseline_ext::sha256_hex(
        format!("field:{}:{local}\n{lang}\n{json}", group.field).as_bytes(),
    );
    if let Some(html) = fragment(conn, site, item, &live, &hash, deps).await? {
        return Ok(html);
    }
    if request_path() {
        mark_missed();
        return Ok(plain());
    }
    let out = match live.loaded(conn, site).await? {
        Ok(loaded) => {
            Runtime::global()
                .display_field(
                    &loaded,
                    local,
                    json,
                    lang,
                    Box::new(baseline_ext::NoContent),
                    Limits::RENDER,
                )
                .await
        }
        Err(e) => Err(e),
    };
    match out {
        Ok(raw) => {
            let prefix = format!("{}-{}", id_prefix(item), group.field.replace('_', "-"));
            let html = baseline_ext::sanitize::sanitize(&raw, &prefix);
            keep_fragment(conn, site, item, &live, &hash, &html, BTreeSet::new(), deps).await?;
            Ok(html)
        }
        Err(e) => {
            tracing::error!(extension = ext, field = %group.field, error = %e, "extensions: a field failed to draw");
            if e.is_trap() {
                trapped(conn, site, ext, &e.to_string()).await?;
            }
            Ok(plain())
        }
    }
}

/// Counts a crash; the third in a row turns the extension off.
pub(crate) async fn trapped(
    conn: &mut PgConnection,
    site: Uuid,
    name: &str,
    why: &str,
) -> CResult<()> {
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
        pages::forget(site, name);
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
    KvGet(String, oneshot::Sender<Option<String>>),
    KvKeys(String, oneshot::Sender<Vec<String>>),
}

/// The guest's reads while drawing, sent to [`draw`]'s loop, which answers them on the page's
/// own connection (inside its transaction).
struct Proxy {
    tx: mpsc::Sender<Req>,
    settings: String,
    /// Whether it read its settings (the page then depends on them).
    read_settings: Arc<AtomicBool>,
}

impl ContentRead for Proxy {
    fn get(&mut self, id: String) -> baseline_ext::runtime::BoxFuture<'_, Option<Item>> {
        let tx = self.tx.clone();
        Box::pin(async move {
            let (r, rx) = oneshot::channel();
            if tx.send(Req::Get(id, r)).await.is_err() {
                return None;
            }
            rx.await.unwrap_or(None)
        })
    }
    fn list(&mut self, t: String, limit: u32) -> baseline_ext::runtime::BoxFuture<'_, Vec<Item>> {
        let tx = self.tx.clone();
        Box::pin(async move {
            let (r, rx) = oneshot::channel();
            if tx.send(Req::List(t, limit, r)).await.is_err() {
                return Vec::new();
            }
            rx.await.unwrap_or_default()
        })
    }
    fn kv_get(&mut self, key: String) -> baseline_ext::runtime::BoxFuture<'_, Option<String>> {
        let tx = self.tx.clone();
        Box::pin(async move {
            let (r, rx) = oneshot::channel();
            if tx.send(Req::KvGet(key, r)).await.is_err() {
                return None;
            }
            rx.await.unwrap_or(None)
        })
    }
    fn kv_keys(&mut self, prefix: String) -> baseline_ext::runtime::BoxFuture<'_, Vec<String>> {
        let tx = self.tx.clone();
        Box::pin(async move {
            let (r, rx) = oneshot::channel();
            if tx.send(Req::KvKeys(prefix, r)).await.is_err() {
                return Vec::new();
            }
            rx.await.unwrap_or_default()
        })
    }
    fn settings(&mut self) -> baseline_ext::runtime::BoxFuture<'_, String> {
        self.read_settings.store(true, Ordering::Relaxed);
        let s = self.settings.clone();
        Box::pin(async move { s })
    }
}

async fn draw(
    conn: &mut PgConnection,
    site: Uuid,
    live: &Live,
    loaded: &baseline_ext::Loaded,
    input: RenderInput,
    read: &mut BTreeSet<String>,
) -> Result<String, ExtError> {
    let scope = live.scope();
    let (tx, mut rx) = mpsc::channel::<Req>(1);
    let read_settings = Arc::new(AtomicBool::new(false));
    let proxy = Proxy {
        tx,
        settings: live.settings.to_string(),
        read_settings: read_settings.clone(),
    };
    let fut = Runtime::global().render(loaded, input, Box::new(proxy), Limits::RENDER);
    tokio::pin!(fut);
    let out = loop {
        tokio::select! {
            biased;
            out = &mut fut => break out,
            Some(req) = rx.recv() => answer(conn, site, &scope, req, read).await,
        }
    };
    if read_settings.load(Ordering::Relaxed) {
        read.insert(format!("ext-settings:{}", live.name));
    }
    out
}

#[derive(sqlx::FromRow)]
pub(crate) struct ItemRow {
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

/// `content-read.get`: a published item of a type the extension may read.
async fn read_item(conn: &mut PgConnection, site: Uuid, scope: &Scope, id: Uuid) -> Option<Item> {
    let row: Option<ItemRow> = sqlx::query_as(&format!("{ITEM_SQL} AND i.id = $2"))
        .bind(site)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .ok()
        .flatten();
    row.filter(|r| scope.may_read(&r.type_name)).map(Into::into)
}

/// `content-read.list`: the newest published items of `t` (already its full name).
async fn read_list(conn: &mut PgConnection, site: Uuid, t: &str, limit: u32) -> Vec<Item> {
    let rows: Vec<ItemRow> = sqlx::query_as(&format!(
        "{ITEM_SQL} AND i.type = $2 ORDER BY i.published_at DESC NULLS LAST, i.id LIMIT $3"
    ))
    .bind(site)
    .bind(t)
    .bind(i64::from(limit.clamp(1, 50)))
    .fetch_all(&mut *conn)
    .await
    .unwrap_or_default();
    rows.into_iter().map(Into::into).collect()
}

async fn answer(
    conn: &mut PgConnection,
    site: Uuid,
    scope: &Scope,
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
            let _ = reply.send(read_item(conn, site, scope, id).await);
        }
        Req::List(t, limit, reply) => {
            let t = scope.full(&t);
            if !scope.may_read(&t) {
                let _ = reply.send(Vec::new());
                return;
            }
            read.insert(format!("listing:{t}"));
            let _ = reply.send(read_list(conn, site, &t, limit).await);
        }
        Req::KvGet(key, reply) => {
            read.insert(kv::dep(&scope.ext, &key));
            let _ = reply.send(kv::get(conn, site, &scope.ext, &key).await);
        }
        Req::KvKeys(prefix, reply) => {
            read.insert(kv::any_dep(&scope.ext));
            let _ = reply.send(kv::keys(conn, site, &scope.ext, &prefix).await);
        }
    }
}

// ---- Tools, the after-publish hook: reading and writing on the pool -------------------------

/// The host for a tool or the after-publish job: reads on the pool, makes drafts as `actor`.
pub(crate) struct DbHost {
    pub db: PgPool,
    pub site: Uuid,
    pub scope: Scope,
    pub actor: crate::content::actor::Actor,
    pub settings: String,
    /// Bytes sent and received over the network in this call, against [`OUTBOUND_CAP`].
    pub net_bytes: usize,
}

/// The most one call (a tool, a hook, a job) may send and receive over the network.
pub const OUTBOUND_CAP: usize = 8 << 20;

impl DbHost {
    pub fn new(
        db: &PgPool,
        site: Uuid,
        scope: Scope,
        actor: crate::content::actor::Actor,
        settings: String,
    ) -> DbHost {
        DbHost {
            db: db.clone(),
            site,
            scope,
            actor,
            settings,
            net_bytes: 0,
        }
    }
}

impl ContentRead for DbHost {
    fn get(&mut self, id: String) -> baseline_ext::runtime::BoxFuture<'_, Option<Item>> {
        Box::pin(async move {
            let id = Uuid::parse_str(id.trim()).ok()?;
            let mut c = self.db.acquire().await.ok()?;
            read_item(&mut c, self.site, &self.scope, id).await
        })
    }
    fn list(&mut self, t: String, limit: u32) -> baseline_ext::runtime::BoxFuture<'_, Vec<Item>> {
        Box::pin(async move {
            let t = self.scope.full(&t);
            if !self.scope.may_read(&t) {
                return Vec::new();
            }
            match self.db.acquire().await {
                Ok(mut c) => read_list(&mut c, self.site, &t, limit).await,
                Err(_) => Vec::new(),
            }
        })
    }
    fn create_draft(
        &mut self,
        type_name: String,
        title: String,
        values: String,
    ) -> baseline_ext::runtime::BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let t = self.scope.full(&type_name);
            if !self.scope.may_write(&t) {
                return Err(format!(
                    "This extension may not make {t} items: add it to write = [...] under [access]."
                ));
            }
            let title = title.trim().to_owned();
            // Idempotent: an item of this type with this title already there is the answer.
            let existing: Option<Uuid> = sqlx::query_scalar(
                "SELECT i.id FROM content_item i JOIN content_revision r ON r.id = i.latest_revision_id
                  WHERE i.site_id = $1 AND i.type = $2 AND r.title = $3 AND i.trashed_at IS NULL
                  LIMIT 1",
            )
            .bind(self.site)
            .bind(&t)
            .bind(&title)
            .fetch_optional(&self.db)
            .await
            .map_err(|e| e.to_string())?;
            if let Some(id) = existing {
                return Ok(id.to_string());
            }
            let mut values: serde_json::Map<String, Value> =
                serde_json::from_str(&values).map_err(|e| format!("values: {e}"))?;
            values.insert("title".into(), Value::String(title));
            let v = crate::content::items::create(
                &self.db,
                &self.actor,
                crate::content::items::CreateInput {
                    type_name: t,
                    values,
                    sections: None,
                    path: None,
                    message: format!("Made by the {} extension", self.scope.ext),
                },
            )
            .await
            .map_err(|p| match p.errors.first() {
                Some(e) => format!("{}: {} {}", p.title, e.path, e.message),
                None => p.title,
            })?;
            Ok(v.id.to_string())
        })
    }
    fn settings(&mut self) -> baseline_ext::runtime::BoxFuture<'_, String> {
        let s = self.settings.clone();
        Box::pin(async move { s })
    }
    fn kv_get(&mut self, key: String) -> baseline_ext::runtime::BoxFuture<'_, Option<String>> {
        Box::pin(async move {
            let mut c = self.db.acquire().await.ok()?;
            kv::get(&mut c, self.site, &self.scope.ext, &key).await
        })
    }
    fn kv_keys(&mut self, prefix: String) -> baseline_ext::runtime::BoxFuture<'_, Vec<String>> {
        Box::pin(async move {
            match self.db.acquire().await {
                Ok(mut c) => kv::keys(&mut c, self.site, &self.scope.ext, &prefix).await,
                Err(_) => Vec::new(),
            }
        })
    }
    fn kv_set(
        &mut self,
        key: String,
        value: String,
    ) -> baseline_ext::runtime::BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { kv::set(&self.db, self.site, &self.scope.ext, &key, &value).await })
    }
    fn kv_delete(
        &mut self,
        key: String,
    ) -> baseline_ext::runtime::BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { kv::delete(&self.db, self.site, &self.scope.ext, &key).await })
    }
    fn fetch(
        &mut self,
        req: baseline_ext::HttpRequest,
    ) -> baseline_ext::runtime::BoxFuture<'_, Result<baseline_ext::HttpResponse, String>> {
        Box::pin(async move {
            if self.net_bytes + req.body.len() > OUTBOUND_CAP {
                return Err(format!(
                    "This call has already moved {} MB over the network, its limit.",
                    OUTBOUND_CAP >> 20
                ));
            }
            self.net_bytes += req.body.len();
            let host = url::Url::parse(&req.url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
                .unwrap_or_default();
            let out = net::fetch(&net::current(), &self.scope.http, &self.scope.ext, req).await;
            match &out {
                Ok(r) => {
                    self.net_bytes += r.body.len();
                    tracing::info!(extension = %self.scope.ext, host, status = r.status, bytes = r.body.len(), "extensions: request");
                }
                Err(e) => {
                    tracing::warn!(extension = %self.scope.ext, host, error = %e, "extensions: request refused or failed")
                }
            }
            out
        })
    }
}

/// Runs an extension's tool for `me` on this request's site.
pub async fn run_tool(
    db: &PgPool,
    me: &crate::auth::CurrentPrincipal,
    ext: &str,
    tool: &str,
    args: serde_json::Map<String, Value>,
) -> Result<Value, ApiError> {
    let site = crate::sites::id(db).await?;
    let mut conn = db.acquire().await?;
    let meta: Option<(String, Option<String>, Value)> = timing::db(
        sqlx::query_as(
            "SELECT t.effect, t.permission, t.input FROM extension_tool t
               JOIN extension e ON e.site_id = t.site_id AND e.name = t.extension
              WHERE t.site_id = $1 AND t.extension = $2 AND t.name = $3 AND e.enabled",
        )
        .bind(site)
        .bind(ext)
        .bind(tool)
        .fetch_optional(&mut *conn),
    )
    .await?;
    let Some((effect, permission, input)) = meta else {
        return Err(ApiError::not_found("Tool"));
    };
    if let Some(p) = permission.as_deref() {
        me.require(p)?;
    }
    tools::check_args(&input, &args).map_err(|m| ApiError::bad_request("invalid_arguments", m))?;
    let Some(live) = live(&mut conn, site, ext).await.map_err(api)? else {
        return Err(ApiError::not_found("Tool"));
    };
    let loaded = live
        .loaded(&mut conn, site)
        .await
        .map_err(api)?
        .map_err(tools::tool_error)?;
    let host = DbHost::new(
        db,
        site,
        live.scope(),
        crate::content::actor::Actor::from_principal(me),
        live.settings.to_string(),
    );
    let out = Runtime::global()
        .call_tool(
            &loaded,
            tool,
            Value::Object(args.clone()).to_string(),
            Box::new(host),
            Limits::TOOL,
        )
        .await;
    if effect != "read" {
        crate::auth::audit::record(
            &mut *conn,
            me.id,
            "extension.tool",
            "extension",
            ext,
            Some(json!({"tool": tool, "args": args, "ok": out.is_ok()})),
        )
        .await?;
    }
    match out {
        Ok(text) => Ok(serde_json::from_str(&text).unwrap_or(Value::String(text))),
        Err(e) => {
            if e.is_trap() {
                trapped(&mut conn, site, ext, &e.to_string())
                    .await
                    .map_err(api)?;
            }
            Err(tools::tool_error(e))
        }
    }
}
