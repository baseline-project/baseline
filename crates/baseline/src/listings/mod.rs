//! Listings (S11, S12): saved queries over content, a simple Drupal Views.
//!
//! A listing picks items of one content type (or any), keeps those that pass every rule
//! (a term and everything under it, an author, published after or before a date, a date field
//! of the type against today, or "shares a term with this page": related content), sorts them
//! and shows some of their fields. The Listing section shows one on a public page.
//!
//! **Speed.** Every query is one indexed scan: `content_item_live_by_type` (newest first),
//! `content_item_live_by_type_published_title` (A to Z), `content_item_term_newest` for term
//! rules. At the 10,000-item reference seed a preview is well under a millisecond of SQL.
//!
//! **What visitors see.** A listing of published items reads the published revision: the
//! fields it shows, the day it went live, and the title it sorts by
//! (`content_item.published_title`, which the database keeps with the published revision,
//! update 1080). `content_item.title` and `updated_at` follow the latest revision, so a draft
//! saved since moves nothing in a public list.
//!
//! **Invalidation.** A page showing a listing depends on `listing-def:<name>` (its definition),
//! `listing:<type>` (or `listing:*` for every type: any publish of a matching item) and
//! `term:<uuid>` for each term rule (the tree under it can change). Saving a listing
//! invalidates exactly the pages showing it. A rule against today (a date field "is today or
//! later") also depends on [`DAY_KEY`]: [`NEW_DAY_JOB`] rebuilds those pages at the site's
//! midnight, since nothing else changes when yesterday's meeting drops off.
//!
//! **Related content.** [`Rule::Related`] keeps items that carry any of the live terms of the
//! page the listing is drawn on ([`crate::theme::current_item`]), and never that page itself.
//! Such a page also depends on `term:<uuid>` for each of its own terms; its own changes rebuild
//! it anyway, and another item gaining or losing a term is a publish (`listing:<type>`). With
//! no page (S12's preview, agents), it runs as on an example page: the given `item`, else the
//! newest live page with a term ([`example_page`]).

#[cfg(feature = "manage")]
pub mod api;
pub mod calendar;
#[cfg(all(test, feature = "manage"))]
pub(crate) mod calendar_tests;
pub mod filter;
#[cfg(all(test, feature = "manage"))]
mod filter_tests;
#[cfg(feature = "manage")]
pub mod ops;

use crate::content::dates::{self, When};
use crate::content::error::{FieldError, Problem, Result};
use crate::content::html::escape;
use crate::content::render::{self, Purge};
use crate::content::schema::{FieldDef, FieldKind, RefTarget};
use crate::content::{Actor, audit};
use crate::taxonomy::{self, check_names, machine};
use crate::timing;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::{PgConnection, Postgres, QueryBuilder};
use std::collections::{BTreeSet, HashMap};
use uuid::Uuid;

pub use crate::permissions::STRUCTURE_CHANGE as PERMISSION;

/// What visitors may see, or (for previews and agents) drafts too.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Published,
    Any,
}

/// One rule; every rule must hold.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Rule {
    /// Has this term, or one under it.
    Term { term: Uuid },
    /// Made by this person or agent.
    Author { author: Uuid },
    /// Published on or after this day.
    PublishedAfter { date: NaiveDate },
    /// Published before this day.
    PublishedBefore { date: NaiveDate },
    /// A date field of the listing's content type against today, on the site's clock
    /// ("Meeting date is today or later").
    DateField { field: String, when: Relative },
    /// Shares a term with the page the listing is on (related content); never that page.
    Related,
    /// Has this value in a field with a set of values: what a visitor narrowed the list to
    /// ([`filter`]). Never part of a definition.
    #[serde(skip)]
    Has { field: String, value: String },
}

/// A date compared with today, on the site's clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Relative {
    TodayOrLater,
    BeforeToday,
}

impl Relative {
    pub const ALL: [Relative; 2] = [Relative::TodayOrLater, Relative::BeforeToday];

    pub fn key(self) -> &'static str {
        match self {
            Relative::TodayOrLater => "today_or_later",
            Relative::BeforeToday => "before_today",
        }
    }

    pub fn parse(s: &str) -> Option<Relative> {
        Relative::ALL.into_iter().find(|r| r.key() == s)
    }

    /// "today or later", after "<field> is".
    pub fn label(self) -> &'static str {
        match self {
            Relative::TodayOrLater => "today or later",
            Relative::BeforeToday => "before today",
        }
    }
}

/// The dependency key of pages whose listing compares a date with today.
pub const DAY_KEY: &str = "day";
/// Rebuilds the pages that depend on [`DAY_KEY`]; runs at the site's midnight.
pub const NEW_DAY_JOB: &str = "listings.new_day";

impl Rule {
    pub fn kind(&self) -> &'static str {
        match self {
            Rule::Term { .. } => "term",
            Rule::Author { .. } => "author",
            Rule::PublishedAfter { .. } => "published_after",
            Rule::PublishedBefore { .. } => "published_before",
            Rule::DateField { .. } => "date_field",
            Rule::Related => "related",
            Rule::Has { .. } => "has",
        }
    }
}

/// The date field a sort orders by: `f:<field>` (soonest first) or `f:<field>:desc`.
pub fn field_sort(sort: &str) -> Option<(&str, bool)> {
    let rest = sort.strip_prefix("f:")?;
    let (name, desc) = match rest.strip_suffix(":desc") {
        Some(n) => (n, true),
        None => (rest, false),
    };
    is_field_name(name).then_some((name, desc))
}

/// Field names are machine names; only those are put into SQL text.
fn is_field_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Filters {
    #[serde(default)]
    pub status: Status,
    #[serde(default)]
    pub rules: Vec<Rule>,
}

pub const SORTS: &[(&str, &str)] = &[
    ("newest", "Newest first"),
    ("oldest", "Oldest first"),
    ("title", "Title, A to Z"),
    ("title_desc", "Title, Z to A"),
    ("updated", "Recently changed first"),
];

/// Fields every listing can show.
pub const BUILT_IN: &[(&str, &str)] = &[
    ("title", "Title"),
    ("published", "Date published"),
    ("summary", "Summary"),
    ("type", "Content type"),
    ("author", "Author"),
    ("updated", "Last changed"),
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Listing {
    #[serde(skip_deserializing)]
    pub id: Uuid,
    #[serde(default)]
    pub machine_name: String,
    pub label: String,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub filters: Filters,
    #[serde(default = "default_sort")]
    pub sort: String,
    #[serde(default = "default_per_page")]
    pub per_page: i32,
    #[serde(default = "default_fields")]
    pub fields: Vec<String>,
}

fn default_sort() -> String {
    "newest".into()
}
fn default_per_page() -> i32 {
    10
}
fn default_fields() -> Vec<String> {
    vec!["title".into()]
}

impl Default for Listing {
    fn default() -> Self {
        Listing {
            id: Uuid::nil(),
            machine_name: String::new(),
            label: String::new(),
            content_type: None,
            filters: Filters::default(),
            sort: default_sort(),
            per_page: default_per_page(),
            fields: default_fields(),
        }
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    machine_name: String,
    label: String,
    content_type: Option<String>,
    filters: Value,
    sort: String,
    per_page: i32,
    fields: Value,
}

impl From<Row> for Listing {
    fn from(r: Row) -> Self {
        Listing {
            id: r.id,
            machine_name: r.machine_name,
            label: r.label,
            content_type: r.content_type,
            filters: serde_json::from_value(r.filters).unwrap_or_default(),
            sort: r.sort,
            per_page: r.per_page,
            fields: serde_json::from_value(r.fields).unwrap_or_else(|_| default_fields()),
        }
    }
}

const COLUMNS: &str = "id, machine_name, label, content_type, filters, sort, per_page, fields";

pub async fn get(conn: &mut PgConnection, site: Uuid, name: &str) -> Result<Listing> {
    find(conn, site, name)
        .await?
        .ok_or_else(|| Problem::not_found("Listing"))
}

pub async fn find(conn: &mut PgConnection, site: Uuid, name: &str) -> Result<Option<Listing>> {
    let row: Option<Row> = timing::db(
        sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM listing WHERE site_id = $1 AND machine_name = $2"
        ))
        .bind(site)
        .bind(name)
        .fetch_optional(conn),
    )
    .await?;
    Ok(row.map(Listing::from))
}

/// S11 counts up to this many items in a listing, then says "1,000+".
pub const ITEMS_CAP: i64 = 1000;

/// A row of S11.
#[derive(Clone, Debug, Serialize)]
pub struct ListingSummary {
    #[serde(flatten)]
    pub listing: Listing,
    /// "News, newest first, 10 per page".
    pub shows: String,
    /// Pages (and frames) that show it.
    pub used_on: Vec<String>,
    /// At most [`ITEMS_CAP`].
    pub items_now: i64,
}

/// Every listing with what it shows, where it is used and how many items it holds now. The
/// counts run side by side on their own connections, so the screen waits for the slowest one,
/// not for their sum.
pub async fn list(db: &sqlx::PgPool, site: Uuid) -> Result<Vec<ListingSummary>> {
    let mut conn = db.acquire().await?;
    let rows: Vec<Row> = timing::db(
        sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM listing l WHERE site_id = $1 AND NOT EXISTS (SELECT 1 FROM extension x WHERE x.site_id = l.site_id AND x.name = l.extension AND x.removed_at IS NOT NULL) ORDER BY label"
        ))
        .bind(site)
        .fetch_all(&mut *conn),
    )
    .await?;
    let ctx = Context::load(&mut conn, site).await?;
    drop(conn);
    let mut tasks = tokio::task::JoinSet::new();
    for (k, r) in rows.into_iter().enumerate() {
        let l = Listing::from(r);
        let db = db.clone();
        tasks.spawn(async move {
            let mut c = db.acquire().await?;
            let used_on = used_on(&mut c, site, &l.machine_name).await?;
            let items_now = count_upto(&mut c, site, &l, l.filters.status, ITEMS_CAP).await?;
            Ok::<_, Problem>((k, l, used_on, items_now))
        });
    }
    let mut done = Vec::new();
    while let Some(r) = tasks.join_next().await {
        let r = r.map_err(|e| {
            tracing::error!(error = %e, "listings: a count failed");
            Problem::new(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "Something went wrong on our side",
            )
        })?;
        done.push(r?);
    }
    done.sort_by_key(|d| d.0);
    Ok(done
        .into_iter()
        .map(|(_, l, used_on, items_now)| ListingSummary {
            shows: describe(&l, &ctx),
            used_on,
            items_now,
            listing: l,
        })
        .collect())
}

/// Where a listing shows: pages built with it (from the rendered store's keys, one GIN
/// lookup), home first, and the frames holding it.
pub async fn used_on(conn: &mut PgConnection, site: Uuid, name: &str) -> Result<Vec<String>> {
    let pages: Vec<String> = timing::db(
        sqlx::query_scalar(
            "SELECT CASE WHEN p.path = '/' THEN 'Home page' ELSE i.title END
               FROM rendered_page p JOIN content_item i ON i.id = p.item_id
              WHERE p.site_id = $1 AND p.dependencies @> ARRAY[$2]::text[]
              ORDER BY (p.path = '/') DESC, i.title LIMIT 6",
        )
        .bind(site)
        .bind(format!("listing-def:{name}"))
        .fetch_all(&mut *conn),
    )
    .await?;
    let frames: Vec<String> = timing::db(
        sqlx::query_scalar(
            "SELECT DISTINCT f.label || ' frame' FROM frame_block b
               JOIN page_frame f ON f.id = b.frame_id
               JOIN listing l ON l.id = b.listing_id
              WHERE l.site_id = $1 AND l.machine_name = $2",
        )
        .bind(site)
        .bind(name)
        .fetch_all(conn),
    )
    .await?;
    // A frame shows it on every page of its template: say that, not six of them.
    if !frames.is_empty() {
        return Ok(frames);
    }
    Ok(pages)
}

/// Labels the builder and descriptions need: content types and their fields, terms, people.
pub struct Context {
    pub types: Vec<(String, String, Vec<FieldDef>)>,
    pub terms: HashMap<Uuid, String>,
    pub people: Vec<(Uuid, String)>,
}

impl Context {
    pub async fn load(conn: &mut PgConnection, site: Uuid) -> Result<Context> {
        let rows: Vec<(String, String, Value)> = timing::db(
            sqlx::query_as(
                "SELECT machine_name, label, fields FROM content_type c
                  WHERE site_id = $1 AND NOT EXISTS (SELECT 1 FROM extension x WHERE x.site_id = c.site_id AND x.name = c.extension AND x.removed_at IS NOT NULL) ORDER BY label",
            )
            .bind(site)
            .fetch_all(&mut *conn),
        )
        .await?;
        let types = rows
            .into_iter()
            .map(|(m, l, f)| (m, l, serde_json::from_value(f).unwrap_or_default()))
            .collect();
        let terms: Vec<(Uuid, String)> = timing::db(
            sqlx::query_as(
                "SELECT t.id, t.name FROM term t JOIN vocabulary v ON v.id = t.vocabulary_id
                  WHERE v.site_id = $1",
            )
            .bind(site)
            .fetch_all(&mut *conn),
        )
        .await?;
        let people: Vec<(Uuid, String)> = timing::db(
            sqlx::query_as(
                // public_person: the public edition's bylines (`snapshot`), empty here.
                "SELECT id, name FROM person WHERE name <> '' UNION ALL SELECT id, name FROM agent
                 UNION ALL SELECT id, name FROM public_person
                 ORDER BY 2 LIMIT 500",
            )
            .fetch_all(conn),
        )
        .await?;
        Ok(Context {
            types,
            terms: terms.into_iter().collect(),
            people,
        })
    }

    pub fn type_label(&self, name: &str) -> String {
        self.types
            .iter()
            .find(|t| t.0 == name)
            .map_or_else(|| name.to_owned(), |t| t.1.clone())
    }

    pub fn fields_of(&self, name: Option<&str>) -> &[FieldDef] {
        name.and_then(|n| self.types.iter().find(|t| t.0 == n))
            .map_or(&[], |t| t.2.as_slice())
    }

    pub fn person(&self, id: Uuid) -> String {
        self.people
            .iter()
            .find(|p| p.0 == id)
            .map_or_else(|| "Someone".to_owned(), |p| p.1.clone())
    }

    /// The fields a listing of `type_name` can show: the built-ins, then the type's own
    /// fields that read as a short value.
    pub fn field_choices(&self, type_name: Option<&str>) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = BUILT_IN
            .iter()
            .map(|(k, l)| ((*k).to_owned(), (*l).to_owned()))
            .collect();
        for f in self.fields_of(type_name) {
            if f.name == "title" || f.name == "summary" || !showable(&f.kind) {
                continue;
            }
            out.push((format!("f:{}", f.name), f.label.clone()));
        }
        out
    }

    /// The type's date fields, `(name, label)`: what a date rule or a date sort can use.
    pub fn date_fields(&self, type_name: Option<&str>) -> Vec<(String, String)> {
        self.fields_of(type_name)
            .iter()
            .filter(|f| matches!(f.kind, FieldKind::Date { .. }) && is_field_name(&f.name))
            .map(|f| (f.name.clone(), f.label.clone()))
            .collect()
    }

    pub fn field_label(&self, type_name: Option<&str>, key: &str) -> String {
        self.field_choices(type_name)
            .into_iter()
            .find(|(k, _)| k == key)
            .map_or_else(|| key.to_owned(), |(_, l)| l)
    }
}

fn showable(k: &FieldKind) -> bool {
    matches!(
        k,
        FieldKind::Text { .. }
            | FieldKind::FormattedText { .. }
            | FieldKind::Number { .. }
            | FieldKind::Boolean
            | FieldKind::Date { .. }
            | FieldKind::Link
            | FieldKind::Email
            | FieldKind::List { .. }
            | FieldKind::Reference {
                target: RefTarget::Term,
                ..
            }
    )
}

pub fn sort_label(sort: &str) -> &'static str {
    SORTS
        .iter()
        .find(|(k, _)| *k == sort)
        .map_or("Newest first", |(_, l)| l)
}

/// "News about Permits, newest first, 10 per page".
pub fn describe(l: &Listing, ctx: &Context) -> String {
    let mut s = match &l.content_type {
        Some(t) => {
            let label = ctx.type_label(t);
            if label.ends_with('s') {
                label
            } else {
                format!("{label}s")
            }
        }
        None => "All content".to_owned(),
    };
    let terms: Vec<String> = l
        .filters
        .rules
        .iter()
        .filter_map(|r| match r {
            Rule::Term { term } => ctx.terms.get(term).cloned(),
            _ => None,
        })
        .collect();
    if !terms.is_empty() {
        s.push_str(&format!(" about {}", terms.join(" and ")));
    }
    if l.filters.rules.contains(&Rule::Related) {
        s.push_str(" sharing a term with the page");
    }
    for r in &l.filters.rules {
        if let Rule::DateField { field, when } = r {
            let label = ctx.field_label(l.content_type.as_deref(), &format!("f:{field}"));
            s.push_str(&format!(
                " where {} is {}",
                label.to_lowercase(),
                when.label()
            ));
        }
    }
    s.push_str(", ");
    match field_sort(&l.sort) {
        Some((name, desc)) => {
            let label = ctx.field_label(l.content_type.as_deref(), &format!("f:{name}"));
            s.push_str(&format!(
                "by {}, {}",
                label.to_lowercase(),
                if desc {
                    "latest first"
                } else {
                    "soonest first"
                }
            ));
        }
        None => s.push_str(match l.sort.as_str() {
            "oldest" => "oldest first",
            "title" => "A to Z",
            "title_desc" => "Z to A",
            "updated" => "recently changed first",
            _ => "newest first",
        }),
    }
    s.push_str(&format!(", {} per page", l.per_page));
    s
}

/// Checks a definition against the site; errors use the input's paths.
pub async fn check(conn: &mut PgConnection, site: Uuid, l: &Listing) -> Result<()> {
    let mut errors = Vec::new();
    check_names(&l.label, &l.machine_name, &mut errors);
    let ctx = Context::load(conn, site).await?;
    if let Some(t) = &l.content_type
        && !ctx.types.iter().any(|x| &x.0 == t)
    {
        errors.push(FieldError::new(
            "content_type",
            "unknown",
            format!("There is no content type called {t}."),
        ));
    }
    let dates = ctx.date_fields(l.content_type.as_deref());
    let is_date = |name: &str| dates.iter().any(|(n, _)| n == name);
    match field_sort(&l.sort) {
        Some((name, _)) if !is_date(name) => errors.push(FieldError::new(
            "sort",
            "sort",
            format!("{name} is not a date field of this content type."),
        )),
        Some(_) => {}
        None if !SORTS.iter().any(|(k, _)| *k == l.sort) => errors.push(FieldError::new(
            "sort",
            "sort",
            "Sort by newest, oldest, title, title_desc, updated, or f:<date field> (add :desc for latest first).",
        )),
        None => {}
    }
    if !(1..=100).contains(&l.per_page) {
        errors.push(FieldError::new(
            "per_page",
            "range",
            "Show between 1 and 100 per page.",
        ));
    }
    if l.fields.is_empty() {
        errors.push(FieldError::new(
            "fields",
            "required",
            "Show at least one field.",
        ));
    }
    let choices = ctx.field_choices(l.content_type.as_deref());
    for (i, f) in l.fields.iter().enumerate() {
        if !choices.iter().any(|(k, _)| k == f) {
            errors.push(FieldError::new(
                format!("fields[{i}]"),
                "unknown",
                format!("{f} is not a field this listing can show."),
            ));
        }
    }
    for (i, r) in l.filters.rules.iter().enumerate() {
        match r {
            Rule::Term { term } if !ctx.terms.contains_key(term) => {
                errors.push(FieldError::new(
                    format!("filters.rules[{i}]"),
                    "unknown",
                    "That term is not there any more.",
                ));
            }
            Rule::DateField { field, .. } if !is_date(field) => {
                errors.push(FieldError::new(
                    format!("filters.rules[{i}]"),
                    "unknown",
                    match &l.content_type {
                        Some(_) => format!("{field} is not a date field of this content type."),
                        None => "Choose a content type to use a rule on one of its date fields."
                            .to_owned(),
                    },
                ));
            }
            _ => {}
        }
    }
    Problem::from_errors(errors)
}

/// Creates (`existing = false`) or replaces a listing. Saving invalidates the pages showing it.
pub async fn save(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    mut l: Listing,
    existing: bool,
) -> Result<(Listing, Purge)> {
    actor.require(PERMISSION)?;
    crate::content::types::owned_by_extension(conn, "listing", &l.machine_name).await?;
    if !existing && l.machine_name.trim().is_empty() {
        l.machine_name = machine(&l.label);
    }
    check(conn, site, &l).await?;
    let old = find(conn, site, &l.machine_name).await?;
    match (&old, existing) {
        (None, true) => return Err(Problem::not_found("Listing")),
        (Some(_), false) => {
            return Err(Problem::validation(vec![FieldError::new(
                "machine_name",
                "exists",
                format!("There is already a listing called {}.", l.machine_name),
            )]));
        }
        _ => {}
    }
    let filters = serde_json::to_value(&l.filters)?;
    let fields = serde_json::to_value(&l.fields)?;
    timing::db(
        sqlx::query(
            "INSERT INTO listing (id, site_id, machine_name, label, content_type, filters, sort, per_page, fields, updated_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
             ON CONFLICT (site_id, machine_name) DO UPDATE SET
                label = excluded.label, content_type = excluded.content_type, filters = excluded.filters,
                sort = excluded.sort, per_page = excluded.per_page, fields = excluded.fields,
                updated_by = excluded.updated_by, updated_at = now()",
        )
        .bind(Uuid::now_v7())
        .bind(site)
        .bind(&l.machine_name)
        .bind(l.label.trim())
        .bind(&l.content_type)
        .bind(filters)
        .bind(&l.sort)
        .bind(l.per_page)
        .bind(fields)
        .bind(actor.id)
        .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        if existing {
            "listing.update"
        } else {
            "listing.create"
        },
        "listing",
        &l.machine_name,
        old.as_ref()
            .map(|o| serde_json::to_value(o).unwrap_or(Value::Null)),
        Some(serde_json::to_value(&l)?),
    )
    .await?;
    let purge = render::invalidate(
        conn,
        Some(site),
        &[format!("listing-def:{}", l.machine_name)],
    )
    .await?;
    Ok((get(conn, site, &l.machine_name).await?, purge))
}

pub async fn delete(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    name: &str,
) -> Result<Purge> {
    actor.require(PERMISSION)?;
    crate::content::types::owned_by_extension(conn, "listing", name).await?;
    let l = get(conn, site, name).await?;
    let frames: Vec<String> = timing::db(
        sqlx::query_scalar(
            "SELECT DISTINCT f.machine_name FROM frame_block b JOIN page_frame f ON f.id = b.frame_id
              WHERE b.listing_id = $1",
        )
        .bind(l.id)
        .fetch_all(&mut *conn),
    )
    .await?;
    timing::db(
        sqlx::query("DELETE FROM listing WHERE id = $1")
            .bind(l.id)
            .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "listing.delete",
        "listing",
        name,
        Some(serde_json::to_value(&l)?),
        None,
    )
    .await?;
    let mut keys = vec![format!("listing-def:{name}")];
    keys.extend(frames.iter().map(|f| format!("frame:{f}")));
    render::invalidate(conn, Some(site), &keys).await
}

// ---------------------------------------------------------------------------------------------
// Running a listing

/// One value in a result row.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Cell {
    /// Plain text (the preview table, agents).
    pub text: String,
    /// For the public page: safe HTML. Empty means "use the text".
    #[serde(skip)]
    pub html: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ResultRow {
    pub id: Uuid,
    pub title: String,
    pub path: String,
    pub status: String,
    pub live: bool,
    /// In `fields` order.
    pub cells: Vec<Cell>,
    /// The link to it, for the public page (safe HTML): its title, and for screen readers its
    /// date where another row has the same title ([`calendar::told_apart`]).
    #[serde(skip)]
    pub link: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Results {
    /// `(key, label)` in order.
    pub columns: Vec<(String, String)>,
    pub rows: Vec<ResultRow>,
    pub total: i64,
    /// Terms whose names the rows show (a page showing them depends on each).
    #[serde(skip)]
    pub term_ids: Vec<Uuid>,
    /// It can show a day by the site's clock: when an item was published or changed, or a date
    /// with a time.
    #[serde(skip)]
    pub by_clock: bool,
}

#[derive(sqlx::FromRow)]
struct ItemRow {
    id: Uuid,
    path: String,
    type_name: String,
    status: String,
    created_by: Uuid,
    title: String,
    field_values: Value,
    live: bool,
    published_day: Option<String>,
    updated_day: String,
    zone: String,
}

/// Adds the shared `FROM … WHERE …` for a listing.
async fn push_where(
    conn: &mut PgConnection,
    q: &mut QueryBuilder<'_, Postgres>,
    site: Uuid,
    l: &Listing,
    status: Status,
) -> Result<()> {
    // Only content_item here, so the plan is one index scan; revisions are joined after the
    // page of ids is chosen.
    q.push(" FROM content_item i");
    q.push(" WHERE i.site_id = ").push_bind(site);
    q.push(" AND i.trashed_at IS NULL");
    if status == Status::Published {
        q.push(" AND i.published_revision_id IS NOT NULL");
    }
    if let Some(t) = &l.content_type {
        q.push(" AND i.type = ").push_bind(t.clone());
    }
    for r in &l.filters.rules {
        match r {
            Rule::Term { term } => {
                let ids = taxonomy::with_descendants(conn, &[*term]).await?;
                q.push(" AND EXISTS (SELECT 1 FROM content_item_term ct WHERE ct.item_id = i.id AND ct.term_id = ANY (")
                    .push_bind(ids)
                    .push("))");
            }
            Rule::Author { author } => {
                q.push(" AND i.created_by = ").push_bind(*author);
            }
            Rule::PublishedAfter { date } => {
                q.push(" AND i.published_at >= ")
                    .push_bind(*date)
                    .push("::date");
            }
            Rule::PublishedBefore { date } => {
                q.push(" AND i.published_at < ")
                    .push_bind(*date)
                    .push("::date");
            }
            Rule::DateField { field, when } => {
                // The day the field names, on the site's clock, against today on that clock.
                // A missing value matches neither way.
                q.push(" AND EXISTS (SELECT 1 FROM content_revision r JOIN site s ON s.id = i.site_id WHERE r.id = ")
                    .push(revision(status))
                    .push(" AND ");
                let v = "(r.field_values ->> ";
                q.push(format!("{DAY_OF_START}{v}"))
                    .push_bind(field.clone());
                q.push(format!("){DAY_OF_MID}{v}")).push_bind(field.clone());
                q.push(format!("){DAY_OF_MID2}{v}"))
                    .push_bind(field.clone());
                q.push(format!("){DAY_OF_END}"));
                q.push(match when {
                    Relative::TodayOrLater => " >= ",
                    Relative::BeforeToday => " < ",
                });
                q.push("to_char(now() AT TIME ZONE s.time_zone, 'YYYY-MM-DD'))");
            }
            Rule::Has { field, value } => {
                // Of the published revision, which is the one visitors choose from.
                q.push(" AND i.live_choices @> ARRAY[")
                    .push_bind(filter::kept(field, value))
                    .push("]");
            }
            Rule::Related => {
                let page = crate::theme::current_item();
                let terms = match page {
                    Some(p) => page_terms(conn, p).await?,
                    None => Vec::new(),
                };
                match page {
                    Some(p) if !terms.is_empty() => {
                        q.push(" AND i.id <> ").push_bind(p);
                        q.push(" AND EXISTS (SELECT 1 FROM content_item_term ct WHERE ct.item_id = i.id AND ct.term_id = ANY (")
                            .push_bind(terms)
                            .push("))");
                    }
                    // No page, or a page with no terms: nothing is related.
                    _ => {
                        q.push(" AND false");
                    }
                }
            }
        }
    }
    Ok(())
}

/// The live terms of a page, read from its published revision (`content_item_term_refs`), so
/// a page drawn in the transaction that publishes it sees its new terms: `content_item_term`
/// is brought up to date only at commit.
pub async fn page_terms(conn: &mut PgConnection, item: Uuid) -> Result<Vec<Uuid>> {
    Ok(timing::db(
        sqlx::query_scalar(
            "SELECT DISTINCT term_id FROM content_item_term_refs(ARRAY[$1]::uuid[])",
        )
        .bind(item)
        .fetch_all(conn),
    )
    .await?)
}

/// For running a related-content listing with no page (S12's preview, agents): the newest live
/// page that carries a term, with its title.
pub async fn example_page(conn: &mut PgConnection, site: Uuid) -> Result<Option<(Uuid, String)>> {
    Ok(timing::db(
        sqlx::query_as(
            "SELECT i.id, i.title FROM content_item i
              WHERE i.site_id = $1 AND i.published_revision_id IS NOT NULL AND i.trashed_at IS NULL
                AND EXISTS (SELECT 1 FROM content_item_term ct WHERE ct.item_id = i.id)
              ORDER BY i.published_at DESC NULLS LAST, i.id LIMIT 1",
        )
        .bind(site)
        .fetch_optional(conn),
    )
    .await?)
}

/// Whether a listing shows related content (needs a page to run against).
pub fn is_related(l: &Listing) -> bool {
    l.filters.rules.contains(&Rule::Related)
}

/// The revision a listing reads fields from.
fn revision(status: Status) -> &'static str {
    match status {
        Status::Published => "i.published_revision_id",
        Status::Any => "coalesce(i.published_revision_id, i.latest_revision_id)",
    }
}

// `CASE WHEN v ~ 'T' THEN local day of the timestamp ELSE the first ten characters END`, with v
// put in three times (a date field holds `YYYY-MM-DD`, or an RFC 3339 timestamp with a time).
const DAY_OF_START: &str = "(CASE WHEN ";
const DAY_OF_MID: &str = " ~ '^\\d{4}-\\d{2}-\\d{2}T' THEN to_char(";
const DAY_OF_MID2: &str = "::timestamptz AT TIME ZONE s.time_zone, 'YYYY-MM-DD') ELSE left(";
const DAY_OF_END: &str = ", 10) END)";

/// How many items the listing holds now, counting no further than `cap` (S11 shows "1,000+").
pub async fn count_upto(
    conn: &mut PgConnection,
    site: Uuid,
    l: &Listing,
    status: Status,
    cap: i64,
) -> Result<i64> {
    let mut q = match term_sets(conn, l, status).await? {
        Some(sets) => terms_only(sets, l, " LIMIT "),
        None => {
            let mut q = QueryBuilder::new("SELECT count(*) FROM (SELECT 1");
            push_where(conn, &mut q, site, l, status).await?;
            q.push(" LIMIT ");
            q
        }
    };
    q.push_bind(cap).push(") capped");
    Ok(timing::db(q.build_query_scalar().fetch_one(&mut *conn)).await?)
}

/// For a listing of live items whose only rules are terms: each rule's term and the terms
/// under it. Such a listing is counted from `content_item_term` alone.
async fn term_sets(
    conn: &mut PgConnection,
    l: &Listing,
    status: Status,
) -> Result<Option<Vec<Vec<Uuid>>>> {
    if status != Status::Published
        || l.filters.rules.is_empty()
        || !l
            .filters
            .rules
            .iter()
            .all(|r| matches!(r, Rule::Term { .. }))
    {
        return Ok(None);
    }
    let mut sets = Vec::new();
    for r in &l.filters.rules {
        if let Rule::Term { term } = r {
            sets.push(taxonomy::with_descendants(conn, &[*term]).await?);
        }
    }
    Ok(Some(sets))
}

/// `SELECT count(*) FROM (<items in every set> <tail>`: the caller closes it.
fn terms_only(sets: Vec<Vec<Uuid>>, l: &Listing, tail: &str) -> QueryBuilder<'static, Postgres> {
    let mut q = QueryBuilder::new("SELECT count(*) FROM (");
    for (k, ids) in sets.into_iter().enumerate() {
        if k > 0 {
            q.push(" INTERSECT ");
        }
        q.push("SELECT item_id FROM content_item_term WHERE term_id = ANY (")
            .push_bind(ids)
            .push(")");
        if let Some(t) = &l.content_type {
            q.push(" AND type = ").push_bind(t.clone());
        }
    }
    q.push(tail);
    q
}

/// How many items the listing holds now.
pub async fn count(
    conn: &mut PgConnection,
    site: Uuid,
    l: &Listing,
    status: Status,
) -> Result<i64> {
    if let Some(sets) = term_sets(conn, l, status).await? {
        let mut q = terms_only(sets, l, ") all_items");
        return Ok(timing::db(q.build_query_scalar().fetch_one(&mut *conn)).await?);
    }
    let mut q = QueryBuilder::new("SELECT count(*)");
    push_where(conn, &mut q, site, l, status).await?;
    Ok(timing::db(q.build_query_scalar().fetch_one(&mut *conn)).await?)
}

/// Runs a listing: the first `limit` items after `offset`, with the chosen fields. `status`
/// is the listing's own for previews and agents, and always `Published` for visitors.
pub async fn run(
    conn: &mut PgConnection,
    site: Uuid,
    l: &Listing,
    status: Status,
    limit: i64,
    offset: i64,
) -> Result<Results> {
    run_counted(conn, site, l, status, limit, offset, None).await
}

/// [`run`], for a listing whose items somebody counted already (`total`).
async fn run_counted(
    conn: &mut PgConnection,
    site: Uuid,
    l: &Listing,
    status: Status,
    limit: i64,
    offset: i64,
    total: Option<i64>,
) -> Result<Results> {
    let nulls = if status == Status::Any {
        " NULLS LAST"
    } else {
        ""
    };
    // When what visitors see last changed: the day it went live. `updated_at` moves with every
    // saved draft, so only previews and agents (`Status::Any`) read it.
    let (changed, changed_order) = match status {
        Status::Published => ("coalesce(i.published_at, i.created_at)", "i.published_at"),
        Status::Any => ("i.updated_at", "i.updated_at"),
    };
    // The title visitors read: the published revision's, kept on the item so the page of ids
    // is still one index scan. `i.title` follows the latest revision, and a draft's new title
    // must not move a page in a public list. A preview of any status sorts each row by the
    // title it shows: the live one, else the latest.
    let title = match status {
        Status::Published => "i.published_title",
        Status::Any => "coalesce(i.published_title, i.title)",
    };
    let order = match field_sort(&l.sort) {
        // The raw value sorts right: ISO dates and timestamps order as text. Items without a
        // value go last either way.
        Some((name, desc)) => format!(
            " ORDER BY (SELECT r.field_values ->> '{name}' FROM content_revision r WHERE r.id = {}) {} NULLS LAST, i.id",
            revision(status),
            if desc { "DESC" } else { "ASC" }
        ),
        None => match l.sort.as_str() {
            "oldest" => format!(" ORDER BY i.published_at ASC{nulls}, i.id"),
            "title" => format!(" ORDER BY {title}, i.id"),
            "title_desc" => format!(" ORDER BY {title} DESC, i.id"),
            "updated" => format!(" ORDER BY {changed_order} DESC, i.id"),
            _ => format!(" ORDER BY i.published_at DESC{nulls}, i.id"),
        },
    };
    let mut q = QueryBuilder::new("SELECT i.id");
    push_where(conn, &mut q, site, l, status).await?;
    q.push(&order);
    q.push(" LIMIT ").push_bind(limit.clamp(0, 500));
    q.push(" OFFSET ").push_bind(offset.max(0));
    let ids: Vec<Uuid> = timing::db(q.build_query_scalar().fetch_all(&mut *conn)).await?;
    // The site row gives dates in the site's own time zone.
    let sql = format!(
        "SELECT i.id, i.path, i.type AS type_name, i.status, i.created_by,
                r.title, r.field_values, (i.published_revision_id IS NOT NULL) AS live,
                to_char(i.published_at AT TIME ZONE s.time_zone, 'YYYY-MM-DD') AS published_day,
                to_char({changed} AT TIME ZONE s.time_zone, 'YYYY-MM-DD') AS updated_day,
                s.time_zone AS zone
           FROM content_item i
           JOIN site s ON s.id = i.site_id
           JOIN content_revision r ON r.id = {}
          WHERE i.id = ANY ($1){order}",
        revision(status)
    );
    let rows: Vec<ItemRow> =
        timing::db(sqlx::query_as(&sql).bind(&ids).fetch_all(&mut *conn)).await?;
    let total = match total {
        Some(n) => n,
        None => count(conn, site, l, status).await?,
    };
    rows_to_results(conn, site, l, rows, total).await
}

async fn rows_to_results(
    conn: &mut PgConnection,
    site: Uuid,
    l: &Listing,
    rows: Vec<ItemRow>,
    total: i64,
) -> Result<Results> {
    let ctx_types: Vec<(String, String, Value)> = timing::db(
        sqlx::query_as("SELECT machine_name, label, fields FROM content_type WHERE site_id = $1")
            .bind(site)
            .fetch_all(&mut *conn),
    )
    .await?;
    let types: HashMap<String, (String, Vec<FieldDef>)> = ctx_types
        .into_iter()
        .map(|(m, lb, f)| (m, (lb, serde_json::from_value(f).unwrap_or_default())))
        .collect();
    // Names for authors and terms, in two queries.
    let mut authors: Vec<Uuid> = rows.iter().map(|r| r.created_by).collect();
    authors.sort();
    authors.dedup();
    let names: HashMap<Uuid, String> = if l.fields.iter().any(|f| f == "author") {
        timing::db(
            sqlx::query_as::<_, (Uuid, String)>(
                "SELECT id, name FROM person WHERE id = ANY ($1) AND name <> ''
                 UNION ALL SELECT id, name FROM agent WHERE id = ANY ($1)
                 UNION ALL SELECT id, name FROM public_person WHERE id = ANY ($1)",
            )
            .bind(&authors)
            .fetch_all(&mut *conn),
        )
        .await?
        .into_iter()
        .collect()
    } else {
        HashMap::new()
    };
    let mut term_ids = Vec::new();
    for r in &rows {
        let fields = types
            .get(&r.type_name)
            .map(|t| t.1.as_slice())
            .unwrap_or(&[]);
        for key in &l.fields {
            if let Some(name) = key.strip_prefix("f:")
                && let Some(f) = fields.iter().find(|f| f.name == name)
                && matches!(
                    f.kind,
                    FieldKind::Reference {
                        target: RefTarget::Term,
                        ..
                    }
                )
            {
                collect_ids(r.field_values.get(name), &mut term_ids);
            }
        }
    }
    term_ids.sort();
    term_ids.dedup();
    let terms = taxonomy::names(conn, &term_ids).await?;
    let columns: Vec<(String, String)> = l
        .fields
        .iter()
        .map(|k| {
            let label = BUILT_IN
                .iter()
                .find(|(b, _)| b == k)
                .map(|(_, lb)| (*lb).to_owned())
                .or_else(|| {
                    let name = k.strip_prefix("f:")?;
                    let fields = l.content_type.as_ref().and_then(|t| types.get(t))?;
                    fields
                        .1
                        .iter()
                        .find(|f| f.name == name)
                        .map(|f| f.label.clone())
                })
                .unwrap_or_else(|| k.clone());
            (k.clone(), label)
        })
        .collect();
    let zone = rows
        .first()
        .map_or(jiff::tz::TimeZone::UTC, |r| crate::fmt::tz(&r.zone));
    let mut whens: Vec<Option<When>> = Vec::with_capacity(rows.len());
    let mut out: Vec<ResultRow> = rows
        .into_iter()
        .map(|r| {
            let values: Map<String, Value> = match &r.field_values {
                Value::Object(m) => m.clone(),
                _ => Map::new(),
            };
            let fields = types
                .get(&r.type_name)
                .map(|t| t.1.as_slice())
                .unwrap_or(&[]);
            let cells = l
                .fields
                .iter()
                .map(|k| match k.as_str() {
                    "title" => Cell {
                        text: r.title.clone(),
                        // `ResultRow::link`, once every row is known.
                        html: String::new(),
                    },
                    "published" => day_cell(r.published_day.as_deref()),
                    "updated" => day_cell(Some(&r.updated_day)),
                    "summary" => formatted(values.get("summary")),
                    "type" => Cell {
                        text: types
                            .get(&r.type_name)
                            .map_or(r.type_name.clone(), |t| t.0.clone()),
                        html: String::new(),
                    },
                    "author" => Cell {
                        text: names
                            .get(&r.created_by)
                            .cloned()
                            .unwrap_or_else(|| "Someone".into()),
                        html: String::new(),
                    },
                    other => {
                        let name = other.strip_prefix("f:").unwrap_or(other);
                        match fields.iter().find(|f| f.name == name) {
                            Some(f) => field_cell(f, values.get(name), &terms, &zone),
                            None => Cell::default(),
                        }
                    }
                })
                .collect();
            // The day of the first date field the listing shows.
            whens.push(l.fields.iter().find_map(|k| {
                let name = k.strip_prefix("f:")?;
                let f = fields
                    .iter()
                    .find(|f| f.name == name && matches!(f.kind, FieldKind::Date { .. }))?;
                dates::with_date(fields, f).read(&values, &zone)
            }));
            ResultRow {
                id: r.id,
                title: r.title,
                path: r.path,
                status: r.status,
                live: r.live,
                cells,
                link: String::new(),
            }
        })
        .collect();
    let (w, lang) = crate::theme::words::current();
    let titles: Vec<(&str, Option<&When>)> = out
        .iter()
        .zip(&whens)
        .map(|(r, d)| (r.title.as_str(), d.as_ref()))
        .collect();
    let tails = calendar::told_apart(&titles, calendar::Tell::Shared, w);
    for (r, tail) in out.iter_mut().zip(tails) {
        r.link = calendar::item_link(&r.path, &r.title, &tail, w, &lang);
        for ((key, _), cell) in columns.iter().zip(&mut r.cells) {
            if key == "title" {
                cell.html = r.link.clone();
            }
        }
    }
    let timed = |(name, (_, fields)): (&String, &(String, Vec<FieldDef>))| {
        l.content_type.as_ref().is_none_or(|t| t == name)
            && fields
                .iter()
                .any(|f| matches!(f.kind, FieldKind::Date { with_time: true }))
    };
    let by_clock =
        l.fields.iter().any(|f| f == "published" || f == "updated") || types.iter().any(timed);
    Ok(Results {
        columns,
        rows: out,
        total,
        term_ids,
        by_clock,
    })
}

fn collect_ids(v: Option<&Value>, out: &mut Vec<Uuid>) {
    match v {
        Some(Value::String(s)) => out.extend(Uuid::parse_str(s).ok()),
        Some(Value::Array(a)) => {
            for x in a {
                collect_ids(Some(x), out);
            }
        }
        _ => {}
    }
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// `2026-12-09` → `Dec 9, 2026`.
pub fn human_day(d: &str) -> String {
    match NaiveDate::parse_from_str(d, "%Y-%m-%d") {
        Ok(day) => {
            use chrono::Datelike;
            format!(
                "{} {}, {}",
                MONTHS[day.month0() as usize],
                day.day(),
                day.year()
            )
        }
        Err(_) => d.to_owned(),
    }
}

fn day_cell(d: Option<&str>) -> Cell {
    match d {
        Some(d) => Cell {
            text: human_day(d),
            html: match NaiveDate::parse_from_str(d, "%Y-%m-%d") {
                Ok(day) => {
                    let (w, lang) = crate::theme::words::current();
                    format!(
                        "<time datetime=\"{day}\"{}>{}</time>",
                        w.attr(&lang),
                        escape(&w.short_day(day))
                    )
                }
                Err(_) => escape(d),
            },
        },
        None => Cell {
            text: "Not published".into(),
            html: String::new(),
        },
    }
}

fn formatted(v: Option<&Value>) -> Cell {
    let html = v.and_then(Value::as_str).unwrap_or("");
    let text = crate::content::html::check(html)
        .map(|c| c.text.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    Cell {
        text,
        html: crate::content::html::drawn(html).into_owned(),
    }
}

/// A date field's value as visitors see it, in the page's language: "Jan 7, 2027", its month,
/// day and year each in an element of its own, so a stylesheet can make a tile of it.
fn date_parts(day: NaiveDate) -> String {
    let (w, lang) = crate::theme::words::current();
    let (day_words, month) = w.short_parts(day);
    let d = format!("<span class=\"day\">{}</span>", escape(&day_words));
    let m = format!("<span class=\"mon\">{}</span>", escape(month));
    let (first, second) = if w.month_first() { (m, d) } else { (d, m) };
    format!(
        "<time datetime=\"{day}\"{}>{first} {second}<span class=\"yr\">{}</span></time>",
        w.attr(&lang),
        escape(&w.short_year(day))
    )
}

fn field_cell(
    f: &FieldDef,
    v: Option<&Value>,
    terms: &HashMap<Uuid, String>,
    zone: &jiff::tz::TimeZone,
) -> Cell {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return Cell::default();
    };
    let day = |x: &Value| crate::content::dates::day_of(x.as_str().unwrap_or(""), zone);
    let one = |x: &Value| -> String {
        match &f.kind {
            FieldKind::Number { decimals, .. } => x
                .as_f64()
                .map(|n| format!("{n:.prec$}", prec = usize::from(*decimals)))
                .unwrap_or_default(),
            FieldKind::Boolean => if x.as_bool() == Some(true) {
                "Yes"
            } else {
                "No"
            }
            .into(),
            FieldKind::Date { .. } => match day(x) {
                Some((d, _)) => human_day(&d.to_string()),
                None => x.as_str().unwrap_or("").to_owned(),
            },
            FieldKind::Link => x
                .get("title")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
                .or_else(|| x.get("url").and_then(Value::as_str))
                .unwrap_or("")
                .to_owned(),
            FieldKind::List { options } => {
                let s = x.as_str().unwrap_or("");
                options
                    .iter()
                    .find(|o| o.value == s)
                    .map_or(s, |o| o.label.as_str())
                    .to_owned()
            }
            FieldKind::Reference { .. } => x
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok())
                .and_then(|id| terms.get(&id).cloned())
                .unwrap_or_default(),
            FieldKind::FormattedText { .. } => formatted(Some(x)).text,
            _ => x.as_str().unwrap_or("").to_owned(),
        }
    };
    let text = match v {
        Value::Array(a) => a
            .iter()
            .map(one)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        x => one(x),
    };
    let each = match v {
        Value::Array(a) => a.iter().collect(),
        x => vec![x],
    };
    let html = match &f.kind {
        FieldKind::Date { .. } => each
            .into_iter()
            .filter_map(day)
            .map(|(d, _)| date_parts(d))
            .collect::<Vec<_>>()
            .join(", "),
        FieldKind::Email => each
            .into_iter()
            .filter_map(Value::as_str)
            .map(crate::content::html::email_link)
            .collect::<Vec<_>>()
            .join(", "),
        // A number to call and an address to write to are links, as in the item's own details.
        FieldKind::Text { .. } => crate::content::table::text_or_link(&text),
        _ => String::new(),
    };
    Cell { text, html }
}

/// The dependency keys of a page that shows `l`.
pub fn keys(l: &Listing, deps: &mut BTreeSet<String>) {
    deps.insert(format!("listing-def:{}", l.machine_name));
    deps.insert(match &l.content_type {
        Some(t) => format!("listing:{t}"),
        None => "listing:*".into(),
    });
    for r in &l.filters.rules {
        match r {
            Rule::Term { term } => {
                deps.insert(format!("term:{term}"));
            }
            Rule::DateField { .. } => {
                deps.insert(DAY_KEY.to_owned());
            }
            _ => {}
        }
    }
}

#[cfg(feature = "manage")]
/// Rebuilds the pages showing a listing that compares a date with today. Runs at the site's
/// midnight ([`crate::checks::TASKS`]).
pub fn handlers(h: crate::jobs::Handlers) -> crate::jobs::Handlers {
    h.on(NEW_DAY_JOB, |db, _| {
        Box::pin(async move {
            new_day(&db).await?;
            Ok(())
        })
    })
}

/// [`NEW_DAY_JOB`]: drops the stored pages that compare a date with today. Returns how many.
pub async fn new_day(db: &sqlx::PgPool) -> anyhow::Result<usize> {
    let mut c = db.acquire().await?;
    let purge = render::invalidate(&mut c, None, &[DAY_KEY.to_owned()]).await?;
    let n = purge.0.len();
    purge.send();
    Ok(n)
}

/// What the page being drawn was asked for, and what its listings came to.
#[derive(Default)]
pub struct Drawing {
    /// `?month=`: the month of its calendars.
    pub month: Option<calendar::Month>,
    /// `?type=`: one value of the field its lists can be narrowed by ([`filter`]).
    pub narrow: Option<String>,
    /// The month a calendar drew when it is not this one, and whether it is out of reach of its
    /// links.
    other: std::cell::Cell<Option<(calendar::Month, bool)>>,
    /// Calendars drawn so far.
    drawn: std::cell::Cell<u32>,
    /// A list was narrowed to `narrow`.
    narrowed: std::cell::Cell<bool>,
}

impl Drawing {
    pub fn new(month: Option<calendar::Month>, narrow: Option<String>) -> Drawing {
        Drawing {
            month,
            narrow,
            ..Drawing::default()
        }
    }
}

tokio::task_local! {
    /// Set while a page is drawn for visitors (`content::render`).
    pub static DRAWING: Drawing;
}

/// The month the page shows, when a calendar on it drew another month than this one, and
/// whether search engines are to leave it out: for its canonical address (`theme::draw`).
pub fn other_month() -> Option<(calendar::Month, bool)> {
    DRAWING.try_with(|d| d.other.get()).ok().flatten()
}

/// The value a list on the page was narrowed to, as an address has it: for its canonical
/// address.
pub fn narrowed_to() -> Option<String> {
    DRAWING
        .try_with(|d| d.narrow.clone().filter(|_| d.narrowed.get()))
        .ok()
        .flatten()
}

/// How a Listing section shows its listing (its `display` and `first_only`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Display {
    /// A page of it, with links to the others.
    List,
    /// Its first page and no more, whatever page an address asks for.
    First,
    /// One month at a time ([`calendar`]), for a listing that can be one; a list otherwise.
    Calendar,
}

/// A listing as visitors see it: a list of the first `per_page` live items, or a month of them.
/// `narrow_by` names the field visitors can narrow it by ([`filter`]), "" for none; it is for a
/// whole list. `heading` is the section's own.
#[allow(clippy::too_many_arguments)]
pub async fn public_html(
    conn: &mut PgConnection,
    site: Uuid,
    name: &str,
    display: Display,
    narrow_by: &str,
    heading: &str,
    heading_id: &str,
    limit: Option<i64>,
    deps: &mut BTreeSet<String>,
) -> Result<String> {
    deps.insert(format!("listing-def:{name}"));
    let Some(mut l) = find(conn, site, name).await? else {
        return Ok(String::new());
    };
    keys(&l, deps);
    if is_related(&l)
        && let Some(page) = crate::theme::current_item()
    {
        deps.extend(
            page_terms(conn, page)
                .await?
                .iter()
                .map(|t| format!("term:{t}")),
        );
    }
    if display == Display::Calendar
        && let Some(html) = calendar::html(conn, site, &l, heading, heading_id, deps).await?
    {
        return Ok(html);
    }
    let filter = if display == Display::List && !narrow_by.is_empty() {
        filter::of(conn, site, &mut l, narrow_by, deps).await?
    } else {
        None
    };
    let per = limit.unwrap_or(l.per_page as i64).max(1);
    let page = match display {
        Display::First => 1,
        _ => i64::from(crate::theme::listing_page()),
    };
    let total = filter.as_ref().map(filter::Filter::total);
    let offset = (page - 1) * per;
    let res = run_counted(conn, site, &l, Status::Published, per, offset, total).await?;
    deps.extend(res.term_ids.iter().map(|t| format!("term:{t}")));
    if res.by_clock {
        deps.insert(calendar::SITE_KEY.to_owned());
    }
    let mut html = list_html(&res, heading, heading_id, l.content_type.as_deref());
    if let Some(f) = &filter {
        // Between the heading and the list.
        let nav = f.html(&filter::page_address(conn).await?, heading_id);
        let at = html
            .find("</h2>\n")
            .map(|i| i + 6)
            .or_else(|| html.find(">\n").map(|i| i + 2))
            .unwrap_or(0);
        html.insert_str(at, &nav);
    }
    let narrowed = filter.as_ref().and_then(filter::Filter::query);
    let pages = (res.total + per - 1) / per;
    if pages > 1 && display != Display::First {
        // Relative to the page itself; page 1 is the stored page (`?page=1` serves it).
        let href = |n: i64| match &narrowed {
            Some(q) => format!("?{q}&amp;page={n}"),
            None => format!("?page={n}"),
        };
        // In the page's language (`theme::words`).
        let (w, page_lang) = crate::theme::words::current();
        let what = if !heading.is_empty() {
            heading
        } else if w.lang == "en" {
            "this list"
        } else {
            ""
        };
        let fill = |t: &str| {
            t.replace("{listing}", &escape(what))
                .replace("{page}", &page.to_string())
                .replace("{pages}", &pages.to_string())
                .trim()
                .to_owned()
        };
        let mut nav = format!(
            "<nav class=\"pager\" aria-label=\"{}\"><p{}>{}</p><ul>",
            fill(w.more_of),
            w.attr(&page_lang),
            fill(w.page_of)
        );
        if page > 1 {
            nav.push_str(&format!(
                "<li><a href=\"{}\" rel=\"prev\"{}>{}<span class=\"sr-only\"> {}</span></a></li>",
                href(page - 1),
                w.attr(&page_lang),
                w.previous,
                fill(w.page_of_listing)
            ));
        }
        if page < pages {
            nav.push_str(&format!(
                "<li><a href=\"{}\" rel=\"next\"{}>{}<span class=\"sr-only\"> {}</span></a></li>",
                href(page + 1),
                w.attr(&page_lang),
                w.next,
                fill(w.page_of_listing)
            ));
        }
        nav.push_str("</ul></nav>\n");
        // Inside the section, after the list.
        match html.rfind("</section>") {
            Some(at) => html.insert_str(at, &nav),
            None => html.push_str(&nav),
        }
    }
    Ok(html)
}

/// A listing's `class`: `listing`, and `listing-<type>` when it shows one content type, its
/// name as `<body>` gives a page's type (`theme::class_of`). One that shows every type is
/// plain `listing`.
pub fn section_class(content_type: Option<&str>) -> String {
    match content_type.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => format!("listing listing-{}", crate::theme::class_of(t)),
        None => "listing".to_owned(),
    }
}

/// The list markup the default theme styles (`.listing`, and `.listing-<type>` for a listing
/// of one `content_type`).
pub fn list_html(
    res: &Results,
    heading: &str,
    heading_id: &str,
    content_type: Option<&str>,
) -> String {
    let (labelled, h2) = if heading.is_empty() {
        (String::new(), String::new())
    } else {
        (
            format!(" aria-labelledby=\"{heading_id}\""),
            format!("<h2 id=\"{heading_id}\">{}</h2>\n", escape(heading)),
        )
    };
    let class = section_class(content_type);
    if res.rows.is_empty() {
        return format!(
            "<section class=\"{class}\"{labelled}>\n{h2}<p>Nothing here yet.</p>\n</section>\n"
        );
    }
    let mut li = String::new();
    for r in &res.rows {
        li.push_str("<li>");
        let mut meta = Vec::new();
        let mut body = String::new();
        let mut extra = String::new();
        let mut has_title = false;
        for ((key, label), cell) in res.columns.iter().zip(&r.cells) {
            if cell.text.is_empty() && cell.html.is_empty() {
                continue;
            }
            let html = if cell.html.is_empty() {
                escape(&cell.text)
            } else {
                cell.html.clone()
            };
            match key.as_str() {
                "title" => {
                    has_title = true;
                    li.push_str(&format!("<p class=\"listing-title\">{html}</p>"));
                }
                "published" | "updated" | "type" | "author" => meta.push(html),
                "summary" => body.push_str(&format!("<div class=\"listing-summary\">{html}</div>")),
                _ => {
                    // Only a date field's cell has the parts of a date (`date_parts`).
                    let class = if cell.html.starts_with("<time ") {
                        " class=\"listing-date\""
                    } else {
                        ""
                    };
                    extra.push_str(&format!("<dt>{}</dt><dd{class}>{html}</dd>", escape(label)));
                }
            }
        }
        if !has_title {
            li.push_str(&format!("<p class=\"listing-title\">{}</p>", r.link));
        }
        if !meta.is_empty() {
            li.push_str(&format!(
                "<p class=\"listing-meta\">{}</p>",
                meta.join(" · ")
            ));
        }
        li.push_str(&body);
        if !extra.is_empty() {
            li.push_str(&format!("<dl class=\"listing-fields\">{extra}</dl>"));
        }
        li.push_str("</li>\n");
    }
    format!(
        "<section class=\"{class}\"{labelled}>\n{h2}<ul class=\"listing-items\">\n{li}</ul>\n</section>\n"
    )
}

/// The local day `at` falls on, for date inputs.
pub fn day_of(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%d").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_read_well() {
        assert_eq!(human_day("2026-12-09"), "Dec 9, 2026");
        assert_eq!(human_day("nope"), "nope");
    }

    #[test]
    fn rules_round_trip() {
        let f = Filters {
            status: Status::Any,
            rules: vec![
                Rule::Term { term: Uuid::nil() },
                Rule::PublishedAfter {
                    date: NaiveDate::from_ymd_opt(2026, 1, 2).unwrap(),
                },
            ],
        };
        let v = serde_json::to_value(&f).unwrap();
        assert_eq!(v["rules"][1]["kind"], "published_after");
        assert_eq!(v["rules"][1]["date"], "2026-01-02");
        assert_eq!(serde_json::from_value::<Filters>(v).unwrap(), f);
    }

    #[test]
    fn keys_cover_definition_type_and_terms() {
        let l = Listing {
            machine_name: "news".into(),
            content_type: Some("news".into()),
            filters: Filters {
                status: Status::Published,
                rules: vec![Rule::Term { term: Uuid::nil() }],
            },
            ..Listing::default()
        };
        let mut d = BTreeSet::new();
        keys(&l, &mut d);
        assert!(d.contains("listing-def:news"));
        assert!(d.contains("listing:news"));
        assert!(d.contains(&format!("term:{}", Uuid::nil())));
    }
}
