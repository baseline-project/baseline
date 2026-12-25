//! The list reports: activity (R02), broken links (R03), not found (R05), inaccessible PDFs
//! (R08) and pages with accessibility issues (R09).
use super::{cache, csv, shell};
use crate::AppState;
use crate::admin::gate::{self, SignedIn};
use crate::checks::{activity, links as checker, pdf};
use crate::fmt;
use crate::jobs::{self, Job};
use crate::permissions;
use askama::Template;
use axum::{
    Form,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use baseline_ui::{ActionItem, Chip, Choice, PageLink, Shell};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use uuid::Uuid;

const PER_PAGE: i64 = 25;

/// A list's paging: the page links, Next, the range ("26–50 of 150") and Previous.
pub struct Paging {
    pub pages: Vec<PageLink>,
    pub next_href: String,
    pub range: String,
    pub prev_href: String,
}

fn paging(page: i64, total: i64, href: impl Fn(i64) -> String) -> Paging {
    let prev_href = if page > 1 {
        href(page - 1)
    } else {
        String::new()
    };
    let (pages, next_href, range) = pager(page, total, href);
    Paging {
        pages,
        next_href,
        range,
        prev_href,
    }
}

fn pager(page: i64, total: i64, href: impl Fn(i64) -> String) -> (Vec<PageLink>, String, String) {
    let last = ((total + PER_PAGE - 1) / PER_PAGE).max(1);
    let lo = (page - 2).max(1);
    let hi = (lo + 4).min(last);
    let first = (page - 1) * PER_PAGE + 1;
    (
        (lo..=hi)
            .map(|n| PageLink {
                number: n as u32,
                href: href(n),
                current: n == page,
                wide_only: (n - page).abs() > 1,
            })
            .collect(),
        if page < last {
            href(page + 1)
        } else {
            String::new()
        },
        if total == 0 {
            String::new()
        } else {
            format!(
                "{}–{} of {}",
                fmt::num(first),
                fmt::num((first + PER_PAGE - 1).min(total)),
                fmt::num(total)
            )
        },
    )
}

fn untitled(t: &str) -> String {
    if t.trim().is_empty() {
        "Untitled".into()
    } else {
        t.to_string()
    }
}

// ---- R02 Activity log --------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub struct ActivityQ {
    #[serde(default)]
    q: String,
    #[serde(default)]
    level: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    when: String,
    #[serde(default)]
    page: Option<i64>,
}

pub struct LogRow {
    pub when: String,
    pub kind: &'static str,
    pub word: &'static str,
    pub source: String,
    pub message: String,
}

#[derive(Template)]
#[template(path = "admin/reports/activity.html")]
struct ActivityPage {
    shell: Shell,
    q: String,
    levels: Vec<Choice>,
    sources: Vec<Choice>,
    whens: Vec<Choice>,
    rows: Vec<LogRow>,
    pages: Vec<PageLink>,
    next_href: String,
    range: String,
    summary: String,
    active: usize,
    level: String,
    source: String,
    when: String,
}

pub async fn activity(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Query(f): Query<ActivityQ>,
) -> Response {
    let shell = match shell(&s, &me, "Activity log").await {
        Ok(sh) => sh,
        Err(r) => return r,
    };
    let q: String = f.q.trim().chars().take(100).collect();
    let level = activity::Level::parse(&f.level).map(|l| l.as_str());
    let source = activity::SOURCES.iter().find(|x| **x == f.source).copied();
    let days: Option<i32> = match f.when.as_str() {
        "today" => Some(1),
        "7" => Some(7),
        "30" => Some(30),
        _ => None,
    };
    let page = f.page.unwrap_or(1).clamp(1, 1000);
    let like = format!(
        "%{}%",
        q.replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    );
    let filter = "($1 = '' OR message ILIKE $2 ESCAPE '\\')
                  AND ($3::text IS NULL OR level = $3)
                  AND ($4::text IS NULL OR source = $4)
                  AND ($5::int IS NULL OR at > CASE WHEN $5 = 1 THEN date_trunc('day', now())
                                                    ELSE now() - make_interval(days => $5) END)
                  AND {}";
    // This site's lines, and the install's when the viewer may see them.
    let rows_sql = format!(
        "SELECT at, level, source, message FROM activity_log WHERE {}
          ORDER BY at DESC, id DESC LIMIT $6 OFFSET $7",
        filter.replace("{}", &activity::visible(8, 9))
    );
    let count_sql = format!(
        "SELECT count(*) FROM (SELECT 1 FROM activity_log WHERE {} LIMIT 10000) x",
        filter.replace("{}", &activity::visible(6, 7))
    );
    let got = tokio::try_join!(
        crate::timing::db(
            sqlx::query_as::<_, (DateTime<Utc>, String, String, String)>(&rows_sql)
                .bind(&q)
                .bind(&like)
                .bind(level)
                .bind(source)
                .bind(days)
                .bind(PER_PAGE)
                .bind((page - 1) * PER_PAGE)
                .bind(me.id)
                .bind(crate::sites::current())
                .fetch_all(&s.db)
        ),
        crate::timing::db(
            sqlx::query_scalar::<_, i64>(&count_sql)
                .bind(&q)
                .bind(&like)
                .bind(level)
                .bind(source)
                .bind(days)
                .bind(me.id)
                .bind(crate::sites::current())
                .fetch_one(&s.db)
        ),
    );
    let (rows, total) = match got {
        Ok(v) => v,
        Err(e) => return gate::internal(e),
    };
    let now = Utc::now();
    let base = |p: i64| {
        let mut u = format!("/admin/reports/activity-log?page={p}");
        for (k, v) in [
            ("q", q.as_str()),
            ("level", f.level.as_str()),
            ("source", f.source.as_str()),
            ("when", f.when.as_str()),
        ] {
            if !v.is_empty() {
                u.push_str(&format!("&{k}={}", gate::enc(v)));
            }
        }
        u
    };
    let (pages, next_href, range) = pager(page, total, base);
    let mut summary = Vec::new();
    if let Some(l) = level.and_then(activity::Level::parse) {
        summary.push(l.status().1.to_string());
    }
    if let Some(src) = source {
        summary.push(src.to_string());
    }
    if let Some(d) = days {
        summary.push(if d == 1 {
            "Today".into()
        } else {
            format!("Last {d} days")
        });
    }
    let active = summary.len();
    gate::render(&ActivityPage {
        shell,
        levels: std::iter::once(Choice::new("", "All levels", "", level.is_none()))
            .chain(
                [
                    activity::Level::Failed,
                    activity::Level::Warning,
                    activity::Level::Info,
                ]
                .iter()
                .map(|l| Choice::new(l.as_str(), l.status().1, "", level == Some(l.as_str()))),
            )
            .collect(),
        sources: std::iter::once(Choice::new("", "All sources", "", source.is_none()))
            .chain(
                activity::SOURCES
                    .iter()
                    .map(|x| Choice::new(x, x, "", source == Some(*x))),
            )
            .collect(),
        whens: [
            ("", "Any time"),
            ("today", "Today"),
            ("7", "Last 7 days"),
            ("30", "Last 30 days"),
        ]
        .iter()
        .map(|(v, l)| Choice::new(v, l, "", f.when == *v))
        .collect(),
        rows: rows
            .into_iter()
            .map(|(at, level, source, message)| {
                let (kind, word) = activity::Level::parse(&level)
                    .unwrap_or(activity::Level::Info)
                    .status();
                LogRow {
                    when: if fmt::is_today(at, now) {
                        format!("Today {}", fmt::clock(at))
                    } else if fmt::is_yesterday(at, now) {
                        format!("Yesterday {}", fmt::clock(at))
                    } else {
                        format!("{}, {}", fmt::day(at, now), fmt::clock(at))
                    },
                    kind,
                    word,
                    source,
                    message,
                }
            })
            .collect(),
        summary: if summary.is_empty() {
            "Nothing filtered".into()
        } else {
            summary.join(", ")
        },
        active,
        level: level.unwrap_or("").to_string(),
        source: source.unwrap_or("").to_string(),
        when: if days.is_some() {
            f.when.clone()
        } else {
            String::new()
        },
        q,
        pages,
        next_href,
        range,
    })
}

// ---- R03 Broken links ----------------------------------------------------------------------

pub struct LinkRow {
    pub title: String,
    pub url: String,
    pub page: String,
    pub page_href: String,
    pub section: String,
    pub what: &'static str,
    pub first_seen: String,
    pub actions: Vec<ActionItem>,
    pub fixed: bool,
}

#[derive(Template)]
#[template(path = "admin/reports/links.html")]
struct LinksPage {
    shell: Shell,
    rows: Vec<LinkRow>,
    fixed_month: i64,
    show_fixed: bool,
    open_count: i64,
    can_check: bool,
    notice: String,
    last_run: String,
    paging: Paging,
}

#[derive(Deserialize, Default)]
pub struct LinksQ {
    #[serde(default)]
    show: String,
    #[serde(default)]
    done: String,
    #[serde(default)]
    page: Option<i64>,
}

type LinkDbRow = (
    Uuid,
    Uuid,
    String,
    String,
    String,
    String,
    String,
    String,
    DateTime<Utc>,
    Option<DateTime<Utc>>,
);

pub async fn links(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Query(f): Query<LinksQ>,
) -> Response {
    let shell = match shell(&s, &me, "Broken links").await {
        Ok(sh) => sh,
        Err(r) => return r,
    };
    let show_fixed = f.show == "fixed";
    let got = tokio::try_join!(
        crate::timing::db(
            sqlx::query_as::<_, LinkDbRow>(
                "SELECT l.id, l.item_id, l.problem, l.url, l.link_text, l.section_id, l.section_label, i.title,
                        l.first_seen, l.fixed_at
                   FROM link_problem l JOIN content_item i ON i.id = l.item_id
                  WHERE CASE WHEN $1 THEN l.fixed_at > date_trunc('month', now())
                             ELSE l.fixed_at IS NULL AND l.ignored_at IS NULL END
                    AND i.site_id = COALESCE($4::uuid, site_only())
                  ORDER BY l.first_seen DESC, l.id LIMIT $2 OFFSET $3",
            )
            .bind(show_fixed)
            .bind(PER_PAGE)
            .bind((f.page.unwrap_or(1).clamp(1, 1000) - 1) * PER_PAGE)
            .bind(crate::sites::current())
            .fetch_all(&s.db)
        ),
        crate::timing::db(
            sqlx::query_as::<_, (i64, i64, Option<DateTime<Utc>>)>(
                "SELECT count(*) FILTER (WHERE l.fixed_at > date_trunc('month', now())),
                        count(*) FILTER (WHERE l.fixed_at IS NULL AND l.ignored_at IS NULL),
                        (SELECT NULLIF(last_run_at, '-infinity') FROM ops_schedule WHERE task = 'links.check')
                   FROM link_problem l JOIN content_item i ON i.id = l.item_id
                  WHERE i.site_id = COALESCE($1::uuid, site_only())",
            )
            .bind(crate::sites::current())
            .fetch_one(&s.db)
        ),
    );
    let (rows, (fixed_month, open_count, last_run)) = match got {
        Ok(v) => v,
        Err(e) => return gate::internal(e),
    };
    let now = Utc::now();
    let can_edit = me.can(permissions::CONTENT_EDIT);
    gate::render(&LinksPage {
        shell,
        rows: rows
            .into_iter()
            .map(
                |(id, item, problem, url, text, section_id, section_label, page, first, fixed)| {
                    let fix = if section_id.is_empty() {
                        format!("/admin/content/{item}/edit")
                    } else {
                        format!(
                            "/admin/content/{item}/edit?section={section_id}#section-{section_id}"
                        )
                    };
                    let mut actions = vec![ActionItem::link("Fix in place", "pencil", &fix)];
                    if can_edit && fixed.is_none() {
                        actions.push(ActionItem::post(
                            "Ignore",
                            "eye-off",
                            &format!("/admin/reports/broken-links/{id}/ignore"),
                        ));
                    }
                    LinkRow {
                        title: if text.is_empty() { url.clone() } else { text },
                        url,
                        page: untitled(&page),
                        page_href: format!("/admin/content/{item}/edit"),
                        section: section_label,
                        what: checker::problem_words(&problem),
                        first_seen: fmt::day(fixed.unwrap_or(first), now),
                        actions,
                        fixed: fixed.is_some(),
                    }
                },
            )
            .collect(),
        fixed_month,
        show_fixed,
        open_count,
        can_check: can_edit,
        notice: match f.done.as_str() {
            "check" => {
                "The link checker is running. Reload in a minute to see what it found.".into()
            }
            "ignore" => "That link will not be reported again.".into(),
            _ => String::new(),
        },
        last_run: match last_run {
            Some(at) => format!("Last checked {}.", fmt::when(at, now).to_lowercase()),
            None => String::new(),
        },
        paging: paging(
            f.page.unwrap_or(1).clamp(1, 1000),
            if show_fixed { fixed_month } else { open_count },
            |p| {
                if show_fixed {
                    format!("/admin/reports/broken-links?show=fixed&page={p}")
                } else {
                    format!("/admin/reports/broken-links?page={p}")
                }
            },
        ),
    })
}

pub async fn check_links(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &s) {
        return r;
    }
    if let Err(r) = gate::require(&s, &me, permissions::CONTENT_EDIT, "Broken links").await {
        return r;
    }
    if let Err(e) = jobs::enqueue(
        &s.db,
        Job::new(checker::JOB_ALL, serde_json::json!({})).dedupe(checker::JOB_ALL),
    )
    .await
    {
        return gate::internal(e);
    }
    gate::see_other("/admin/reports/broken-links?done=check")
}

pub async fn ignore_link(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &s) {
        return r;
    }
    if let Err(r) = gate::require(&s, &me, permissions::CONTENT_EDIT, "Broken links").await {
        return r;
    }
    let n = match crate::timing::db(
        sqlx::query(
            "UPDATE link_problem l SET ignored_at = now(), ignored_by = $2
              WHERE l.id = $1 AND l.ignored_at IS NULL
                AND EXISTS (SELECT 1 FROM content_item i WHERE i.id = l.item_id
                               AND i.site_id = COALESCE($3::uuid, site_only()))",
        )
        .bind(id)
        .bind(me.id)
        .bind(crate::sites::current())
        .execute(&s.db),
    )
    .await
    {
        Ok(r) => r.rows_affected(),
        Err(e) => return gate::internal(e),
    };
    if n == 0 {
        return gate::not_found();
    }
    gate::see_other("/admin/reports/broken-links?done=ignore")
}

// ---- R05 Not found ---------------------------------------------------------------------------

pub struct MissRow {
    pub path: String,
    pub hits: String,
    pub bar: i64,
    pub from: String,
    pub href: String,
    pub open: bool,
}

#[derive(Template)]
#[template(path = "admin/reports/not_found.html")]
struct NotFoundPage {
    shell: Shell,
    rows: Vec<MissRow>,
    /// The inline "Make a redirect" form: (from, to, error).
    form: Option<(String, String, String)>,
    /// They may make redirects (`structure.change`); without it the report only lists.
    can_redirect: bool,
    notice: String,
    total: i64,
    paging: Paging,
}

#[derive(Deserialize, Default)]
pub struct NotFoundQ {
    #[serde(default)]
    redirect: String,
    #[serde(default)]
    done: String,
    #[serde(default)]
    page: Option<i64>,
}

async fn not_found_page(
    s: &AppState,
    me: &crate::auth::CurrentPrincipal,
    form: Option<(String, String, String)>,
    notice: String,
    status: StatusCode,
    page: i64,
) -> Response {
    let page = page.clamp(1, 1000);
    let can_redirect = me.can(crate::permissions::STRUCTURE_CHANGE);
    let form = form.filter(|_| can_redirect);
    let shell = match shell(s, me, "Not found").await {
        Ok(sh) => sh,
        Err(r) => return r,
    };
    let got = tokio::try_join!(
        crate::timing::db(
            sqlx::query_as::<_, (String, i64, Option<String>)>(
                "SELECT n.path, n.hits, NULLIF(n.referrer, '') FROM not_found_30d n
                  WHERE n.site_id = COALESCE($3::uuid, site_only())
                    AND NOT EXISTS (SELECT 1 FROM redirect r
                                     WHERE r.site_id = n.site_id AND r.from_path = n.path)
                  ORDER BY n.hits DESC, n.path LIMIT $1 OFFSET $2",
            )
            .bind(PER_PAGE)
            .bind((page - 1) * PER_PAGE)
            .bind(crate::sites::current())
            .fetch_all(&s.db)
        ),
        crate::timing::db(
            sqlx::query_scalar::<_, i64>(
                "SELECT coalesce(max(hits), 0)::bigint FROM not_found_30d n
                  WHERE n.site_id = COALESCE($1::uuid, site_only())
                    AND NOT EXISTS (SELECT 1 FROM redirect r
                                     WHERE r.site_id = n.site_id AND r.from_path = n.path)"
            )
            .bind(crate::sites::current())
            .fetch_one(&s.db)
        ),
        crate::timing::db(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM not_found_30d n
                  WHERE n.site_id = COALESCE($1::uuid, site_only())
                    AND NOT EXISTS (SELECT 1 FROM redirect r
                                     WHERE r.site_id = n.site_id AND r.from_path = n.path)"
            )
            .bind(crate::sites::current())
            .fetch_one(&s.db)
        ),
    );
    let (rows, top, total) = match got {
        Ok(v) => v,
        Err(e) => return gate::internal(e),
    };
    let top = top.max(1);
    let open_path = form.as_ref().map(|f| f.0.clone()).unwrap_or_default();
    let page_view = NotFoundPage {
        shell,
        rows: rows
            .into_iter()
            .map(|(path, hits, from)| MissRow {
                href: format!(
                    "/admin/reports/not-found?redirect={}#make",
                    gate::enc(&path)
                ),
                open: path == open_path,
                bar: ((hits * 100) / top).clamp(2, 100),
                hits: fmt::num(hits),
                from: from.unwrap_or_else(|| "Typed or bookmarked".into()),
                path,
            })
            .collect(),
        form,
        can_redirect,
        notice,
        total,
        paging: paging(page, total, |p| {
            format!("/admin/reports/not-found?page={p}")
        }),
    };
    gate::render_status(status, &page_view)
}

pub async fn not_found(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Query(f): Query<NotFoundQ>,
) -> Response {
    let form = (!f.redirect.is_empty()).then(|| (f.redirect.clone(), String::new(), String::new()));
    let notice = match f.done.as_str() {
        "" => String::new(),
        from => format!("Visitors to {from} now go to the new address."),
    };
    not_found_page(&s, &me, form, notice, StatusCode::OK, f.page.unwrap_or(1)).await
}

#[derive(Deserialize)]
pub struct RedirectForm {
    #[serde(default)]
    from: String,
    #[serde(default)]
    to: String,
}

pub async fn make_redirect(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Form(f): Form<RedirectForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &s) {
        return r;
    }
    let error = if f.to.trim().is_empty() {
        "Enter the address visitors should go to instead, like /services/parking.".to_string()
    } else {
        let actor = crate::content::Actor::from_principal(&me);
        match crate::content::redirects::create(
            &s.db,
            &actor,
            crate::content::redirects::CreateInput {
                from_path: f.from.clone(),
                to_path: f.to.trim().to_string(),
                status_code: 301,
            },
        )
        .await
        {
            Ok(r) => {
                crate::checks::activity::log(
                    &s.db,
                    activity::Level::Info,
                    "Publishing",
                    &format!(
                        "Redirect made from {} to {} (Not found report).",
                        r.from_path, r.to_path
                    ),
                )
                .await;
                return gate::see_other(&format!(
                    "/admin/reports/not-found?done={}",
                    gate::enc(&r.from_path)
                ));
            }
            Err(p) if p.status == StatusCode::FORBIDDEN => {
                return gate::forbidden(&s, &me, "Redirects").await;
            }
            Err(p) => p
                .errors
                .first()
                .map(|e| e.message.clone())
                .or(p.detail.clone())
                .unwrap_or(p.title),
        }
    };
    not_found_page(
        &s,
        &me,
        Some((f.from, f.to, error)),
        String::new(),
        StatusCode::UNPROCESSABLE_ENTITY,
        1,
    )
    .await
}

// ---- R08 Inaccessible PDFs ------------------------------------------------------------------

pub struct PdfRow {
    pub file: String,
    pub file_href: String,
    pub sub: String,
    pub what: String,
    pub result: &'static str,
    pub severe: bool,
    pub used_on: String,
    pub used_href: String,
    pub visits: String,
    pub actions: Vec<ActionItem>,
}

#[derive(Template)]
#[template(path = "admin/reports/pdfs.html")]
struct PdfsPage {
    shell: Shell,
    chips: Vec<Chip>,
    rows: Vec<PdfRow>,
    failing: i64,
    total: i64,
    busy_pages: i64,
    can_check: bool,
    notice: String,
    paging: Paging,
}

#[derive(Deserialize, Default)]
pub struct FilterQ {
    #[serde(default)]
    page: Option<i64>,
    #[serde(default)]
    show: String,
    #[serde(default)]
    done: String,
}

type PdfDbRow = (
    Uuid,
    String,
    Option<i32>,
    DateTime<Utc>,
    String,
    String,
    Vec<String>,
    Option<Uuid>,
    Option<String>,
    i64,
);

/// The failing PDFs, the report's page of them (or the CSV's all). The site is worked out
/// once per statement (`checks::site_once`).
async fn pdf_list(
    s: &AppState,
    show: &str,
    limit: i64,
    offset: i64,
) -> Result<Vec<PdfDbRow>, sqlx::Error> {
    let result = match show {
        "cannot_read" | "hard_to_follow" | "cannot_fill" => Some(show),
        _ => None,
    };
    crate::timing::db(
        sqlx::query_as::<_, PdfDbRow>(
            "WITH used AS (
                     SELECT DISTINCT ON (u.media_id) u.media_id, i.id, i.title, i.path
                       FROM pdf_check c JOIN media_usage u ON u.media_id = c.media_id
                       JOIN content_item i ON i.id = u.item_id
                      WHERE c.result <> 'ok' AND i.trashed_at IS NULL
                        AND i.site_id = (SELECT COALESCE($4::uuid, site_only()))
                      ORDER BY u.media_id, i.published_at DESC NULLS LAST)
                 SELECT m.id, m.filename, c.pages, m.created_at,
                        coalesce(NULLIF(pe.name, ''), pe.email, a.name, 'someone'),
                        c.result, c.problems, used.id, used.title, coalesce(v.visits_30d, 0)
                   FROM pdf_check c JOIN media m ON m.id = c.media_id
                   LEFT JOIN person pe ON pe.id = m.uploaded_by
                   LEFT JOIN agent a ON a.id = m.uploaded_by
                   LEFT JOIN used ON used.media_id = c.media_id
                   LEFT JOIN page_visits v ON v.site_id = m.site_id AND v.path = used.path
                  WHERE c.result <> 'ok' AND ($1::text IS NULL OR c.result = $1)
                    AND m.site_id = (SELECT COALESCE($4::uuid, site_only()))
                  ORDER BY coalesce(v.visits_30d, 0) DESC, m.filename, m.id LIMIT $2 OFFSET $3",
        )
        .bind(result)
        .bind(limit)
        .bind(offset)
        .bind(crate::sites::current())
        .fetch_all(&s.db),
    )
    .await
}

/// R08's counts: every failing PDF, each chip's, all PDFs, and the failing ones on a page with
/// over 100 visits a month.
#[derive(Clone)]
struct PdfCounts {
    failing: i64,
    cannot_read: i64,
    hard_to_follow: i64,
    cannot_fill: i64,
    busy: i64,
    total: i64,
}

impl PdfCounts {
    fn of(&self, result: &str) -> i64 {
        match result {
            "cannot_read" => self.cannot_read,
            "hard_to_follow" => self.hard_to_follow,
            "cannot_fill" => self.cannot_fill,
            _ => 0,
        }
    }
}

/// One line of [`pdf_report`]: the counts, and a row of the page when there is one.
#[derive(sqlx::FromRow)]
struct PdfReportLine {
    failing: i64,
    cannot_read: i64,
    hard_to_follow: i64,
    cannot_fill: i64,
    busy: i64,
    total: i64,
    media_id: Option<Uuid>,
    filename: Option<String>,
    pages: Option<i32>,
    created_at: Option<DateTime<Utc>>,
    by: Option<String>,
    result: Option<String>,
    problems: Option<Vec<String>>,
    used_id: Option<Uuid>,
    used_title: Option<String>,
    visits: Option<i64>,
}

/// The HTML report's page of rows and its counts, in one statement: the counts and the rows
/// share one pass over the failing PDFs and the pages they are on (as four statements they
/// joined those twice: about 5.8 ms where this takes 3). The counts come on every line, and
/// on one line with no row when the page is past the end. Same rows and counts as
/// [`pdf_list`] and the four statements it replaced, checked on the reference seed.
async fn pdf_report(
    s: &AppState,
    show: &str,
    limit: i64,
    offset: i64,
) -> Result<(Vec<PdfDbRow>, PdfCounts), sqlx::Error> {
    let result = match show {
        "cannot_read" | "hard_to_follow" | "cannot_fill" => Some(show),
        _ => None,
    };
    let lines: Vec<PdfReportLine> = crate::timing::db(
        sqlx::query_as(
            "WITH f AS (
                 SELECT c.media_id, c.result, c.pages, c.problems,
                        m.filename, m.created_at, m.uploaded_by
                   FROM pdf_check c JOIN media m ON m.id = c.media_id
                  WHERE c.result <> 'ok' AND m.site_id = (SELECT COALESCE($4::uuid, site_only()))),
              -- Every page a failing PDF is on, in the trash or not, with its visits.
              on_page AS (
                 SELECT u.media_id, i.id, i.title, i.published_at,
                        i.trashed_at IS NULL AS kept, v.visits_30d
                   FROM f JOIN media_usage u ON u.media_id = f.media_id
                   JOIN content_item i ON i.id = u.item_id
                    AND i.site_id = (SELECT COALESCE($4::uuid, site_only()))
                   LEFT JOIN page_visits v ON v.site_id = i.site_id AND v.path = i.path),
              -- The page each is listed with: the newest published one not in the trash.
              used AS (
                 SELECT DISTINCT ON (media_id) media_id, id, title, visits_30d
                   FROM on_page WHERE kept
                  ORDER BY media_id, published_at DESC NULLS LAST)
             SELECT k.failing, k.cannot_read, k.hard_to_follow, k.cannot_fill, k.busy, k.total,
                    r.media_id, r.filename, r.pages, r.created_at, r.by, r.result, r.problems,
                    r.used_id, r.used_title, r.visits
               FROM (SELECT count(*) AS failing,
                            count(*) FILTER (WHERE result = 'cannot_read') AS cannot_read,
                            count(*) FILTER (WHERE result = 'hard_to_follow') AS hard_to_follow,
                            count(*) FILTER (WHERE result = 'cannot_fill') AS cannot_fill,
                            (SELECT count(DISTINCT media_id) FROM on_page
                              WHERE visits_30d > 100) AS busy,
                            (SELECT count(*) FROM media
                              WHERE site_id = (SELECT COALESCE($4::uuid, site_only()))
                                AND mime = 'application/pdf') AS total
                       FROM f) k
               LEFT JOIN LATERAL (
                    SELECT f.media_id, f.filename, f.pages, f.created_at,
                           coalesce(NULLIF(pe.name, ''), pe.email, a.name, 'someone') AS by,
                           f.result, f.problems, used.id AS used_id, used.title AS used_title,
                           coalesce(used.visits_30d, 0) AS visits
                      FROM f LEFT JOIN used ON used.media_id = f.media_id
                      LEFT JOIN person pe ON pe.id = f.uploaded_by
                      LEFT JOIN agent a ON a.id = f.uploaded_by
                     WHERE $1::text IS NULL OR f.result = $1
                     ORDER BY coalesce(used.visits_30d, 0) DESC, f.filename, f.media_id
                     LIMIT $2 OFFSET $3) r ON true",
        )
        .bind(result)
        .bind(limit)
        .bind(offset)
        .bind(crate::sites::current())
        .fetch_all(&s.db),
    )
    .await?;
    let counts = lines.first().map_or(
        PdfCounts {
            failing: 0,
            cannot_read: 0,
            hard_to_follow: 0,
            cannot_fill: 0,
            busy: 0,
            total: 0,
        },
        |l| PdfCounts {
            failing: l.failing,
            cannot_read: l.cannot_read,
            hard_to_follow: l.hard_to_follow,
            cannot_fill: l.cannot_fill,
            busy: l.busy,
            total: l.total,
        },
    );
    let rows = lines
        .into_iter()
        .filter_map(|l| {
            Some((
                l.media_id?,
                l.filename?,
                l.pages,
                l.created_at?,
                l.by?,
                l.result?,
                l.problems?,
                l.used_id,
                l.used_title,
                l.visits?,
            ))
        })
        .collect();
    Ok((rows, counts))
}

pub async fn pdfs(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Query(f): Query<FilterQ>,
) -> Response {
    let shell = match shell(&s, &me, "Inaccessible PDFs").await {
        Ok(sh) => sh,
        Err(r) => return r,
    };
    let page = f.page.unwrap_or(1).clamp(1, 1000);
    static CACHE: cache::Cache<(Vec<PdfDbRow>, PdfCounts)> = cache::Cache::new();
    let report = pdf_report(&s, &f.show, PER_PAGE, (page - 1) * PER_PAGE);
    let (rows, counts) = match CACHE.get(format!("{}/{page}", f.show), report).await {
        Ok(v) => v,
        Err(e) => return gate::internal(e),
    };
    let (failing, total, busy) = (counts.failing, counts.total, counts.busy);
    let count = |r: &str| counts.of(r);
    let now = Utc::now();
    let chip = |label: &str, key: &str, n: i64| {
        Chip::new(
            label,
            &fmt::num(n),
            &if key.is_empty() {
                "/admin/reports/inaccessible-pdfs".to_string()
            } else {
                format!("/admin/reports/inaccessible-pdfs?show={key}")
            },
            f.show == key
                || (key.is_empty()
                    && !["cannot_read", "hard_to_follow", "cannot_fill"]
                        .contains(&f.show.as_str())),
        )
    };
    gate::render(&PdfsPage {
        shell,
        chips: vec![
            chip("All", "", failing),
            chip("Cannot be read", "cannot_read", count("cannot_read")),
            chip("Hard to follow", "hard_to_follow", count("hard_to_follow")),
            chip("Forms without labels", "cannot_fill", count("cannot_fill")),
        ],
        rows: rows
            .into_iter()
            .map(
                |(id, name, pages, at, by, result, problems, used, used_title, visits)| PdfRow {
                    file_href: format!("/admin/media/{id}"),
                    sub: format!(
                        "{} · added by {by}, {}",
                        pages.map_or("Pages unknown".into(), |p| fmt::count(
                            p as i64, "page", "pages"
                        )),
                        fmt::day(at, now)
                    ),
                    file: name.clone(),
                    what: problems.first().cloned().unwrap_or_default()
                        + &if problems.len() > 1 {
                            format!(" (and {} more)", problems.len() - 1)
                        } else {
                            String::new()
                        },
                    severe: matches!(
                        result.as_str(),
                        "cannot_read" | "cannot_fill" | "damaged" | "missing"
                    ),
                    result: pdf::result_words(&result),
                    used_on: used_title.map(|t| untitled(&t)).unwrap_or_default(),
                    used_href: used
                        .map(|u| format!("/admin/content/{u}/edit"))
                        .unwrap_or_default(),
                    visits: fmt::num(visits),
                    actions: vec![
                        ActionItem::link(
                            "Replace file",
                            "upload",
                            &format!("/admin/media/{id}/replace"),
                        ),
                        ActionItem::link("Make it a page", "file-text", "/admin/content/new"),
                    ],
                },
            )
            .collect(),
        failing,
        total,
        busy_pages: busy,
        paging: {
            let key = match f.show.as_str() {
                "cannot_read" | "hard_to_follow" | "cannot_fill" => f.show.clone(),
                _ => String::new(),
            };
            let n = if key.is_empty() { failing } else { count(&key) };
            paging(page, n, |p| {
                if key.is_empty() {
                    format!("/admin/reports/inaccessible-pdfs?page={p}")
                } else {
                    format!("/admin/reports/inaccessible-pdfs?show={key}&page={p}")
                }
            })
        },
        can_check: me.can(permissions::CONTENT_EDIT),
        notice: if f.done == "check" {
            "The PDF check is running. Reload in a minute to see what it found.".into()
        } else {
            String::new()
        },
    })
}

fn csv_response(name: &str, body: String) -> Response {
    let mut r = body.into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    r
}

pub async fn pdfs_csv(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Query(f): Query<FilterQ>,
) -> Response {
    if let Err(r) = gate::require(&s, &me, permissions::REPORTS_VIEW, "Reports").await {
        return r;
    }
    // The rows only: the CSV has no counts.
    static CACHE: cache::Cache<Vec<PdfDbRow>> = cache::Cache::new();
    let rows = match CACHE
        .get(f.show.clone(), pdf_list(&s, &f.show, 5000, 0))
        .await
    {
        Ok(v) => v,
        Err(e) => return gate::internal(e),
    };
    let mut out = String::from("File,Pages,Result,What is wrong,Used on,Visits in 30 days\n");
    for (_, name, pages, _, _, result, problems, _, used, visits) in rows {
        out.push_str(&format!(
            "{},{},{},{},{},{}\n",
            csv(&name),
            pages.map(|p| p.to_string()).unwrap_or_default(),
            csv(pdf::result_words(&result)),
            csv(&problems.join(". ")),
            csv(&used.unwrap_or_default()),
            visits
        ));
    }
    csv_response("inaccessible-pdfs.csv", out)
}

pub async fn check_pdfs(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &s) {
        return r;
    }
    if let Err(r) = gate::require(&s, &me, permissions::CONTENT_EDIT, "Inaccessible PDFs").await {
        return r;
    }
    if let Err(e) = jobs::enqueue(
        &s.db,
        Job::new(pdf::JOB_ALL, serde_json::json!({})).dedupe(pdf::JOB_ALL),
    )
    .await
    {
        return gate::internal(e);
    }
    gate::see_other("/admin/reports/inaccessible-pdfs?done=check")
}

// ---- R09 Pages with accessibility issues ------------------------------------------------------

pub struct IssueRow {
    pub title: String,
    pub href: String,
    pub type_label: String,
    pub issues: i64,
    pub what: String,
    pub blocks: bool,
    pub editor: String,
    pub visits: String,
}

#[derive(Template)]
#[template(path = "admin/reports/pages.html")]
struct PagesPage {
    shell: Shell,
    chips: Vec<Chip>,
    rows: Vec<IssueRow>,
    pages: i64,
    issues: i64,
    blocking: i64,
    published: i64,
    scan_note: String,
    can_scan: bool,
    notice: String,
    paging: Paging,
}

type PageDbRow = (Uuid, String, String, i32, Uuid, bool, String, i64);

/// R09's page of rows, its totals (pages, problems, blocking, mine, scanned) and the published
/// page count.
type PageReport = (Vec<PageDbRow>, (i64, i64, i64, i64, i64), i64);

/// The pages with problems, the report's page of them (or the CSV's all).
async fn page_list(
    s: &AppState,
    me: uuid::Uuid,
    show: &str,
    limit: i64,
    offset: i64,
) -> Result<Vec<PageDbRow>, sqlx::Error> {
    let filter = match show {
        "blocks" => "AND c.blocks",
        "harder" => "AND NOT c.blocks",
        "mine" => "AND (i.created_by = $2 OR i.updated_by = $2)",
        _ => "",
    };
    // Each checked page's item is looked up by its key (`OFFSET 0` keeps it a lookup), as in
    // `checks::live`: a few hundred lookups where a join read every item on the site.
    let sql = format!(
        "WITH c AS (
             SELECT pc.item_id, pc.problems,
                    pc.item_id IN (SELECT a.item_id FROM a11y_issue a WHERE a.severity = 'error') AS blocks
               FROM a11y_page_check pc
              WHERE pc.site_id = (SELECT COALESCE($4::uuid, site_only())) AND pc.problems > 0)
         SELECT i.id, i.title, coalesce(t.label, i.type), c.problems, i.updated_by, c.blocks,
                coalesce((SELECT string_agg(x.title, '. ') FROM (
                    SELECT DISTINCT ON (a.title) a.title, a.n FROM a11y_issue a
                     WHERE a.item_id = i.id ORDER BY a.title, a.n) x), ''),
                coalesce(v.visits_30d, 0)
           FROM c
           CROSS JOIN LATERAL (SELECT id, title, type, site_id, path, created_by, updated_by
                                 FROM content_item
                                WHERE id = c.item_id AND trashed_at IS NULL
                                  AND published_revision_id IS NOT NULL OFFSET 0) i
           LEFT JOIN content_type t ON t.machine_name = i.type AND t.site_id = i.site_id
           LEFT JOIN page_visits v ON v.site_id = i.site_id AND v.path = i.path
          WHERE $2::uuid IS NOT NULL {filter}
          ORDER BY c.blocks DESC, c.problems * ln(coalesce(v.visits_30d, 0) + 2.718) DESC, i.title, i.id
          LIMIT $1 OFFSET $3"
    );
    crate::timing::db(
        sqlx::query_as::<_, PageDbRow>(&sql)
            .bind(limit)
            .bind(me)
            .bind(offset)
            .bind(crate::sites::current())
            .fetch_all(&s.db),
    )
    .await
}

/// The report's totals and the published page count, in one statement.
async fn page_totals(
    s: &AppState,
    me: uuid::Uuid,
) -> Result<((i64, i64, i64, i64, i64), i64), sqlx::Error> {
    let sql = format!(
        // The same pages R04 counts (`LIVE`), so the two reports agree.
        // `IN` reads the error issues once; EXISTS in a FILTER probed them page by page.
        "SELECT count(*) FILTER (WHERE c.problems > 0),
                coalesce(sum(c.problems), 0)::bigint,
                count(*) FILTER (WHERE c.problems > 0 AND c.item_id IN (
                    SELECT a.item_id FROM a11y_issue a WHERE a.severity = 'error')),
                count(*) FILTER (WHERE c.problems > 0
                       AND (li.created_by = $1 OR li.updated_by = $1)),
                (SELECT count(*) FROM axe_scan x JOIN content_item xi ON xi.id = x.item_id
                  WHERE xi.site_id = (SELECT COALESCE($2::uuid, site_only()))),
                ({})
         {}",
        crate::admin::content::checks::published(2),
        crate::admin::content::checks::live(2)
    );
    let (pages, problems, blocking, mine, scanned, published): (i64, i64, i64, i64, i64, i64) =
        crate::timing::db(
            sqlx::query_as(&sql)
                .bind(me)
                .bind(crate::sites::current())
                .fetch_one(&s.db),
        )
        .await?;
    Ok(((pages, problems, blocking, mine, scanned), published))
}

/// The page of rows, the totals and the published count: the HTML report's data.
async fn page_rows(
    s: &AppState,
    me: uuid::Uuid,
    show: &str,
    limit: i64,
    offset: i64,
) -> Result<PageReport, sqlx::Error> {
    let (rows, (totals, published)) =
        tokio::try_join!(page_list(s, me, show, limit, offset), page_totals(s, me))?;
    Ok((rows, totals, published))
}

pub async fn pages(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Query(f): Query<FilterQ>,
) -> Response {
    let shell = match shell(&s, &me, "Pages with accessibility issues").await {
        Ok(sh) => sh,
        Err(r) => return r,
    };
    let page = f.page.unwrap_or(1).clamp(1, 1000);
    let (rows, (pages, issues, blocking, mine, scanned), published) = {
        // Per person: the "Mine" count and filter are theirs.
        static CACHE: cache::Cache<PageReport> = cache::Cache::new();
        let report = page_rows(&s, me.id, &f.show, PER_PAGE, (page - 1) * PER_PAGE);
        match CACHE
            .get(format!("{}/{}/{page}", me.id, f.show), report)
            .await
        {
            Ok(v) => v,
            Err(e) => return gate::internal(e),
        }
    };
    let ids: Vec<Uuid> = rows.iter().map(|r| r.4).collect();
    let names = match fmt::Names::load(&s.db, &ids).await {
        Ok(n) => n,
        Err(e) => return gate::internal(e),
    };
    let show = match f.show.as_str() {
        "blocks" | "harder" | "mine" => f.show.as_str(),
        _ => "",
    };
    let chip = |label: &str, key: &str, n: i64| {
        Chip::new(
            label,
            &fmt::num(n),
            &if key.is_empty() {
                "/admin/reports/pages-with-accessibility-issues".to_string()
            } else {
                format!("/admin/reports/pages-with-accessibility-issues?show={key}")
            },
            show == key,
        )
    };
    let total_shown = match show {
        "blocks" => blocking,
        "harder" => pages - blocking,
        "mine" => mine,
        _ => pages,
    };
    let axe = crate::checks::axe::setup().and_then(|s| s.missing());
    gate::render(&PagesPage {
        shell,
        chips: vec![
            chip("All", "", pages),
            chip("Blocks some visitors", "blocks", blocking),
            chip("Harder to use", "harder", pages - blocking),
            chip("Mine", "mine", mine),
        ],
        rows: rows
            .into_iter()
            .map(
                |(id, title, type_label, problems, editor, blocks, what, visits)| IssueRow {
                    title: untitled(&title),
                    href: format!("/admin/content/{id}/edit"),
                    type_label,
                    issues: problems as i64,
                    what,
                    blocks,
                    editor: names.name(editor),
                    visits: fmt::num(visits),
                },
            )
            .collect(),
        pages,
        issues,
        blocking,
        published,
        paging: paging(page, total_shown, |p| {
            if show.is_empty() {
                format!("/admin/reports/pages-with-accessibility-issues?page={p}")
            } else {
                format!("/admin/reports/pages-with-accessibility-issues?show={show}&page={p}")
            }
        }),
        scan_note: match axe {
            None => format!(
                "Pages are checked on every save, and the accessibility checker scans published pages nightly in a browser ({} scanned so far).",
                fmt::num(scanned)
            ),
            Some(_) => "Pages are checked on every save. The nightly check in a browser is off on this server; your host can turn it on.".into(),
        },
        can_scan: me.can(permissions::CONTENT_EDIT) && axe.is_none(),
        notice: if f.done == "scan" {
            "The browser scan is running. Reload in a few minutes to see what it found.".into()
        } else {
            String::new()
        },
    })
}

pub async fn pages_csv(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Query(f): Query<FilterQ>,
) -> Response {
    if let Err(r) = gate::require(&s, &me, permissions::REPORTS_VIEW, "Reports").await {
        return r;
    }
    // The rows only: the CSV has no totals.
    static CACHE: cache::Cache<Vec<PageDbRow>> = cache::Cache::new();
    let list = page_list(&s, me.id, &f.show, 5000, 0);
    let rows = match CACHE.get(format!("{}/{}", me.id, f.show), list).await {
        Ok(v) => v,
        Err(e) => return gate::internal(e),
    };
    let mut out = String::from("Page,Type,Issues,What is wrong,Result,Visits in 30 days\n");
    for (_, title, type_label, problems, _, blocks, what, visits) in rows {
        out.push_str(&format!(
            "{},{},{},{},{},{}\n",
            csv(&untitled(&title)),
            csv(&type_label),
            problems,
            csv(&what),
            if blocks {
                "Blocks some visitors"
            } else {
                "Harder to use"
            },
            visits
        ));
    }
    csv_response("pages-with-accessibility-issues.csv", out)
}

pub async fn scan_pages(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &s) {
        return r;
    }
    if let Err(r) = gate::require(&s, &me, permissions::CONTENT_EDIT, "Accessibility").await {
        return r;
    }
    if let Err(e) = jobs::enqueue(
        &s.db,
        Job::new(crate::checks::axe::JOB_ALL, serde_json::json!({}))
            .dedupe(crate::checks::axe::JOB_ALL),
    )
    .await
    {
        return gate::internal(e);
    }
    gate::see_other("/admin/reports/pages-with-accessibility-issues?done=scan")
}
