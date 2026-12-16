//! Native accessibility checking: in the editor on every save (C16), and stored for published
//! pages for the report (R04).
//!
//! The editor renders the latest revision's sections as visitors would see them, each wrapped in
//! `data-section="<id>"`, and checks them in one pass, so `Report::for_section` can put each
//! problem at the foot of its section. Published pages are checked as whole documents when
//! they are rendered for visitors (`content::render::render_item` calls [`record`]).

use super::{AdminError, AdminResult, Editor, fmt, render_page, see_other, shell, site};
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

/// What the checker is told about a page in `lang`: its language (the `<html lang>` it should
/// have, and the language its words should be in), and the reading-level rule, which scores
/// English only, for English pages.
pub fn context(mode: Mode, lang: &str) -> Context {
    let english = lang.split('-').next() == Some("en");
    Context {
        language: Some(lang.into()),
        mode,
        reading_level: if english {
            Context::default().reading_level
        } else {
            None
        },
        ..Context::default()
    }
}

/// The page head as `content::render` draws it: the title and the summary.
fn head_html(title: &str, values: &Map<String, Value>) -> String {
    let summary = values.get("summary").and_then(Value::as_str).unwrap_or("");
    let mut h = format!("<header class=\"page-head\">\n<h1>{}</h1>\n", escape(title));
    if !summary.is_empty() {
        h.push_str(&format!(
            "<div class=\"summary\">{}</div>\n",
            crate::content::html::trusted(summary)
        ));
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

/// Checks rendered sections in the site's default language (a fragment: page-level rules are
/// the template's job).
pub fn check_sections(html: &str) -> Report {
    check_sections_in(html, &crate::content::languages::default_cached())
}

/// Checks rendered sections written in `lang` (C13 checks a translation in its language).
pub fn check_sections_in(html: &str, lang: &str) -> Report {
    crate::timing::tpl(|| baseline_a11y::check(html, &context(Mode::Fragment, lang)))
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
}

impl From<&Issue> for Shown {
    fn from(i: &Issue) -> Self {
        Shown {
            title: i.title.clone(),
            message: i.message.clone(),
            fix: i.fix.clone(),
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
    lang: &str,
) -> Result<(), Problem> {
    crate::admin::reports::cache::forget();
    let report = crate::timing::tpl(|| baseline_a11y::check(html, &context(Mode::Document, lang)));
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

/// Drops a page's result when visitors can no longer see it (`render_item` calls this).
pub async fn forget(conn: &mut PgConnection, item_id: Uuid) -> Result<(), Problem> {
    crate::admin::reports::cache::forget();
    crate::timing::db(
        sqlx::query("DELETE FROM a11y_page_check WHERE item_id = $1")
            .bind(item_id)
            .execute(&mut *conn),
    )
    .await?;
    Ok(())
}

/// This site, bound as `$n` (`crate::sites::current()`), worked out once per statement.
/// `site_id = COALESCE($n::uuid, site_only())` bare runs the function for every row a plain
/// scan reads, so Postgres walks every row of the site through an index instead: 5,000 media
/// rows one by one where reading the table takes 203 pages.
pub fn site_once(n: u8) -> String {
    format!("(SELECT COALESCE(${n}::uuid, site_only()))")
}

/// The checked pages R04 and R09 both count: live (published, not in the trash) on this site,
/// which is bound as `$n` (`crate::sites::current()`). Both reports use this and [`published`],
/// so their numbers agree. Each checked page's item is looked up by its key (`OFFSET 0` keeps
/// it a lookup): a few hundred lookups, where a join read every item on the site.
pub fn live(n: u8) -> String {
    format!(
        "FROM a11y_page_check c
   CROSS JOIN LATERAL (SELECT li.created_by, li.updated_by FROM content_item li
                        WHERE li.id = c.item_id
                          AND li.published_revision_id IS NOT NULL AND li.trashed_at IS NULL
                       OFFSET 0) li
   WHERE c.site_id = {}",
        site_once(n)
    )
}

/// Published pages on this site (bound as `$n`): what visitors can see (a draft over a live
/// revision counts).
pub fn published(n: u8) -> String {
    format!(
        "SELECT count(*) FROM content_item WHERE published_revision_id IS NOT NULL
            AND trashed_at IS NULL AND site_id = {}",
        site_once(n)
    )
}

pub struct Group {
    pub rule: String,
    pub title: String,
    pub sub: String,
    pub count_text: String,
    pub rows: Vec<GroupRow>,
    /// "26–50 of 3,227 pages", when the group has more pages than one screen.
    pub range: String,
    pub prev_href: String,
    pub next_href: String,
    /// Open, but `from` is past its last page: say so, with a way back.
    pub past_end: bool,
    /// Opens this group (its pages load only when open).
    pub href: String,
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

/// Pages shown in the open group at a time.
const PER_GROUP: i64 = 25;

/// R04: accessibility problems across published pages, grouped by what is wrong. Three
/// queries: the totals, one line per rule, and the pages for the open rule (`?rule=`, else the
/// rule with most problems).
pub async fn report(
    State(s): State<AppState>,
    me: Editor,
    axum::extract::RawQuery(q): axum::extract::RawQuery,
) -> AdminResult<Response> {
    me.actor.require(crate::auth::permissions::CONTENT_VIEW)?;
    let pairs = super::form::pairs(q.as_deref().unwrap_or(""));
    let wanted = pairs
        .iter()
        .find(|(k, _)| k == "rule")
        .map(|(_, v)| v.clone());
    // The open group's pages: the first 25, and 25 more each time (`from` is how many were
    // already shown; they stay on the page). At most 500.
    let from: i64 = pairs
        .iter()
        .find(|(k, _)| k == "from")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0)
        .clamp(0, 475);
    let summary_sql = format!(
        "SELECT count(*) FILTER (WHERE c.problems > 0),
                coalesce(sum(c.problems), 0)::bigint,
                count(*) FILTER (WHERE c.problems = 0),
                ({})
         {}",
        published(1),
        live(1)
    );
    let groups_sql = format!(
        "SELECT a.rule, count(*) AS n, count(DISTINCT a.item_id), min(a.title) FROM a11y_issue a
           JOIN (SELECT c.item_id {}) c ON c.item_id = a.item_id
          GROUP BY a.rule ORDER BY n DESC, a.rule",
        live(1)
    );
    let (site, summary, counts) = tokio::try_join!(
        async { site(&s.db).await },
        async {
            Ok::<_, AdminError>(
                crate::timing::db(
                    sqlx::query_as::<_, (i64, i64, i64, i64)>(&summary_sql)
                        .bind(crate::sites::current())
                        .fetch_one(&s.db),
                )
                .await?,
            )
        },
        async {
            Ok::<_, AdminError>(
                crate::timing::db(
                    sqlx::query_as::<_, (String, i64, i64, String)>(&groups_sql)
                        .bind(crate::sites::current())
                        .fetch_all(&s.db),
                )
                .await?,
            )
        },
    )?;
    let open = wanted
        .filter(|w| counts.iter().any(|(r, ..)| r == w))
        .or_else(|| counts.first().map(|(r, ..)| r.clone()));
    let rows: Vec<(Uuid, String, String, i64)> = match &open {
        Some(rule) => {
            crate::timing::db(
                sqlx::query_as(&format!(
                    // Each page's title by its key: a join read every item on the site.
                    "SELECT c.item_id, i.title, min(a.message), count(*)
                       FROM a11y_issue a
                       JOIN a11y_page_check c ON c.item_id = a.item_id
                       CROSS JOIN LATERAL (SELECT title FROM content_item
                                            WHERE id = c.item_id OFFSET 0) i
                      WHERE a.rule = $1 AND c.site_id = {}
                      GROUP BY c.item_id, i.title ORDER BY i.title, c.item_id LIMIT $2",
                    site_once(3)
                ))
                .bind(rule)
                .bind(from + PER_GROUP)
                .bind(crate::sites::current())
                .fetch_all(&s.db),
            )
            .await?
        }
        None => Vec::new(),
    };
    let (pages, issues, passing, published) = summary;
    let rules = baseline_a11y::rule_set();
    let checks: HashMap<&str, &str> = rules
        .checks
        .iter()
        .map(|c| (c.id.as_str(), c.title.as_str()))
        .collect();
    let groups: Vec<Group> = counts
        .into_iter()
        .map(|(rule, count, page_count, stored_title)| {
            let meta = rules.get(&rule);
            let title = match rule.as_str() {
                "reading-level" => "Reading level above the target".to_string(),
                "link-ambiguous" => "Link text like \"click here\"".to_string(),
                // axe-core's problems (checks::axe) carry their own title.
                _ => meta.map_or(stored_title.clone(), |m| {
                    // Titles with {placeholders} are written for one page; keep the words.
                    m.title
                        .split('{')
                        .next()
                        .unwrap_or(&m.title)
                        .trim_end_matches([' ', '"'])
                        .to_string()
                }),
            };
            let sub = meta.map_or(
                "Found by the accessibility checker in a browser".to_string(),
                |m| {
                    let check = checks.get(m.check.as_str()).copied().unwrap_or("");
                    format!("{check} · WCAG {}", m.wcag)
                },
            );
            let is_open = open.as_deref() == Some(rule.as_str());
            let shown: Vec<GroupRow> = if is_open {
                rows.iter()
                    .map(|(id, page, message, n)| GroupRow {
                        title: if page.trim().is_empty() {
                            "Untitled".into()
                        } else {
                            page.clone()
                        },
                        what: if *n > 1 {
                            format!("{n} problems like this. {message}")
                        } else {
                            message.clone()
                        },
                        href: format!("/admin/content/{id}#checks"),
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let at = |n: i64| {
                format!(
                    "/admin/reports/accessibility?rule={}&from={n}#r-{rule}",
                    fmt::q(&rule)
                )
            };
            let paged = is_open && page_count > PER_GROUP;
            Group {
                href: format!(
                    "/admin/reports/accessibility?rule={}#r-{rule}",
                    fmt::q(&rule)
                ),
                range: if paged && !shown.is_empty() {
                    format!(
                        "{}–{} of {} pages",
                        fmt::num(1),
                        fmt::num(shown.len() as i64),
                        fmt::num(page_count)
                    )
                } else {
                    String::new()
                },
                past_end: is_open && from > 0 && shown.is_empty(),
                prev_href: String::new(),
                next_href: if paged && from + PER_GROUP < page_count.min(500) {
                    at(from + PER_GROUP)
                } else {
                    String::new()
                },
                count_text: fmt::num(count),
                rows: shown,
                open: is_open,
                rule,
                title,
                sub,
            }
        })
        .collect();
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
pub async fn run(State(s): State<AppState>, me: Editor) -> AdminResult<Response> {
    me.actor.require(crate::auth::permissions::CONTENT_EDIT)?;
    if !RUNNING.swap(true, Ordering::SeqCst) {
        let db = s.db.clone();
        // The request's site goes with the work (`crate::sites`).
        let site = crate::sites::current();
        tokio::spawn(async move {
            let run = check_unchecked(&db);
            let r = match site {
                Some(site) => crate::sites::scope(site, run).await,
                None => run.await,
            };
            if let Err(e) = r {
                tracing::warn!(error = %e, "admin: checking published pages failed");
            }
            RUNNING.store(false, Ordering::SeqCst);
        });
    }
    Ok(see_other("/admin/reports/accessibility"))
}

async fn check_unchecked(db: &sqlx::PgPool) -> Result<(), Problem> {
    let mut tried = std::collections::HashSet::new();
    loop {
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT i.id FROM content_item i
               LEFT JOIN a11y_page_check c ON c.item_id = i.id
              WHERE i.published_revision_id IS NOT NULL AND i.trashed_at IS NULL
                AND c.revision_id IS DISTINCT FROM i.published_revision_id
                AND i.site_id = COALESCE($1::uuid, site_only())
              LIMIT 100",
        )
        .bind(crate::sites::current())
        .fetch_all(db)
        .await?;
        // A page that renders but still has no result would come back forever: stop then.
        let ids: Vec<Uuid> = ids.into_iter().filter(|id| tried.insert(*id)).collect();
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
