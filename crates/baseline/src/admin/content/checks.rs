//! Native accessibility checking: in the editor on every save (C16), and stored for published
//! pages for the report (R04).
//!
//! The editor renders the latest revision's sections as visitors would see them, each wrapped in
//! `data-section="<id>"`, and checks them in one pass, so `Report::for_section` can put each
//! problem at the foot of its section. Published pages are checked as whole documents when
//! they are rendered for visitors (`content::render::render_item` calls [`record`]).

use super::{AdminResult, Editor, fmt, render_page, see_other, shell, site};
use crate::AppState;
use crate::content::Problem;
use crate::content::html::escape;
use crate::content::render;
use crate::content::schema::SectionType;
use crate::content::validate::Section;
use askama::Template;
use axum::extract::State;
use axum::response::Response;
use baseline_a11y::{Context, Issue, Mode, Report, Severity};
use baseline_ui::{Section as MenuSection, Shell};
use serde_json::{Map, Value};
use sqlx::PgConnection;
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

/// The site language. TODO(sites): from the site's settings once there are languages (T02).
const LANGUAGE: &str = "en";

fn context(mode: Mode) -> Context {
    Context {
        language: Some(LANGUAGE.into()),
        mode,
        ..Context::default()
    }
}

/// The page head as `content::render` draws it: the title and the summary.
fn head_html(title: &str, values: &Map<String, Value>) -> String {
    let summary = values.get("summary").and_then(Value::as_str).unwrap_or("");
    let mut h = format!("<header class=\"page-head\">\n<h1>{}</h1>\n", escape(title));
    if !summary.is_empty() {
        h.push_str(&format!("<div class=\"summary\">{summary}</div>\n"));
    }
    h.push_str("</header>\n");
    h
}

/// The id the page head is checked under when the item has no page head section.
pub const HEAD: &str = "head";

/// Renders each section as visitors see it, wrapped in `data-section`, in page order.
/// Returns the HTML and each section's own HTML (for the C07 preview).
pub async fn render_sections(
    conn: &mut PgConnection,
    site_id: Uuid,
    title: &str,
    values: &Map<String, Value>,
    sections: &[Section],
    section_types: &HashMap<String, SectionType>,
) -> Result<(String, HashMap<Uuid, String>), Problem> {
    let head = head_html(title, values);
    let mut out = String::with_capacity(4096);
    let mut each = HashMap::new();
    let mut deps = BTreeSet::new();
    if !sections.iter().any(|s| s.section_type == "page_head") {
        out.push_str(&format!("<div data-section=\"{HEAD}\">\n{head}</div>\n"));
    }
    for s in sections {
        let html = if s.section_type == "page_head" {
            head.clone()
        } else if let Some(st) = section_types.get(&s.section_type) {
            render::render_section(conn, site_id, s, &st.fields, &mut deps).await?
        } else {
            continue;
        };
        out.push_str(&format!("<div data-section=\"{}\">\n{html}</div>\n", s.id));
        each.insert(s.id, html);
    }
    Ok((out, each))
}

/// Checks rendered sections (a fragment: page-level rules are the template's job).
pub fn check_sections(html: &str) -> Report {
    crate::timing::tpl(|| baseline_a11y::check(html, &context(Mode::Fragment)))
}

/// One line in the rail's "Accessibility checks", passed or failed.
pub struct RailCheck {
    pub title: String,
    pub passed: bool,
    pub note: String,
}

/// The checks the rail always lists, then any other that looked at something or failed.
const ALWAYS: &[&str] = &["images", "headings", "links", "contrast", "reading"];

pub fn rail(report: &Report) -> Vec<RailCheck> {
    report
        .checks
        .iter()
        .filter(|c| ALWAYS.contains(&c.id.as_str()) || c.examined > 0 || !c.passed)
        .map(|c| {
            let note = if !c.passed {
                let first = report
                    .problems()
                    .find(|i| i.check == c.id)
                    .map(|i| i.title.clone())
                    .unwrap_or_default();
                if c.problems > 1 {
                    format!("{} problems. {first}", c.problems)
                } else {
                    first
                }
            } else {
                let noun = match c.id.as_str() {
                    "images" => Some(("image", "images")),
                    "headings" => Some(("heading", "headings")),
                    "links" => Some(("link", "links")),
                    "tables" => Some(("table", "tables")),
                    "forms" => Some(("field", "fields")),
                    _ => None,
                };
                match (c.id.as_str(), noun) {
                    ("reading", _) => match report.stats.reading_grade {
                        Some(g) => format!("Passed, grade {}", g.round().max(1.0)),
                        None => "Passed. Not enough text to score yet".into(),
                    },
                    (_, Some((one, many))) if c.examined > 0 => {
                        format!("Passed, {}", fmt::count(c.examined as i64, one, many))
                    }
                    (_, Some((_, many))) => format!("Passed. No {many} yet"),
                    _ => "Passed".into(),
                }
            };
            RailCheck {
                title: c.title.clone(),
                passed: c.passed,
                note,
            }
        })
        .collect()
}

/// A problem as the editor shows it.
#[derive(Clone)]
pub struct Shown {
    pub title: String,
    pub message: String,
    pub fix: String,
    pub error: bool,
}

impl From<&Issue> for Shown {
    fn from(i: &Issue) -> Self {
        Shown {
            title: i.title.clone(),
            message: i.message.clone(),
            fix: i.fix.clone(),
            error: i.severity == Severity::Error,
        }
    }
}

// --- Stored results for published pages (R04) ----------------------------------------------

/// Checks a published page and stores the result. Called by `content::render::render_item`
/// each time it renders a page for visitors.
pub async fn record(
    conn: &mut PgConnection,
    site_id: Uuid,
    item_id: Uuid,
    revision_id: Uuid,
    html: &str,
) -> Result<(), Problem> {
    let report = crate::timing::tpl(|| baseline_a11y::check(html, &context(Mode::Document)));
    let problems: Vec<&Issue> = report.problems().collect();
    crate::timing::db(
        sqlx::query(
            "INSERT INTO a11y_page_check (item_id, site_id, revision_id, rules_version, problems, notices)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (item_id) DO UPDATE SET site_id = excluded.site_id,
                revision_id = excluded.revision_id, rules_version = excluded.rules_version,
                problems = excluded.problems, notices = excluded.notices, checked_at = now()",
        )
        .bind(item_id)
        .bind(site_id)
        .bind(revision_id)
        .bind(report.rules_version as i32)
        .bind(problems.len() as i32)
        .bind(report.count(Severity::Notice) as i32)
        .execute(&mut *conn),
    )
    .await?;
    crate::timing::db(
        sqlx::query("DELETE FROM a11y_issue WHERE item_id = $1")
            .bind(item_id)
            .execute(&mut *conn),
    )
    .await?;
    if !problems.is_empty() {
        let n: Vec<i32> = (0..problems.len() as i32).collect();
        let col = |f: fn(&Issue) -> String| problems.iter().map(|i| f(i)).collect::<Vec<_>>();
        crate::timing::db(
            sqlx::query(
                "INSERT INTO a11y_issue (item_id, n, rule, check_id, severity, wcag, title, message)
                 SELECT $1, * FROM unnest($2::int[], $3::text[], $4::text[], $5::text[], $6::text[],
                                          $7::text[], $8::text[])",
            )
            .bind(item_id)
            .bind(&n)
            .bind(col(|i| i.rule.clone()))
            .bind(col(|i| i.check.clone()))
            .bind(col(|i| {
                if i.severity == Severity::Error {
                    "error".into()
                } else {
                    "warning".into()
                }
            }))
            .bind(col(|i| i.wcag.clone()))
            .bind(col(|i| i.title.clone()))
            .bind(col(|i| i.message.clone()))
            .execute(&mut *conn),
        )
        .await?;
    }
    Ok(())
}

/// Only results for the revision visitors see now count.
const LIVE: &str = "FROM a11y_page_check c
    JOIN content_item i ON i.id = c.item_id AND i.published_revision_id = c.revision_id
                       AND i.trashed_at IS NULL
   WHERE c.site_id = (SELECT id FROM site ORDER BY created_at, id LIMIT 1)";

pub struct Group {
    pub rule: String,
    pub title: String,
    pub sub: String,
    pub count: i64,
    pub rows: Vec<GroupRow>,
    pub more: i64,
    pub open: bool,
}

pub struct GroupRow {
    pub title: String,
    pub what: String,
    pub href: String,
}

#[derive(Template)]
#[template(path = "admin/content/checks.html")]
struct ChecksPage {
    shell: Shell,
    headline: String,
    pass_line: String,
    unchecked: i64,
    unchecked_line: String,
    checked: i64,
    groups: Vec<Group>,
    running: bool,
}

/// Pages per group shown before "and N more".
const PER_GROUP: i64 = 25;

#[derive(sqlx::FromRow)]
struct IssueRow {
    rule: String,
    rule_total: i64,
    item_id: Uuid,
    page: String,
    message: String,
    n: i64,
    rn: i64,
}

/// R04: accessibility problems across published pages, grouped by what is wrong.
pub async fn report(State(s): State<AppState>, me: Editor) -> AdminResult<Response> {
    let site = site(&s.db).await?;
    let summary_sql = format!(
        "SELECT count(*) FILTER (WHERE c.problems > 0),
                coalesce(sum(c.problems), 0)::bigint,
                count(*) FILTER (WHERE c.problems = 0),
                (SELECT count(*) FROM content_item
                  WHERE published_revision_id IS NOT NULL AND trashed_at IS NULL)
         {LIVE}"
    );
    let rows_sql = format!(
        "WITH per_page AS (
                    SELECT a.rule, i.id AS item_id, i.title AS page, min(a.message) AS message,
                           count(*) AS n
                      FROM a11y_issue a JOIN a11y_page_check c ON c.item_id = a.item_id
                      JOIN content_item i ON i.id = c.item_id
                       AND i.published_revision_id = c.revision_id AND i.trashed_at IS NULL
                     WHERE c.site_id = (SELECT id FROM site ORDER BY created_at, id LIMIT 1)
                     GROUP BY a.rule, i.id, i.title
                 ), ranked AS (
                    SELECT *, sum(n) OVER (PARTITION BY rule)::bigint AS rule_total,
                           row_number() OVER (PARTITION BY rule ORDER BY page, item_id) AS rn
                      FROM per_page
                 )
                 SELECT rule, rule_total, item_id, page, message, n, rn FROM ranked
                  WHERE rn <= {PER_GROUP} + 1
                  ORDER BY rule_total DESC, rule, rn"
    );
    let (summary, rows) = tokio::try_join!(
        crate::timing::db(sqlx::query_as::<_, (i64, i64, i64, i64)>(&summary_sql).fetch_one(&s.db)),
        crate::timing::db(sqlx::query_as::<_, IssueRow>(&rows_sql).fetch_all(&s.db)),
    )?;
    let (pages, issues, passing, published) = summary;
    let rules = baseline_a11y::rule_set();
    let checks: HashMap<&str, &str> = rules
        .checks
        .iter()
        .map(|c| (c.id.as_str(), c.title.as_str()))
        .collect();
    let mut groups: Vec<Group> = Vec::new();
    for r in rows {
        if groups.last().is_none_or(|g| g.rule != r.rule) {
            let meta = rules.get(&r.rule);
            let title = meta.map_or(r.rule.clone(), |m| {
                m.title
                    .replace("\"{text}\"", "\"click here\"")
                    .replace("{text}", "click here")
            });
            let sub = meta
                .and_then(|m| checks.get(m.check.as_str()))
                .map_or(String::new(), |t| {
                    format!("{t} · WCAG {}", meta.unwrap().wcag)
                });
            groups.push(Group {
                rule: r.rule.clone(),
                title,
                sub,
                count: r.rule_total,
                rows: Vec::new(),
                more: 0,
                open: groups.is_empty(),
            });
        }
        let g = groups.last_mut().unwrap();
        if r.rn > PER_GROUP {
            g.more = g.count - g.rows.len() as i64;
            continue;
        }
        g.rows.push(GroupRow {
            title: if r.page.trim().is_empty() {
                "Untitled".into()
            } else {
                r.page
            },
            what: if r.n > 1 {
                format!("{} problems like this. {}", r.n, r.message)
            } else {
                r.message
            },
            href: format!("/admin/content/{}#checks", r.item_id),
        });
    }
    render_page(&ChecksPage {
        shell: shell(&site, &me, MenuSection::Reports, "Accessibility"),
        headline: if issues == 0 {
            "Nothing to fix.".into()
        } else {
            format!(
                "{} to fix on {}.",
                fmt::count(issues, "thing", "things"),
                fmt::count(pages, "page", "pages")
            )
        },
        pass_line: format!("{} pass.", fmt::count(passing, "page", "pages")),
        unchecked: (published - pages - passing).max(0),
        unchecked_line: format!(
            "{} published since checking began, or imported, have not been checked yet.",
            fmt::count((published - pages - passing).max(0), "page", "pages")
        ),
        checked: pages + passing,
        groups,
        running: RUNNING.load(Ordering::Relaxed),
    })
}

static RUNNING: AtomicBool = AtomicBool::new(false);

/// Checks every published page that has no result for the revision visitors see, in the
/// background (pages that were published before checking existed, or before an import).
pub async fn run(State(s): State<AppState>, _me: Editor) -> AdminResult<Response> {
    if !RUNNING.swap(true, Ordering::SeqCst) {
        let db = s.db.clone();
        tokio::spawn(async move {
            if let Err(e) = check_unchecked(&db).await {
                tracing::warn!(error = %e, "admin: checking published pages failed");
            }
            RUNNING.store(false, Ordering::SeqCst);
        });
    }
    Ok(see_other("/admin/reports/accessibility"))
}

async fn check_unchecked(db: &sqlx::PgPool) -> Result<(), Problem> {
    loop {
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT i.id FROM content_item i
               LEFT JOIN a11y_page_check c ON c.item_id = i.id
              WHERE i.published_revision_id IS NOT NULL AND i.trashed_at IS NULL
                AND c.revision_id IS DISTINCT FROM i.published_revision_id
              LIMIT 100",
        )
        .fetch_all(db)
        .await?;
        if ids.is_empty() {
            return Ok(());
        }
        for id in ids {
            let mut tx = db.begin().await?;
            // Renders the page for visitors, which stores its check (see `record`).
            render::render_item(&mut tx, id).await?;
            tx.commit().await?;
        }
    }
}
