//! Content › Import: import from Drupal, after install (G07's "Import from Drupal" starts the
//! same thing). One screen in four states, all without script:
//!
//! | State | Shows |
//! |---|---|
//! | No source (or `?edit`) | the Drupal address and an optional account or token |
//! | A plan or an import running | the steps, what has been read and made so far; the page reloads itself (`Refresh` header) |
//! | A plan finished | what will be made, and what cannot be brought across, before anything is written |
//! | An import finished | what was made, updated and left alone, and every problem, with "Import again" |
//!
//! | Route | What |
//! |---|---|
//! | `GET /admin/content/import?edit&page` | the screen |
//! | `POST /admin/content/import/source` | save the source and start a plan |
//! | `POST /admin/content/import/plan` | plan again |
//! | `POST /admin/content/import/run` | import, or import again |
//! | `POST /admin/content/import/cancel` | stop after the current page |

use crate::AppState;
use crate::admin::account::form;
use crate::admin::content::fmt;
use crate::admin::gate::{self, SignedIn};
use crate::content::Actor;
use crate::import::run::{Counter, Cursor};
use crate::import::schema::{Conv, Mapping};
use crate::import::{self, RunView, SourceInput};
use crate::manifest::{Auth, Kind, Route, Routes};
use askama::Template;
use axum::Form;
use axum::extract::{Query, State};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use baseline_ui::{FormErrors, PageLink, Section, Shell};
use chrono::Utc;
use serde::Deserialize;
use std::collections::BTreeMap;

pub const BASE: &str = "/admin/content/import";
const T: &[&str] = &["crates/baseline/templates/admin/import/import.html"];
const PER_PAGE: i64 = 25;

pub fn routes(r: Routes) -> Routes {
    const POST: Route = Route {
        auth: Auth::Editor,
        body: form(""),
        load_test: false, // starts background work against another site
        ..Route::POST
    };
    r.add(
        Route {
            path: BASE,
            auth: Auth::Editor,
            templates: T,
            ..Route::GET
        },
        get(page),
    )
    .add(
        Route {
            path: "/admin/content/import/source",
            body: form("url="),
            kind: Kind::Html,
            expect_status: 422,
            templates: T,
            ..POST
        },
        post(save_source),
    )
    .add(
        Route {
            path: "/admin/content/import/plan",
            ..POST
        },
        post(plan),
    )
    .add(
        Route {
            path: "/admin/content/import/run",
            ..POST
        },
        post(run),
    )
    .add(
        Route {
            path: "/admin/content/import/cancel",
            ..POST
        },
        post(cancel),
    )
}

// ---- View model --------------------------------------------------------------------------

pub struct StepLine {
    pub label: String,
    /// passed (done), working (now), draft (waiting).
    pub mark: &'static str,
    pub words: String,
}

/// A row of "What will be made".
pub struct PlanRow {
    pub kind: &'static str,
    pub from: String,
    pub to: String,
    pub detail: String,
    pub count: String,
}

/// A row of the report.
pub struct ReportRow {
    pub label: String,
    pub created: String,
    pub updated: String,
    pub unchanged: String,
    pub skipped: String,
}

pub struct ProblemLine {
    pub mark: &'static str,
    pub kind: &'static str,
    pub subject: String,
    pub message: String,
    pub url: String,
}

#[derive(Template)]
#[template(path = "admin/import/import.html")]
struct ImportPage {
    shell: Shell,
    /// form, running, plan, report, stopped
    state: &'static str,
    // The form.
    url: String,
    username: String,
    errors: FormErrors,
    url_error: String,
    password_error: String,
    token_error: String,
    has_source: bool,
    // The source.
    source_url: String,
    source_host: String,
    source_auth: String,
    // The run.
    mode: String,
    headline: String,
    status_kind: &'static str,
    status_words: String,
    when: String,
    steps: Vec<StepLine>,
    progress_value: i32,
    progress_max: i32,
    progress_words: String,
    error: String,
    plan_rows: Vec<PlanRow>,
    plan_from: String,
    report_rows: Vec<ReportRow>,
    can_import: bool,
    problems: Vec<ProblemLine>,
    problems_total: i64,
    problems_summary: String,
    pages: Vec<PageLink>,
    prev_href: String,
    next_href: String,
}

impl ImportPage {
    fn empty(shell: Shell) -> Self {
        ImportPage {
            shell,
            state: "form",
            url: String::new(),
            username: String::new(),
            errors: FormErrors::new(),
            url_error: String::new(),
            password_error: String::new(),
            token_error: String::new(),
            has_source: false,
            source_url: String::new(),
            source_host: String::new(),
            source_auth: String::new(),
            mode: String::new(),
            headline: String::new(),
            status_kind: "draft",
            status_words: String::new(),
            when: String::new(),
            steps: Vec::new(),
            progress_value: 0,
            progress_max: 0,
            progress_words: String::new(),
            error: String::new(),
            plan_rows: Vec::new(),
            plan_from: String::new(),
            report_rows: Vec::new(),
            can_import: false,
            problems: Vec::new(),
            problems_total: 0,
            problems_summary: String::new(),
            pages: Vec::new(),
            prev_href: String::new(),
            next_href: String::new(),
        }
    }
}

fn host(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| url.to_string())
}

/// What a step does, in words.
fn step_label(step: &str, m: Option<&Mapping>) -> String {
    let (kind, arg) = step.split_once(':').unwrap_or((step, ""));
    let type_label = |b: &str| {
        m.and_then(|m| m.node_type(b))
            .map(|t| t.label.clone())
            .unwrap_or_else(|| crate::import::schema::humanise(b))
    };
    match kind {
        "structure" => "Content types, sections, taxonomies and menus".into(),
        "people" => "People".into(),
        "terms" => format!(
            "Terms in {}",
            m.and_then(|m| m.vocabulary(arg))
                .map(|v| v.label.clone())
                .unwrap_or_else(|| crate::import::schema::humanise(arg))
        ),
        "index" => format!("Addresses for {} pages", type_label(arg)),
        "media" => format!(
            "Media: {}",
            m.and_then(|m| m.media_type(arg))
                .map(|v| v.label.clone())
                .unwrap_or_else(|| crate::import::schema::humanise(arg))
        ),
        "nodes" => format!("Pages: {}", type_label(arg)),
        "menus" => "Menu links".into(),
        "redirects" => "Redirects".into(),
        "files" => "Files".into(),
        _ => "Finishing".into(),
    }
}

fn counts_of(run: &RunView) -> BTreeMap<String, Counter> {
    serde_json::from_value(run.counts.clone()).unwrap_or_default()
}

fn steps(run: &RunView, m: Option<&Mapping>) -> Vec<StepLine> {
    let cursor: Cursor = serde_json::from_value(run.cursor.clone()).unwrap_or_default();
    let counts = counts_of(run);
    let finished = !run.active();
    cursor
        .steps
        .iter()
        .enumerate()
        .filter(|(_, s)| s.as_str() != "finish")
        .map(|(i, s)| {
            let c = counts.get(s).cloned().unwrap_or_default();
            let (mark, state) = if i < cursor.at || (finished && run.status == "done") {
                ("passed", "Done")
            } else if i == cursor.at && !finished {
                ("working", "Now")
            } else {
                ("draft", "Waiting")
            };
            let words = if c.read > 0 || mark != "draft" {
                format!("{state}. {} read", fmt::num(c.read))
            } else {
                state.into()
            };
            StepLine {
                label: step_label(s, m),
                mark,
                words,
            }
        })
        .collect()
}

fn n(v: i64) -> String {
    if v == 0 { "–".into() } else { fmt::num(v) }
}

fn conv_words(c: &Conv) -> &'static str {
    match c {
        Conv::Text => "text",
        Conv::Formatted => "formatted text",
        Conv::Number { .. } => "number",
        Conv::Bool => "yes or no",
        Conv::Date { .. } | Conv::DateStart { .. } => "date",
        Conv::Link => "link",
        Conv::Email => "email",
        Conv::Content => "page reference",
        Conv::Term => "term reference",
        Conv::Media | Conv::File => "media",
        Conv::List => "list",
        Conv::Sections => "sections",
        Conv::Body => "text sections",
    }
}

fn plan_rows(run: &RunView) -> Vec<PlanRow> {
    let Some(m) = run.mapping() else {
        return Vec::new();
    };
    let counts = counts_of(run);
    let read = |k: &str| counts.get(k).map(|c| c.read).unwrap_or(0);
    let mut rows = Vec::new();
    for t in &m.types {
        let fields: Vec<String> = t
            .fields
            .iter()
            .map(|f| format!("{} ({})", f.label, conv_words(&f.conv)))
            .collect();
        rows.push(PlanRow {
            kind: "Content type",
            from: t.label.clone(),
            to: if t.exists {
                format!("{} (already here)", t.target)
            } else {
                format!("{} (new)", t.target)
            },
            detail: if fields.is_empty() {
                "Title only".into()
            } else {
                fields.join(", ")
            },
            count: fmt::count(read(&format!("nodes:{}", t.bundle)), "page", "pages"),
        });
    }
    for s in &m.sections {
        let fields: Vec<String> = s
            .fields
            .iter()
            .map(|f| format!("{} ({})", f.label, conv_words(&f.conv)))
            .collect();
        rows.push(PlanRow {
            kind: "Section",
            from: format!("{} paragraphs", s.label),
            to: if s.exists {
                format!("{} (already here)", s.target)
            } else {
                format!("{} (new)", s.target)
            },
            detail: fields.join(", "),
            count: String::new(),
        });
    }
    for v in &m.vocabularies {
        rows.push(PlanRow {
            kind: "Taxonomy",
            from: v.label.clone(),
            to: if v.exists {
                format!("{} (already here)", v.target)
            } else {
                format!("{} (new)", v.target)
            },
            detail: "With each term's parent and order".into(),
            count: fmt::count(read(&format!("terms:{}", v.source)), "term", "terms"),
        });
    }
    for md in &m.media {
        rows.push(PlanRow {
            kind: "Media",
            from: md.label.clone(),
            to: if md.unmappable.is_some() {
                "Not brought across".into()
            } else {
                "Media library".into()
            },
            detail: md
                .unmappable
                .clone()
                .unwrap_or_else(|| "Files are downloaded; alt text comes too".into()),
            count: fmt::count(read(&format!("media:{}", md.source)), "item", "items"),
        });
    }
    if m.users.is_some() {
        let c = counts.get("people").cloned().unwrap_or_default();
        rows.push(PlanRow {
            kind: "People",
            from: "User accounts".into(),
            to: "People, invited".into(),
            detail: format!(
                "No passwords, and nobody is emailed. {} without a readable email address {} left out.",
                fmt::num(c.skipped),
                if c.skipped == 1 { "is" } else { "are" }
            ),
            count: fmt::count(c.read, "account", "accounts"),
        });
    }
    if m.menu_links.is_some() {
        let labels: Vec<String> = m.menus.iter().map(|x| x.label.clone()).collect();
        rows.push(PlanRow {
            kind: "Menus",
            from: if labels.is_empty() {
                "Menu links".into()
            } else {
                labels.join(", ")
            },
            to: "Menus".into(),
            detail: "Links to pages follow the pages' new addresses".into(),
            count: fmt::count(read("menus"), "link", "links"),
        });
    }
    if m.redirects.is_some() {
        rows.push(PlanRow {
            kind: "Redirects",
            from: "Redirect module".into(),
            to: "Redirects".into(),
            detail: String::new(),
            count: fmt::count(read("redirects"), "redirect", "redirects"),
        });
    }
    rows
}

fn report_rows(run: &RunView) -> Vec<ReportRow> {
    let m = run.mapping();
    let cursor: Cursor = serde_json::from_value(run.cursor.clone()).unwrap_or_default();
    let counts = counts_of(run);
    let mut keys: Vec<String> = cursor
        .steps
        .iter()
        .filter(|s| !s.starts_with("index:") && s.as_str() != "finish")
        .cloned()
        .collect();
    if counts.contains_key("files") {
        keys.push("files".into());
    }
    keys.into_iter()
        .map(|k| {
            let c = counts.get(&k).cloned().unwrap_or_default();
            ReportRow {
                label: step_label(&k, m.as_ref()),
                created: n(c.created),
                updated: n(c.updated),
                unchanged: n(c.unchanged),
                skipped: n(c.skipped),
            }
        })
        .collect()
}

fn problem_lines(rows: Vec<import::ProblemRow>) -> Vec<ProblemLine> {
    rows.into_iter()
        .map(|p| {
            let (mark, kind) = match p.severity.as_str() {
                "unmappable" => ("warning", "Not brought across"),
                "error" => ("failed", "Failed"),
                _ => ("warning", "Changed on the way"),
            };
            ProblemLine {
                mark,
                kind,
                subject: p.subject,
                message: p.message,
                url: p.source_url,
            }
        })
        .collect()
}

#[derive(Deserialize, Default)]
pub struct PageQ {
    #[serde(default)]
    edit: Option<String>,
    #[serde(default)]
    page: Option<i64>,
}

async fn shell(state: &AppState, me: &crate::auth::CurrentPrincipal) -> Result<Shell, Response> {
    gate::require(state, me, import::PERMISSION, "Import").await?;
    Ok(gate::shell(state, me).await.at(Section::Content, "Import"))
}

async fn page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Query(q): Query<PageQ>,
) -> Response {
    let shell = match shell(&state, &me).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    let actor = Actor::from_principal(&me);
    let st = match import::status(&state.db, &actor).await {
        Ok(s) => s,
        Err(e) => return gate::internal(e),
    };
    let mut p = ImportPage::empty(shell);
    let Some(src) = st.source else {
        return gate::render(&p);
    };
    p.has_source = true;
    p.url = src.base_url.clone();
    p.username = src.username.clone();
    p.source_url = src.base_url.clone();
    p.source_host = host(&src.base_url);
    p.source_auth = match src.auth_kind.as_str() {
        "basic" => format!("signed in as {}", src.username),
        "bearer" => format!("with a token ending …{}", src.secret_hint),
        _ => "without signing in".into(),
    };
    if q.edit.is_some() {
        return gate::render(&p);
    }
    let Some(run) = st.run else {
        return gate::render(&p);
    };
    let now = Utc::now();
    p.mode = run.mode.clone();
    p.when = fmt::when(run.finished_at.unwrap_or(run.updated_at), now);
    p.error = run.error.clone();
    let mapping = run
        .mapping()
        .or_else(|| st.plan.as_ref().and_then(RunView::mapping));
    p.steps = steps(&run, mapping.as_ref());
    let active = run.active();
    p.state = match (active, run.mode.as_str(), run.status.as_str()) {
        (true, ..) => "running",
        (false, "plan", "done") => "plan",
        (false, "import", "done") => "report",
        _ => "stopped",
    };
    p.can_import = !active;
    (p.status_kind, p.status_words, p.headline) = match p.state {
        "running" if run.mode == "plan" => (
            "working",
            "Planning".into(),
            format!("Reading {}", p.source_host),
        ),
        "running" => (
            "working",
            "Importing".into(),
            format!("Importing from {}", p.source_host),
        ),
        "plan" => (
            "passed",
            "Plan ready".into(),
            "Ready to import. Nothing has been written yet.".into(),
        ),
        "report" => (
            "published",
            "Imported".into(),
            format!("Imported from {}", p.source_host),
        ),
        _ if run.status == "cancelled" => {
            ("off", "Stopped".into(), "Stopped before the end".into())
        }
        _ => (
            "failed",
            "Did not finish".into(),
            "It did not finish".into(),
        ),
    };
    if active {
        p.progress_value = run.done;
        p.progress_max = run.total.max(run.done);
        p.progress_words = if run.total > 0 {
            format!(
                "{} of about {} things read",
                fmt::num(i64::from(run.done)),
                fmt::num(i64::from(p.progress_max))
            )
        } else {
            format!("{} things read so far", fmt::num(i64::from(run.done)))
        };
    }
    let plan_run = if run.mode == "plan" {
        Some(&run)
    } else {
        st.plan.as_ref()
    };
    if let Some(pr) = plan_run {
        p.plan_rows = plan_rows(pr);
        p.plan_from = fmt::when(pr.finished_at.unwrap_or(pr.updated_at), now);
    }
    if run.mode == "import" {
        p.report_rows = report_rows(&run);
    }
    let pg = q.page.unwrap_or(1).max(1);
    match import::problems(&state.db, &actor, run.id, pg, PER_PAGE).await {
        Ok((rows, total)) => {
            p.problems = problem_lines(rows);
            p.problems_total = total;
            let last = ((total + PER_PAGE - 1) / PER_PAGE).max(1);
            if total > PER_PAGE {
                let lo = (pg - 2).max(1);
                let hi = (lo + 4).min(last);
                p.pages = (lo..=hi)
                    .map(|i| PageLink {
                        number: i as u32,
                        href: format!("{BASE}?page={i}#problems"),
                        current: i == pg,
                        wide_only: (i - pg).abs() > 1,
                    })
                    .collect();
                if pg < last {
                    p.next_href = format!("{BASE}?page={}#problems", pg + 1);
                }
                if pg > 1 {
                    p.prev_href = format!("{BASE}?page={}#problems", pg - 1);
                }
            }
            let first = (pg - 1) * PER_PAGE + 1;
            p.problems_summary = if total == 0 {
                String::new()
            } else {
                format!(
                    "{}–{} of {}",
                    fmt::num(first),
                    fmt::num((first + PER_PAGE - 1).min(total)),
                    fmt::num(total)
                )
            };
        }
        Err(e) => return gate::internal(e),
    }
    let mut res = gate::render(&p);
    if active {
        // No script needed: the browser reloads the page while the run works.
        res.headers_mut()
            .insert("refresh", HeaderValue::from_static("4"));
    }
    res
}

#[derive(Deserialize, Default)]
pub struct SourceForm {
    #[serde(default)]
    url: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    token: String,
}

async fn save_source(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    headers: axum::http::HeaderMap,
    Form(f): Form<SourceForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    let shell = match shell(&state, &me).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    let actor = Actor::from_principal(&me);
    let secrets = state.auth.secrets().ok();
    let input = SourceInput {
        url: f.url.clone(),
        username: f.username.clone(),
        password: f.password.clone(),
        token: f.token.clone(),
    };
    match import::save_source(&state.db, &actor, secrets, input).await {
        Ok(_) => gate::see_other(BASE),
        Err(p) if p.status.is_client_error() => {
            let mut page = ImportPage::empty(shell);
            page.url = f.url;
            page.username = f.username;
            let mut errs = FormErrors::new();
            for e in &p.errors {
                let id = match e.path.as_str() {
                    "password" => "password",
                    "token" => "token",
                    _ => "url",
                };
                match id {
                    "password" => page.password_error = e.message.clone(),
                    "token" => page.token_error = e.message.clone(),
                    _ => page.url_error = e.message.clone(),
                }
                errs.add(id, e.message.clone());
            }
            if !errs.any() {
                errs.add("", p.title.clone());
            }
            page.errors = errs.finish();
            gate::render_status(StatusCode::UNPROCESSABLE_ENTITY, &page)
        }
        Err(p) => gate::internal(p),
    }
}

async fn start(
    state: &AppState,
    me: &crate::auth::CurrentPrincipal,
    headers: &axum::http::HeaderMap,
    mode: &str,
) -> Response {
    if let Err(r) = gate::same_origin(headers, state) {
        return r;
    }
    if let Err(r) = gate::require(state, me, import::PERMISSION, "Import").await {
        return r;
    }
    match import::start(&state.db, &Actor::from_principal(me), mode).await {
        // Already running, or no source yet: the screen says which.
        Ok(_) | Err(_) => gate::see_other(BASE),
    }
}

async fn plan(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    headers: axum::http::HeaderMap,
) -> Response {
    start(&state, &me, &headers, "plan").await
}

async fn run(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    headers: axum::http::HeaderMap,
) -> Response {
    start(&state, &me, &headers, "import").await
}

async fn cancel(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    headers: axum::http::HeaderMap,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = gate::require(&state, &me, import::PERMISSION, "Import").await {
        return r;
    }
    let _ = import::cancel(&state.db, &Actor::from_principal(&me)).await;
    gate::see_other(BASE).into_response()
}
