//! What people sent: the answers list (newest first, 25 a page), one answer, its files, and
//! the CSV, streamed in batches so a 50,000-answer export never sits in memory.

use super::{BASE, PAGE, Staff, count, href, html, post, see_other, shell, thousands};
use crate::AppState;
use crate::admin::structure::{PageResult, Query};
use crate::forms::api::{self as fapi, SUBMISSION_COLUMNS, SubmissionRow};
use crate::forms::{self as svc, FORMS_SUBMISSIONS_VIEW, Form, Kind};
use crate::manifest::{Kind as RouteKind, Route, Routes};
use crate::timing;
use askama::Template;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post as post_route};
use baseline_ui::{Choice, Crumb, Shell};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;

const LIST: &[&str] = &[
    "crates/baseline/templates/admin/forms/answers.html",
    "crates/baseline-ui/templates/kit/layout.html",
    "crates/baseline-ui/templates/kit/ui.html",
];
const ONE: &[&str] = &["crates/baseline/templates/admin/forms/answer.html"];

/// `baseline-loadtest id form_submission 0` (the pothole form's).
const SAMPLE: &str = "1e481a9d-dd6f-845a-bcc6-1618d335b4e5";

pub fn routes(r: Routes) -> Routes {
    let one = &[("name", "report_a_pothole")][..];
    let sub = &[("name", "report_a_pothole"), ("id", SAMPLE)][..];
    r.add(
        Route {
            path: "/admin/structure/forms/{name}/answers",
            params: one,
            templates: LIST,
            ..PAGE
        },
        get(list),
    )
    .add(
        Route {
            path: "/admin/structure/forms/{name}/answers.csv",
            params: one,
            kind: RouteKind::Text,
            ..PAGE
        },
        get(csv),
    )
    .add(
        Route {
            path: "/admin/structure/forms/{name}/answers/{id}",
            params: sub,
            templates: ONE,
            ..PAGE
        },
        get(one_answer),
    )
    .add(
        Route {
            params: sub,
            ..post("/admin/structure/forms/{name}/answers/{id}/delete", "")
        },
        post_route(delete),
    )
    .add(
        Route {
            params: one,
            ..post(
                "/admin/structure/forms/{name}/answers/delete",
                "id=00000000-0000-0000-0000-000000000000",
            )
        },
        post_route(delete_many),
    )
    .add(
        Route {
            path: "/admin/structure/forms/{name}/answers/{id}/files/{q}",
            params: &[
                ("name", "report_a_pothole"),
                ("id", SAMPLE),
                ("q", "qphoto1"),
            ],
            kind: RouteKind::Asset,
            // The seeded answers have no files in the store.
            load_test: false,
            ..PAGE
        },
        get(file),
    )
}

const PER_PAGE: i64 = 25;

/// `Dec 5, 2026, 3:12 pm` in `tz`.
fn when(at: DateTime<Utc>, tz: &str) -> String {
    use chrono::Timelike;
    let fmt = crate::admin::content::fmt::local(at, &crate::admin::content::fmt::tz(tz));
    let (pm, h12) = fmt.hour12();
    format!(
        "{}, {h12}:{:02} {}",
        fmt.format("%b %-d, %Y"),
        fmt.minute(),
        if pm { "pm" } else { "am" }
    )
}

async fn load(
    s: &AppState,
    staff: &Staff,
    name: &str,
) -> Result<(sqlx::pool::PoolConnection<sqlx::Postgres>, svc::Row), Response> {
    staff.need(s, FORMS_SUBMISSIONS_VIEW).await?;
    let mut c = s.db.acquire().await.map_err(crate::admin::gate::internal)?;
    let site = crate::theme::site_id(&mut c)
        .await
        .map_err(|p| crate::admin::structure::PageError(p).into_response())?;
    match svc::get(&mut c, site, name).await {
        Ok(r) => Ok((c, r)),
        Err(p) => Err(crate::admin::structure::PageError(p).into_response()),
    }
}

// --- Filters ----------------------------------------------------------------------------------

/// What the answers list shows: search (words, an email address or a reference), New or Read,
/// and a date range in the site's time zone.
#[derive(Clone, Default)]
struct Filter {
    q: String,
    show: String,
    from: String,
    to: String,
}

impl Filter {
    fn read(q: &crate::admin::structure::Form) -> Filter {
        let day = |k: &str| {
            let v = q.get(k).trim();
            chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d")
                .map(|_| v.to_owned())
                .unwrap_or_default()
        };
        Filter {
            q: q.get("q").trim().chars().take(200).collect(),
            show: match q.get("show") {
                "new" | "read" => q.get("show").to_owned(),
                _ => String::new(),
            },
            from: day("from"),
            to: day("to"),
        }
    }

    /// How many filters are in use (search apart), for the phone's Filters button.
    fn count(&self) -> usize {
        usize::from(!self.show.is_empty())
            + usize::from(!self.from.is_empty() || !self.to.is_empty())
    }

    fn any(&self) -> bool {
        !self.q.is_empty() || self.count() > 0
    }

    /// `q=…&show=…` for links that keep the filters.
    fn query(&self) -> String {
        let mut out = Vec::new();
        for (k, v) in [
            ("q", &self.q),
            ("show", &self.show),
            ("from", &self.from),
            ("to", &self.to),
        ] {
            if !v.is_empty() {
                out.push(format!("{k}={}", crate::admin::gate::enc(v)));
            }
        }
        out.join("&")
    }

    /// "New, Dec 1 to Dec 5" (the phone's one-line summary).
    fn summary(&self) -> String {
        let mut parts = Vec::new();
        match self.show.as_str() {
            "new" => parts.push("New".to_owned()),
            "read" => parts.push("Read".to_owned()),
            _ => {}
        }
        match (self.from.as_str(), self.to.as_str()) {
            ("", "") => {}
            (f, "") => parts.push(format!("from {f}")),
            ("", t) => parts.push(format!("up to {t}")),
            (f, t) => parts.push(format!("{f} to {t}")),
        }
        parts.join(", ")
    }

    /// ` AND …` for these filters.
    fn push(&self, qb: &mut QueryBuilder<'_, Postgres>) {
        let zone = crate::admin::content::fmt::tz(&crate::admin::content::fmt::site_zone_name());
        let at = |d: &str, plus: i64| {
            chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d")
                .ok()
                .and_then(|d| (d + chrono::Duration::days(plus)).and_hms_opt(0, 0, 0))
                .and_then(|n| crate::admin::content::fmt::from_local(n, &zone))
        };
        match self.show.as_str() {
            "new" => {
                qb.push(" AND read_at IS NULL");
            }
            "read" => {
                qb.push(" AND read_at IS NOT NULL");
            }
            _ => {}
        }
        if let Some(t) = at(&self.from, 0) {
            qb.push(" AND created_at >= ").push_bind(t);
        }
        if let Some(t) = at(&self.to, 1) {
            qb.push(" AND created_at < ").push_bind(t);
        }
        if !self.q.is_empty() {
            match svc::reference_hex(&self.q) {
                Some(hex) => {
                    qb.push(" AND right(replace(id::text, '-', ''), 8) = ")
                        .push_bind(hex);
                }
                None => {
                    qb.push(" AND words @@ plainto_tsquery('simple', ")
                        .push_bind(self.q.to_lowercase())
                        .push(")");
                }
            }
        }
    }
}

/// Where a page of answers starts.
enum Cursor {
    First,
    /// Older than this answer.
    Before(Uuid),
    /// Newer than this answer (Previous).
    After(Uuid),
}

async fn fetch(
    c: &mut sqlx::PgConnection,
    form: Uuid,
    f: &Filter,
    cursor: Cursor,
) -> Result<Vec<SubmissionRow>, crate::content::Problem> {
    let mut qb = QueryBuilder::<Postgres>::new(format!(
        "SELECT {SUBMISSION_COLUMNS} FROM form_submission WHERE form_id = "
    ));
    qb.push_bind(form);
    f.push(&mut qb);
    let after = matches!(cursor, Cursor::After(_));
    match cursor {
        Cursor::First => {}
        Cursor::Before(id) => {
            qb.push(
                " AND (created_at, id) < (SELECT created_at, id FROM form_submission WHERE id = ",
            )
            .push_bind(id)
            .push(" AND form_id = ")
            .push_bind(form)
            .push(")");
        }
        Cursor::After(id) => {
            qb.push(
                " AND (created_at, id) > (SELECT created_at, id FROM form_submission WHERE id = ",
            )
            .push_bind(id)
            .push(" AND form_id = ")
            .push_bind(form)
            .push(")");
        }
    }
    qb.push(if after {
        " ORDER BY created_at, id LIMIT "
    } else {
        " ORDER BY created_at DESC, id DESC LIMIT "
    })
    .push_bind(PER_PAGE);
    let mut rows: Vec<SubmissionRow> = timing::db(qb.build_query_as().fetch_all(&mut *c)).await?;
    if after {
        rows.reverse();
    }
    Ok(rows)
}

/// Matching answers newer than `first` (where this page starts), and in all; filtered counts
/// stop at [`COUNT_CAP`].
const COUNT_CAP: i64 = 1_000;

async fn count_filtered(
    c: &mut sqlx::PgConnection,
    form: Uuid,
    f: &Filter,
    newer_than: Option<(DateTime<Utc>, Uuid)>,
) -> Result<i64, crate::content::Problem> {
    let mut qb = QueryBuilder::<Postgres>::new(
        "SELECT count(*) FROM (SELECT 1 FROM form_submission WHERE form_id = ",
    );
    qb.push_bind(form);
    f.push(&mut qb);
    if let Some((at, id)) = newer_than {
        qb.push(" AND (created_at, id) > (")
            .push_bind(at)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    qb.push(" LIMIT ").push_bind(COUNT_CAP + 1).push(") capped");
    Ok(timing::db(qb.build_query_scalar().fetch_one(&mut *c)).await?)
}

/// The last day an answer sent at `at` is kept: "Dec 5, 2027".
fn kept_until(at: DateTime<Utc>, days: i64) -> String {
    crate::admin::content::fmt::local(
        at + chrono::Duration::days(days),
        &crate::admin::content::fmt::tz(&crate::admin::content::fmt::site_zone_name()),
    )
    .format("%b %-d, %Y")
    .to_string()
}

/// How long this form keeps answers: its own setting, never longer than the site's.
async fn keep_days(s: &AppState, f: &Form) -> i64 {
    let site = svc::site_keep_days(&s.db).await;
    f.keep_days.map_or(site, |d| i64::from(d).min(site))
}

// --- The list ---------------------------------------------------------------------------------

struct Line {
    id: String,
    href: String,
    when: String,
    first: String,
    rest: String,
    unread: bool,
    kept: String,
    reference: String,
    checked: bool,
}

#[derive(Template)]
#[template(path = "admin/forms/answers.html")]
struct ListPage {
    shell: Shell,
    title: String,
    base: String,
    lines: Vec<Line>,
    summary: String,
    zone: String,
    prev: String,
    next: String,
    csv: String,
    edit: String,
    total: i64,
    first_q: String,
    no_pages: Vec<baseline_ui::PageLink>,
    filter_q: String,
    show: Vec<Choice>,
    from: String,
    to: String,
    active: usize,
    filter_line: String,
    filtered: bool,
    keep_words: String,
    /// The bulk delete confirm: how many, their ids, and where Cancel goes.
    confirm: Option<(usize, Vec<String>, String)>,
    confirm_error: bool,
    deleted: String,
    /// How many rows are ticked as the page is drawn.
    ticked_n: usize,
    select_all: String,
    /// "267 answers for clinic@example.org", and the list without the search.
    search_line: String,
    clear_search: String,
}

/// The first answered question's text, and the next one's, for a row.
fn gist(f: &Form, answers: &Value) -> (String, String) {
    let mut it = f
        .questions
        .iter()
        .filter(|q| q.kind != Kind::File)
        .map(|q| svc::answer_text(q, answers.get(&q.id)))
        .filter(|t| !t.is_empty());
    let cut = |s: String| {
        if s.chars().count() > 90 {
            format!("{}…", s.chars().take(88).collect::<String>().trim_end())
        } else {
            s
        }
    };
    let a = it.next().map(cut).unwrap_or_else(|| "(no answers)".into());
    let b = it.next().map(cut).unwrap_or_default();
    (a, b)
}

async fn list(
    State(s): State<AppState>,
    staff: Staff,
    Path(name): Path<String>,
    Query(q): Query,
) -> PageResult {
    let (mut c, row) = match load(&s, &staff, &name).await {
        Ok(x) => x,
        Err(r) => return Ok(r),
    };
    let f = row.form();
    let tz = crate::admin::content::fmt::site_zone_name();
    let filter = Filter::read(&q);
    let cursor = if let Ok(a) = Uuid::parse_str(q.get("after")) {
        Cursor::After(a)
    } else if let Ok(b) = Uuid::parse_str(q.get("before")) {
        Cursor::Before(b)
    } else {
        Cursor::First
    };
    let paged = !matches!(cursor, Cursor::First);
    let rows = fetch(&mut c, f.id, &filter, cursor).await?;
    // Where this page starts, and how many match in all.
    let newer = match rows.first() {
        Some(first) if paged => {
            count_filtered(&mut c, f.id, &filter, Some((first.created_at, first.id))).await?
        }
        _ => 0,
    };
    let total = if filter.any() {
        count_filtered(&mut c, f.id, &filter, None).await?
    } else {
        row.submission_count
    };
    let total = total.max(newer + rows.len() as i64);
    let base = format!("{}/answers", href(&name));
    let fq = filter.query();
    let with = |extra: &str| {
        let mut parts: Vec<&str> = Vec::new();
        if !fq.is_empty() {
            parts.push(&fq);
        }
        if !extra.is_empty() {
            parts.push(extra);
        }
        if parts.is_empty() {
            base.clone()
        } else {
            format!("{base}?{}", parts.join("&"))
        }
    };
    let more_older = newer + (rows.len() as i64) < total;
    let summary = if rows.is_empty() {
        String::new()
    } else {
        let of = if filter.any() && total > COUNT_CAP {
            format!("{}+ answers", thousands(COUNT_CAP))
        } else {
            count(total, "answer", "answers")
        };
        format!(
            "{}–{} of {of}",
            thousands(newer + 1),
            thousands(newer + rows.len() as i64),
        )
    };
    // Rows ticked: every one (`tick=all`, Select all without script) or those being deleted.
    let tick_all = q.get("tick") == "all";
    let ticked: Vec<String> = q
        .all("id")
        .into_iter()
        .filter(|i| Uuid::parse_str(i).is_ok())
        .map(str::to_owned)
        .collect();
    let days = keep_days(&s, &f).await;
    let lines: Vec<Line> = rows
        .iter()
        .map(|r| {
            let (first, rest) = gist(&f, &r.answers);
            Line {
                id: r.id.to_string(),
                href: format!("{base}/{}", r.id),
                when: when(r.created_at, &tz),
                first,
                rest,
                unread: r.read_at.is_none(),
                kept: kept_until(r.created_at, days),
                reference: svc::reference(r.id),
                checked: tick_all || ticked.iter().any(|t| *t == r.id.to_string()),
            }
        })
        .collect();
    let prev = match rows.first() {
        Some(r) if newer > 0 => with(&format!("after={}", r.id)),
        _ => String::new(),
    };
    let next = match rows.last() {
        Some(r) if more_older => with(&format!("before={}", r.id)),
        _ => String::new(),
    };
    // The bulk delete confirm (`confirm=bulk&id=…`).
    let ids: Vec<String> = q
        .all("id")
        .into_iter()
        .filter(|i| Uuid::parse_str(i).is_ok())
        .map(str::to_owned)
        .collect();
    let (confirm, confirm_error) = if q.get("confirm") == "bulk" {
        if ids.is_empty() {
            (None, true)
        } else {
            (Some((ids.len(), ids, with(""))), false)
        }
    } else {
        (None, false)
    };
    let (shell, _) = shell(
        &mut c,
        &staff,
        vec![
            Crumb::link(
                f.label.clone(),
                if staff.can_change() {
                    href(&name)
                } else {
                    base.clone()
                },
            ),
            Crumb::here("Answers"),
        ],
    )
    .await?;
    let show = [("", "New and read"), ("new", "New"), ("read", "Read")]
        .iter()
        .map(|(v, l)| Choice::new(v, l, "", filter.show == *v))
        .collect();
    let ticked_n = lines.iter().filter(|l| l.checked).count();
    html(
        StatusCode::OK,
        crate::timing::render(&ListPage {
            shell,
            title: f.label.clone(),
            base: base.clone(),
            lines,
            summary,
            zone: crate::admin::content::fmt::zone_line(),
            prev,
            next,
            csv: format!("{}/answers.csv", href(&name)),
            edit: if staff.can_change() {
                href(&name)
            } else {
                String::new()
            },
            total: row.submission_count,
            first_q: f
                .questions
                .iter()
                .find(|q| q.kind != Kind::File)
                .map(|q| q.label.clone())
                .unwrap_or_else(|| "Answer".into()),
            no_pages: Vec::new(),
            filter_q: filter.q.clone(),
            show,
            from: filter.from.clone(),
            to: filter.to.clone(),
            active: filter.count(),
            filter_line: filter.summary(),
            filtered: filter.any(),
            keep_words: format!(
                "Each answer is kept for {} after it is sent, then deleted.",
                svc::days_words(days)
            ),
            confirm,
            confirm_error,
            ticked_n,
            select_all: with("tick=all"),
            search_line: if filter.q.is_empty() {
                String::new()
            } else if total > COUNT_CAP {
                format!("{}+ answers for {}", thousands(COUNT_CAP), filter.q)
            } else {
                format!("{} for {}", count(total, "answer", "answers"), filter.q)
            },
            clear_search: {
                let f2 = Filter {
                    q: String::new(),
                    ..filter.clone()
                };
                match f2.query() {
                    s if s.is_empty() => base.clone(),
                    s => format!("{base}?{s}"),
                }
            },
            deleted: match q.get("deleted").parse::<i64>() {
                Ok(n) if n > 0 => format!("Deleted {}.", count(n, "answer", "answers")),
                _ => String::new(),
            },
        }),
    )
}

/// `POST …/answers/delete`: the answers ticked on the list, after the confirm.
async fn delete_many(
    State(s): State<AppState>,
    staff: Staff,
    Path(name): Path<String>,
    f: crate::admin::structure::Form,
) -> PageResult {
    if let Err(r) = staff.need(&s, FORMS_SUBMISSIONS_VIEW).await {
        return Ok(r);
    }
    let ids: Vec<Uuid> = f
        .all("id")
        .into_iter()
        .filter_map(|i| Uuid::parse_str(i).ok())
        .take(500)
        .collect();
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let form = svc::get(&mut tx, site, &name).await?.form();
    let n = fapi::delete_many(&mut tx, &staff.actor, &form, &ids).await?;
    tx.commit().await?;
    let back = crate::admin::gate::safe_next(f.get("back"))
        .filter(|b| b.starts_with(&format!("{}/answers", href(&name))))
        .unwrap_or_else(|| format!("{}/answers", href(&name)));
    let sep = if back.contains('?') { '&' } else { '?' };
    Ok(see_other(&format!("{back}{sep}deleted={n}")))
}

// --- One answer -------------------------------------------------------------------------------

struct Item {
    question: String,
    answer: String,
    file: String,
}

#[derive(Template)]
#[template(path = "admin/forms/answer.html")]
struct OnePage {
    shell: Shell,
    title: String,
    form: String,
    sent: String,
    items: Vec<Item>,
    page: String,
    delete: String,
    confirm_href: String,
    confirming: bool,
    here: String,
    back: String,
    zone: String,
    kept: String,
    newer: String,
    older: String,
}

async fn neighbour(
    c: &mut sqlx::PgConnection,
    form: Uuid,
    r: &SubmissionRow,
    newer: bool,
) -> Result<Option<Uuid>, crate::content::Problem> {
    let sql = if newer {
        "SELECT id FROM form_submission WHERE form_id = $1 AND (created_at, id) > ($2, $3)
          ORDER BY created_at, id LIMIT 1"
    } else {
        "SELECT id FROM form_submission WHERE form_id = $1 AND (created_at, id) < ($2, $3)
          ORDER BY created_at DESC, id DESC LIMIT 1"
    };
    Ok(timing::db(
        sqlx::query_scalar(sql)
            .bind(form)
            .bind(r.created_at)
            .bind(r.id)
            .fetch_optional(&mut *c),
    )
    .await?)
}

async fn one_answer(
    State(s): State<AppState>,
    staff: Staff,
    Path((name, id)): Path<(String, String)>,
    Query(q): Query,
) -> PageResult {
    let (mut c, row) = match load(&s, &staff, &name).await {
        Ok(x) => x,
        Err(r) => return Ok(r),
    };
    let f = row.form();
    let Ok(id) = Uuid::parse_str(&id) else {
        return Ok(crate::admin::gate::not_found());
    };
    let r = fapi::read_one(&mut c, f.id, id, staff.actor.id).await?;
    let newer = neighbour(&mut c, f.id, &r, true).await?;
    let older = neighbour(&mut c, f.id, &r, false).await?;
    let tz = crate::admin::content::fmt::site_zone_name();
    let base = format!("{}/answers", href(&name));
    let title = format!("Answer {}", svc::reference(r.id));
    let (shell, _) = shell(
        &mut c,
        &staff,
        vec![
            Crumb::link(f.label.clone(), base.clone()),
            Crumb::here(title.clone()),
        ],
    )
    .await?;
    drop(c);
    let mut items: Vec<Item> = f
        .questions
        .iter()
        .map(|q| {
            let v = r.answers.get(&q.id);
            Item {
                question: q.label.clone(),
                answer: svc::answer_text(q, v),
                file: if q.kind == Kind::File && v.is_some_and(|v| v.get("key").is_some()) {
                    format!("{base}/{}/files/{}", r.id, q.id)
                } else {
                    String::new()
                },
            }
        })
        .collect();
    if let Value::Object(m) = &r.answers {
        for (k, v) in m {
            if f.question(k).is_none() {
                items.push(Item {
                    question: format!("Removed question ({k})"),
                    answer: match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    },
                    file: String::new(),
                });
            }
        }
    }
    let here = format!("{base}/{}", r.id);
    let days = keep_days(&s, &f).await;
    html(
        StatusCode::OK,
        crate::timing::render(&OnePage {
            shell,
            title,
            form: f.label.clone(),
            sent: when(r.created_at, &tz),
            items,
            page: r.page_path.clone(),
            delete: format!("{here}/delete"),
            confirm_href: format!("{here}?delete=1"),
            confirming: q.has("delete"),
            here,
            back: base.clone(),
            zone: crate::admin::content::fmt::zone_line(),
            kept: kept_until(r.created_at, days),
            newer: newer.map(|i| format!("{base}/{i}")).unwrap_or_default(),
            older: older.map(|i| format!("{base}/{i}")).unwrap_or_default(),
        }),
    )
}

async fn delete(
    State(s): State<AppState>,
    staff: Staff,
    Path((name, id)): Path<(String, String)>,
) -> PageResult {
    if let Err(r) = staff.need(&s, FORMS_SUBMISSIONS_VIEW).await {
        return Ok(r);
    }
    let Ok(id) = Uuid::parse_str(&id) else {
        return Ok(crate::admin::gate::not_found());
    };
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let f = svc::get(&mut tx, site, &name).await?.form();
    fapi::delete_one(&mut tx, &staff.actor, &f, id).await?;
    tx.commit().await?;
    Ok(see_other(&format!("{}/answers?deleted=1", href(&name))))
}

async fn file(
    State(s): State<AppState>,
    staff: Staff,
    Path((name, id, qid)): Path<(String, String, String)>,
) -> PageResult {
    let (mut c, row) = match load(&s, &staff, &name).await {
        Ok(x) => x,
        Err(r) => return Ok(r),
    };
    let Ok(id) = Uuid::parse_str(&id) else {
        return Ok(crate::admin::gate::not_found());
    };
    let answers: Option<Value> = timing::db(
        sqlx::query_scalar("SELECT answers FROM form_submission WHERE id = $1 AND form_id = $2")
            .bind(id)
            .bind(row.form().id)
            .fetch_optional(&mut *c),
    )
    .await?;
    drop(c);
    let Some(v) = answers.as_ref().and_then(|a| a.get(&qid)) else {
        return Ok(crate::admin::gate::not_found());
    };
    let key = v.get("key").and_then(Value::as_str).unwrap_or("");
    if !crate::media::keys::valid(key) {
        return Ok(crate::admin::gate::not_found());
    }
    let bytes = match crate::media::store().get(key).await {
        Ok(Some(b)) => b,
        Ok(None) => return Ok(crate::admin::gate::not_found()),
        Err(e) => return Ok(crate::admin::gate::internal(e)),
    };
    let ext = key.rsplit('.').next().unwrap_or("");
    let mime = crate::media::sniff::for_ext(ext).map_or("application/octet-stream", |t| t.mime);
    let filename: String = v
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("file")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || " ._-()".contains(*c))
        .collect();
    let mut r = Response::new(Body::from(bytes));
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(r)
}

// --- CSV --------------------------------------------------------------------------------------

/// One CSV cell: quoted, with formula starts defused (a spreadsheet must not run an answer).
fn cell(s: &str, out: &mut String) {
    let risky = s.starts_with(['=', '+', '-', '@', '\t', '\r']);
    out.push('"');
    if risky {
        out.push('\'');
    }
    for ch in s.chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push('"');
}

fn csv_row(cells: impl IntoIterator<Item = String>) -> String {
    let mut line = String::new();
    for (i, c) in cells.into_iter().enumerate() {
        if i > 0 {
            line.push(',');
        }
        cell(&c, &mut line);
    }
    line.push_str("\r\n");
    line
}

const BATCH: i64 = 1000;

async fn csv(State(s): State<AppState>, staff: Staff, Path(name): Path<String>) -> PageResult {
    let (c, row) = match load(&s, &staff, &name).await {
        Ok(x) => x,
        Err(r) => return Ok(r),
    };
    drop(c);
    let f = row.form();
    let mut head = vec![
        "Reference".to_owned(),
        "Sent (UTC)".to_owned(),
        "Page".to_owned(),
        "Read".to_owned(),
    ];
    head.extend(f.questions.iter().map(|q| q.label.clone()));
    // A byte-order mark, so spreadsheets read the accents right.
    let first = format!("\u{feff}{}", csv_row(head));
    let db = s.db.clone();
    let form = std::sync::Arc::new(f);
    // State: (rows still to come, the last row seen).
    let stream = futures_util::stream::unfold(
        (true, None::<(DateTime<Utc>, Uuid)>),
        move |(more, last)| {
            let db = db.clone();
            let form = form.clone();
            async move {
                if !more {
                    return None;
                }
                let rows: Result<Vec<SubmissionRow>, sqlx::Error> = sqlx::query_as(&format!(
                    "SELECT {SUBMISSION_COLUMNS} FROM form_submission
                      WHERE form_id = $1 AND ($2::timestamptz IS NULL OR (created_at, id) < ($2, $3))
                      ORDER BY created_at DESC, id DESC LIMIT $4"
                ))
                .bind(form.id)
                .bind(last.map(|l| l.0))
                .bind(last.map(|l| l.1))
                .bind(BATCH)
                .fetch_all(&db)
                .await;
                match rows {
                    Err(e) => {
                        tracing::error!(error = %e, "forms: CSV export failed part way");
                        Some((Err(std::io::Error::other(e)), (false, last)))
                    }
                    Ok(rows) => {
                        let done = (rows.len() as i64) < BATCH;
                        let next = rows.last().map(|r| (r.created_at, r.id));
                        let mut out = String::with_capacity(rows.len() * 160);
                        for r in &rows {
                            let mut cells = vec![
                                svc::reference(r.id),
                                r.created_at.format("%Y-%m-%d %H:%M:%S").to_string(),
                                r.page_path.clone(),
                                if r.read_at.is_some() { "yes" } else { "no" }.to_owned(),
                            ];
                            cells.extend(
                                form.questions
                                    .iter()
                                    .map(|q| svc::answer_text(q, r.answers.get(&q.id))),
                            );
                            out.push_str(&csv_row(cells));
                        }
                        if rows.is_empty() {
                            return None;
                        }
                        Some((Ok(Bytes::from(out)), (!done, next.or(last))))
                    }
                }
            }
        },
    );
    let head_chunk = futures_util::stream::once(async move { Ok(Bytes::from(first)) });
    let body = Body::from_stream(futures_util::StreamExt::chain(head_chunk, stream));
    let mut r = Response::new(body);
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!(
        "attachment; filename=\"{}-answers.csv\"",
        row.form().machine_name
    )) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    let _ = BASE;
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_cells_are_quoted_and_defused() {
        assert_eq!(
            csv_row(vec!["a\"b".into(), "=SUM(A1)".into(), "x,y".into()]),
            "\"a\"\"b\",\"'=SUM(A1)\",\"x,y\"\r\n"
        );
    }

    #[test]
    fn times_are_local() {
        let at = DateTime::parse_from_rfc3339("2026-12-05T20:12:00Z")
            .unwrap()
            .to_utc();
        assert_eq!(when(at, "UTC"), "Dec 5, 2026, 8:12 pm");
        assert_eq!(when(at, "America/Toronto"), "Dec 5, 2026, 3:12 pm");
    }
}
