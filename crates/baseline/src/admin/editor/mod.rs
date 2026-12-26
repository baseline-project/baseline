//! The inline editor (C05, C06, C07, C08, C11, C16 inline, X05, X06): the page as visitors
//! see it, click to edit. "Edit as a form" (C09, `admin::content`) is the fallback.
//!
//! | Screen | Route |
//! |---|---|
//! | C05–C08, C16 the editor | `GET /admin/content/{id}/edit` |
//! | autosave (JSON) | `PUT /admin/content/{id}/edit/save` |
//! | end the session: one revision | `POST /admin/content/{id}/edit/commit` |
//! | Send for review (blocked by accessibility problems) | `POST /admin/content/{id}/edit/submit` |
//! | accept a suggestion (C08) | `POST /admin/content/{id}/edit/suggestions/{sid}/accept` |
//! | presence heartbeat, take over (X05) | `POST /admin/content/{id}/edit/presence`, `.../take-over`, `POST /api/v1/content/{id}/presence` |
//! | C11 preview | `GET /admin/content/{id}/preview` |
//!
//! **The canvas.** The page is drawn by the site's own public template
//! (`crate::theme`, `templates/theme/default/page.html`, with the page frame) and section renderer (`content::render::render_section`),
//! from the working copy or the latest revision, into a same-origin `<iframe srcdoc>`. An
//! iframe rather than a shadow root because "as visitors see it" is literal: the theme's
//! `html`/`body` rules, its media queries (which follow the iframe's width, so C11's phone and
//! tablet widths are real), and its fonts all apply exactly as on the public site, and no admin
//! CSS can leak in. Each section sits in a plain `div[data-section]` (the same wrapper the
//! accessibility check uses). The editor script (`editor/` → `baseline-ui/assets/editor.js`)
//! reaches into the iframe from the admin page: the selected section's black bar, its foot
//! (suggestion, problem) and the problem tags are `<bl-ui>` elements with a shadow root that
//! links the admin stylesheet, so admin styles and the theme never touch.
//!
//! **Saving.** See `session`: autosave into a working copy, one revision per session.

mod presence;
pub mod sanitize;
pub mod session;
pub mod tracked;

#[cfg(test)]
mod site_tests;
#[cfg(test)]
mod tests;

pub use session::spawn_sweeper;

use crate::AppState;
use crate::admin::content::checks::{self, RailCheck};
use crate::admin::content::{AdminResult, Editor, render_page};
use crate::content::details::{self, Details};
use crate::content::html;
use crate::content::items::{self, TransitionInput};
use crate::content::schema::{ContentType, FieldDef, FieldKind, SectionType};
use crate::content::validate::Section;
use crate::content::workflow::Action;
use crate::content::{Problem, suggestions, table, types};
use crate::fmt;
use crate::listings::calendar::{Calendars, calendars_sql};
use crate::manifest::{Auth, Body, Kind, Method, Route, Routes};
use crate::permissions as perm;
use askama::Template;
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use baseline_a11y::Report;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use std::collections::HashMap;
use uuid::Uuid;

// --- Routes --------------------------------------------------------------------------------

/// `baseline-loadtest id content 0`: the seeded, published `/about` page with a pending
/// suggestion on its text section.
const ITEM: (&str, &str) = ("id", "1d9dc733-42e5-82ce-b02b-28714b1d0889");
/// `baseline-loadtest id suggestion 0`
const SUGGESTION: (&str, &str) = ("sid", "9460f5bb-8585-8033-bd63-14de401dccd1");
const T_EDITOR: &[&str] = &["crates/baseline/templates/admin/editor/editor.html"];
const T_PREVIEW: &[&str] = &["crates/baseline/templates/admin/editor/preview.html"];

/// The load test's autosave: a whole page (a save always is) in a fixed session on content 0.
/// Repeating it rewrites one working copy row that nothing else reads; the sweeper never
/// commits this session ([`session::LOADTEST_SESSION`]).
const SAVE_SAMPLE: &str = r#"{"session":"0190d5a8-0000-7000-8000-00000000e417","base_revision_id":"77c81bc8-d007-83fe-8926-e1f0050c73ab","values":{"title":"About Port Alder"},"sections":[{"id":"53a72d98-7017-8a3c-b52e-5ab43abaa217","type":"page_head","values":{}},{"id":"7e7be4bb-09eb-8d6d-b352-6dcd204e8e82","type":"text","values":{"body":"<p>Port Alder is a small town on the coast. Most work on a building needs a permit.</p>"}}]}"#;
const PRESENCE_SAMPLE: &str =
    r#"{"session":"0190d5a8-0000-7000-8000-00000000e417","section":null}"#;

const JSON_WRITE: Route = Route {
    method: Method::Post,
    auth: Auth::Editor,
    kind: Kind::Json,
    load_test: false, // changes content; see each route
    expect_status: 200,
    ..Route::GET
};

const fn json_body(data: &'static str) -> Option<Body> {
    Some(Body {
        content_type: "application/json",
        data,
    })
}

pub fn routes(r: Routes) -> Routes {
    let item = &[ITEM][..];
    r.add(
        Route {
            path: "/admin/content/{id}/edit",
            params: item,
            auth: Auth::Editor,
            templates: T_EDITOR,
            ..Route::GET
        },
        get(page),
    )
    .add(
        Route {
            path: "/admin/content/{id}/preview",
            params: item,
            auth: Auth::Editor,
            templates: T_PREVIEW,
            ..Route::GET
        },
        get(preview),
    )
    .add(
        Route {
            method: Method::Put,
            path: "/admin/content/{id}/edit/save",
            params: item,
            body: json_body(SAVE_SAMPLE),
            // Load tested: it only rewrites the sample session's working copy.
            load_test: true,
            ..JSON_WRITE
        },
        put(save),
    )
    .add(
        Route {
            path: "/admin/content/{id}/edit/presence",
            params: item,
            body: json_body(PRESENCE_SAMPLE),
            load_test: true, // upserts one presence row
            ..JSON_WRITE
        },
        post(heartbeat),
    )
    .add(
        Route {
            path: "/api/v1/content/{id}/presence",
            params: item,
            body: json_body(PRESENCE_SAMPLE),
            load_test: true,
            ..JSON_WRITE
        },
        post(heartbeat_api),
    )
    .add(
        Route {
            path: "/admin/content/{id}/edit/take-over",
            params: item,
            body: json_body(r#"{"session":"0190d5a8-0000-7000-8000-00000000e417","section":"7e7be4bb-09eb-8d6d-b352-6dcd204e8e82"}"#),
            ..JSON_WRITE
        },
        post(take_over),
    )
    .add(
        Route {
            path: "/admin/content/{id}/edit/commit",
            params: item,
            body: json_body(r#"{"session":"0190d5a8-0000-7000-8000-00000000e417"}"#),
            ..JSON_WRITE
        },
        post(commit),
    )
    .add(
        Route {
            path: "/admin/content/{id}/edit/submit",
            params: item,
            body: json_body(r#"{"session":"0190d5a8-0000-7000-8000-00000000e417"}"#),
            expect_status: 409, // the sample page has accessibility problems or is published
            ..JSON_WRITE
        },
        post(submit),
    )
    .add(
        Route {
            path: "/admin/content/{id}/edit/suggestions/{sid}/accept",
            params: &[ITEM, SUGGESTION],
            body: json_body(r#"{"session":"0190d5a8-0000-7000-8000-00000000e417"}"#),
            ..JSON_WRITE
        },
        post(accept),
    )
}

/// For the MCP registry: an agent says it is on a page, and which section it is working on,
/// so people in the editor see it (X05) and it sees them.
pub const OPS: &[crate::mcp::registry::Op] = &[crate::mcp::registry::Op {
    name: "content.presence",
    title: "Say you are working on a page",
    description: "Tells people editing this page in the inline editor that you are working on it, and on which section (null for none). Call it every 15 seconds while you work; send gone: true when you finish. Returns who else is on the page and which sections they have, so you can leave those alone.",
    method: Method::Post,
    path: "/api/v1/content/{id}/presence",
    permission: Some(perm::CONTENT_VIEW),
    input: || {
        crate::mcp::registry::obj(
            json!({
                "id": crate::mcp::registry::uuid("The content item's id"),
                "session": crate::mcp::registry::uuid("Any id you choose, the same on every call while you work"),
                "section": crate::mcp::registry::uuid("The section you are working on, or null"),
                "gone": {"type": "boolean", "description": "true when you have finished"},
            }),
            &["id", "session"],
        )
    },
    ..crate::mcp::registry::Op::write(crate::mcp::registry::Effect::Read, "announce")
}];

// --- Shared lookups ------------------------------------------------------------------------

/// A person's or agent's name ("Someone" if gone).
pub(crate) async fn name_of(conn: &mut PgConnection, id: Uuid) -> String {
    crate::timing::db(
        sqlx::query_scalar::<_, String>(
            "SELECT COALESCE(NULLIF(pe.name, ''), pe.email, a.name, '')
               FROM principal p
               LEFT JOIN person pe ON pe.id = p.id
               LEFT JOIN agent a ON a.id = p.id
              WHERE p.id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *conn),
    )
    .await
    .ok()
    .flatten()
    .filter(|n| !n.is_empty())
    .unwrap_or_else(|| "Someone".into())
}

// --- What the editor script is given -------------------------------------------------------

#[derive(Serialize)]
struct FieldOut<'a> {
    name: &'a str,
    label: &'a str,
    kind: &'static str,
    required: bool,
    help: &'a str,
    many: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    default: Option<&'a Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    options: Vec<(&'a str, &'a str)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max: Option<u32>,
}

fn kind_name(k: &FieldKind) -> &'static str {
    match k {
        FieldKind::Text { .. } => "text",
        FieldKind::FormattedText { .. } => "formatted",
        FieldKind::Number { .. } => "number",
        FieldKind::Boolean => "boolean",
        FieldKind::Date { .. } => "date",
        FieldKind::Link => "link",
        FieldKind::Email => "email",
        FieldKind::Reference {
            target: crate::content::schema::RefTarget::Media,
            ..
        } => "media",
        FieldKind::Reference { .. } => "reference",
        FieldKind::Media => "media",
        FieldKind::List { .. } => "list",
    }
}

fn fields_out(fields: &[FieldDef]) -> Vec<FieldOut<'_>> {
    fields
        .iter()
        .map(|f| FieldOut {
            name: &f.name,
            label: &f.label,
            kind: kind_name(&f.kind),
            required: f.required,
            help: &f.help,
            many: f.cardinality != 1,
            default: f.default.as_ref(),
            options: match &f.kind {
                FieldKind::List { options } => options
                    .iter()
                    .map(|o| (o.value.as_str(), o.label.as_str()))
                    .collect(),
                _ => Vec::new(),
            },
            max: match &f.kind {
                FieldKind::Text { max_length, .. } | FieldKind::FormattedText { max_length } => {
                    *max_length
                }
                _ => None,
            },
        })
        .collect()
}

/// Every section type the add menu may offer for this content type, in its order.
fn allowed(ct: &ContentType, sts: &HashMap<String, SectionType>) -> Vec<String> {
    let mut out: Vec<&SectionType> = sts
        .values()
        .filter(|s| ct.allowed_section_types.contains(&s.machine_name))
        .filter(|s| s.machine_name != "page_head")
        // Details, only for a type with fields of its own to show.
        .filter(|s| !details::is_details(&s.machine_name, &s.fields) || details::has_any(ct))
        .collect();
    // The frame's order: the everyday sections first, then the rest by name.
    let rank = |n: &str| {
        [
            "text",
            "steps",
            "image",
            "callout",
            "table",
            "disclosure",
            "details",
            "contact",
            "listing",
            "related_links",
        ]
        .iter()
        .position(|x| *x == n)
        .unwrap_or(99)
    };
    out.sort_by(|a, b| {
        rank(&a.machine_name)
            .cmp(&rank(&b.machine_name))
            .then(a.label.cmp(&b.label))
    });
    out.into_iter().map(|s| s.machine_name.clone()).collect()
}

/// The checks as the editor draws them: the strip, each section's problems, the rail.
#[derive(Serialize)]
pub struct ChecksOut {
    pub count: usize,
    pub items: Vec<ProblemOut>,
    pub rail: Vec<RailOut>,
}

#[derive(Serialize)]
pub struct ProblemOut {
    /// A section id, or `head` for the page head when the page has no page head section.
    pub section: String,
    /// "Image: no description"
    pub label: String,
    pub title: String,
    pub message: String,
    pub fix: String,
    pub rule: String,
    /// A heading that skips a level: the level it should be (the "Fix" applies it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<u8>,
    /// The words of the element the problem is about, to find it in the section.
    pub target: String,
}

#[derive(Serialize)]
pub struct RailOut {
    pub title: String,
    pub passed: bool,
    pub note: String,
}

impl From<RailCheck> for RailOut {
    fn from(c: RailCheck) -> Self {
        RailOut {
            title: c.title,
            passed: c.passed,
            note: c.note,
        }
    }
}

fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_lowercase().chain(c).collect(),
        None => String::new(),
    }
}

pub fn checks_out(
    report: &Report,
    html: &str,
    sections: &[Section],
    sts: &HashMap<String, SectionType>,
) -> ChecksOut {
    let label_of = |id: &str| -> String {
        if id == checks::HEAD {
            return "Page head".into();
        }
        sections
            .iter()
            .find(|s| s.id.to_string() == id)
            .and_then(|s| sts.get(&s.section_type))
            .map_or("Page".into(), |t| t.label.clone())
    };
    let items: Vec<ProblemOut> = report
        .problems()
        .map(|i| {
            let section = i
                .location
                .as_ref()
                .and_then(|l| l.section.clone())
                .unwrap_or_default();
            let label = format!("{}: {}", label_of(&section), lower_first(&i.title));
            let level = match &i.detail {
                Some(baseline_a11y::Detail::HeadingSkip { from, .. }) => Some(from + 1),
                _ => None,
            };
            let target = i
                .location
                .as_ref()
                .and_then(|l| html.get(l.start..l.end))
                .map(visible_words)
                .unwrap_or_default();
            ProblemOut {
                level,
                target,
                section,
                label,
                title: i.title.clone(),
                message: i.message.clone(),
                fix: i.fix.clone(),
                rule: i.rule.clone(),
            }
        })
        .collect();
    ChecksOut {
        count: items.len(),
        items,
        rail: checks::rail(report)
            .into_iter()
            .map(RailOut::from)
            .collect(),
    }
}

/// The words in a piece of markup, spaces collapsed.
fn visible_words(h: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in h.chars() {
        match c {
            '<' => tag = true,
            '>' => {
                tag = false;
                out.push(' ');
            }
            c if !tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Renders the page's sections as visitors see them and checks them (C16).
async fn check(
    conn: &mut PgConnection,
    site_id: Uuid,
    title: &str,
    values: &Map<String, Value>,
    sections: &[Section],
    sts: &HashMap<String, SectionType>,
) -> Result<(String, HashMap<Uuid, String>, Report), Problem> {
    let (html, each) = checks::render_sections(conn, site_id, title, values, sections, sts).await?;
    let report = checks::check_sections(&html);
    Ok((html, each, report))
}

/// [`check`] for the canvas, whose sections are drawn as the page draws them: its first
/// picture loads at once, and is the hero on the home page (`theme::FIRST_PICTURE`), and a
/// Details section shows the page's own fields as they are in the editor.
async fn check_canvas(
    conn: &mut PgConnection,
    l: &Loaded,
    title: &str,
    values: &Map<String, Value>,
    sections: &[Section],
) -> Result<(String, HashMap<Uuid, String>, Report), Problem> {
    Details::new(l.item.id, l.ct.clone(), values.clone())
        .scope(crate::theme::FIRST_PICTURE.scope(
            std::cell::Cell::new(Some(l.item.path == "/")),
            check(conn, l.item.site_id, title, values, sections, &l.sts),
        ))
        .await
}

#[derive(Serialize)]
struct SuggestionOut {
    id: Uuid,
    section: Uuid,
    by: String,
    agent: bool,
    /// "suggests 21 days, to match the fee schedule updated Nov 30."
    says: String,
    /// Field name → the section's text with the change tracked (a list for steps).
    tracked: Map<String, Value>,
}

fn visible(s: &str) -> String {
    html::check(s)
        .map(|c| c.text)
        .unwrap_or_else(|_| s.to_string())
}

/// A pending suggestion against what the editor shows now.
fn suggestion_out(s: &Pending, section: &Section, st: Option<&SectionType>) -> SuggestionOut {
    let mut tracked = Map::new();
    let mut inserted = String::new();
    for f in st.map(|t| t.fields.as_slice()).unwrap_or(&[]) {
        let (old, new) = (section.values.get(&f.name), s.proposed_values.get(&f.name));
        if old == new {
            continue;
        }
        let as_str = |v: Option<&Value>| v.and_then(Value::as_str).unwrap_or("").to_string();
        let words = |a: &str, b: &str, inserted: &mut String| {
            for p in crate::content::diff::words(a, b) {
                if p.op == crate::content::diff::Op::Insert {
                    inserted.push_str(&p.text);
                }
            }
        };
        match (&f.kind, f.cardinality == 1) {
            (FieldKind::FormattedText { .. }, true) => {
                let (a, b) = (as_str(old), as_str(new));
                words(&visible(&a), &visible(&b), &mut inserted);
                tracked.insert(f.name.clone(), Value::String(tracked::html(&a, &b)));
            }
            (FieldKind::Text { .. }, true) => {
                let (a, b) = (as_str(old), as_str(new));
                words(&a, &b, &mut inserted);
                tracked.insert(f.name.clone(), Value::String(tracked::text(&a, &b)));
            }
            (FieldKind::Text { .. }, false) => {
                let list = |v: Option<&Value>| -> Vec<String> {
                    v.and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .map(|x| x.as_str().unwrap_or("").to_string())
                                .collect()
                        })
                        .unwrap_or_default()
                };
                let (a, b) = (list(old), list(new));
                let n = a.len().max(b.len());
                let out: Vec<Value> = (0..n)
                    .map(|i| {
                        let (x, y) = (
                            a.get(i).map_or("", String::as_str),
                            b.get(i).map_or("", String::as_str),
                        );
                        words(x, y, &mut inserted);
                        Value::String(tracked::text(x, y))
                    })
                    .collect();
                tracked.insert(f.name.clone(), Value::Array(out));
            }
            _ => {}
        }
    }
    let inserted = inserted.split_whitespace().collect::<Vec<_>>().join(" ");
    let what = if !inserted.is_empty() && inserted.chars().count() <= 40 {
        format!("suggests {}", inserted.trim_end_matches(['.', ',']))
    } else {
        "suggests a change".to_string()
    };
    let note = s.note.trim().trim_end_matches('.');
    let says = if note.is_empty() {
        format!("{what}.")
    } else if note.starts_with("to ") || note.starts_with("so ") || note.starts_with("because") {
        format!("{what}, {note}.")
    } else {
        format!("{what}. {note}.")
    };
    SuggestionOut {
        id: s.id,
        section: s.section_id,
        by: s.by_name.clone(),
        agent: s.agent,
        says,
        tracked,
    }
}

#[derive(Serialize)]
struct ActivityOut {
    who: String,
    agent: bool,
    what: String,
    when: String,
}

fn activity_words(action: &str) -> &'static str {
    match action {
        "content.create" => "created the page",
        "content.save" => "edited the page",
        "content.restore_revision" => "restored an older revision",
        "content.accept_suggestion" | "suggestion.accept" => "accepted a suggestion",
        "suggestion.create" => "suggested 1 change",
        "suggestion.dismiss" => "dismissed a suggestion",
        "content.submit" => "sent it for review",
        "content.return" => "sent it back from review",
        "content.publish" => "published it",
        "content.schedule" => "scheduled it",
        crate::content::items::SCHEDULE_FAILED => "could not publish it on time",
        "content.unpublish" => "unpublished it",
        "content.archive" => "archived it",
        "content.change_path" => "changed its address",
        "content.trash" => "moved it to the trash",
        "content.untrash" => "restored it from the trash",
        _ => "changed it",
    }
}

#[derive(Serialize)]
struct Data {
    item: ItemOut,
    session: Uuid,
    version: Option<i32>,
    base: Uuid,
    values: Map<String, Value>,
    sections: Vec<Section>,
    types: HashMap<String, TypeOut>,
    allowed: Vec<String>,
    /// What a Listing section can show as a calendar.
    calendars: Calendars,
    suggestions: Vec<SuggestionOut>,
    checks: ChecksOut,
    presence: Vec<presence::Other>,
    me: Me,
    icons: HashMap<&'static str, String>,
    css: String,
    font: String,
    can_submit: bool,
    resumed: bool,
    /// Files the page's fields point at, by id.
    media: HashMap<String, MediaOut>,
    /// Back from the media picker (M06): `[field, media id]`, where field is
    /// `<section id>.<name>` or `item.<name>`.
    pick: Option<(String, Uuid)>,
    /// A notice to show on arrival ("Created as a draft.").
    arrived: String,
}

#[derive(Serialize)]
struct ItemOut {
    id: Uuid,
    title: String,
    path: String,
    type_label: String,
    /// The status whose mark the band shows ([`mark_of`]), and its words.
    status: String,
    status_label: String,
    /// The words for a phone (`fmt::status_short`).
    status_short: &'static str,
    /// The number the session's changes will be saved as.
    next_revision: i32,
    published_revision: Option<i32>,
}

#[derive(Serialize)]
struct Me {
    id: Uuid,
    name: String,
}

#[derive(Serialize)]
struct TypeOut {
    label: String,
    description: String,
    icon: String,
    fields: Value,
}

const ICONS: &[&str] = &[
    "arrow-up",
    "arrow-down",
    "copy",
    "trash-2",
    "ellipsis",
    "plus",
    "chevron-down",
    "search",
    "bot",
    "users",
    "triangle-alert",
    "x",
    "check",
    "grip-vertical",
    "link",
    "image",
    "file-text",
    "list",
    "wifi-off",
    "refresh-cw",
];

fn icons(sts: &HashMap<String, SectionType>) -> HashMap<&'static str, String> {
    let mut out: HashMap<&'static str, String> = ICONS
        .iter()
        .filter(|n| baseline_ui::icon_body(n).is_some())
        .map(|n| (*n, baseline_ui::icon_stroke(n, 20, "2.2").to_string()))
        .collect();
    // Section type icons are chosen by site builders: only the ones the kit has.
    for st in sts.values() {
        let name = crate::admin::content::icon_or(&st.icon, "file-text");
        if let Some(k) = baseline_ui::icon_names().find(|n| *n == name) {
            out.entry(k)
                .or_insert_with(|| baseline_ui::icon_stroke(k, 22, "2").to_string());
        }
    }
    out
}

/// The item and its latest revision, as the editor needs them.
#[derive(Deserialize)]
struct ItemLite {
    id: Uuid,
    site_id: Uuid,
    #[serde(rename = "type")]
    type_name: String,
    status: String,
    path: String,
    trashed: bool,
    publish_at: Option<chrono::DateTime<Utc>>,
    revision_id: Uuid,
    number: i32,
    title: String,
    field_values: Value,
    sections: Value,
    published: Option<i32>,
    /// The shapes its workflow lets it move to now (`content::workflows`).
    #[serde(default)]
    wf_targets: Vec<String>,
    /// Its workflow has no state of its status: the v1 moves are offered.
    #[serde(default)]
    wf_stranded: bool,
}

impl ItemLite {
    /// Its status as the admin shows it, as `items::ItemView::shown_status`.
    fn shown_status(&self, now: chrono::DateTime<Utc>) -> (&'static str, String) {
        fmt::item_status(&self.status, self.published.is_some(), None, now)
    }

    /// The v1 actions the item's workflow allows now (`items::view` works out the same list).
    fn allowed(&self) -> Vec<Action> {
        use crate::content::workflow;
        match workflow::Status::parse(&self.status) {
            Some(st) if !self.trashed => workflow::allowed(st)
                .into_iter()
                .filter(|a| {
                    self.wf_stranded
                        || workflow::transition(st, *a)
                            .is_some_and(|to| self.wf_targets.iter().any(|t| t == to.as_str()))
                })
                .collect(),
            _ => Vec::new(),
        }
    }
}

#[derive(Deserialize)]
struct SiteLite {
    name: String,
    origin: String,
}

#[derive(Deserialize)]
struct Pending {
    id: Uuid,
    section_id: Uuid,
    proposed_values: Value,
    note: String,
    by_name: String,
    agent: bool,
}

#[derive(Deserialize)]
struct Act {
    action: String,
    at: chrono::DateTime<Utc>,
    by_name: String,
    agent: bool,
}

/// Everything the editor page needs.
struct Loaded {
    site: SiteLite,
    item: ItemLite,
    ct: ContentType,
    sts: HashMap<String, SectionType>,
    pending: Vec<Pending>,
    working: Option<session::WorkingCopy>,
    others: Vec<presence::Other>,
    activity: Vec<Act>,
    calendars: Calendars,
}

/// A principal's name and whether it is an agent, for a column `col`.
macro_rules! who {
    ($col:literal) => {
        concat!(
            "COALESCE((SELECT COALESCE(NULLIF(pe.name, ''), pe.email) FROM person pe WHERE pe.id = ", $col, "),
                      (SELECT ag.name FROM agent ag WHERE ag.id = ", $col, "), 'Someone') AS by_name,
             EXISTS (SELECT 1 FROM agent ag WHERE ag.id = ", $col, ") AS agent"
        )
    };
}

/// One round trip: the page answers in well under 15ms only if it doesn't wait on a dozen.
const LOAD_SQL: &str = concat!(
    "WITH i AS (SELECT * FROM content_item WHERE id = $1 AND site_id = COALESCE($5::uuid, site_only())),
          r AS (SELECT r.* FROM content_revision r JOIN i ON r.id = i.latest_revision_id)
     SELECT
      (SELECT row_to_json(x) FROM (
         SELECT i.id, i.site_id, i.type, i.status, i.path, i.trashed_at IS NOT NULL AS trashed,
                i.publish_at, r.id AS revision_id, r.number, r.title, r.field_values, r.sections,
                (SELECT p.number FROM content_revision p WHERE p.id = i.published_revision_id) AS published,
                ARRAY(SELECT ts.shape FROM workflow_transition t JOIN workflow_state ts ON ts.id = t.to_state
                       WHERE t.from_state = w.state) AS wf_targets,
                w.state IS NULL AS wf_stranded
           FROM i CROSS JOIN r
           CROSS JOIN LATERAL (SELECT workflow_item_state(i.site_id, i.type, i.status, i.state_id) AS state) w) x) AS item,
      (SELECT row_to_json(x) FROM (SELECT name, origin FROM site WHERE id = (SELECT site_id FROM i)) x) AS site,
      (SELECT row_to_json(x) FROM (
         SELECT c.machine_name, c.label, c.description, c.icon, c.fields, c.default_sections, c.url_pattern,
                ARRAY(SELECT s.machine_name FROM section_type s
                       WHERE s.allowed_everywhere
                          OR s.machine_name IN (SELECT section_type FROM content_type_section_type
                                                 WHERE site_id = c.site_id AND content_type = c.machine_name)
                       ORDER BY s.machine_name) AS allowed_section_types
           FROM content_type c JOIN i ON c.machine_name = i.type AND c.site_id = i.site_id) x) AS ct,
      (SELECT json_agg(x) FROM (
         SELECT s.machine_name, s.label, s.description, s.icon, s.fields, s.allowed_everywhere,
                ARRAY(SELECT content_type FROM content_type_section_type j
                       WHERE j.section_type = s.machine_name AND j.site_id = (SELECT site_id FROM i)
                       ORDER BY content_type) AS allowed_on
           FROM section_type s) x) AS sts,
      (SELECT json_agg(x) FROM (
         SELECT g.id, g.section_id, g.proposed_values, g.note, ", who!("g.suggested_by"), "
           FROM content_suggestion g WHERE g.item_id = $1 AND g.status = 'pending'
          ORDER BY g.created_at DESC) x) AS pending,
      (SELECT row_to_json(x) FROM (
         SELECT w.session_id, w.item_id, w.author_id, w.base_revision_id, w.title, w.field_values,
                w.sections, w.version, w.updated_at
           FROM editor_working_copy w
          WHERE w.item_id = $1 AND CASE WHEN $3::uuid IS NULL THEN w.author_id = $2 AND w.session_id <> $4 ELSE w.session_id = $3 END
          ORDER BY w.updated_at DESC LIMIT 1) x) AS working,
      (SELECT json_agg(x) FROM (
         SELECT session_id AS session, name, kind, section_id AS section FROM editor_presence
          WHERE item_id = $1 AND seen_at > now() - interval '45 seconds'
          ORDER BY seen_at DESC LIMIT 10) x) AS presence,
      (SELECT json_agg(x) FROM (
         SELECT a.action, a.at, ", who!("a.actor_id"), "
           FROM audit_event a WHERE a.target_type = 'content_item' AND a.target_id = $1::text
          ORDER BY a.at DESC LIMIT 4) x) AS activity,
      ", calendars_sql!("(SELECT site_id FROM i)"), " AS calendars"
);

async fn load(
    s: &AppState,
    me: &Editor,
    id: Uuid,
    session_hint: Option<Uuid>,
) -> AdminResult<Loaded> {
    me.actor.require(perm::CONTENT_VIEW)?;
    #[allow(clippy::type_complexity)]
    let row: (
        Option<Value>,
        Option<Value>,
        Option<Value>,
        Option<Value>,
        Option<Value>,
        Option<Value>,
        Option<Value>,
        Option<Value>,
        Option<Value>,
    ) = crate::timing::db(
        sqlx::query_as(LOAD_SQL)
            .bind(id)
            .bind(me.id)
            .bind(session_hint)
            .bind(session::LOADTEST_SESSION)
            .bind(crate::sites::current())
            .fetch_one(&s.db),
    )
    .await?;
    let (item, site, ct, sts, pending, working, others, activity, calendars) = row;
    let item: ItemLite =
        serde_json::from_value(item.ok_or_else(|| Problem::not_found("Content item"))?)?;
    let site: SiteLite = serde_json::from_value(site.ok_or_else(|| {
        Problem::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "not_installed",
            "Baseline is not installed yet",
        )
    })?)?;
    let ct: ContentType =
        serde_json::from_value(ct.ok_or_else(|| Problem::not_found("Content type"))?)?;
    let list = |v: Option<Value>| v.unwrap_or(Value::Array(Vec::new()));
    let sts: Vec<SectionType> = serde_json::from_value(list(sts))?;
    Ok(Loaded {
        site,
        item,
        ct,
        sts: sts
            .into_iter()
            .map(|t| (t.machine_name.clone(), t))
            .collect(),
        pending: serde_json::from_value(list(pending))?,
        working: working.map(serde_json::from_value).transpose()?,
        others: serde_json::from_value(list(others))?,
        activity: serde_json::from_value(list(activity))?,
        calendars: calendars
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default(),
    })
}

/// The content to show: the working copy if there is one, else the latest revision.
/// Title, item values, sections and the base revision.
type Shown = (String, Map<String, Value>, Vec<Section>, Uuid);

fn content(l: &Loaded) -> Result<Shown, Problem> {
    Ok(match &l.working {
        Some(w) => (
            w.title.clone(),
            serde_json::from_value(w.field_values.clone())?,
            serde_json::from_value(w.sections.clone())?,
            w.base_revision_id,
        ),
        None => (
            l.item.title.clone(),
            serde_json::from_value(l.item.field_values.clone())?,
            serde_json::from_value(l.item.sections.clone())?,
            l.item.revision_id,
        ),
    })
}

/// The page as visitors would see it, drawn by the public theme with its page frame (menus,
/// breadcrumbs, footer), so the canvas is literally the public page.
async fn canvas_html(
    conn: &mut PgConnection,
    l: &Loaded,
    title: &str,
    values: &Map<String, Value>,
    body: &str,
) -> Result<String, Problem> {
    let summary = values.get("summary").and_then(Value::as_str).unwrap_or("");
    let description = crate::theme::description(&visible(summary), body, title);
    let mut deps = std::collections::BTreeSet::new();
    let lang = crate::content::languages::default_cached();
    crate::theme::render_page(
        conn,
        &crate::theme::PageParts {
            site_id: l.item.site_id,
            site_name: &l.site.name,
            origin: &l.site.origin,
            lang: &lang,
            type_name: &l.item.type_name,
            title,
            description: &description,
            path: &l.item.path,
            body,
            search_title: "",
            share_image: None,
            i18n: None,
            not_found: false,
        },
        &mut deps,
    )
    .await
}

/// `<script type="application/json">` content: nothing in it can close the element.
fn script_json<T: Serialize>(v: &T) -> Result<String, Problem> {
    Ok(serde_json::to_string(v)?
        .replace("</", "<\\/")
        .replace("<!--", "<\\!--"))
}

/// A chosen file as the rail and canvas show it (C07): never its id.
#[derive(Serialize)]
pub struct MediaOut {
    name: String,
    alt: String,
    decorative: bool,
    /// A small ready thumbnail, or "".
    thumb: String,
    image: bool,
}

fn is_media(k: &FieldKind) -> bool {
    matches!(
        k,
        FieldKind::Media
            | FieldKind::Reference {
                target: crate::content::schema::RefTarget::Media,
                ..
            }
    )
}

/// Every media id the page's fields point at.
fn media_ids(
    values: &Map<String, Value>,
    sections: &[Section],
    sts: &HashMap<String, SectionType>,
) -> Vec<Uuid> {
    let mut out = Vec::new();
    let mut take = |v: Option<&Value>| {
        for x in v.into_iter().flat_map(|v| match v {
            Value::Array(a) => a.iter().collect::<Vec<_>>(),
            other => vec![other],
        }) {
            if let Some(id) = x.as_str().and_then(|s| Uuid::parse_str(s).ok()) {
                out.push(id);
            }
        }
    };
    for s in sections {
        for f in sts.get(&s.section_type).map_or(&[][..], |t| &t.fields[..]) {
            if is_media(&f.kind) {
                take(s.values.get(&f.name));
            }
        }
    }
    // Item fields: any value that looks like an id and is a media row (checked by the query).
    for v in values.values() {
        take(Some(v));
    }
    out.sort();
    out.dedup();
    out
}

async fn media_out(db: &sqlx::PgPool, ids: &[Uuid]) -> Result<HashMap<String, MediaOut>, Problem> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<crate::media::Media> = crate::timing::db(
        sqlx::query_as(&format!(
            "SELECT {} FROM media WHERE id = ANY($1) AND site_id = COALESCE($2::uuid, site_only())",
            crate::media::COLUMNS
        ))
        .bind(ids)
        .bind(crate::sites::current())
        .fetch_all(db),
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|m| {
            let thumb = crate::media::html::thumb(&m).map_or(String::new(), |d| d.url());
            (
                m.id.to_string(),
                MediaOut {
                    name: m.filename.clone(),
                    alt: m.alt_text.clone(),
                    decorative: m.decorative,
                    thumb,
                    image: m.kind == "image",
                },
            )
        })
        .collect())
}

// --- The editor page -----------------------------------------------------------------------

struct RailSection {
    id: String,
    label: String,
    note: String,
    problem: bool,
    href: String,
}

#[derive(Template)]
#[template(path = "admin/editor/editor.html")]
struct EditorPage {
    id: Uuid,
    title: String,
    status: &'static str,
    /// The band's: without the day of a scheduled update, which the Status panel has.
    status_label: String,
    status_short: &'static str,
    /// The band is full on a phone: a live page's status and Send.
    crowded: bool,
    /// The day of a live page's update, after the words (`fmt::status_day`).
    status_day: String,
    canvas: String,
    data: String,
    script: String,
    rail_sections: Vec<RailSection>,
    problems: usize,
    strip: Vec<(String, String)>,
    rail_checks: Vec<RailOut>,
    status_note: String,
    path: String,
    type_label: String,
    publish_note: String,
    activity: Vec<ActivityOut>,
    can_submit: bool,
}

fn section_note(s: &Section, st: Option<&SectionType>) -> String {
    let v = &s.values;
    let count = |k: &str, one: &str, many: &str| {
        let n = v.get(k).and_then(Value::as_array).map_or(0, Vec::len) as i64;
        fmt::count(n, one, many)
    };
    match s.section_type.as_str() {
        "page_head" => "Title, summary".into(),
        "text" => {
            let body = v.get("body").and_then(Value::as_str).unwrap_or("");
            let n = body.matches("<p>").count() as i64;
            if n == 0 {
                "Empty".into()
            } else {
                fmt::count(n, "paragraph", "paragraphs")
            }
        }
        "steps" => count("steps", "step", "steps"),
        "related_links" => count("links", "link", "links"),
        "disclosure" => v
            .get("heading")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        "contact" => v
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        t if st.is_some_and(|st| crate::theme::search_box::is_search_box(t, &st.fields)) => {
            match v.get("label").and_then(Value::as_str).map(str::trim) {
                Some(l) if !l.is_empty() => l.to_owned(),
                _ => "Search this site".into(),
            }
        }
        t if st.is_some_and(|st| table::is_table(t, &st.fields)) => table::note(v),
        _ => st.map_or(String::new(), |t| t.description.clone()),
    }
}

#[derive(Deserialize)]
pub struct PageQuery {
    session: Option<Uuid>,
    /// `form`: opened from Edit as a form (C09), which saves revisions, not a working copy.
    from: Option<String>,
    /// Set when C09's Preview saved first.
    saved: Option<String>,
}

pub async fn page(
    State(s): State<AppState>,
    me: Editor,
    Path(id): Path<Uuid>,
    axum::extract::RawQuery(q): axum::extract::RawQuery,
) -> AdminResult<Response> {
    me.need(perm::CONTENT_EDIT)?;
    let q: Vec<(String, String)> =
        url::form_urlencoded::parse(q.as_deref().unwrap_or("").as_bytes())
            .into_owned()
            .collect();
    let get = |k: &str| q.iter().find(|(kk, _)| kk == k).map(|(_, v)| v.clone());
    let pick = get("pick").zip(get("media").and_then(|m| Uuid::parse_str(&m).ok()));
    let arrived = match get("done").as_deref() {
        Some("create") => "Created as a draft. Click any part of the page to edit it.".to_string(),
        _ => String::new(),
    };
    let l = load(&s, &me, id, None).await?;
    let (title, values, sections, base) = content(&l)?;
    let mut c = s.db.acquire().await?;
    let (body, _, report) = check_canvas(&mut c, &l, &title, &values, &sections).await?;
    let canvas = canvas_html(&mut c, &l, &title, &values, &body).await?;

    drop(c);
    let sugg: Vec<SuggestionOut> = l
        .pending
        .iter()
        .filter_map(|sg| {
            let section = sections.iter().find(|x| x.id == sg.section_id)?;
            Some(suggestion_out(
                sg,
                section,
                l.sts.get(&section.section_type),
            ))
        })
        .collect();
    let checks = checks_out(&report, &body, &sections, &l.sts);
    let now = Utc::now();
    let activity: Vec<ActivityOut> = l
        .activity
        .iter()
        .map(|a| ActivityOut {
            // Kept under the person who scheduled it, who did nothing wrong.
            who: if a.action == crate::content::items::SCHEDULE_FAILED {
                "The scheduler".into()
            } else {
                a.by_name.clone()
            },
            agent: a.agent,
            what: activity_words(&a.action).into(),
            when: fmt::ago(a.at, now),
        })
        .collect();
    let next_revision = l.item.number + 1;
    let published = l.item.published;
    let status_note = match published {
        Some(p) if p != l.item.number || l.working.is_some() => format!(
            "Visitors still see revision {p}. Your changes are saved as revision {next_revision}."
        ),
        Some(p) => format!(
            "Visitors see revision {p}. Your changes are saved as revision {next_revision}."
        ),
        None => format!("Not published yet. Your changes are saved as revision {next_revision}."),
    };
    let status_note = match l.item.status.as_str() {
        "draft" | "in_review" => {
            let mut c = s.db.acquire().await?;
            let missed = items::missed_note(&mut c, id, &title).await?;
            format!("{missed} {status_note}").trim_start().to_owned()
        }
        _ => status_note,
    };
    let rail_sections: Vec<RailSection> = {
        let mut out = Vec::new();
        if !sections.iter().any(|x| x.section_type == "page_head") {
            out.push(RailSection {
                id: checks::HEAD.into(),
                label: "Page head".into(),
                note: "Title, summary".into(),
                problem: checks.items.iter().any(|p| p.section == checks::HEAD),
                href: format!("/admin/content/{id}"),
            });
        }
        for x in &sections {
            let st = l.sts.get(&x.section_type);
            let sid = x.id.to_string();
            let problem = checks.items.iter().find(|p| p.section == sid);
            let n_sugg = sugg.iter().filter(|g| g.section == x.id).count();
            out.push(RailSection {
                label: st.map_or(x.section_type.clone(), |t| t.label.clone()),
                note: match (problem, n_sugg) {
                    (Some(p), _) => p.title.clone(),
                    (None, n) if n > 0 => fmt::count(n as i64, "suggestion", "suggestions"),
                    _ => section_note(x, st),
                },
                problem: problem.is_some(),
                href: format!("/admin/content/{id}/sections/{sid}"),
                id: sid,
            });
        }
        out
    };
    let can_submit = l.item.allowed().contains(&Action::Submit);
    let session = l
        .working
        .as_ref()
        .map_or_else(Uuid::now_v7, |w| w.session_id);
    let data = Data {
        item: ItemOut {
            id,
            title: title.clone(),
            path: l.item.path.clone(),
            type_label: l.ct.label.clone(),
            status: mark_of(&l.item.status, published.is_some()).to_owned(),
            status_label: l.item.shown_status(now).1,
            status_short: fmt::status_short(&l.item.status, published.is_some()),
            next_revision,
            published_revision: published,
        },
        session,
        version: l.working.as_ref().map(|w| w.version),
        base,
        values: values.clone(),
        sections: sections.clone(),
        types: l
            .sts
            .iter()
            .map(|(k, t)| {
                (
                    k.clone(),
                    TypeOut {
                        label: t.label.clone(),
                        description: t.description.clone(),
                        icon: crate::admin::content::icon_or(&t.icon, "file-text"),
                        fields: serde_json::to_value(fields_out(&t.fields)).unwrap_or_default(),
                    },
                )
            })
            .chain(std::iter::once((
                "@item".to_string(),
                TypeOut {
                    label: l.ct.label.clone(),
                    description: String::new(),
                    icon: String::new(),
                    fields: serde_json::to_value(fields_out(&l.ct.fields)).unwrap_or_default(),
                },
            )))
            .collect(),
        allowed: allowed(&l.ct, &l.sts),
        calendars: l.calendars.clone(),
        suggestions: sugg,
        presence: l.others.clone(),
        me: Me {
            id: me.id,
            name: me.name.clone(),
        },
        icons: icons(&l.sts),
        css: baseline_ui::assets::url("admin.css"),
        font: baseline_ui::assets::url("fonts/schibsted-grotesk-latin-wght-normal.woff2"),
        can_submit,
        resumed: l.working.is_some(),
        media: {
            let mut ids = media_ids(&values, &sections, &l.sts);
            ids.extend(pick.as_ref().map(|p| p.1));
            media_out(&s.db, &ids).await?
        },
        pick,
        arrived,
        checks,
    };
    let strip = data
        .checks
        .items
        .iter()
        .map(|p| (p.section.clone(), p.label.clone()))
        .collect();
    let page = EditorPage {
        id,
        title: if title.trim().is_empty() {
            "Untitled".into()
        } else {
            title
        },
        status: l.item.shown_status(now).0,
        status_label: l.item.shown_status(now).1,
        status_short: fmt::status_short(&l.item.status, published.is_some()),
        crowded: published.is_some() && can_submit,
        status_day: fmt::status_day(
            &l.item.status,
            l.item.published.is_some(),
            l.item.publish_at,
            now,
        ),
        canvas,
        problems: data.checks.count,
        strip,
        rail_checks: Vec::new(),
        status_note,
        path: l.item.path.clone(),
        type_label: l.ct.label.clone(),
        publish_note: match l.item.publish_at {
            Some(at) => format!("{} (UTC)", fmt::when(at, now)),
            None => "not scheduled".into(),
        },
        activity,
        can_submit,
        rail_sections,
        script: baseline_ui::assets::url("editor.js"),
        data: String::new(),
    };
    let page = EditorPage {
        rail_checks: data
            .checks
            .rail
            .iter()
            .map(|r| RailOut {
                title: r.title.clone(),
                passed: r.passed,
                note: r.note.clone(),
            })
            .collect(),
        data: script_json(&data)?,
        ..page
    };
    render_page(&page)
}

// --- Autosave, commit, submit --------------------------------------------------------------

type JsonResult = Result<Response, Problem>;

pub async fn save(
    State(s): State<AppState>,
    me: Editor,
    Path(id): Path<Uuid>,
    Json(body): Json<session::SaveBody>,
) -> JsonResult {
    let render = body.render.clone();
    let saved = session::save(&s.db, &me.actor, id, body).await?;
    let mut c = s.db.acquire().await?;
    let sts = &saved.sts;
    let (checked_html, each, report) =
        Details::new(saved.item.id, saved.ct.clone(), saved.values.clone())
            .scope(check(
                &mut c,
                saved.item.site_id,
                &saved.title,
                &saved.values,
                &saved.sections,
                sts,
            ))
            .await?;
    let html: Map<String, Value> = render
        .iter()
        .filter_map(|sid| {
            each.get(sid)
                .map(|h| (sid.to_string(), Value::String(h.clone())))
        })
        .collect();
    Ok(Json(json!({
        "version": saved.version,
        "saved_at": saved.saved_at,
        "latest_revision_id": saved.item.latest_revision_id,
        "next_revision": saved.item.revision_count + 1,
        "status": saved.item.status,
        "checks": checks_out(&report, &checked_html, &saved.sections, sts),
        "html": html,
        "media": media_out(&s.db, &media_ids(&saved.values, &saved.sections, sts)).await?,
    }))
    .into_response())
}

#[derive(Deserialize)]
pub struct SessionBody {
    session: Uuid,
}

/// The status whose mark the band shows: a live page's is the published one, whatever is over
/// it (`fmt::item_status`).
fn mark_of(status: &str, live: bool) -> &str {
    if live { "published" } else { status }
}

fn view_json(v: &items::ItemView) -> Value {
    json!({
        // For the band's mark and words, which `editor.js` draws again.
        "status": mark_of(&v.status, v.published_revision.is_some()),
        "status_label": v.shown_status(false).1,
        "status_short": v.short_status(),
        "revision": v.latest_revision.number,
        "latest_revision_id": v.latest_revision.id,
        "published_revision": v.published_revision.as_ref().map(|p| p.number),
    })
}

/// Ends a session. `save` carries the last changes when the page is being left, so one
/// `keepalive` request saves and commits.
#[derive(Deserialize)]
pub struct CommitBody {
    session: Uuid,
    #[serde(default)]
    save: Option<session::SaveBody>,
}

pub async fn commit(
    State(s): State<AppState>,
    me: Editor,
    Path(id): Path<Uuid>,
    Json(b): Json<CommitBody>,
) -> JsonResult {
    if let Some(save) = b.save {
        if save.session != b.session {
            return Err(Problem::bad_request("The save is for another session."));
        }
        session::save(&s.db, &me.actor, id, save).await?;
    }
    let out = session::commit(&s.db, &me.actor, id, b.session).await?;
    let v = match out {
        session::Committed::Revision(v) => *v,
        session::Committed::Nothing => {
            let mut c = s.db.acquire().await?;
            items::get(&mut c, &me.actor, id).await?
        }
    };
    Ok(Json(view_json(&v)).into_response())
}

/// Send for review: commit the session, check the page, and only then submit. Blocked (409,
/// `accessibility`) while the checker finds problems, whatever the client thinks.
pub async fn submit(
    State(s): State<AppState>,
    me: Editor,
    Path(id): Path<Uuid>,
    Json(b): Json<SessionBody>,
) -> JsonResult {
    session::commit(&s.db, &me.actor, id, b.session).await?;
    let mut c = s.db.acquire().await?;
    let v = items::get(&mut c, &me.actor, id).await?;
    let values: Map<String, Value> = serde_json::from_value(v.latest_revision.values.clone())?;
    let sections: Vec<Section> = serde_json::from_value(v.latest_revision.sections.clone())?;
    let sts = types::section_types(&mut c).await?;
    let ct = session::content_type(&mut c, &v.type_name).await?;
    let (_, _, report) = Details::new(id, ct, values.clone())
        .scope(check(
            &mut c,
            v.site_id,
            &v.latest_revision.title,
            &values,
            &sections,
            &sts,
        ))
        .await?;
    drop(c);
    let n = report.problems().count();
    if n > 0 {
        return Err(Problem::conflict(
            "accessibility",
            format!(
                "Fix {} first",
                fmt::count(n as i64, "accessibility problem", "accessibility problems")
            ),
        )
        .detail("Problems found by the accessibility check must be fixed before the page goes for review."));
    }
    let (v, purge) = items::transition(
        &s.db,
        &me.actor,
        id,
        TransitionInput::action(Action::Submit),
    )
    .await?;
    purge.send();
    Ok(Json(view_json(&v)).into_response())
}

/// Accept (C08): the session is committed first, so the suggestion lands on the newest text
/// and nothing typed is lost. The editor then reloads into a new session.
pub async fn accept(
    State(s): State<AppState>,
    me: Editor,
    Path((id, sid)): Path<(Uuid, Uuid)>,
    Json(b): Json<SessionBody>,
) -> JsonResult {
    session::commit(&s.db, &me.actor, id, b.session).await?;
    let (sug, v) = suggestions::accept(&s.db, &me.actor, sid).await?;
    if sug.item_id != id {
        return Err(Problem::bad_request("That suggestion is for another page."));
    }
    Ok(Json(view_json(&v)).into_response())
}

// --- Presence ------------------------------------------------------------------------------

pub async fn heartbeat(
    State(s): State<AppState>,
    me: Editor,
    Path(id): Path<Uuid>,
    Json(b): Json<presence::Beat>,
) -> JsonResult {
    presence::beat(&s, me.id, &me.name, &me.actor, id, b).await
}

/// The same heartbeat for agents on the JSON API (bearer token), so an agent working on a page
/// shows in the editor.
pub async fn heartbeat_api(
    State(s): State<AppState>,
    who: crate::auth::CurrentPrincipal,
    Path(id): Path<Uuid>,
    Json(b): Json<presence::Beat>,
) -> JsonResult {
    let actor = crate::content::Actor::from_principal(&who);
    presence::beat(&s, who.id, &who.name, &actor, id, b).await
}

pub async fn take_over(
    State(s): State<AppState>,
    me: Editor,
    Path(id): Path<Uuid>,
    Json(b): Json<presence::Beat>,
) -> JsonResult {
    presence::take_over(&s, &me, id, b).await
}

// --- Preview (C11) -------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "admin/editor/preview.html")]
struct PreviewPage {
    title: String,
    canvas: String,
    live_path: String,
    edit_href: String,
    back_label: &'static str,
    saved_first: bool,
}

pub async fn preview(
    State(s): State<AppState>,
    me: Editor,
    Path(id): Path<Uuid>,
    Query(q): Query<PageQuery>,
) -> AdminResult<Response> {
    me.need(perm::CONTENT_VIEW)?;
    let from_form = q.from.as_deref() == Some("form");
    let mut l = load(&s, &me, id, q.session).await?;
    if from_form {
        // The form saves revisions: show the latest, not an inline-editor working copy.
        l.working = None;
    }
    let (title, values, sections, _) = content(&l)?;
    let mut c = s.db.acquire().await?;
    let (body, _, _) = check_canvas(&mut c, &l, &title, &values, &sections).await?;
    // Visitors see no editing wrappers' attributes either: they are plain divs.
    let canvas = canvas_html(&mut c, &l, &title, &values, &body).await?;
    render_page(&PreviewPage {
        title: if title.trim().is_empty() {
            "Untitled".into()
        } else {
            title
        },
        canvas,
        live_path: if l.item.published.is_some() {
            l.item.path.clone()
        } else {
            String::new()
        },
        edit_href: if from_form {
            format!("/admin/content/{id}")
        } else {
            format!("/admin/content/{id}/edit")
        },
        saved_first: from_form && q.saved.is_some(),
        back_label: if from_form {
            "Back to the form"
        } else {
            "Back to the editor"
        },
    })
}
