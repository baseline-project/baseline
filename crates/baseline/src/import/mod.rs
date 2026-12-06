//! Import from Drupal 10 and 11 (core and Paragraphs), through Drupal's core JSON:API module.
//!
//! A person gives the Drupal site's address (and, optionally, a Drupal account or an OAuth
//! token, stored encrypted with `BASELINE_SECRET_KEY`). Then:
//!
//! 1. **Plan.** A read-only run: discover the resource types and fields, work out what each
//!    becomes here, read every page of content, and list what cannot be brought across, in
//!    plain words. Nothing is written but the plan.
//! 2. **Import.** The same steps, writing: vocabularies, section types (Paragraphs types) and
//!    content types (node types) first, then people, terms, media, pages, menus and redirects.
//!
//! Both run as a chain of `import.step` background jobs (`crate::jobs`), never in a request.
//! Each job reads one page of one collection (`links.next`), writes it and records where the
//! next one starts in `import_run.cursor`, so a run survives restarts and a step that runs
//! twice changes nothing the second time. `import_map` remembers what every Drupal uuid
//! became; a second import updates those things (a new revision when a page changed) instead
//! of making copies.
//!
//! Everything is written as the "Migration importer" agent ([`AGENT_ID`]), so the audit log,
//! revisions and People › Agents credit it; pages keep their Drupal author as revision author
//! where Drupal shares it.
//!
//! - `source`: the HTTP client (GET only, throttled, credentials only to the source host)
//! - `schema`: discovery and the mapping rules
//! - `html`: formatted text → Baseline's subset; images out, links rewritten
//! - `run`: the job steps
//! - `write`: pages and revisions
//! - `api`: the JSON API and its MCP operations

pub mod api;
pub mod html;
pub mod run;
pub mod schema;
pub mod source;
mod write;

#[cfg(test)]
mod site_tests;
#[cfg(test)]
mod tests;

use crate::auth::crypto::SecretBox;
use crate::content::error::{FieldError, Problem, Result};
use crate::content::{Actor, audit};
use crate::jobs::{self, Job};
use crate::timing;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

pub use crate::auth::permissions::SETTINGS_CHANGE as PERMISSION;

/// The job kind. Payload: `{"run": "<uuid>"}`.
pub const JOB: &str = "import.step";

/// The "Migration importer" agent: every write of an import is its.
pub const AGENT_ID: Uuid = Uuid::from_u128(0x01938a00_0000_7000_8000_000000000620);
pub const AGENT_ROLE_ID: Uuid = Uuid::from_u128(0x01938a00_0000_7000_8000_000000000621);
pub const AGENT_PERMISSIONS: &[&str] = &[
    "content.view",
    "content.edit",
    "content.publish",
    "media.view",
    "media.upload",
    "media.edit",
    "structure.change",
    "people.invite",
];

/// The importer as an actor.
pub fn agent() -> Actor {
    Actor::new(
        AGENT_ID,
        AGENT_PERMISSIONS.iter().map(|s| s.to_string()).collect(),
    )
}

/// Makes the importer agent and its role, once.
pub async fn ensure_agent(db: &PgPool) -> sqlx::Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'agent') ON CONFLICT DO NOTHING")
        .bind(AGENT_ID)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO agent (id, name, connects_as, description, policy, site_id)
         VALUES ($1, 'Migration importer', 'Drupal import, background job',
                 'Brings pages, files, people, menus and redirects across from a Drupal site (Content › Import).',
                 'act_alone', COALESCE($2, site_only()))
         ON CONFLICT DO NOTHING",
    )
    .bind(AGENT_ID)
    .bind(crate::sites::current())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO role (id, slug, name, description, permissions)
         VALUES ($1, 'migration_importer', 'Migration importer',
                 'For the Drupal importer. Makes content, media, structure and invited people.', $2)
         ON CONFLICT DO NOTHING",
    )
    .bind(AGENT_ROLE_ID)
    .bind(AGENT_PERMISSIONS)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO principal_role (principal_id, role_id, site_id)
         VALUES ($1, $2, COALESCE($3, site_only())) ON CONFLICT DO NOTHING",
    )
    .bind(AGENT_ID)
    .bind(AGENT_ROLE_ID)
    .bind(crate::sites::current())
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

/// The step handler, with the key that opens stored credentials.
pub fn handlers(h: jobs::Handlers, secret_key: Option<[u8; 32]>) -> jobs::Handlers {
    h.on(JOB, move |db, payload| {
        Box::pin(async move { run::step(&db, &payload, secret_key).await })
    })
}

// ---- Reading -----------------------------------------------------------------------------

/// The source, without its secret.
#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct SourceView {
    pub id: Uuid,
    pub base_url: String,
    /// none, basic or bearer.
    pub auth_kind: String,
    pub username: String,
    pub secret_hint: String,
    pub created_at: DateTime<Utc>,
    /// "Keep this sign-in for importing again" was ticked.
    pub keep_secret: bool,
    /// A password or token is stored now. When the source signs in and this is false, the
    /// next plan or import asks for it again.
    pub has_secret: bool,
}

impl SourceView {
    /// Signs in to Drupal but has no password or token stored: ask for it before a run.
    pub fn needs_secret(&self) -> bool {
        self.auth_kind != "none" && !self.has_secret
    }
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct RunView {
    pub id: Uuid,
    pub source_id: Uuid,
    /// plan or import.
    pub mode: String,
    /// queued, running, done, failed or cancelled.
    pub status: String,
    pub cursor: Value,
    pub plan: Option<Value>,
    pub counts: Value,
    pub done: i32,
    pub total: i32,
    pub error: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

impl RunView {
    pub fn active(&self) -> bool {
        matches!(self.status.as_str(), "queued" | "running")
    }
    /// The mapping the run worked out (once its first step is done).
    pub fn mapping(&self) -> Option<schema::Mapping> {
        self.plan
            .as_ref()
            .and_then(|p| p.get("mapping"))
            .and_then(|m| serde_json::from_value(m.clone()).ok())
    }
}

const RUN_COLUMNS: &str = "id, source_id, mode, status, cursor, plan, counts, done, total, error, \
     created_at, updated_at, finished_at";

/// Where the import stands: the source, the newest run, and the newest finished plan.
#[derive(Debug, Serialize)]
pub struct Status {
    pub source: Option<SourceView>,
    pub run: Option<RunView>,
    pub plan: Option<RunView>,
}

pub async fn status(db: &PgPool, actor: &Actor) -> Result<Status> {
    actor.require(PERMISSION)?;
    let source: Option<SourceView> = timing::db(
        sqlx::query_as(
            "SELECT s.id, s.base_url, s.auth_kind, s.username, s.secret_hint, s.created_at,
                    s.keep_secret, s.secret_enc IS NOT NULL AS has_secret
               FROM import_source s
              WHERE s.site_id = COALESCE($1::uuid, site_only())
              ORDER BY s.created_at DESC LIMIT 1",
        )
        .bind(crate::sites::current())
        .fetch_optional(db),
    )
    .await?;
    let Some(src) = source else {
        return Ok(Status {
            source: None,
            run: None,
            plan: None,
        });
    };
    let runs: Vec<RunView> = timing::db(
        sqlx::query_as(&format!(
            "(SELECT {RUN_COLUMNS} FROM import_run WHERE source_id = $1 ORDER BY created_at DESC LIMIT 1)
             UNION ALL
             (SELECT {RUN_COLUMNS} FROM import_run WHERE source_id = $1 AND mode = 'plan' AND status = 'done'
               ORDER BY created_at DESC LIMIT 1)"
        ))
        .bind(src.id)
        .fetch_all(db),
    )
    .await?;
    let mut it = runs.into_iter();
    let run = it.next();
    let plan = it.next().or_else(|| {
        run.as_ref()
            .filter(|r| r.mode == "plan" && r.status == "done")
            .cloned()
    });
    Ok(Status {
        source: Some(src),
        run,
        plan,
    })
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct ProblemRow {
    pub id: i64,
    pub severity: String,
    /// What sort of problem (see [`problem_kind`]); each kind has a next step.
    pub kind: String,
    pub subject: String,
    pub message: String,
    pub source_url: String,
    /// The thing here, in the admin, when there is one.
    pub target_url: String,
}

const PROBLEM_COLUMNS: &str = "id, severity, kind, subject, message, source_url, target_url";

/// `AND` the run (`$1`) is one of this site's (the site bound at `$n`): another site's run
/// has no problems here, like a run that is not there.
macro_rules! own_run {
    ($n:literal) => {
        concat!(
            "\n                AND EXISTS (SELECT 1 FROM import_run r JOIN import_source s ON s.id = r.source_id",
            "\n                             WHERE r.id = $1 AND s.site_id = COALESCE($",
            $n,
            "::uuid, site_only()))"
        )
    };
}
const OWN2: &str = own_run!("2");
const OWN3: &str = own_run!("3");
const OWN5: &str = own_run!("5");

/// A run's problems in order, `per_page` a page (optionally one kind only), and how many.
pub async fn problems(
    db: &PgPool,
    actor: &Actor,
    run: Uuid,
    kind: Option<&str>,
    page: i64,
    per_page: i64,
) -> Result<(Vec<ProblemRow>, i64)> {
    actor.require(PERMISSION)?;
    let page = page.max(1);
    let rows: Vec<ProblemRow> = timing::db(
        sqlx::query_as(&format!(
            "SELECT {PROBLEM_COLUMNS} FROM import_problem
              WHERE run_id = $1 AND ($4::text IS NULL OR kind = $4){OWN5}
              ORDER BY id LIMIT $2 OFFSET $3"
        ))
        .bind(run)
        .bind(per_page)
        .bind((page - 1) * per_page)
        .bind(kind)
        .bind(crate::sites::current())
        .fetch_all(db),
    )
    .await?;
    let total: i64 = timing::db(
        sqlx::query_scalar(&format!(
            "SELECT count(*) FROM import_problem
              WHERE run_id = $1 AND ($2::text IS NULL OR kind = $2){OWN3}"
        ))
        .bind(run)
        .bind(kind)
        .bind(crate::sites::current())
        .fetch_one(db),
    )
    .await?;
    Ok((rows, total))
}

/// Problems of one kind: how many, and the first few.
#[derive(Clone, Debug, Serialize)]
pub struct ProblemGroup {
    pub severity: String,
    pub kind: String,
    pub count: i64,
    pub first: Vec<ProblemRow>,
}

/// A run's problems grouped by severity (not brought across, failed, changed on the way) and
/// kind, with the first `per_group` of each.
pub async fn problem_groups(
    db: &PgPool,
    actor: &Actor,
    run: Uuid,
    per_group: i64,
) -> Result<Vec<ProblemGroup>> {
    actor.require(PERMISSION)?;
    let rows: Vec<(String, String, i64)> = timing::db(
        sqlx::query_as(&format!(
            "SELECT severity, kind, count(*) FROM import_problem WHERE run_id = $1{OWN2}
              GROUP BY severity, kind
              ORDER BY CASE severity WHEN 'unmappable' THEN 0 WHEN 'error' THEN 1 ELSE 2 END, min(id)"
        ))
        .bind(run)
        .bind(crate::sites::current())
        .fetch_all(db),
    )
    .await?;
    let first: Vec<ProblemRow> = timing::db(
        sqlx::query_as(&format!(
            "SELECT {PROBLEM_COLUMNS} FROM (
               SELECT *, row_number() OVER (PARTITION BY severity, kind ORDER BY id) AS rn
                 FROM import_problem WHERE run_id = $1{OWN3}) x
              WHERE rn <= $2 ORDER BY id"
        ))
        .bind(run)
        .bind(per_group)
        .bind(crate::sites::current())
        .fetch_all(db),
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|(severity, kind, count)| ProblemGroup {
            first: first
                .iter()
                .filter(|p| p.severity == severity && p.kind == kind)
                .cloned()
                .collect(),
            severity,
            kind,
            count,
        })
        .collect())
}

/// What sort of problem this is, from the words the run wrote.
pub fn problem_kind(severity: &str, subject: &str, message: &str) -> &'static str {
    let m = message;
    match () {
        _ if subject == "Field settings" => "field_settings",
        _ if subject == "People" => "people",
        _ if severity == "unmappable" && subject.contains(" field on ") => "field",
        _ if subject == "Menu links" => "menu_off",
        _ if severity == "unmappable"
            && (subject.ends_with(" media")
                || m.ends_with("come across.")
                || m.ends_with("left out.") && !m.contains("paragraph")) =>
        {
            "media_type"
        }
        _ if severity == "unmappable" && m.contains("paragraph") => "paragraph",
        _ if m.contains("alt text") || m.contains("does not describe the image") => "alt",
        _ if m.starts_with("Links to") => "links",
        _ if m.contains("A table becomes") => "format",
        _ if m.contains("embedded") => "embed",
        _ if m.contains("script or form") => "script",
        _ if m.contains("formatting is lost") => "format",
        _ if m.starts_with("An image in the text") => "image",
        _ if m.contains("kept as a draft") || m.contains("stay drafts") => "draft",
        _ if m.contains("reference") => "reference",
        _ if m.contains(" link “") => "link_field",
        _ if m.contains("paragraph") => "paragraph",
        _ if m.starts_with("Left out:") => "value",
        _ if m.contains("in the trash here") || m.contains("archived here") => "left_alone",
        _ if subject.starts_with("Redirect") || m.starts_with("No redirect") => "redirect",
        _ if subject.starts_with("Menu") => "menu",
        _ if subject.starts_with("Term ") => "term",
        _ if subject.starts_with("File ") => "file",
        _ if severity == "error" => "error",
        _ if severity == "warning" && !subject.contains(':') => "type",
        _ => "other",
    }
}

/// A kind's heading and what to do about it, with an optional link.
pub struct NextStep {
    pub heading: &'static str,
    pub words: &'static str,
    pub label: &'static str,
    pub href: &'static str,
}

pub fn next_step(kind: &str) -> NextStep {
    let n = |heading, words, label, href| NextStep {
        heading,
        words,
        label,
        href,
    };
    match kind {
        "field_settings" => n(
            "Field settings",
            "Sign in to Drupal as an administrator, then make the plan again.",
            "Change the source",
            "/admin/content/import?edit=1",
        ),
        "people" => n(
            "Accounts with no email address",
            "Invite the person by hand once you have an address, or sign in to Drupal as an administrator and import again.",
            "Invite people",
            "/admin/people/invite",
        ),
        "field" => n(
            "Fields with no place here",
            "If you need it, add a field to the content type by hand after the import.",
            "Content types",
            "/admin/structure",
        ),
        "media_type" => n("Remote video", "Link to the video from the page.", "", ""),
        "paragraph" => n(
            "Paragraphs",
            "Add a section by hand where the paragraph was.",
            "",
            "",
        ),
        "alt" => n(
            "Images with no alt text",
            "Write alt text for each, or mark it decorative.",
            "Media without alt text",
            "/admin/media?use=no_alt",
        ),
        "links" => n(
            "Links to pages not imported",
            "Add a redirect for each old address, or change the links.",
            "Addresses",
            "/admin/structure/addresses",
        ),
        "embed" => n(
            "Embedded videos and frames",
            "Add a link to the video or map in the text.",
            "",
            "",
        ),
        "script" => n(
            "Scripts and forms",
            "Nothing to do: scripts and forms never come across.",
            "",
            "",
        ),
        "format" => n(
            "Formatting made plain",
            "Baseline has no tables yet, so each table becomes paragraphs, one per row. Open each page and check how it reads.",
            "",
            "",
        ),
        "image" => n(
            "Images in text",
            "Add the image again from the media library.",
            "Media",
            "/admin/media",
        ),
        "draft" => n(
            "Kept as drafts",
            "Fill in the missing value, then publish.",
            "Drafts",
            "/admin/content?status=draft",
        ),
        "reference" => n(
            "References",
            "Choose the item again on the page once it exists here.",
            "",
            "",
        ),
        "link_field" => n("Links", "Set the link again on the page.", "", ""),
        "value" => n(
            "Values left out",
            "Check the value on the page and enter it again.",
            "",
            "",
        ),
        "left_alone" => n(
            "Left alone",
            "Restore the item here if you want the Drupal version, then import again.",
            "",
            "",
        ),
        "redirect" => n(
            "Redirects",
            "Add the redirect by hand.",
            "Addresses",
            "/admin/structure/addresses",
        ),
        "menu_off" => n(
            "Menu links turned off",
            "Add them to the menu by hand if you still want them.",
            "Menus",
            "/admin/structure/menus",
        ),
        "menu" => n(
            "Menus",
            "Check the menu and move links where you want them.",
            "Menus",
            "/admin/structure/menus",
        ),
        "term" => n(
            "Terms",
            "Check the taxonomy.",
            "Taxonomies",
            "/admin/structure/taxonomies",
        ),
        "file" => n(
            "Files",
            "Check the file opens in Drupal, then import again.",
            "",
            "",
        ),
        "type" => n(
            "Content types",
            "Nothing to do: this is how Drupal's types fit here.",
            "",
            "",
        ),
        "error" => n(
            "Failed",
            "Import again; if it fails again, check the item in Drupal.",
            "",
            "",
        ),
        _ => n("Other", "Check these after the import.", "", ""),
    }
}

// ---- Changing ----------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize)]
pub struct SourceInput {
    pub url: String,
    /// A Drupal account (with `password`) …
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    /// … or an OAuth token.
    #[serde(default)]
    pub token: String,
    /// "Keep this sign-in for importing again". Off: the password or token is used for the
    /// plan this starts, then wiped; each later run asks for it again.
    #[serde(default)]
    pub keep: bool,
}

/// Saves the Drupal site to read from and starts a plan. The same address again updates the
/// sign-in and keeps what earlier runs made; another address is a new source with its own map.
pub async fn save_source(
    db: &PgPool,
    actor: &Actor,
    secrets: Option<&SecretBox>,
    input: SourceInput,
) -> Result<(SourceView, RunView)> {
    actor.require(PERMISSION)?;
    let mut errors = Vec::new();
    let base = source::normalise_base(&input.url)
        .map_err(|m| errors.push(FieldError::new("url", "url", m)))
        .unwrap_or_default();
    // The same address and username again with the password left empty: the stored
    // password, when it was kept and still is.
    let kept: Option<(Vec<u8>, String)> = if !base.is_empty()
        && !input.username.trim().is_empty()
        && input.password.is_empty()
        && input.token.trim().is_empty()
    {
        timing::db(
            sqlx::query_as(
                "SELECT secret_enc, secret_hint FROM import_source
                  WHERE site_id = COALESCE($3::uuid, site_only())
                    AND base_url = $1 AND auth_kind = 'basic' AND username = $2
                    AND keep_secret AND secret_enc IS NOT NULL
                  ORDER BY created_at DESC LIMIT 1",
            )
            .bind(&base)
            .bind(input.username.trim())
            .bind(crate::sites::current())
            .fetch_optional(db),
        )
        .await?
    } else {
        None
    };
    if !input.keep && !base.is_empty() {
        // Unticked: nothing stays stored for this site, whatever happens next.
        timing::db(
            sqlx::query(
                "UPDATE import_source SET keep_secret = false,
                        secret_enc = CASE WHEN EXISTS (SELECT 1 FROM import_run r
                                                        WHERE r.source_id = import_source.id
                                                          AND r.status IN ('queued', 'running'))
                                          THEN secret_enc END
                  WHERE base_url = $1
                    AND site_id = COALESCE($2::uuid, site_only())",
            )
            .bind(&base)
            .bind(crate::sites::current())
            .execute(db),
        )
        .await?;
    }
    let kept = kept.filter(|_| input.keep);
    let (kind, secret) = match (
        input.username.trim(),
        input.password.as_str(),
        input.token.trim(),
    ) {
        (_, _, t) if !t.is_empty() => ("bearer", t.to_string()),
        (u, p, _) if !u.is_empty() && !p.is_empty() => ("basic", p.to_string()),
        (u, _, _) if !u.is_empty() && kept.is_some() => ("basic", String::new()),
        (u, _, _) if !u.is_empty() => {
            errors.push(FieldError::new(
                "password",
                "required",
                "Enter the password, or clear the username.",
            ));
            ("none", String::new())
        }
        _ => ("none", String::new()),
    };
    let enc = if let Some((enc, _)) = kept
        .as_ref()
        .filter(|_| kind == "basic" && secret.is_empty())
    {
        Some(enc.clone())
    } else if kind == "none" {
        None
    } else {
        match secrets {
            Some(b) => Some(b.encrypt(secret.as_bytes())),
            None => {
                errors.push(FieldError::new(
                    if kind == "bearer" {
                        "token"
                    } else {
                        "password"
                    },
                    "secret_key_missing",
                    "BASELINE_SECRET_KEY is not set, so Baseline cannot keep a password. \
                     Set it and restart, or import without signing in.",
                ));
                None
            }
        }
    };
    Problem::from_errors(errors)?;
    let hint: String = if kind == "none" {
        String::new()
    } else if secret.is_empty() {
        kept.as_ref().map(|k| k.1.clone()).unwrap_or_default()
    } else {
        let c: Vec<char> = secret.chars().collect();
        c[c.len().saturating_sub(4)..].iter().collect()
    };
    let mut tx = db.begin().await?;
    // A running import of the old source stops: the new one replaces it.
    timing::db(
        sqlx::query(
            "UPDATE import_run SET status = 'cancelled', finished_at = now(), updated_at = now(),
                    error = 'Stopped: the source was changed.'
              WHERE status IN ('queued', 'running')
                AND source_id IN (SELECT id FROM import_source
                                   WHERE site_id = COALESCE($1::uuid, site_only()))",
        )
        .bind(crate::sites::current())
        .execute(&mut *tx),
    )
    .await?;
    let site = crate::content::items::current_site(&mut tx).await?;
    // The same site again (say, to sign in this time) keeps its map, so nothing is copied twice.
    let same: Option<Uuid> = timing::db(
        sqlx::query_scalar(
            "SELECT id FROM import_source WHERE site_id = $1 AND base_url = $2
              ORDER BY created_at DESC LIMIT 1",
        )
        .bind(site)
        .bind(&base)
        .fetch_optional(&mut *tx),
    )
    .await?;
    let id = same.unwrap_or_else(Uuid::now_v7);
    let username = if kind == "basic" {
        input.username.trim().to_string()
    } else {
        String::new()
    };
    let src: SourceView = timing::db(
        sqlx::query_as(
            "INSERT INTO import_source (id, site_id, base_url, auth_kind, username, secret_enc, secret_hint, created_by, keep_secret)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             ON CONFLICT (id) DO UPDATE SET auth_kind = excluded.auth_kind, username = excluded.username,
                secret_enc = excluded.secret_enc, secret_hint = excluded.secret_hint,
                keep_secret = excluded.keep_secret, created_at = now(), updated_at = now()
             RETURNING id, base_url, auth_kind, username, secret_hint, created_at, keep_secret,
                       secret_enc IS NOT NULL AS has_secret",
        )
        .bind(id)
        .bind(site)
        .bind(&base)
        .bind(kind)
        .bind(&username)
        .bind(enc)
        .bind(&hint)
        .bind(actor.id)
        .bind(input.keep && kind != "none")
        .fetch_one(&mut *tx),
    )
    .await?;
    audit::record(
        &mut tx,
        actor.id,
        "import.source",
        "import_source",
        id,
        None,
        Some(json!({"url": base, "auth": kind, "keep_sign_in": input.keep && kind != "none"})),
    )
    .await?;
    let run = new_run(&mut tx, actor, id, "plan").await?;
    tx.commit().await?;
    Ok((src, run))
}

async fn new_run(
    conn: &mut sqlx::PgConnection,
    actor: &Actor,
    source: Uuid,
    mode: &str,
) -> Result<RunView> {
    let id = Uuid::now_v7();
    // The total, when a plan has counted things.
    let total: i64 = if mode == "import" {
        timing::db(
            sqlx::query_scalar(
                "SELECT coalesce((SELECT sum((v ->> 'read')::bigint) FROM jsonb_each(counts) e(k, v)
                                   WHERE k NOT LIKE 'index:%' AND k <> 'structure'), 0)::bigint
                   FROM import_run WHERE source_id = $1 AND mode = 'plan' AND status = 'done'
                  ORDER BY created_at DESC LIMIT 1",
            )
            .bind(source)
            .fetch_optional(&mut *conn),
        )
        .await?
        .unwrap_or(0)
    } else {
        0
    };
    let run: RunView = timing::db(
        sqlx::query_as(&format!(
            "INSERT INTO import_run (id, source_id, mode, cursor, total, started_by)
             VALUES ($1, $2, $3, '{{\"steps\": [\"structure\"], \"at\": 0}}', $4, $5)
             RETURNING {RUN_COLUMNS}"
        ))
        .bind(id)
        .bind(source)
        .bind(mode)
        .bind(total.min(i32::MAX as i64) as i32)
        .bind(actor.id)
        .fetch_one(&mut *conn),
    )
    .await
    .map_err(|e| match Problem::from(e) {
        p if p.kind == "conflict" => Problem::conflict(
            "busy",
            "A plan or an import is already running. Wait for it to finish, or stop it.",
        ),
        p => p,
    })?;
    audit::record(
        conn,
        actor.id,
        if mode == "plan" {
            "import.plan"
        } else {
            "import.start"
        },
        "import_run",
        id,
        None,
        Some(json!({"source": source})),
    )
    .await?;
    jobs::enqueue(
        &mut *conn,
        Job::new(JOB, json!({"run": id}))
            .dedupe(format!("{JOB}:{id}"))
            .attempts(3),
    )
    .await?;
    Ok(run)
}

/// Starts a plan or an import of the current source.
pub async fn start(db: &PgPool, actor: &Actor, mode: &str) -> Result<RunView> {
    start_signed_in(db, actor, None, mode, "").await
}

/// [`start`], with the password (or token) for a source whose sign-in was not kept. It is
/// stored encrypted for this run and wiped when the run ends. Without it, such a source is
/// refused with a `password` (or `token`) error that asks for it.
pub async fn start_signed_in(
    db: &PgPool,
    actor: &Actor,
    secrets: Option<&SecretBox>,
    mode: &str,
    secret: &str,
) -> Result<RunView> {
    actor.require(PERMISSION)?;
    if mode != "plan" && mode != "import" {
        return Err(Problem::bad_request("mode is plan or import"));
    }
    let st = status(db, actor).await?;
    let Some(src) = st.source else {
        return Err(Problem::conflict(
            "no_source",
            "Enter the Drupal site's address first.",
        ));
    };
    if st.run.as_ref().is_some_and(RunView::active) {
        return Err(Problem::conflict(
            "busy",
            "A plan or an import is already running. Wait for it to finish, or stop it.",
        ));
    }
    let mut tx = db.begin().await?;
    if src.needs_secret() {
        let field = if src.auth_kind == "bearer" {
            "token"
        } else {
            "password"
        };
        if secret.is_empty() {
            return Err(Problem::validation(vec![FieldError::new(
                field,
                "required",
                if field == "token" {
                    "Enter the access token again: it was not kept."
                } else {
                    "Enter the Drupal password again: it was not kept."
                },
            )]));
        }
        let Some(b) = secrets else {
            return Err(Problem::validation(vec![FieldError::new(
                field,
                "secret_key_missing",
                "BASELINE_SECRET_KEY is not set, so Baseline cannot use a password even for one run. \
                 Set it and restart, or import without signing in.",
            )]));
        };
        timing::db(
            sqlx::query(
                "UPDATE import_source SET secret_enc = $2, updated_at = now() WHERE id = $1",
            )
            .bind(src.id)
            .bind(b.encrypt(secret.as_bytes()))
            .execute(&mut *tx),
        )
        .await?;
    }
    let run = new_run(&mut tx, actor, src.id, mode).await?;
    tx.commit().await?;
    Ok(run)
}

/// Stops the running plan or import after the page it is on. What was written stays; a new
/// import picks up from the map.
pub async fn cancel(db: &PgPool, actor: &Actor) -> Result<bool> {
    actor.require(PERMISSION)?;
    let done = timing::db(
        sqlx::query(
            "UPDATE import_run SET status = 'cancelled', finished_at = now(), updated_at = now(),
                    error = 'Stopped by a person.'
              WHERE status IN ('queued', 'running')
                AND source_id IN (SELECT id FROM import_source
                                   WHERE site_id = COALESCE($1::uuid, site_only()))",
        )
        .bind(crate::sites::current())
        .execute(db),
    )
    .await?;
    if done.rows_affected() > 0 {
        let mut c = db.acquire().await?;
        audit::record(
            &mut c,
            actor.id,
            "import.cancel",
            "import_run",
            "",
            None,
            None,
        )
        .await?;
    }
    Ok(done.rows_affected() > 0)
}
