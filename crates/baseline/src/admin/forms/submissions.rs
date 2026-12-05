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
use baseline_ui::{Crumb, Shell};
use chrono::{DateTime, Utc};
use serde_json::Value;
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

/// The site's time zone, for "Dec 5, 2026, 3:12 pm".
async fn zone(c: &mut sqlx::PgConnection) -> Result<String, crate::content::Problem> {
    Ok(timing::db(
        sqlx::query_scalar("SELECT time_zone FROM site ORDER BY created_at, id LIMIT 1")
            .fetch_one(c),
    )
    .await?)
}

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

// --- The list ---------------------------------------------------------------------------------

struct Line {
    href: String,
    when: String,
    first: String,
    rest: String,
    unread: bool,
}

#[derive(Template)]
#[template(path = "admin/forms/answers.html")]
struct ListPage {
    shell: Shell,
    title: String,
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
    let tz = zone(&mut c).await?;
    let before = Uuid::parse_str(q.get("before")).ok();
    let after = Uuid::parse_str(q.get("after")).ok();
    let mut rows: Vec<SubmissionRow> = if let Some(a) = after {
        // Going back: the 25 just newer than `after`, oldest first, then turned round.
        let mut r: Vec<SubmissionRow> = timing::db(
            sqlx::query_as(&format!(
                "SELECT {SUBMISSION_COLUMNS} FROM form_submission
                  WHERE form_id = $1
                    AND (created_at, id) > (SELECT created_at, id FROM form_submission WHERE id = $2)
                  ORDER BY created_at, id LIMIT $3"
            ))
            .bind(f.id)
            .bind(a)
            .bind(PER_PAGE)
            .fetch_all(&mut *c),
        )
        .await?;
        r.reverse();
        r
    } else {
        fapi::page(&mut c, f.id, before, PER_PAGE).await?
    };
    // Where this page starts: how many are newer than its first row (index-only).
    let newer: i64 = match rows.first() {
        Some(first) if before.is_some() || after.is_some() => {
            timing::db(
                sqlx::query_scalar(
                    "SELECT count(*) FROM form_submission
                  WHERE form_id = $1 AND (created_at, id) > ($2, $3)",
                )
                .bind(f.id)
                .bind(first.created_at)
                .bind(first.id)
                .fetch_one(&mut *c),
            )
            .await?
        }
        _ => 0,
    };
    let total = row.submission_count.max(newer + rows.len() as i64);
    rows.truncate(PER_PAGE as usize);
    let (shell, _) = shell(
        &mut c,
        &staff,
        vec![
            Crumb::link(
                f.label.clone(),
                if staff.can_change() {
                    href(&name)
                } else {
                    format!("{}/answers", href(&name))
                },
            ),
            Crumb::here("Answers"),
        ],
    )
    .await?;
    let base = format!("{}/answers", href(&name));
    let more_older = newer + (rows.len() as i64) < total;
    let summary = if rows.is_empty() {
        "No answers yet".into()
    } else {
        format!(
            "{}–{} of {}",
            thousands(newer + 1),
            thousands(newer + rows.len() as i64),
            count(total, "answer", "answers")
        )
    };
    let lines = rows
        .iter()
        .map(|r| {
            let (first, rest) = gist(&f, &r.answers);
            Line {
                href: format!("{base}/{}", r.id),
                when: when(r.created_at, &tz),
                first,
                rest,
                unread: r.read_at.is_none(),
            }
        })
        .collect();
    let prev = match rows.first() {
        Some(r) if newer > 0 => format!("{base}?after={}", r.id),
        _ => String::new(),
    };
    let next = match rows.last() {
        Some(r) if more_older => format!("{base}?before={}", r.id),
        _ => String::new(),
    };
    html(
        StatusCode::OK,
        crate::timing::render(&ListPage {
            shell,
            title: f.label.clone(),
            lines,
            summary,
            zone: crate::admin::content::fmt::tz_words(&tz),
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
        }),
    )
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
    items: Vec<Item>,
    page: String,
    delete: String,
    back: String,
    zone: String,
}

async fn one_answer(
    State(s): State<AppState>,
    staff: Staff,
    Path((name, id)): Path<(String, String)>,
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
    let tz = zone(&mut c).await?;
    let base = format!("{}/answers", href(&name));
    let title = format!("Sent {}", when(r.created_at, &tz));
    let (shell, _) = shell(
        &mut c,
        &staff,
        vec![
            Crumb::link(f.label.clone(), base.clone()),
            Crumb::here(title.clone()),
        ],
    )
    .await?;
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
    html(
        StatusCode::OK,
        crate::timing::render(&OnePage {
            shell,
            title,
            form: f.label.clone(),
            items,
            page: r.page_path.clone(),
            delete: format!("{base}/{}/delete", r.id),
            back: base,
            zone: crate::admin::content::fmt::tz_words(&tz),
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
    Ok(see_other(&format!("{}/answers", href(&name))))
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
