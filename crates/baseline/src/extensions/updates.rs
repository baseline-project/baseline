//! Phase 3: installing from the registry (E01 Available, E03) and updates (E04).
//!
//! - **Install** takes the newest release this core can run, fetches it, and checks it against
//!   the signed index and its publisher's key before anything reads it
//!   (`baseline_ext::registry::Release::open`). The person must have ticked "I have read what
//!   this extension can access", checked here, not only in the browser.
//! - **Updates** compare each registry install with the newest release: the version, a security
//!   fix, what changes (the publisher's words, then what it adds or drops) and the access it
//!   gains or loses (`baseline_ext::diff`).
//!   - One that **adds access** waits for its own tick, and Update all leaves it out until then.
//!   - One that **drops a section type still on pages**, or a content type with items, is blocked.
//!   - Baseline itself (the core row) shows when the registry names a newer release.
//! - **Backup, then update.** Update and Update all record an `extension_update` and queue
//!   [`UPDATE_JOB`], which makes a backup of the whole site (`backups`) and, only once it is
//!   complete, installs each release that was shown, by version. Baseline's own release is
//!   installed by whoever runs the server: its row says so and offers a backup, and Update and
//!   Update all never include it.
use super::registry::{self, Kept};
use super::{AccessLine, Prepared, Signer, bad, full_types, labels};
use crate::auth::ApiError;
use crate::jobs::{self, Handlers, Job};
use crate::timing;
use axum::http::StatusCode;
use baseline_ext::diff::Diff;
use baseline_ext::registry::{Index, Runnable, version_cmp};
use baseline_ext::signing::PublicKey;
use baseline_ext::{Manifest, Package};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use std::cmp::Ordering;
use uuid::Uuid;

pub const UPDATE_JOB: &str = "extensions.update";

/// The core row's name.
pub const CORE: &str = "core";

/// Why the core row has no Update (CHECK-v11-ext3 ruling 1).
pub const CORE_WORDS: &str =
    "Baseline cannot replace itself. Take a backup, then follow the release notes.";

fn access_not_read(what: &str) -> ApiError {
    ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "access_not_read",
        format!("Tick \"I have read what this {what} can access\" first."),
    )
}

fn no_registry(k: &Kept) -> ApiError {
    if k.none {
        ApiError::unavailable(
            "no_registry",
            "No extension registry is set up on this server.",
        )
    } else if !k.error.is_empty() {
        ApiError::unavailable(
            "registry_unavailable",
            format!("The registry can't be read: {}", k.error),
        )
    } else {
        ApiError::unavailable(
            "registry_unavailable",
            "Baseline is checking the registry. Try again in a moment.",
        )
    }
}

// ---- Available (E01) and install (E03) -----------------------------------------------------

/// One extension that can be installed here: from the registry, or one removed from this site
/// in the last 30 days (installing it again brings its content back).
#[derive(Clone, Debug, Serialize)]
pub struct Listed {
    pub name: String,
    pub title: String,
    pub description: String,
    pub icon: String,
    pub version: String,
    /// Its publisher, as the registry vouches for it (or as its manifest says, for a file).
    pub publisher: String,
    pub licence: String,
    /// Removed here in the last 30 days: installing it brings its content back.
    pub held: bool,
    /// When it was removed, and until when its content is kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub removed_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept_until: Option<DateTime<Utc>>,
    /// What it adds and can access (E03), when asked for.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub adds: Vec<super::Adds>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub access: Vec<AccessLine>,
}

impl Listed {
    /// "Removed Dec 7. Its content is kept until Jan 6." Empty unless it was removed here.
    pub fn removed_words(&self) -> String {
        match (self.removed_at, self.kept_until) {
            (Some(at), Some(until)) => format!(
                "Removed {}. Its content is kept until {}.",
                at.format("%b %-d"),
                until.format("%b %-d")
            ),
            _ => String::new(),
        }
    }
}

/// An extension removed from a site and still held.
#[derive(sqlx::FromRow)]
struct HeldRow {
    name: String,
    title: String,
    description: String,
    icon: String,
    version: String,
    publisher: String,
    licence: String,
    manifest: Value,
    removed_at: DateTime<Utc>,
}

/// Names installed on `site`, and the extensions removed from it in the last 30 days.
async fn names_here(db: &PgPool, site: Uuid) -> sqlx::Result<(Vec<String>, Vec<HeldRow>)> {
    let installed: Vec<String> = timing::db(
        sqlx::query_scalar("SELECT name FROM extension WHERE site_id = $1 AND removed_at IS NULL")
            .bind(site)
            .fetch_all(db),
    )
    .await?;
    let held: Vec<HeldRow> = timing::db(
        sqlx::query_as(
            "SELECT name, title, description, icon, version, publisher, licence, manifest,
                    removed_at
               FROM extension WHERE site_id = $1 AND removed_at IS NOT NULL",
        )
        .bind(site)
        .fetch_all(db),
    )
    .await?;
    Ok((installed, held))
}

fn listed(r: &Runnable<'_>, held: Option<&HeldRow>) -> Listed {
    let m = &r.manifest.extension;
    Listed {
        name: r.entry.name.clone(),
        title: m.title.clone(),
        description: m.description.clone(),
        icon: super::icon_or_puzzle(&m.icon),
        version: r.release.version.clone(),
        publisher: r.publisher.name.clone(),
        licence: m.licence.clone(),
        held: held.is_some(),
        removed_at: held.map(|h| h.removed_at),
        kept_until: held.map(|h| h.removed_at + chrono::Duration::days(super::HOLD_DAYS)),
        adds: Vec::new(),
        access: Vec::new(),
    }
}

fn listed_held(h: &HeldRow) -> Listed {
    Listed {
        name: h.name.clone(),
        title: h.title.clone(),
        description: h.description.clone(),
        icon: super::icon_or_puzzle(&h.icon),
        version: h.version.clone(),
        publisher: h.publisher.clone(),
        licence: h.licence.clone(),
        held: true,
        removed_at: Some(h.removed_at),
        kept_until: Some(h.removed_at + chrono::Duration::days(super::HOLD_DAYS)),
        adds: Vec::new(),
        access: Vec::new(),
    }
}

/// What can be installed here, by title: the registry's extensions not installed, and those
/// removed in the last 30 days (from the registry's newest release, or as they were). `full`
/// adds what each adds and can access (the API and E03).
pub async fn available(
    db: &PgPool,
    site: Uuid,
    full: bool,
) -> Result<(Vec<Listed>, Kept), ApiError> {
    let kept = registry::index(db).await?;
    let (installed, held) = names_here(db, site).await?;
    let known: Vec<(String, String)> = if full {
        timing::db(
            sqlx::query_as("SELECT machine_name, label FROM content_type WHERE site_id = $1")
                .bind(site)
                .fetch_all(db),
        )
        .await?
    } else {
        Vec::new()
    };
    let mut out = Vec::new();
    if let Some(ix) = kept.index.clone() {
        for e in &ix.extensions {
            if installed.contains(&e.name) || super::builtin::find(&e.name).is_some() {
                continue;
            }
            let Some(r) = ix.latest(&e.name) else {
                continue;
            };
            let mut l = listed(&r, held.iter().find(|h| h.name == e.name));
            if full {
                let d = super::describe_in(db, site, Some(&*r.manifest), Some(&known)).await?;
                l.adds = d.adds;
                l.access = d.access;
            }
            out.push(l);
        }
    }
    for h in &held {
        if out.iter().any(|l| l.name == h.name) {
            continue;
        }
        let mut l = listed_held(h);
        if full {
            let m: Option<Manifest> = serde_json::from_value(h.manifest.clone()).ok();
            let d = super::describe_in(db, site, m.as_ref(), Some(&known)).await?;
            l.adds = d.adds;
            l.access = d.access;
        }
        out.push(l);
    }
    out.sort_by_key(|a| a.title.to_lowercase());
    Ok((out, kept))
}

/// The tabs' counts, cheaply (one query, no diffs, no labels): extensions installed here (not
/// counting Baseline's own), available and updates.
pub async fn counts(db: &PgPool, site: Uuid) -> sqlx::Result<(usize, usize, usize)> {
    let kept = registry::index(db).await?;
    let rows: Vec<(String, String, bool, String)> = timing::db(
        sqlx::query_as(
            "SELECT name, version, removed_at IS NOT NULL, source FROM extension WHERE site_id = $1",
        )
        .bind(site)
        .fetch_all(db),
    )
    .await?;
    let installed = rows.iter().filter(|r| !r.2).count();
    let Some(ix) = kept.index else {
        return Ok((installed, 0, 0));
    };
    let mut available = 0;
    let mut updates = 0;
    for e in &ix.extensions {
        let here = rows.iter().find(|r| r.0 == e.name && !r.2);
        if super::builtin::find(&e.name).is_some() {
            continue;
        }
        let Some(r) = ix.latest(&e.name) else {
            continue;
        };
        match here {
            None => available += 1,
            Some(h)
                if h.3 == "registry"
                    && version_cmp(&r.release.version, &h.1) == Ordering::Greater =>
            {
                updates += 1
            }
            Some(_) => {}
        }
    }
    if ix
        .core
        .as_ref()
        .is_some_and(|c| version_cmp(&c.version, core_version()) == Ordering::Greater)
    {
        updates += 1;
    }
    Ok((installed, available, updates))
}

/// One extension that can be installed here, with what it adds and can access (E03, and its
/// page on the Available tab).
pub async fn listed_one(db: &PgPool, site: Uuid, name: &str) -> Result<Listed, ApiError> {
    let (all, kept) = available(db, site, true).await?;
    match all.into_iter().find(|l| l.name == name) {
        Some(l) => Ok(l),
        // No registry set up: `all` is every extension that can be installed here (the ones
        // removed lately), so this one has no page.
        None if kept.none => Err(ApiError::not_found("That extension")),
        None if kept.index.is_none() => Err(no_registry(&kept)),
        None => Err(ApiError::not_found("That extension in the registry")),
    }
}

fn signer(r: &Runnable<'_>) -> Signer {
    Signer {
        publisher: r.publisher.name.clone(),
        key_id: PublicKey::parse(&r.publisher.key)
            .map(|k| k.id())
            .unwrap_or_default(),
    }
}

/// Fetches a release and checks it against the index and its publisher's key.
async fn fetch(r: &Runnable<'_>) -> Result<(Package, Vec<u8>), ApiError> {
    let bytes = registry::package(&r.release.url).await.map_err(|e| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "registry_unreachable",
            format!("The package could not be fetched: {e}"),
        )
    })?;
    let pkg = r.release.open(r.publisher, &bytes).map_err(|e| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "bad_signature",
            format!("{} was not installed. {e}", r.manifest.extension.title),
        )
    })?;
    Ok((pkg, bytes))
}

/// Installs `name` from the registry on this request's site. `read_access`: the person ticked
/// "I have read what this extension can access". `version`: the one they were shown (it must
/// still be the newest, so what they read is what gets installed).
pub async fn install_listed(
    db: &PgPool,
    actor: Uuid,
    name: &str,
    read_access: bool,
    version: Option<&str>,
) -> Result<super::View, ApiError> {
    let kept = registry::index(db).await?;
    let listed = kept.index.clone().filter(|ix| ix.latest(name).is_some());
    let Some(ix) = listed else {
        // Not in the registry (or no registry): one removed here lately comes back as it was.
        return restore_kept(db, actor, name, read_access, version, &kept).await;
    };
    let r = ix.latest(name).expect("listed");
    if let Some(v) = version.filter(|v| !v.is_empty())
        && v != r.release.version
    {
        return Err(ApiError::conflict(
            "changed",
            format!(
                "The registry now has {} {}, not {v}. Look at what it can access again.",
                r.manifest.extension.title, r.release.version
            ),
        ));
    }
    if !read_access {
        return Err(access_not_read("extension"));
    }
    let (pkg, bytes) = fetch(&r).await?;
    super::install_package(db, actor, &pkg, &bytes, Some(signer(&r))).await
}

/// Installs again, from the package kept on its row, an extension removed from this site in
/// the last 30 days that the registry doesn't list.
async fn restore_kept(
    db: &PgPool,
    actor: Uuid,
    name: &str,
    read_access: bool,
    version: Option<&str>,
    kept: &Kept,
) -> Result<super::View, ApiError> {
    let site = crate::sites::id(db).await?;
    type KeptRow = (Vec<u8>, String, bool, String, String);
    let row: Option<KeptRow> = timing::db(
        sqlx::query_as(
            "SELECT package, version, signed, publisher, publisher_key FROM extension
              WHERE site_id = $1 AND name = $2 AND removed_at IS NOT NULL",
        )
        .bind(site)
        .bind(name)
        .fetch_optional(db),
    )
    .await?;
    let Some((bytes, kept_version, signed, publisher, key_id)) = row else {
        return Err(if kept.index.is_none() {
            no_registry(kept)
        } else {
            ApiError::not_found("That extension in the registry")
        });
    };
    if let Some(v) = version.filter(|v| !v.is_empty())
        && v != kept_version
    {
        return Err(ApiError::conflict(
            "changed",
            format!("It was removed at {kept_version}, not {v}."),
        ));
    }
    if !read_access {
        return Err(access_not_read("extension"));
    }
    let pkg = Package::read(&bytes).map_err(|e| bad("invalid_package", e.to_string()))?;
    let signer = signed.then_some(Signer { publisher, key_id });
    super::install_package(db, actor, &pkg, &bytes, signer).await
}

// ---- Updates (E04) -------------------------------------------------------------------------

/// One line of "Access changes".
#[derive(Clone, Debug, Serialize)]
pub struct AccessChange {
    /// `added` or `removed`.
    pub change: &'static str,
    pub icon: &'static str,
    pub words: String,
}

/// One row of E04.
#[derive(Clone, Debug, Serialize)]
pub struct UpdateRow {
    /// The extension's name, or `core` for Baseline.
    pub name: String,
    pub title: String,
    /// `core` or `extension`.
    pub kind: &'static str,
    pub icon: String,
    pub from: String,
    pub to: String,
    pub security: bool,
    /// What changes, in words: the publisher's, then what it adds or drops.
    pub changes: Vec<String>,
    pub access: Vec<AccessChange>,
    /// It gains access: it needs its own tick, and Update all leaves it out until then.
    pub adds_access: bool,
    /// Why it can't be updated yet; empty when it can.
    pub blocked: String,
    /// Baseline's release notes (the core row).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
}

/// An Update or Update all, as it goes.
#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Run {
    pub id: Uuid,
    pub names: Vec<String>,
    /// waiting, backing_up, updating, done or failed.
    pub status: String,
    pub done: Vec<String>,
    pub error: String,
    pub backup_id: Option<Uuid>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

impl Run {
    pub fn running(&self) -> bool {
        matches!(self.status.as_str(), "waiting" | "backing_up" | "updating")
    }
}

/// The latest Update on `site`.
pub async fn latest_run(db: &PgPool, site: Uuid) -> sqlx::Result<Option<Run>> {
    timing::db(
        sqlx::query_as(
            "SELECT id, names, status, done, error, backup_id, started_at, finished_at
               FROM extension_update WHERE site_id = $1 ORDER BY started_at DESC LIMIT 1",
        )
        .bind(site)
        .fetch_optional(db),
    )
    .await
}

/// Why updating from `old` to `new` must wait: a section type it drops is still on pages, or a
/// content type it drops still has items (the trash and held items count).
async fn blocked(
    conn: &mut PgConnection,
    site: Uuid,
    old: &Manifest,
    new: &Manifest,
    d: &Diff,
) -> sqlx::Result<String> {
    let mut why = Vec::new();
    for s in &d.sections_removed {
        let full = old.section_type(s);
        let pages: i64 = timing::db(
            sqlx::query_scalar(
                "SELECT count(DISTINCT i.id) FROM content_item i
                   JOIN content_revision r
                     ON r.id = COALESCE(i.published_revision_id, i.latest_revision_id)
                  WHERE i.site_id = $1 AND i.trashed_at IS NULL
                    AND EXISTS (SELECT 1 FROM jsonb_array_elements(r.sections) x
                                 WHERE x ->> 'type' = $2)",
            )
            .bind(site)
            .bind(&full)
            .fetch_one(&mut *conn),
        )
        .await?;
        if pages > 0 {
            let label = old
                .sections
                .iter()
                .find(|x| &x.name == s)
                .map_or(s.as_str(), |x| x.label.as_str());
            why.push(format!(
                "This update removes the {label} section, which {} still {}. Take it off {} first.",
                crate::admin::content::fmt::count(pages, "page", "pages"),
                if pages == 1 { "uses" } else { "use" },
                if pages == 1 {
                    "that page"
                } else {
                    "those pages"
                },
            ));
        }
    }
    for t in &d.types_removed {
        let full = old.content_type(t);
        let items: i64 = timing::db(
            sqlx::query_scalar(
                "SELECT count(*) FROM content_item WHERE site_id = $1 AND type = $2",
            )
            .bind(site)
            .bind(&full)
            .fetch_one(&mut *conn),
        )
        .await?;
        if items > 0 {
            let label = old
                .content_types
                .iter()
                .find(|x| &x.name == t)
                .map_or(t.as_str(), |x| x.label.as_str());
            let n = crate::admin::content::fmt::num(items);
            let what = if items == 1 {
                label.to_owned()
            } else {
                super::plural(label)
            };
            why.push(format!(
                "This update removes the {label} content type, and {n} {what} {} still on the site or in the trash. Delete {} for good first.",
                if items == 1 { "is" } else { "are" },
                if items == 1 { "it" } else { "them" },
            ));
        }
    }
    let _ = new;
    Ok(why.join(" "))
}

/// What changes, in words: the publisher's notes, then what it adds or drops.
pub(crate) fn change_words(
    old: &Manifest,
    new: &Manifest,
    d: &Diff,
    notes: &[String],
) -> Vec<String> {
    let mut out: Vec<String> = notes
        .iter()
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty())
        .collect();
    let label = |m: &Manifest, kind: &str, n: &str| -> String {
        match kind {
            "section" => m
                .sections
                .iter()
                .find(|x| x.name == n)
                .map(|x| x.label.clone()),
            "content type" => m
                .content_types
                .iter()
                .find(|x| x.name == n)
                .map(|x| x.label.clone()),
            "listing" => m
                .listings
                .iter()
                .find(|x| x.name == n)
                .map(|x| x.label.clone()),
            "field type" => m
                .field_types
                .iter()
                .find(|x| x.name == n)
                .map(|x| x.label.clone()),
            "scheduled job" => m.jobs.iter().find(|x| x.name == n).map(|x| x.title.clone()),
            _ => None,
        }
        .unwrap_or_else(|| n.to_owned())
    };
    for (kind, added, removed) in [
        ("content type", &d.types_added, &d.types_removed),
        ("field type", &d.field_types_added, &d.field_types_removed),
        ("section", &d.sections_added, &d.sections_removed),
        ("listing", &d.listings_added, &d.listings_removed),
        ("scheduled job", &d.jobs_added, &d.jobs_removed),
    ] {
        for n in added {
            out.push(format!("Adds the {} {kind}.", label(new, kind, n)));
        }
        for n in removed {
            out.push(format!("Removes the {} {kind}.", label(old, kind, n)));
        }
    }
    let tools = |l: &[String], prefix: &str| -> Option<String> {
        (!l.is_empty()).then(|| {
            let names: Vec<String> = l
                .iter()
                .map(|t| format!("{}.{t}", new.extension.name))
                .collect();
            format!(
                "{prefix} {} for AI agents: {}.",
                if l.len() == 1 { "a tool" } else { "tools" },
                super::and_list(&names)
            )
        })
    };
    out.extend(tools(&d.tools_added, "Adds"));
    out.extend(tools(&d.tools_removed, "Removes"));
    // Pages and permissions (API 1.3), in words.
    let page = |m: &Manifest, n: &str| -> String {
        m.page(n)
            .map(|p| {
                let under = baseline_ui::Section::from_slug(&p.section)
                    .map(|s| s.label())
                    .unwrap_or("Content");
                format!("the {} page under {under}", p.title)
            })
            .unwrap_or_else(|| format!("the {n} page"))
    };
    for n in &d.pages_added {
        out.push(format!("Adds {}.", page(new, n)));
    }
    for n in &d.pages_removed {
        out.push(format!("Removes {}.", page(old, n)));
    }
    let perm = |m: &Manifest, n: &str| {
        m.permissions
            .iter()
            .find(|p| p.name == n)
            .map_or_else(|| n.to_owned(), |p| p.label.clone())
    };
    for n in &d.permissions_added {
        out.push(format!(
            "Adds a permission: {}. No role has it yet, except site administrators.",
            perm(new, n)
        ));
    }
    for n in &d.permissions_removed {
        out.push(format!(
            "Removes a permission: {}. Roles that have it lose it.",
            perm(old, n)
        ));
    }
    if out.is_empty() {
        out.push("No changes to what it adds or can access.".into());
    }
    out
}

/// "Access changes": each read, write or host added or removed, in E02's words.
async fn access_words(
    db: &PgPool,
    site: Uuid,
    old: &Manifest,
    new: &Manifest,
    d: &Diff,
) -> sqlx::Result<Vec<AccessChange>> {
    let mut out = Vec::new();
    let types = |db: &PgPool, m: &Manifest, l: &[String]| {
        let full = full_types(m, l);
        let m = m.clone();
        let db = db.clone();
        async move {
            if full.iter().any(|t| t == "*") {
                Ok::<_, sqlx::Error>("all published content".to_owned())
            } else {
                Ok(super::and_list(&labels(&db, site, &m, &full).await?))
            }
        }
    };
    if !d.read_added.is_empty() {
        out.push(AccessChange {
            change: "added",
            icon: "eye",
            words: format!("Reads {}", types(db, new, &d.read_added).await?),
        });
    }
    if !d.write_added.is_empty() {
        out.push(AccessChange {
            change: "added",
            icon: "pencil",
            words: format!("Makes drafts of {}", types(db, new, &d.write_added).await?),
        });
    }
    if !d.hosts_added.is_empty() {
        let purpose = new.access.http_purpose.trim().trim_end_matches('.');
        let words =
            if !purpose.is_empty() && d.hosts_added.iter().all(|h| purpose.contains(h.as_str())) {
                purpose.to_owned()
            } else {
                format!("Sends data to {}", super::and_list(&d.hosts_added))
            };
        out.push(AccessChange {
            change: "added",
            icon: "send",
            words,
        });
    }
    if !d.read_removed.is_empty() {
        out.push(AccessChange {
            change: "removed",
            icon: "eye",
            words: format!("No longer reads {}", types(db, old, &d.read_removed).await?),
        });
    }
    if !d.write_removed.is_empty() {
        out.push(AccessChange {
            change: "removed",
            icon: "pencil",
            words: format!(
                "No longer makes drafts of {}",
                types(db, old, &d.write_removed).await?
            ),
        });
    }
    if !d.hosts_removed.is_empty() {
        out.push(AccessChange {
            change: "removed",
            icon: "send",
            words: format!(
                "No longer sends data to {}",
                super::and_list(&d.hosts_removed)
            ),
        });
    }
    Ok(out)
}

/// The version this server runs.
pub fn core_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// The updates waiting on `site`: Baseline first (when the registry names a newer release),
/// then each registry install with a newer release this core can run.
pub async fn updates(db: &PgPool, site: Uuid) -> Result<(Vec<UpdateRow>, Kept), ApiError> {
    let kept = registry::index(db).await?;
    let Some(ix) = kept.index.clone() else {
        return Ok((Vec::new(), kept));
    };
    let mut out = Vec::new();
    if let Some(c) = &ix.core
        && version_cmp(&c.version, core_version()) == Ordering::Greater
    {
        out.push(UpdateRow {
            name: CORE.into(),
            title: "Baseline".into(),
            kind: "core",
            icon: "server".into(),
            from: core_version().into(),
            to: c.version.clone(),
            security: c.security,
            changes: if c.changes.is_empty() {
                vec!["No notes for this release.".into()]
            } else {
                c.changes.clone()
            },
            access: Vec::new(),
            adds_access: false,
            blocked: String::new(),
            url: c.url.clone(),
        });
    }
    let installed: Vec<(String, String, String, Value)> = timing::db(
        sqlx::query_as(
            "SELECT name, title, version, manifest FROM extension
              WHERE site_id = $1 AND removed_at IS NULL AND source = 'registry'
              ORDER BY title",
        )
        .bind(site)
        .fetch_all(db),
    )
    .await?;
    let mut conn = db.acquire().await?;
    for (name, title, version, manifest) in installed {
        let Some(r) = ix.latest(&name) else { continue };
        if version_cmp(&r.release.version, &version) != Ordering::Greater {
            continue;
        }
        let Ok(old) = serde_json::from_value::<Manifest>(manifest) else {
            continue;
        };
        let d = Diff::of(&old, &r.manifest);
        out.push(UpdateRow {
            name: name.clone(),
            title,
            kind: "extension",
            icon: super::icon_or_puzzle(&r.manifest.extension.icon),
            from: version,
            to: r.release.version.clone(),
            security: r.release.security,
            changes: change_words(&old, &r.manifest, &d, &r.release.changes),
            access: access_words(db, site, &old, &r.manifest, &d).await?,
            adds_access: d.adds_access(),
            blocked: blocked(&mut conn, site, &old, &r.manifest, &d).await?,
            url: String::new(),
        });
    }
    Ok((out, kept))
}

/// Starts an update of `names` (or, with `all`, of every update that may go now) on this
/// request's site: records it, takes a backup, then updates, in a job. `ticked`: the updates
/// whose "I have read what this update can access" box is ticked. Returns the run's id, what
/// it will update, and what waits for its tick.
pub async fn start(
    db: &PgPool,
    actor: Uuid,
    names: &[String],
    all: bool,
    ticked: &[String],
) -> Result<(Uuid, Vec<String>, Vec<String>), ApiError> {
    let site = crate::sites::id(db).await?;
    let (rows, kept) = updates(db, site).await?;
    if kept.index.is_none() {
        return Err(no_registry(&kept));
    }
    if latest_run(db, site).await?.is_some_and(|r| r.running()) {
        return Err(ApiError::conflict(
            "update_running",
            "An update is already running on this site. Wait for it to finish.",
        ));
    }
    let mut go = Vec::new();
    let mut waiting = Vec::new();
    if all {
        for r in &rows {
            if !r.blocked.is_empty() || r.name == CORE {
                continue;
            }
            if r.adds_access && !ticked.contains(&r.name) {
                waiting.push(r.name.clone());
            } else {
                go.push(r);
            }
        }
        if go.is_empty() {
            return Err(ApiError::conflict(
                "nothing_to_update",
                if waiting.is_empty() {
                    "Everything is up to date.".to_owned()
                } else {
                    "Each update waiting asks for more access. Tick its box first.".to_owned()
                },
            ));
        }
    } else {
        for n in names {
            if n == CORE {
                return Err(ApiError::conflict("core_self", CORE_WORDS));
            }
            let Some(r) = rows.iter().find(|r| &r.name == n) else {
                return Err(ApiError::not_found(&format!("An update for {n}")));
            };
            if !r.blocked.is_empty() {
                return Err(ApiError::conflict("blocked", r.blocked.clone()));
            }
            if r.adds_access && !ticked.contains(&r.name) {
                return Err(access_not_read("update"));
            }
            go.push(r);
        }
        if go.is_empty() {
            return Err(bad("nothing_to_update", "Name an update."));
        }
    }
    let id = Uuid::now_v7();
    let chosen: Vec<String> = go.iter().map(|r| r.name.clone()).collect();
    let versions: serde_json::Map<String, Value> =
        go.iter().map(|r| (r.name.clone(), json!(r.to))).collect();
    let mut tx = db.begin().await?;
    let backup = crate::backups::begin(&mut tx, site, "before_update", Some(actor)).await?;
    timing::db(
        sqlx::query(
            "INSERT INTO extension_update (id, site_id, names, versions, backup_id, started_by)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(id)
        .bind(site)
        .bind(&chosen)
        .bind(Value::Object(versions))
        .bind(backup)
        .bind(actor)
        .execute(&mut *tx),
    )
    .await?;
    crate::auth::audit::record(
        &mut *tx,
        actor,
        "extension.update_start",
        "extension_update",
        id,
        Some(json!({"names": chosen, "backup": backup})),
    )
    .await?;
    jobs::enqueue(
        &mut *tx,
        Job::new(UPDATE_JOB, json!({"id": id}))
            .attempts(1)
            .site(Some(site)),
    )
    .await?;
    tx.commit().await?;
    Ok((id, chosen, waiting))
}

async fn set_status(db: &PgPool, id: Uuid, status: &str, error: &str) -> sqlx::Result<()> {
    let finished = matches!(status, "done" | "failed");
    timing::db(
        sqlx::query(
            "UPDATE extension_update SET status = $2, error = $3,
                    finished_at = CASE WHEN $4 THEN now() ELSE finished_at END
              WHERE id = $1",
        )
        .bind(id)
        .bind(status)
        .bind(error)
        .bind(finished)
        .execute(db),
    )
    .await
    .map(|_| ())
}

/// The update job: the backup, then each release shown, by version.
pub async fn run(db: &PgPool, id: Uuid) -> anyhow::Result<()> {
    type RunRow = (Uuid, Vec<String>, Value, String, Option<Uuid>, Option<Uuid>);
    let row: Option<RunRow> = sqlx::query_as(
        "SELECT site_id, names, versions, status, backup_id, started_by
           FROM extension_update WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    let Some((site, names, versions, status, backup, by)) = row else {
        return Ok(());
    };
    if status != "waiting" {
        return Ok(());
    }
    let by = by.unwrap_or(Uuid::nil());
    set_status(db, id, "backing_up", "").await?;
    let complete = match backup {
        Some(b) => {
            crate::backups::run(db, b).await?;
            let (st, err): (String, String) =
                sqlx::query_as("SELECT status, error FROM backup WHERE id = $1")
                    .bind(b)
                    .fetch_one(db)
                    .await?;
            if st == "complete" { Ok(()) } else { Err(err) }
        }
        None => Err("no backup was made".to_owned()),
    };
    if let Err(why) = complete {
        set_status(
            db,
            id,
            "failed",
            &format!("The backup failed ({why}), so nothing was updated."),
        )
        .await?;
        return Ok(());
    }
    set_status(db, id, "updating", "").await?;
    let mut errors = Vec::new();
    for name in &names {
        let result = if name == CORE {
            // Installed by whoever runs the server; the backup was the part Baseline does.
            Ok(())
        } else {
            let version = versions[name].as_str().unwrap_or("").to_owned();
            crate::sites::scope(site, apply_listed(db, site, by, name, &version)).await
        };
        match result {
            Ok(()) => {
                sqlx::query(
                    "UPDATE extension_update SET done = array_append(done, $2) WHERE id = $1",
                )
                .bind(id)
                .bind(name)
                .execute(db)
                .await?;
            }
            Err(e) => {
                tracing::info!(name, error = %e.message, "extensions: update failed");
                errors.push(format!("{name}: {}", e.message));
            }
        }
    }
    if errors.is_empty() {
        set_status(db, id, "done", "").await?;
    } else {
        set_status(db, id, "failed", &errors.join(" ")).await?;
    }
    Ok(())
}

/// Fetches release `version` of `name`, checks it and installs it over the installed one.
async fn apply_listed(
    db: &PgPool,
    site: Uuid,
    actor: Uuid,
    name: &str,
    version: &str,
) -> Result<(), ApiError> {
    let kept = registry::index(db).await?;
    let Some(ix) = kept.index.clone() else {
        return Err(no_registry(&kept));
    };
    let ix: &Index = &ix.index;
    let Some(r) = ix
        .runnable(name)
        .into_iter()
        .find(|r| r.release.version == version)
    else {
        return Err(ApiError::not_found(&format!(
            "Version {version} in the registry"
        )));
    };
    let (pkg, bytes) = fetch(&r).await?;
    let prepared = super::prepare(&pkg.manifest)?;
    super::load_checked(&pkg).await?;
    apply(
        db,
        site,
        actor,
        &pkg,
        &bytes,
        Some(signer(&r)),
        &prepared,
        false,
    )
    .await
}

/// Puts `pkg` in place of the installed (or, with `restore`, the removed) copy on `site`,
/// keeping its settings, store and how its jobs went. Blocked when it drops a section type
/// still on pages or a content type with items.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn apply(
    db: &PgPool,
    site: Uuid,
    actor: Uuid,
    pkg: &Package,
    bytes: &[u8],
    signer: Option<Signer>,
    p: &Prepared,
    restore: bool,
) -> Result<(), ApiError> {
    let m = &pkg.manifest;
    let name = m.extension.name.as_str();
    let mut tx = db.begin().await?;
    let row: Option<(Value, String, bool)> = timing::db(
        sqlx::query_as(
            "SELECT manifest, package_sha256, removed_at IS NOT NULL FROM extension
              WHERE site_id = $1 AND name = $2 FOR UPDATE",
        )
        .bind(site)
        .bind(name)
        .fetch_optional(&mut *tx),
    )
    .await?;
    let Some((old, old_sha, removed)) = row else {
        return Err(ApiError::not_found("Extension"));
    };
    if removed != restore {
        return Err(ApiError::conflict(
            "changed",
            format!("{} was installed or removed meanwhile.", m.extension.title),
        ));
    }
    let old: Manifest = serde_json::from_value(old)
        .map_err(|e| ApiError::internal(format!("stored manifest: {e}")))?;
    let d = Diff::of(&old, m);
    let why = blocked(&mut tx, site, &old, m, &d).await?;
    if !why.is_empty() {
        return Err(ApiError::conflict("blocked", why));
    }
    let (publisher, key_id, source) = match &signer {
        Some(s) => (s.publisher.as_str(), s.key_id.as_str(), "registry"),
        None => (m.extension.publisher.trim(), "", "file"),
    };
    timing::db(
        sqlx::query(
            "UPDATE extension SET title = $3, description = $4, version = $5, api = $6,
                    publisher = $7, licence = $8, icon = $9, manifest = $10, package = $11,
                    package_sha256 = $12, signed = $13, source = $14, publisher_key = $15,
                    traps = 0, off_reason = '', updated_at = now(),
                    removed_at = NULL, removed_by = NULL,
                    enabled = enabled OR $16,
                    installed_at = CASE WHEN $16 THEN now() ELSE installed_at END,
                    installed_by = CASE WHEN $16 THEN $17 ELSE installed_by END
              WHERE site_id = $1 AND name = $2",
        )
        .bind(site)
        .bind(name)
        .bind(m.extension.title.trim())
        .bind(m.extension.description.trim())
        .bind(&m.extension.version)
        .bind(&m.extension.api)
        .bind(publisher)
        .bind(m.extension.licence.trim())
        .bind(super::icon_or_puzzle(&m.extension.icon))
        .bind(serde_json::to_value(m).map_err(|e| ApiError::internal(e.to_string()))?)
        .bind(bytes)
        .bind(&pkg.sha256)
        .bind(signer.is_some())
        .bind(source)
        .bind(key_id)
        .bind(restore)
        .bind(actor)
        .execute(&mut *tx),
    )
    .await?;
    super::write_parts(&mut tx, site, name, m, p, Some(&old)).await?;
    // A permission it no longer has comes off every role (one it adds starts on none).
    let dropped: Vec<String> = d
        .permissions_removed
        .iter()
        .map(|n| old.permission_key(n))
        .collect();
    super::pages::drop_ticks(&mut tx, &dropped).await?;
    let mut purge = if restore {
        super::unhold(&mut tx, site, name).await?
    } else {
        crate::content::render::Purge::default()
    };
    crate::auth::audit::record(
        &mut *tx,
        actor,
        if restore {
            "extension.restore"
        } else {
            "extension.update"
        },
        "extension",
        name,
        Some(
            json!({"from": old.extension.version, "to": m.extension.version,
                    "sha256": pkg.sha256, "signed": signer.is_some()}),
        ),
    )
    .await?;
    let mut sections = super::section_names(&old);
    sections.extend(super::section_names(m));
    sections.sort();
    sections.dedup();
    purge.extend(
        super::changed(&mut tx, site, name, &sections)
            .await
            .map_err(ApiError::from)?,
    );
    tx.commit().await?;
    purge.send();
    super::tools::refresh_site(db).await;
    if old_sha != pkg.sha256 {
        super::forget_if_unused(db, &old_sha).await;
    }
    Ok(())
}

pub fn handlers(h: Handlers) -> Handlers {
    h.on(UPDATE_JOB, |db, p| {
        Box::pin(async move {
            let id: Uuid = p
                .get("id")
                .and_then(Value::as_str)
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| anyhow::anyhow!("payload has no id"))?;
            run(&db, id).await
        })
    })
}
