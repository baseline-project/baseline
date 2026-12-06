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
use crate::import::schema::Mapping;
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
use std::collections::{BTreeMap, HashMap};

pub const BASE: &str = "/admin/content/import";
const T: &[&str] = &[
    "crates/baseline/templates/admin/import/import.html",
    "crates/baseline/templates/admin/import/plan_table.html",
    "crates/baseline/templates/admin/import/problem_list.html",
];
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
        crate::extensions::builtin::import_gate(get(page)),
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
        crate::extensions::builtin::import_gate(post(save_source)),
    )
    .add(
        Route {
            path: "/admin/content/import/plan",
            ..POST
        },
        crate::extensions::builtin::import_gate(post(plan)),
    )
    .add(
        Route {
            path: "/admin/content/import/run",
            ..POST
        },
        crate::extensions::builtin::import_gate(post(run)),
    )
    .add(
        Route {
            path: "/admin/content/import/cancel",
            ..POST
        },
        crate::extensions::builtin::import_gate(post(cancel)),
    )
}

// ---- View model --------------------------------------------------------------------------

pub struct StepLine {
    pub label: String,
    /// passed (done), scheduled (now), draft (waiting).
    pub mark: &'static str,
    pub state: &'static str,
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
    /// The phone's one line: "2 new · 1 left out".
    pub summary: String,
}

pub struct ProblemLine {
    pub subject: String,
    pub message: String,
    pub url: String,
    pub here: String,
}

/// Problems of one kind, with what to do about them.
pub struct KindGroup {
    pub kind: String,
    pub heading: &'static str,
    pub count: i64,
    pub next: String,
    pub next_label: &'static str,
    pub next_href: &'static str,
    pub rows: Vec<ProblemLine>,
    /// "Show all 40" when more than shown.
    pub all_href: String,
}

/// Not brought across, failed, or changed on the way.
pub struct SeverityGroup {
    pub id: &'static str,
    pub label: &'static str,
    pub mark: &'static str,
    pub count: i64,
    pub kinds: Vec<KindGroup>,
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
    /// "Keep this sign-in for importing again".
    keep: bool,
    /// The source signs in but its password or token was not kept: ask with each run.
    needs_secret: bool,
    source_bearer: bool,
    // The source.
    source_url: String,
    source_auth: String,
    // The run.
    mode: String,
    headline: String,
    status_kind: &'static str,
    status_words: String,
    when: String,
    /// "Los Angeles time": named once, after the run's time.
    zone: String,
    steps: Vec<StepLine>,
    progress_value: i32,
    progress_max: i32,
    progress_words: String,
    /// "51 come across. 10 are read and left out; the plan lists them."
    progress_note: String,
    error: String,
    plan_rows: Vec<PlanRow>,
    plan_from: String,
    /// "43 pages, 4 terms, 2 media items and 2 people".
    plan_size: String,
    report_rows: Vec<ReportRow>,
    show_report: bool,
    imported_href: String,
    can_import: bool,
    groups: Vec<SeverityGroup>,
    problems_total: i64,
    // One kind, in full.
    kind_heading: String,
    kind_next: String,
    kind_rows: Vec<ProblemLine>,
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
            keep: false,
            needs_secret: false,
            source_bearer: false,
            source_url: String::new(),
            source_auth: String::new(),
            mode: String::new(),
            headline: String::new(),
            status_kind: "draft",
            status_words: String::new(),
            when: String::new(),
            zone: fmt::zone_line(),
            steps: Vec::new(),
            progress_value: 0,
            progress_max: 0,
            progress_words: String::new(),
            progress_note: String::new(),
            error: String::new(),
            plan_rows: Vec::new(),
            plan_from: String::new(),
            plan_size: String::new(),
            report_rows: Vec::new(),
            show_report: false,
            imported_href: "/admin/content".into(),
            can_import: false,
            groups: Vec::new(),
            problems_total: 0,
            kind_heading: String::new(),
            kind_next: String::new(),
            kind_rows: Vec::new(),
            problems_summary: String::new(),
            pages: Vec::new(),
            prev_href: String::new(),
            next_href: String::new(),
        }
    }
}

/// "today at 9:43 pm", "yesterday at 4:10 pm", "on Dec 2 at 4:10 pm" (site's time zone).
fn at_words(at: chrono::DateTime<Utc>, now: chrono::DateTime<Utc>) -> String {
    let day = if fmt::is_today(at, now) {
        "today".to_string()
    } else if fmt::is_yesterday(at, now) {
        "yesterday".to_string()
    } else {
        format!("on {}", fmt::day(at, now))
    };
    format!("{day} at {}", fmt::clock(at))
}

/// What a step does, in words.
fn step_label(step: &str, m: Option<&Mapping>) -> String {
    let (kind, arg) = step.split_once(':').unwrap_or((step, ""));
    let type_label = |b: &str| {
        m.and_then(|m| m.node_type(b))
            .map(|t| t.label.clone())
            .unwrap_or_else(|| crate::import::schema::humanise(b))
    };
    match (kind, arg) {
        ("structure", _) => "Content types, sections, taxonomies and menus".into(),
        ("people", _) => "People".into(),
        ("terms", "") => "Terms".into(),
        ("terms", v) => format!(
            "Terms in {}",
            m.and_then(|m| m.vocabulary(v))
                .map(|v| v.label.clone())
                .unwrap_or_else(|| crate::import::schema::humanise(v))
        ),
        ("index", b) => format!("Addresses: {}", type_label(b)),
        ("media", "") => "Media".into(),
        ("media", b) => plural(
            &m.and_then(|m| m.media_type(b))
                .map(|v| v.label.clone())
                .unwrap_or_else(|| crate::import::schema::humanise(b)),
        ),
        ("nodes", "") => "Pages".into(),
        ("nodes", b) => format!("Pages: {}", type_label(b)),
        ("menus", _) => "Menu links".into(),
        ("redirects", _) => "Redirects".into(),
        ("files", _) => "Other files, from pages' text and fields".into(),
        _ => "Finishing".into(),
    }
}

/// A media step for a type nothing here can take: counted for the plan, not shown as a step.
fn unmappable_media(step: &str, m: Option<&Mapping>) -> bool {
    step.strip_prefix("media:")
        .and_then(|b| m?.media_type(b))
        .is_some_and(|t| t.unmappable.is_some())
}

/// "Image" → "Images", for media types named as what they hold.
fn plural(label: &str) -> String {
    if label.ends_with('s') {
        label.to_string()
    } else {
        format!("{label}s")
    }
}

/// What one media item of a type is called: "image", "video", "document", "item".
fn media_noun(bundle: &str) -> (&'static str, &'static str) {
    match bundle {
        "image" => ("image", "images"),
        "remote_video" | "video" => ("video", "videos"),
        "document" => ("document", "documents"),
        "audio" => ("audio file", "audio files"),
        _ => ("media item", "media items"),
    }
}

fn counts_of(run: &RunView) -> BTreeMap<String, Counter> {
    serde_json::from_value(run.counts.clone()).unwrap_or_default()
}

/// Every step of the run, from the start: the run's own list once it has one, else the
/// plan's, else the usual steps.
fn steps(run: &RunView, m: Option<&Mapping>, planned: &BTreeMap<String, Counter>) -> Vec<StepLine> {
    let cursor: Cursor = serde_json::from_value(run.cursor.clone()).unwrap_or_default();
    let list: Vec<String> = if cursor.steps.len() > 1 {
        cursor.steps.clone()
    } else if let Some(m) = m {
        crate::import::run::steps_for(m, run.mode == "plan")
    } else {
        [
            "structure",
            "people",
            "terms",
            "media",
            "nodes",
            "menus",
            "redirects",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    };
    let counts = counts_of(run);
    let finished = !run.active();
    list.iter()
        .enumerate()
        .filter(|(_, s)| s.as_str() != "finish" && !unmappable_media(s, m))
        .map(|(i, s)| {
            let c = counts.get(s).cloned().unwrap_or_default();
            let (mark, state) = if i < cursor.at || (finished && run.status == "done") {
                ("passed", "Done")
            } else if i == cursor.at && !finished {
                ("scheduled", "Now")
            } else {
                ("draft", "Waiting")
            };
            // How many the plan found for this step (addresses are found per page type).
            let plan_key = s.replacen("index:", "nodes:", 1);
            let expected = planned.get(&plan_key).map(|c| c.read).unwrap_or(0);
            let words = match mark {
                "draft" => String::new(),
                "scheduled" if expected > 0 => {
                    format!("{} of {}", fmt::num(c.read), fmt::num(expected))
                }
                _ if run.mode == "plan" || c.read == 0 => {
                    if c.read > 0 {
                        format!("{} read", fmt::count(c.read, "item", "items"))
                    } else {
                        String::new()
                    }
                }
                _ => done_words(s, &c),
            };
            StepLine {
                label: step_label(s, m),
                mark,
                state,
                words,
            }
        })
        .collect()
}

/// "2 new, 2 already here", "2 invited", "41 addresses", "4 new, 1 left out".
fn done_words(step: &str, c: &Counter) -> String {
    let mut parts = Vec::new();
    if step.starts_with("index:") {
        return fmt::count(c.read, "address", "addresses");
    }
    if c.created > 0 {
        parts.push(if step == "people" {
            format!("{} invited", fmt::num(c.created))
        } else {
            format!("{} new", fmt::num(c.created))
        });
    }
    if step == "structure" {
        if c.updated + c.unchanged > 0 {
            parts.push(format!(
                "{} already here",
                fmt::num(c.updated + c.unchanged)
            ));
        }
    } else {
        if c.updated > 0 {
            parts.push(format!("{} updated", fmt::num(c.updated)));
        }
        if c.unchanged > 0 {
            parts.push(format!("{} unchanged", fmt::num(c.unchanged)));
        }
    }
    if c.skipped > 0 {
        parts.push(format!("{} left out", fmt::num(c.skipped)));
    }
    parts.join(", ")
}

fn n(v: i64) -> String {
    if v == 0 { "–".into() } else { fmt::num(v) }
}

/// Baseline's own names for its types, sections and taxonomies.
#[derive(Default)]
struct Labels(HashMap<(String, String), String>);

impl Labels {
    async fn load(db: &sqlx::PgPool) -> sqlx::Result<Self> {
        let rows: Vec<(String, String, String)> = crate::timing::db(
            sqlx::query_as(
                "SELECT 'ct', machine_name, label FROM content_type
                  WHERE site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only())
                 UNION ALL SELECT 'st', machine_name, label FROM section_type
                 UNION ALL SELECT 'v', machine_name, label FROM vocabulary
                  WHERE site_id = COALESCE($1::uuid, site_only())
                 UNION ALL SELECT 'm', machine_name, label FROM menu
                  WHERE site_id = COALESCE($1::uuid, site_only())",
            )
            .bind(crate::sites::current())
            .fetch_all(db),
        )
        .await?;
        Ok(Labels(
            rows.into_iter().map(|(k, m, l)| ((k, m), l)).collect(),
        ))
    }
    fn get(&self, kind: &str, machine: &str, fallback: &str) -> String {
        self.0
            .get(&(kind.to_string(), machine.to_string()))
            .cloned()
            .unwrap_or_else(|| fallback.to_string())
    }
}

/// "Article, new content type" / "Page, already here".
fn here(name: String, exists: bool, what: &str) -> String {
    if exists {
        format!("{name}, already here")
    } else {
        format!("{name}, new {what}")
    }
}

/// What the plan found: its rows, the size line, and (coming across, read in all).
struct PlanView {
    rows: Vec<PlanRow>,
    size: String,
    coming: i64,
    listed: i64,
}

fn plan_rows(run: &RunView, labels: &Labels) -> PlanView {
    let Some(m) = run.mapping() else {
        return PlanView {
            rows: Vec::new(),
            size: String::new(),
            coming: 0,
            listed: 0,
        };
    };
    let counts = counts_of(run);
    let read = |k: &str| counts.get(k).map(|c| c.read).unwrap_or(0);
    let mut rows = Vec::new();
    let (mut pages, mut terms, mut people) = (0, 0, 0);
    // (count, one, many) per media type that comes across.
    let mut media: Vec<(i64, &str, &str)> = Vec::new();
    let names = |fields: &[crate::import::schema::FieldMap]| {
        fields
            .iter()
            .map(|f| f.label.clone())
            .collect::<Vec<_>>()
            .join(", ")
    };
    for t in &m.types {
        let count = read(&format!("nodes:{}", t.bundle));
        pages += count;
        let fields = names(&t.fields);
        rows.push(PlanRow {
            kind: "Content type",
            from: t.label.clone(),
            to: here(
                labels.get("ct", &t.target, &t.label),
                t.exists,
                "content type",
            ),
            detail: if fields.is_empty() {
                "Title only".into()
            } else {
                fields
            },
            count: fmt::count(count, "page", "pages"),
        });
    }
    for s in &m.sections {
        rows.push(PlanRow {
            kind: "Section",
            from: s.label.clone(),
            to: here(labels.get("st", &s.target, &s.label), s.exists, "section"),
            detail: names(&s.fields),
            count: String::new(),
        });
    }
    for v in &m.vocabularies {
        let count = read(&format!("terms:{}", v.source));
        terms += count;
        rows.push(PlanRow {
            kind: "",
            from: v.label.clone(),
            to: here(labels.get("v", &v.target, &v.label), v.exists, "taxonomy"),
            detail: "Taxonomy, with each term's parent and order".into(),
            count: fmt::count(count, "term", "terms"),
        });
    }
    for md in &m.media {
        let count = read(&format!("media:{}", md.source));
        let (one, many) = media_noun(&md.source);
        if md.unmappable.is_none() {
            media.push((count, one, many));
        }
        rows.push(PlanRow {
            kind: "",
            from: plural(&md.label),
            to: if md.unmappable.is_some() {
                "Not brought across".into()
            } else {
                "Media library".into()
            },
            detail: match (&md.unmappable, md.source.as_str()) {
                (Some(_), "remote_video") => {
                    "YouTube and Vimeo videos are not imported; link to them instead".into()
                }
                (Some(why), _) => why.trim_end_matches('.').to_string(),
                (None, _) => "Files are downloaded and alt text comes too".into(),
            },
            count: fmt::count(count, one, many),
        });
    }
    if m.users.is_some() {
        let c = counts.get("people").cloned().unwrap_or_default();
        people = c.created + c.updated + c.unchanged;
        rows.push(PlanRow {
            kind: "",
            from: "User accounts".into(),
            to: "People, invited".into(),
            detail: if c.skipped > 0 {
                format!(
                    "No passwords, and nobody is emailed. {} no email address and will be left out",
                    if c.skipped == 1 {
                        "1 account has".to_string()
                    } else {
                        format!("{} accounts have", fmt::num(c.skipped))
                    }
                )
            } else {
                "No passwords, and nobody is emailed".into()
            },
            count: format!(
                "{} of {}",
                fmt::num(people),
                fmt::count(c.read, "account", "accounts")
            ),
        });
    }
    if m.menu_links.is_some() {
        let from: Vec<String> = m.menus.iter().map(|x| x.label.clone()).collect();
        let to: Vec<String> = m
            .menus
            .iter()
            .map(|x| labels.get("m", &x.target, &x.label))
            .collect();
        rows.push(PlanRow {
            kind: "",
            from: if from.is_empty() {
                "Menu links".into()
            } else {
                from.join(", ")
            },
            to: if to.is_empty() {
                "Menus".into()
            } else {
                to.join(", ")
            },
            detail: "Links follow the pages' new addresses".into(),
            count: fmt::count(read("menus"), "link", "links"),
        });
    }
    if m.redirects.is_some() {
        rows.push(PlanRow {
            kind: "",
            from: "Redirects".into(),
            to: "Redirects".into(),
            detail: String::new(),
            count: fmt::count(read("redirects"), "redirect", "redirects"),
        });
    }
    let mut size: Vec<String> = Vec::new();
    if pages > 0 {
        size.push(fmt::count(pages, "page", "pages"));
    }
    if terms > 0 {
        size.push(fmt::count(terms, "term", "terms"));
    }
    for (n, one, many) in media {
        if n > 0 {
            size.push(fmt::count(n, one, many));
        }
    }
    if people > 0 {
        size.push(fmt::count(people, "account", "accounts"));
    }
    let size = match size.len() {
        0 => String::new(),
        1 => size[0].clone(),
        k => format!("{} and {}", size[..k - 1].join(", "), size[k - 1]),
    };
    // Everything the import reads, against what comes across (what is left out is listed).
    let listed: i64 = counts
        .iter()
        .filter(|(k, _)| !k.starts_with("index:") && k.as_str() != "structure")
        .map(|(_, c)| c.read)
        .sum();
    let comes: i64 = counts
        .iter()
        .filter(|(k, _)| !k.starts_with("index:") && k.as_str() != "structure")
        .map(|(_, c)| c.created + c.updated + c.unchanged)
        .sum();
    PlanView {
        rows,
        size,
        coming: comes,
        listed,
    }
}

fn report_rows(run: &RunView) -> Vec<ReportRow> {
    let m = run.mapping();
    let cursor: Cursor = serde_json::from_value(run.cursor.clone()).unwrap_or_default();
    let counts = counts_of(run);
    let mut keys: Vec<String> = cursor
        .steps
        .iter()
        .filter(|s| {
            !s.starts_with("index:") && s.as_str() != "finish" && !unmappable_media(s, m.as_ref())
        })
        .cloned()
        .collect();
    if counts.get("files").is_some_and(|c| c.created > 0) {
        keys.push("files".into());
    }
    keys.into_iter()
        .map(|k| {
            let c = counts.get(&k).cloned().unwrap_or_default();
            let mut parts = Vec::new();
            for (v, w) in [
                (c.created, "new"),
                (c.updated, "updated"),
                (c.unchanged, "unchanged"),
                (c.skipped, "left out"),
            ] {
                if v > 0 {
                    parts.push(format!("{} {w}", fmt::num(v)));
                }
            }
            ReportRow {
                label: if k == "structure" {
                    "Content types and sections".into()
                } else {
                    step_label(&k, m.as_ref())
                },
                summary: if parts.is_empty() {
                    "Nothing to do".into()
                } else {
                    parts.join(" · ")
                },
                created: n(c.created),
                updated: n(c.updated),
                unchanged: n(c.unchanged),
                skipped: n(c.skipped),
            }
        })
        .collect()
}

fn line(p: import::ProblemRow) -> ProblemLine {
    ProblemLine {
        // The kind's line says what happens to tables; each row names its page.
        message: if p.message.starts_with("A table becomes paragraphs") && !p.subject.is_empty() {
            p.subject.clone()
        } else if p.subject.is_empty() {
            p.message.clone()
        } else {
            format!("{}: {}", p.subject, p.message)
        },
        subject: p.subject,
        url: p.source_url,
        here: p.target_url,
    }
}

const PER_KIND: i64 = 10;

fn severity_groups(groups: Vec<import::ProblemGroup>) -> Vec<SeverityGroup> {
    // Not brought across, failed, changed on the way, then notes with nothing to do.
    let mut out: Vec<SeverityGroup> = [
        ("unmappable", "Not brought across", "warning"),
        ("error", "Failed", "failed"),
        ("warning", "Changed on the way", "warning"),
        ("note", "Good to know", ""),
    ]
    .into_iter()
    .map(|(id, label, mark)| SeverityGroup {
        id,
        label,
        mark,
        count: 0,
        kinds: Vec::new(),
    })
    .collect();
    for g in groups {
        let id = match (g.severity.as_str(), g.kind.as_str()) {
            (_, "type") => "note",
            ("unmappable", _) => "unmappable",
            ("error", _) => "error",
            _ => "warning",
        };
        let next = import::next_step(&g.kind);
        let mut words = next.words.to_string();
        let mut heading = next.heading;
        let mut first = g.first;
        if g.kind == "type" {
            // Types that already exist need nothing: one line names them, no rows.
            let (here, rest): (Vec<_>, Vec<_>) = first
                .into_iter()
                .partition(|r| r.message.contains("already exists here"));
            let names: Vec<String> = here
                .iter()
                .filter_map(|r| r.message.split(" already exists here").next())
                .map(str::to_string)
                .collect();
            if !names.is_empty() {
                heading = "Content types already here";
                let k = names.len();
                let list = if k == 1 {
                    names[0].clone()
                } else {
                    format!("{} and {}", names[..k - 1].join(", "), names[k - 1])
                };
                words = format!(
                    "Nothing to do. {list} {} used as {} {}.",
                    if k == 1 { "is" } else { "are" },
                    if k == 1 { "it" } else { "they" },
                    if k == 1 { "is" } else { "are" }
                );
            }
            first = rest;
        }
        let sev = out.iter_mut().find(|s| s.id == id).expect("listed above");
        sev.count += g.count;
        sev.kinds.push(KindGroup {
            all_href: if g.count > PER_KIND {
                format!("{BASE}?kind={}#problems", g.kind)
            } else {
                String::new()
            },
            heading,
            count: g.count,
            next: words,
            next_label: next.label,
            next_href: next.href,
            // A row that only repeats its group's heading ("People" under People) drops it.
            rows: first
                .into_iter()
                .map(|mut r| {
                    // A subject that only names the group again ("People") is dropped.
                    if r.subject == next.heading
                        || matches!(
                            r.subject.as_str(),
                            "People" | "Menus" | "Menu links" | "Field settings"
                        )
                    {
                        r.subject.clear();
                    }
                    line(r)
                })
                .collect(),
            kind: g.kind,
        });
    }
    out.retain(|s| !s.kinds.is_empty());
    out
}

#[derive(Deserialize, Default)]
pub struct PageQ {
    #[serde(default)]
    edit: Option<String>,
    /// Back from a plan or import refused for want of the sign-in.
    #[serde(default)]
    ask: Option<String>,
    #[serde(default)]
    page: Option<i64>,
    #[serde(default)]
    kind: Option<String>,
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
    p.keep = src.keep_secret;
    p.needs_secret = src.needs_secret();
    p.source_bearer = src.auth_kind == "bearer";
    if q.ask.is_some() && p.needs_secret {
        p.password_error = if p.source_bearer {
            "Enter the access token again: it was not kept.".into()
        } else {
            "Enter the Drupal password again: it was not kept.".into()
        };
    }
    p.source_url = src.base_url.clone();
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
    p.when = at_words(run.finished_at.unwrap_or(run.updated_at), now);
    if run.mode == "import"
        && let Some(end) = run.finished_at
    {
        let mins = (end - run.created_at).num_minutes();
        p.when.push_str(&match mins {
            0 => ", in under a minute".to_string(),
            1 => ", in 1 minute".to_string(),
            m => format!(", in {m} minutes"),
        });
    }
    p.error = run.error.clone();
    let mapping = run
        .mapping()
        .or_else(|| st.plan.as_ref().and_then(RunView::mapping));
    let planned = st.plan.as_ref().map(counts_of).unwrap_or_default();
    p.steps = steps(&run, mapping.as_ref(), &planned);
    let active = run.active();
    p.state = match (active, run.mode.as_str(), run.status.as_str()) {
        (true, ..) => "running",
        (false, "plan", "done") => "plan",
        (false, "import", "done") => "report",
        _ => "stopped",
    };
    p.can_import = !active;
    // One line each: the mark and words say where the run is.
    (p.status_kind, p.status_words, p.headline) = match p.state {
        "running" if run.mode == "plan" => ("scheduled", "Making a plan".into(), String::new()),
        "running" => ("scheduled", "Importing".into(), String::new()),
        "plan" => (
            "passed",
            "Plan ready".into(),
            "Nothing has been written yet.".into(),
        ),
        "report" => ("published", "Imported".into(), String::new()),
        _ if run.status == "cancelled" => ("off", "Stopped before the end".into(), String::new()),
        _ => ("failed", "Did not finish".into(), String::new()),
    };
    if active {
        p.progress_value = run.done;
        p.progress_max = run.total.max(run.done);
        p.progress_words = if run.total > 0 {
            format!(
                "{} of about {} items read",
                fmt::num(i64::from(run.done)),
                fmt::num(i64::from(p.progress_max))
            )
        } else {
            format!(
                "{} read so far",
                fmt::count(i64::from(run.done), "item", "items")
            )
        };
    }
    let labels = match Labels::load(&state.db).await {
        Ok(l) => l,
        Err(e) => return gate::internal(e),
    };
    let plan_run = if run.mode == "plan" {
        Some(&run)
    } else {
        st.plan.as_ref()
    };
    if let Some(pr) = plan_run {
        let pv = plan_rows(pr, &labels);
        (p.plan_rows, p.plan_size) = (pv.rows, pv.size);
        if active && run.mode == "import" && pv.listed > pv.coming {
            p.progress_note = format!(
                "{} come across. {} {} read and left out; the plan lists them.",
                fmt::num(pv.coming),
                fmt::num(pv.listed - pv.coming),
                if pv.listed - pv.coming == 1 {
                    "is"
                } else {
                    "are"
                }
            );
        }
        p.plan_from = at_words(pr.finished_at.unwrap_or(pr.updated_at), now);
    }
    if run.mode == "import" {
        p.report_rows = report_rows(&run);
        let any = counts_of(&run)
            .values()
            .any(|c| c.created + c.updated + c.unchanged + c.skipped > 0);
        p.show_report = !active || any;
        let day = run.finished_at.unwrap_or(run.created_at).date_naive();
        p.imported_href = format!("/admin/content?imported={day}");
    }
    if let Some(kind) = q
        .kind
        .as_deref()
        .filter(|k| k.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
    {
        let pg = q.page.unwrap_or(1).max(1);
        match import::problems(&state.db, &actor, run.id, Some(kind), pg, PER_PAGE).await {
            Ok((rows, total)) => {
                let next = import::next_step(kind);
                p.kind_heading = next.heading.into();
                p.kind_next = next.words.into();
                p.kind_rows = rows.into_iter().map(line).collect();
                p.problems_total = total;
                let last = ((total + PER_PAGE - 1) / PER_PAGE).max(1);
                let href = |i: i64| format!("{BASE}?kind={kind}&page={i}#problems");
                if total > PER_PAGE {
                    let lo = (pg - 2).max(1);
                    let hi = (lo + 4).min(last);
                    p.pages = (lo..=hi)
                        .map(|i| PageLink {
                            number: i as u32,
                            href: href(i),
                            current: i == pg,
                            wide_only: (i - pg).abs() > 1,
                        })
                        .collect();
                    if pg < last {
                        p.next_href = href(pg + 1);
                    }
                    if pg > 1 {
                        p.prev_href = href(pg - 1);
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
    } else {
        match import::problem_groups(&state.db, &actor, run.id, PER_KIND).await {
            Ok(g) => {
                p.groups = severity_groups(g);
                p.problems_total = p
                    .groups
                    .iter()
                    .filter(|g| g.id != "note")
                    .map(|g| g.count)
                    .sum();
            }
            Err(e) => return gate::internal(e),
        }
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
    #[serde(default)]
    keep: Option<String>,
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
        keep: f.keep.is_some(),
    };
    match import::save_source(&state.db, &actor, secrets, input).await {
        Ok(_) => gate::see_other(BASE),
        Err(p) if p.status.is_client_error() => {
            let mut page = ImportPage::empty(shell);
            page.url = f.url;
            page.username = f.username;
            page.keep = f.keep.is_some();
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
            errs.title = match errs.items.len() {
                1 => "No plan was made. Fix this:".to_owned(),
                n => format!("No plan was made. Fix these {n} problems:"),
            };
            page.errors = errs.finish();
            gate::render_status(StatusCode::UNPROCESSABLE_ENTITY, &page)
        }
        Err(p) => gate::internal(p),
    }
}

/// A plan or import's form: the sign-in, when it was not kept.
#[derive(Deserialize, Default)]
pub struct StartForm {
    #[serde(default)]
    password: String,
    #[serde(default)]
    token: String,
}

async fn start(
    state: &AppState,
    me: &crate::auth::CurrentPrincipal,
    headers: &axum::http::HeaderMap,
    mode: &str,
    f: StartForm,
) -> Response {
    if let Err(r) = gate::same_origin(headers, state) {
        return r;
    }
    if let Err(r) = gate::require(state, me, import::PERMISSION, "Import").await {
        return r;
    }
    let secret = if f.token.trim().is_empty() {
        f.password
    } else {
        f.token.trim().to_owned()
    };
    let secrets = state.auth.secrets().ok();
    match import::start_signed_in(
        &state.db,
        &Actor::from_principal(me),
        secrets,
        mode,
        &secret,
    )
    .await
    {
        // The sign-in was not kept and none was given: ask for it.
        Err(p)
            if p.errors
                .iter()
                .any(|e| e.path == "password" || e.path == "token") =>
        {
            gate::see_other(&format!("{BASE}?ask=1#password"))
        }
        // Already running, or no source yet: the screen says which.
        Ok(_) | Err(_) => gate::see_other(BASE),
    }
}

async fn plan(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    headers: axum::http::HeaderMap,
    Form(f): Form<StartForm>,
) -> Response {
    start(&state, &me, &headers, "plan", f).await
}

async fn run(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    headers: axum::http::HeaderMap,
    Form(f): Form<StartForm>,
) -> Response {
    start(&state, &me, &headers, "import", f).await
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
