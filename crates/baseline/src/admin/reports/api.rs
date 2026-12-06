//! JSON API for the reports, with their operations (`OPS`).
//!
//! | Route | Operation |
//! |---|---|
//! | `GET /api/v1/reports/status` | `reports.status`: every site check |
//! | `GET /api/v1/reports/speed` | `reports.speed`: visitors' TTFB and the slowest routes, last 24 hours |
//! | `GET /api/v1/reports/activity` | `reports.activity`: the activity log |
//! | `GET /api/v1/reports/broken-links` | `reports.broken_links` |
//! | `GET /api/v1/reports/not-found` | `reports.not_found` |
//! | `GET /api/v1/reports/pdfs` | `reports.pdfs` |
//! | `POST /api/v1/reports/run` | `reports.run`: start the link checker, PDF check or browser scan |
use crate::AppState;
use crate::auth::{ApiError, CurrentPrincipal, permissions};
use crate::checks::{self, status, traffic};
use crate::jobs::{self, Job};
use crate::manifest::{Auth, Body, Kind, Method, Route, Routes};
use crate::mcp::registry::{Effect, Op, integer, obj, one_of, string};
use axum::{
    Json,
    extract::{Query, State},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};

fn read(path: &'static str) -> Route {
    Route {
        path,
        auth: Auth::Editor,
        kind: Kind::Json,
        ..Route::GET
    }
}

pub fn routes(r: Routes) -> Routes {
    r.add(read("/api/v1/reports/status"), get(status_json))
        .add(read("/api/v1/reports/speed"), get(speed))
        .add(read("/api/v1/reports/activity"), get(activity))
        .add(read("/api/v1/reports/broken-links"), get(broken_links))
        .add(read("/api/v1/reports/not-found"), get(not_found))
        .add(read("/api/v1/reports/pdfs"), get(pdfs))
        .add(
            Route {
                method: Method::Post,
                path: "/api/v1/reports/run",
                auth: Auth::Editor,
                kind: Kind::Json,
                body: Some(Body {
                    content_type: "application/json",
                    data: "{\"check\":\"nothing\"}",
                }),
                expect_status: 400,
                ..Route::GET
            },
            post(run),
        )
}

type LinkRow = (
    uuid::Uuid,
    String,
    String,
    String,
    String,
    String,
    chrono::DateTime<chrono::Utc>,
);
type PdfRow = (uuid::Uuid, String, Option<i32>, String, Vec<String>);

const P: Option<&str> = Some(permissions::REPORTS_VIEW);

pub const OPS: &[Op] = &[
    Op {
        name: "reports.status",
        title: "Site status",
        description: "Every site check (software, security, content health, jobs) with its status, what it found and where to fix it.",
        path: "/api/v1/reports/status",
        permission: P,
        ..Op::GET
    },
    Op {
        name: "reports.speed",
        title: "Site speed",
        description: "Live traffic over the last 24 hours: visitors' time to first byte (p50, p95, p99, from the browser) overall and for the slowest pages, and the slowest routes by server time.",
        path: "/api/v1/reports/speed",
        permission: P,
        ..Op::GET
    },
    Op {
        name: "reports.activity",
        title: "Activity log",
        description: "System events and errors, newest first. Filter by level (info, warning, failed), source and words.",
        path: "/api/v1/reports/activity",
        permission: P,
        input: || {
            obj(
                json!({"level": one_of("Level", &["info", "warning", "failed"]),
                       "source": string("Source, e.g. Email, Link checker"),
                       "q": string("Words in the message"),
                       "page": integer("Page, from 1 (50 a page)")}),
                &[],
            )
        },
        ..Op::GET
    },
    Op {
        name: "reports.broken_links",
        title: "Broken links",
        description: "Links on published pages that did not work at the last check: the address, its text, the page and section it is in, and what happened.",
        path: "/api/v1/reports/broken-links",
        permission: P,
        ..Op::GET
    },
    Op {
        name: "reports.not_found",
        title: "Addresses not found",
        description: "Addresses visitors tried in the last 30 days that answered 'not found', most hits first, with where visitors came from. Make a redirect with redirects.create.",
        path: "/api/v1/reports/not-found",
        permission: P,
        ..Op::GET
    },
    Op {
        name: "reports.pdfs",
        title: "Inaccessible PDFs",
        description: "PDFs in the media library that the PDF check found hard or impossible to use with assistive technology, and why.",
        path: "/api/v1/reports/pdfs",
        permission: P,
        ..Op::GET
    },
    Op {
        name: "reports.run",
        title: "Run a check now",
        description: "Starts a check in the background instead of waiting for the night: links (the link checker), pdfs (the PDF check) or axe (the browser accessibility scan).",
        path: "/api/v1/reports/run",
        permission: Some(permissions::CONTENT_EDIT),
        input: || {
            obj(
                json!({"check": one_of("Which check", &["links", "pdfs", "axe"])}),
                &["check"],
            )
        },
        ..Op::write(Effect::Draft, "change")
    },
];

async fn status_json(
    State(s): State<AppState>,
    me: CurrentPrincipal,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::REPORTS_VIEW)?;
    let checks = status::checks(&s.db).await?;
    Ok(Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "needs_attention": checks.iter().filter(|c| c.needs_attention()).count(),
        "checks": checks.iter().map(|c| json!({
            "group": c.group, "name": c.name, "status": c.kind, "words": c.word,
            "detail": c.detail, "count": c.count, "href": c.href,
        })).collect::<Vec<_>>(),
    })))
}

fn line(l: &traffic::Line) -> Value {
    json!({"key": l.key, "requests": l.n, "p50_ms": l.p50, "p95_ms": l.p95, "p99_ms": l.p99})
}

async fn speed(State(s): State<AppState>, me: CurrentPrincipal) -> Result<Json<Value>, ApiError> {
    me.require(permissions::REPORTS_VIEW)?;
    let (all, pages, routes) = tokio::try_join!(
        traffic::overall(&s.db, "ttfb"),
        traffic::slowest(&s.db, "ttfb", 20, 5),
        traffic::slowest(&s.db, "server", 20, 20),
    )?;
    Ok(Json(json!({
        "window_hours": 24,
        "ttfb": {"budget_p95_ms": 50, "all": all.as_ref().map(line),
                 "slowest_pages": pages.iter().map(line).collect::<Vec<_>>()},
        "server": {"budget_p99_ms": 15, "slowest_routes": routes.iter().map(line).collect::<Vec<_>>()},
    })))
}

#[derive(Deserialize, Default)]
pub struct ActivityQ {
    #[serde(default)]
    level: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    page: Option<i64>,
}

async fn activity(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Query(f): Query<ActivityQ>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::REPORTS_VIEW)?;
    let page = f.page.unwrap_or(1).clamp(1, 1000);
    let q = f.q.unwrap_or_default();
    let rows: Vec<(chrono::DateTime<chrono::Utc>, String, String, String)> = crate::timing::db(
        sqlx::query_as(&format!(
            "SELECT at, level, source, message FROM activity_log
                  WHERE ($1::text IS NULL OR level = $1) AND ($2::text IS NULL OR source = $2)
                    AND ($3 = '' OR message ILIKE '%' || $3 || '%') AND {}
                  ORDER BY at DESC, id DESC LIMIT 50 OFFSET $4",
            checks::activity::visible(5, 6)
        ))
        .bind(f.level)
        .bind(f.source)
        .bind(q)
        .bind((page - 1) * 50)
        .bind(me.id)
        .bind(crate::sites::current())
        .fetch_all(&s.db),
    )
    .await?;
    Ok(Json(json!({
        "page": page,
        "items": rows.iter().map(|(at, level, source, message)| json!({
            "at": at, "level": level, "source": source, "message": message,
        })).collect::<Vec<_>>(),
    })))
}

async fn broken_links(
    State(s): State<AppState>,
    me: CurrentPrincipal,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::REPORTS_VIEW)?;
    let rows: Vec<LinkRow> =
        crate::timing::db(
            sqlx::query_as(
                "SELECT l.item_id, i.title, l.url, l.link_text, l.section_label, l.problem, l.first_seen
                   FROM link_problem l JOIN content_item i ON i.id = l.item_id
                  WHERE l.fixed_at IS NULL AND l.ignored_at IS NULL
                    AND i.site_id = COALESCE($1::uuid, site_only())
                  ORDER BY l.first_seen DESC LIMIT 500",
            )
            .bind(crate::sites::current())
            .fetch_all(&s.db),
        )
        .await?;
    Ok(Json(
        json!({"items": rows.iter().map(|(item, title, url, text, section, problem, first)| json!({
        "item_id": item, "page": title, "url": url, "text": text, "section": section,
        "problem": problem, "what": checks::links::problem_words(problem), "first_seen": first,
    })).collect::<Vec<_>>()}),
    ))
}

async fn not_found(
    State(s): State<AppState>,
    me: CurrentPrincipal,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::REPORTS_VIEW)?;
    let rows: Vec<(String, i64, Option<String>)> = crate::timing::db(
        sqlx::query_as(
            "SELECT n.path, n.hits, NULLIF(n.referrer, '') FROM not_found_30d n
              WHERE n.site_id = COALESCE($1::uuid, site_only())
                AND NOT EXISTS (SELECT 1 FROM redirect r
                                 WHERE r.site_id = n.site_id AND r.from_path = n.path)
              ORDER BY n.hits DESC, n.path LIMIT 200",
        )
        .bind(crate::sites::current())
        .fetch_all(&s.db),
    )
    .await?;
    Ok(Json(
        json!({"days": 30, "items": rows.iter().map(|(p, h, r)| json!({
        "path": p, "hits": h, "came_from": r,
    })).collect::<Vec<_>>()}),
    ))
}

async fn pdfs(State(s): State<AppState>, me: CurrentPrincipal) -> Result<Json<Value>, ApiError> {
    me.require(permissions::REPORTS_VIEW)?;
    let rows: Vec<PdfRow> = crate::timing::db(
        sqlx::query_as(
            "SELECT m.id, m.filename, c.pages, c.result, c.problems
               FROM pdf_check c JOIN media m ON m.id = c.media_id
              WHERE c.result <> 'ok' AND m.site_id = COALESCE($1::uuid, site_only())
              ORDER BY m.filename LIMIT 1000",
        )
        .bind(crate::sites::current())
        .fetch_all(&s.db),
    )
    .await?;
    Ok(Json(
        json!({"items": rows.iter().map(|(id, name, pages, result, problems)| json!({
        "media_id": id, "file": name, "pages": pages, "result": result,
        "result_words": checks::pdf::result_words(result), "problems": problems,
    })).collect::<Vec<_>>()}),
    ))
}

#[derive(Deserialize)]
pub struct RunBody {
    check: String,
}

async fn run(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Json(b): Json<RunBody>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::CONTENT_EDIT)?;
    let job = match b.check.as_str() {
        "links" => checks::links::JOB_ALL,
        "pdfs" => checks::pdf::JOB_ALL,
        "axe" => checks::axe::JOB_ALL,
        _ => {
            return Err(ApiError::bad_request(
                "unknown_check",
                "check must be links, pdfs or axe.",
            ));
        }
    };
    jobs::enqueue(&s.db, Job::new(job, json!({})).dedupe(job)).await?;
    Ok(Json(json!({"started": job})))
}
