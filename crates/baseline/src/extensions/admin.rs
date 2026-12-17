//! Extend › Extensions: the Installed list (E01) and one extension (E02), with Remove (E03-remove).
//!
//! | Route | |
//! |---|---|
//! | `GET /admin/extend` | E01: installed extensions and Baseline's own modules, each with an on/off switch |
//! | `GET /admin/extend/{name}` | E02: what it adds, what it can access, about |
//! | `POST /admin/extend/{name}/toggle` | Turn it on (`on=1`) or off (`on=0`). Turning off something in use asks first |
//! | `GET /admin/extend/{name}/off` | The "Turn it off?" dialog: what stops (E01, or E02 with `back=page`) |
//! | `GET /admin/extend/{name}/remove`, `POST …/remove` | Remove it, after a dialog |
//!
//! The Available tab, the install dialog and Updates are `admin_registry`. The switch is a
//! submit button in a small form per row, so it works without JavaScript.
use super::View;
use crate::AppState;
use crate::admin::account::form;
use crate::admin::gate::{self, SignedIn};
use crate::auth::{CurrentPrincipal, permissions};
use crate::manifest::{Auth, Route, Routes};
use askama::Template;
use axum::{
    Form,
    extract::{Path, RawQuery, State},
    http::HeaderMap,
    response::Response,
    routing::{get, post},
};
use baseline_ui::{Crumb, Section, Shell};
use serde::Deserialize;

const T_LIST: &[&str] = &["crates/baseline/templates/admin/extend/list.html"];
const T_ONE: &[&str] = &["crates/baseline/templates/admin/extend/extension.html"];
const PAGE: &str = "Extensions";

pub fn routes(r: Routes) -> Routes {
    const GET: Route = Route {
        auth: Auth::Admin,
        ..Route::GET
    };
    const POST: Route = Route {
        auth: Auth::Admin,
        load_test: false, // turns extensions off or removes them
        ..Route::POST
    };
    r.add(
        Route {
            path: "/admin/extend",
            templates: T_LIST,
            ..GET
        },
        get(list),
    )
    .add(
        Route {
            path: "/admin/extend/{name}",
            params: &[("name", "forms")],
            templates: T_ONE,
            ..GET
        },
        get(one),
    )
    .add(
        Route {
            path: "/admin/extend/{name}/toggle",
            params: &[("name", "nosuch")],
            body: form("on=1"),
            expect_status: 404,
            ..POST
        },
        post(toggle),
    )
    .add(
        Route {
            path: "/admin/extend/{name}/settings",
            params: &[("name", "nosuch")],
            body: form(""),
            templates: T_ONE,
            expect_status: 404,
            ..POST
        },
        post(save_settings),
    )
    .add(
        Route {
            path: "/admin/extend/{name}/jobs/{job}/run",
            params: &[("name", "nosuch"), ("job", "nothing")],
            body: form(""),
            expect_status: 404,
            ..POST
        },
        post(run_job),
    )
    .add(
        Route {
            path: "/admin/extend/{name}/off",
            params: &[("name", "nosuch")],
            query: "back=list",
            templates: T_LIST,
            expect_status: 404,
            ..GET
        },
        get(off_page),
    )
    .add(
        Route {
            path: "/admin/extend/{name}/remove",
            params: &[("name", "nosuch")],
            templates: T_ONE,
            expect_status: 404,
            ..GET
        },
        get(remove_page),
    )
    .add(
        Route {
            path: "/admin/extend/{name}/remove",
            params: &[("name", "nosuch")],
            body: form(""),
            expect_status: 404,
            ..POST
        },
        post(remove),
    )
}

async fn allowed(state: &AppState, me: &CurrentPrincipal) -> Result<(), Response> {
    gate::require(state, me, permissions::SETTINGS_CHANGE, "Extend").await
}

fn crumbs(here: Option<&str>) -> Vec<Crumb> {
    let mut c = vec![Crumb::link("Extend", "/admin/extend")];
    match here {
        Some(h) => {
            c.push(Crumb::link(PAGE, "/admin/extend"));
            c.push(Crumb::here(h));
        }
        None => c.push(Crumb::here(PAGE)),
    }
    c
}

async fn shell(state: &AppState, me: &CurrentPrincipal, here: Option<&str>) -> Shell {
    gate::shell(state, me)
        .await
        .at(Section::Extend, PAGE)
        .crumbs(crumbs(here))
}

fn done_of(q: &Option<String>) -> String {
    q.as_deref()
        .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("done=")))
        .unwrap_or("")
        .to_owned()
}

/// A row of E01 or the header of E02.
pub struct Row {
    pub v: View,
    pub href: String,
}

#[derive(Template)]
#[template(path = "admin/extend/list.html")]
struct ListPage {
    shell: Shell,
    /// Installed, Available and Updates, with counts.
    chips: Vec<baseline_ui::Chip>,
    rows: Vec<Row>,
    done: String,
    off: Option<OffDialog>,
}

/// "Turn Forms off?": what stops, then Keep it on and Turn off.
pub struct OffDialog {
    pub name: String,
    pub title: String,
    pub lines: Vec<String>,
    /// `list` (E01) or `page` (E02).
    pub back: String,
    pub cancel: String,
}

async fn list(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    RawQuery(q): RawQuery,
) -> Response {
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    list_page(&state, &me, &q, None).await
}

async fn list_page(
    state: &AppState,
    me: &CurrentPrincipal,
    q: &Option<String>,
    off: Option<OffDialog>,
) -> Response {
    let site = match crate::sites::id(&state.db).await {
        Ok(s) => s,
        Err(e) => return gate::internal(e),
    };
    let all = match super::list(&state.db, site).await {
        Ok(a) => a,
        Err(e) => return gate::internal(e),
    };
    let done = match done_of(q).as_str() {
        "removed" => format!(
            "Removed. Install it again within {} days to bring everything back.",
            super::HOLD_DAYS
        ),
        _ => String::new(),
    };
    let chips = match super::admin_registry::tabs(&state.db, site, "installed").await {
        Ok(c) => c,
        Err(e) => return gate::internal(e),
    };
    let rows = all
        .into_iter()
        .map(|v| Row {
            href: format!("/admin/extend/{}", v.name),
            v,
        })
        .collect();
    gate::render(&ListPage {
        shell: shell(state, me, None).await,
        chips,
        rows,
        done,
        off,
    })
}

/// "One section: ", "Two sections: ".
fn count_lead(n: usize, one: &str, many: &str) -> String {
    const WORDS: &[&str] = &[
        "No", "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine", "Ten",
    ];
    let w = WORDS
        .get(n)
        .map_or_else(|| n.to_string(), |w| (*w).to_owned());
    format!("{w} {}: ", if n == 1 { one } else { many })
}

/// A name in "What it adds", with the page that shows it (empty: none, or it is off).
pub struct NameLink {
    pub name: String,
    pub href: String,
}

/// One line of "What it adds": the words, then the bold names joined by "and".
pub struct AddsLine {
    pub lead: String,
    /// The bold names, each linked when it has a page ("Event" to its content type).
    pub names: Vec<NameLink>,
    /// Tool names, one per line in mono under the words.
    pub codes: Vec<String>,
}

pub(crate) fn adds_lines(v: &View) -> Vec<AddsLine> {
    let mut lines = adds_lines_of(&v.adds);
    if !v.enabled {
        // Its pages are not there while it is off.
        for l in lines.iter_mut().filter(|l| l.lead.contains(" under ")) {
            for n in &mut l.names {
                n.href.clear();
            }
        }
    }
    lines
}

/// "What it adds" (E02) and "This will add" (E03), from its parts.
pub(crate) fn adds_lines_of(adds: &[super::Adds]) -> Vec<AddsLine> {
    let href = |kind: &str, name: &str| match kind {
        "content_type" => format!("/admin/structure/content-types/{name}"),
        "listing" => format!("/admin/structure/listings/{name}"),
        _ => String::new(),
    };
    let of = |kind: &str| -> Vec<NameLink> {
        adds.iter()
            .filter(|a| a.kind == kind)
            .map(|a| NameLink {
                name: a.label.clone(),
                href: href(kind, &a.name),
            })
            .collect()
    };
    let mut out = Vec::new();
    for (kind, one, many) in [
        ("content_type", "content type", "content types"),
        ("field_type", "field type", "field types"),
        ("section", "section", "sections"),
        ("listing", "listing", "listings"),
    ] {
        let names = of(kind);
        if !names.is_empty() {
            out.push(AddsLine {
                lead: count_lead(names.len(), one, many),
                names,
                codes: Vec::new(),
            });
        }
    }
    // "Two pages under Content: Agenda packets and Boards and committees" (E02, E03).
    for section in baseline_ui::Section::ALL {
        let names: Vec<NameLink> = adds
            .iter()
            .filter(|a| a.kind == "page" && a.lead == section.label())
            .map(|a| NameLink {
                name: a.label.clone(),
                href: format!("{}/{}", super::pages::BASE, a.name),
            })
            .collect();
        if !names.is_empty() {
            let under = section.label();
            out.push(AddsLine {
                lead: count_lead(
                    names.len(),
                    &format!("page under {under}"),
                    &format!("pages under {under}"),
                ),
                names,
                codes: Vec::new(),
            });
        }
    }
    let tools: Vec<String> = adds
        .iter()
        .filter(|a| a.kind == "tool")
        .map(|a| a.name.clone())
        .collect();
    if !tools.is_empty() {
        let lead = count_lead(tools.len(), "tool", "tools");
        out.push(AddsLine {
            lead: format!("{} for AI agents (MCP):", lead.trim_end_matches(": ")),
            names: Vec::new(),
            codes: tools,
        });
    }
    out.extend(
        adds.iter()
            .filter(|a| a.kind == "feature")
            .map(|a| AddsLine {
                lead: a.lead.clone(),
                names: vec![NameLink {
                    name: a.label.clone(),
                    href: a.href.clone(),
                }],
                codes: Vec::new(),
            }),
    );
    out
}

#[derive(Template)]
#[template(path = "admin/extend/extension.html")]
struct OnePage {
    shell: Shell,
    v: View,
    adds: Vec<AddsLine>,
    installed: String,
    done: String,
    confirm_remove: bool,
    /// For the Remove dialog: what stops showing.
    remove_lines: Vec<String>,
    remove_title: String,
    remove_label: String,
    remove_href: String,
    /// Under the list: what bringing it back takes (E03-remove).
    remove_after: String,
    off: Option<OffDialog>,
    settings: Vec<SettingField>,
    settings_errors: baseline_ui::FormErrors,
    /// "Saved your settings." at the top of the Settings panel.
    settings_saved: bool,
    /// Scheduled jobs and how they last went.
    jobs: Vec<JobRow>,
}

/// A scheduled job on E02.
pub struct JobRow {
    pub name: String,
    pub title: String,
    /// In words: "Every day at 3:00 am".
    pub schedule: String,
    /// A status kind for the mark: passed, failed, working or off.
    pub kind: &'static str,
    pub status: String,
    /// Its note, or why it failed.
    pub detail: String,
    pub next: String,
}

fn job_rows(v: &View) -> Vec<JobRow> {
    use crate::admin::content::fmt::{clock, day};
    let now = chrono::Utc::now();
    let at = |t: chrono::DateTime<chrono::Utc>| format!("{}, {}", day(t, now), clock(t));
    v.jobs
        .iter()
        .map(|j| {
            let when = j.last_finished_at.or(j.last_started_at);
            let (kind, status, detail) = match (j.last_status.as_str(), when) {
                ("running", Some(t)) => {
                    ("working", format!("Running since {}", at(t)), String::new())
                }
                _ if j.queued => ("working", "Waiting to run".to_owned(), String::new()),
                ("ok", Some(t)) => ("passed", format!("Ran {}", at(t)), j.last_note.clone()),
                ("failed", Some(t)) => (
                    "failed",
                    format!("Failed {}: {}", at(t), j.last_error),
                    if j.failures > 1 {
                        format!("It has failed {} times in a row.", j.failures)
                    } else {
                        String::new()
                    },
                ),
                _ => ("off", "Not run yet".to_owned(), String::new()),
            };
            let next = match (v.enabled, j.next_at) {
                (false, _) => "Runs again when the extension is turned on.".to_owned(),
                (true, Some(t)) => format!("Next run: {}", at(t)),
                (true, None) => String::new(),
            };
            JobRow {
                name: j.name.clone(),
                title: j.title.clone(),
                schedule: baseline_ext::cron::describe(&j.schedule),
                kind,
                status,
                detail,
                next,
            }
        })
        .collect()
}

/// One field of an extension's settings form (E02).
pub struct SettingField {
    pub name: String,
    pub id: String,
    pub label: String,
    pub help: String,
    /// text, number, email, boolean or list.
    pub kind: &'static str,
    pub itype: String,
    pub value: String,
    pub on: bool,
    pub choices: Vec<baseline_ui::Choice>,
}

/// What a failed settings save sends back to the page.
pub struct SettingsForm {
    pub values: serde_json::Map<String, serde_json::Value>,
    pub errors: baseline_ui::FormErrors,
}

fn setting_fields(
    fields: &[crate::content::schema::FieldDef],
    values: &serde_json::Map<String, serde_json::Value>,
) -> Vec<SettingField> {
    use crate::content::schema::FieldKind;
    use serde_json::Value;
    fields
        .iter()
        .map(|f| {
            let v = values.get(&f.name).cloned().unwrap_or(Value::Null);
            let text = match &v {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                _ => String::new(),
            };
            let (kind, itype) = match &f.kind {
                FieldKind::Boolean => ("boolean", "checkbox"),
                FieldKind::List { .. } => ("list", "text"),
                FieldKind::Number { .. } => ("number", "text"),
                FieldKind::Email => ("email", "email"),
                _ => ("text", "text"),
            };
            let choices = match &f.kind {
                FieldKind::List { options } => {
                    std::iter::once(baseline_ui::Choice::new("", "Not set", "", text.is_empty()))
                        .chain(options.iter().map(|o| {
                            baseline_ui::Choice::new(&o.value, &o.label, "", o.value == text)
                        }))
                        .collect()
                }
                _ => Vec::new(),
            };
            SettingField {
                name: f.name.clone(),
                id: format!("setting-{}", f.name),
                label: f.label.clone(),
                help: f.help.clone(),
                kind,
                itype: itype.to_owned(),
                on: v.as_bool() == Some(true),
                value: text,
                choices,
            }
        })
        .collect()
}

async fn page(
    state: &AppState,
    me: &CurrentPrincipal,
    name: &str,
    q: &Option<String>,
    confirm_remove: bool,
    off: Option<OffDialog>,
    form: Option<SettingsForm>,
) -> Response {
    let site = match crate::sites::id(&state.db).await {
        Ok(s) => s,
        Err(e) => return gate::internal(e),
    };
    let v = match super::get(&state.db, site, name).await {
        Ok(Some(v)) => v,
        Ok(None) => return gate::not_found(),
        Err(e) => return gate::internal(e),
    };
    if confirm_remove && v.built_in {
        return gate::not_found();
    }
    let installed = match (&v.installed_at, v.built_in) {
        (_, true) => "With Baseline".to_owned(),
        (Some(at), false) => {
            let day = crate::admin::content::fmt::day(*at, chrono::Utc::now());
            let from = if v.from_registry {
                "from the extension list"
            } else {
                "from a file"
            };
            match &v.installed_by {
                Some(who) => format!("{day}, {from}, by {who}"),
                None => format!("{day}, {from}"),
            }
        }
        (None, false) => String::new(),
    };
    let done = match done_of(q).as_str() {
        "on" => format!("{} is on.", v.title),
        "installed" => format!("{} is installed and on.", v.title),
        "off" => format!("{} is off. Nothing was removed.", v.title),
        "queued" => "The job will run in a moment.".to_owned(),
        "waiting" => "The job is already waiting to run.".to_owned(),
        _ => String::new(),
    };
    let (remove_lines, remove_after) = if confirm_remove {
        match remove_words(&state.db, site, &v).await {
            Ok(w) => w,
            Err(e) => return gate::internal(e),
        }
    } else {
        (Vec::new(), String::new())
    };
    let (settings, settings_errors) = if v.built_in {
        (Vec::new(), baseline_ui::FormErrors::new())
    } else {
        match super::settings::values(&state.db, &v.name).await {
            Ok((fields, values)) => match form {
                Some(f) => (setting_fields(&fields, &f.values), f.errors),
                None => (
                    setting_fields(&fields, &values),
                    baseline_ui::FormErrors::new(),
                ),
            },
            Err(e) => return gate::api_problem(e),
        }
    };
    let status = if settings_errors.any() {
        axum::http::StatusCode::UNPROCESSABLE_ENTITY
    } else {
        axum::http::StatusCode::OK
    };
    let title = v.title.clone();
    gate::render_status(
        status,
        &OnePage {
            shell: shell(state, me, Some(&title)).await,
            adds: adds_lines(&v),
            installed,
            done,
            confirm_remove,
            remove_lines,
            remove_title: format!("Remove {title}?"),
            remove_after,
            remove_label: format!("Remove {title}"),
            remove_href: format!("/admin/extend/{}/remove", v.name),
            off,
            settings,
            settings_errors,
            settings_saved: done_of(q) == "settings",
            jobs: job_rows(&v),
            v,
        },
    )
}

async fn one(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Path(name): Path<String>,
    RawQuery(q): RawQuery,
) -> Response {
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    page(&state, &me, &name, &q, false, None, None).await
}

/// `GET /admin/extend/{name}/off`: the "Turn it off?" dialog over E01 (`back=list`) or E02.
async fn off_page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Path(name): Path<String>,
    RawQuery(q): RawQuery,
) -> Response {
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    let site = match crate::sites::id(&state.db).await {
        Ok(s) => s,
        Err(e) => return gate::internal(e),
    };
    let v = match super::get(&state.db, site, &name).await {
        Ok(Some(v)) => v,
        Ok(None) => return gate::not_found(),
        Err(e) => return gate::internal(e),
    };
    let lines = match super::stops(&state.db, site, &v).await {
        Ok(l) => l,
        Err(e) => return gate::internal(e),
    };
    let back = if q.as_deref().unwrap_or("").contains("back=list") {
        "list"
    } else {
        "page"
    };
    let dialog = OffDialog {
        name: v.name.clone(),
        title: format!("Turn {} off?", v.title),
        lines,
        back: back.to_owned(),
        cancel: if back == "list" {
            format!("/admin/extend#ext-{}", v.name)
        } else {
            format!("/admin/extend/{}", v.name)
        },
    };
    if back == "list" {
        list_page(&state, &me, &None, Some(dialog)).await
    } else {
        page(&state, &me, &name, &None, false, Some(dialog), None).await
    }
}

async fn remove_page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Path(name): Path<String>,
) -> Response {
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    page(&state, &me, &name, &None, true, None, None).await
}

#[derive(Deserialize)]
pub struct ToggleForm {
    #[serde(default)]
    on: String,
    /// `list` to come back to E01; otherwise E02.
    #[serde(default)]
    back: String,
    /// `1` once the person has seen what stops (the "Turn it off?" dialog).
    #[serde(default)]
    confirm: String,
}

async fn toggle(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Path(name): Path<String>,
    Form(f): Form<ToggleForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    let on = f.on == "1";
    if !on && f.confirm != "1" {
        // Something in use stops: ask first.
        let site = match crate::sites::id(&state.db).await {
            Ok(s) => s,
            Err(e) => return gate::internal(e),
        };
        let v = match super::get(&state.db, site, &name).await {
            Ok(Some(v)) => v,
            Ok(None) => return gate::not_found(),
            Err(e) => return gate::internal(e),
        };
        match super::stops(&state.db, site, &v).await {
            Ok(lines) if !lines.is_empty() => {
                let back = if f.back == "list" { "list" } else { "page" };
                return gate::see_other(&format!("/admin/extend/{name}/off?back={back}"));
            }
            Ok(_) => {}
            Err(e) => return gate::internal(e),
        }
    }
    // From one of its pages (E05-off): back to that page once it is on.
    let page = f
        .back
        .strip_prefix(&format!("{}/{name}/", super::pages::BASE))
        .filter(|p| {
            !p.is_empty()
                && p.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        })
        .map(|p| super::pages::href(&name, p));
    match super::set_enabled(&state.db, me.id, &name, on).await {
        Ok(_) if f.back == "list" => gate::see_other(&format!("/admin/extend#ext-{name}")),
        Ok(_) if on && page.is_some() => gate::see_other(&page.unwrap_or_default()),
        Ok(_) => gate::see_other(&format!(
            "/admin/extend/{name}?done={}",
            if on { "on" } else { "off" }
        )),
        Err(e) => gate::api_problem(e),
    }
}

async fn remove(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    match super::remove(&state.db, me.id, &name).await {
        Ok(()) => gate::see_other("/admin/extend?done=removed"),
        Err(e) => gate::api_problem(e),
    }
}

/// `POST /admin/extend/{name}/settings`: the E02 settings form.
async fn save_settings(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Path(name): Path<String>,
    Form(f): Form<std::collections::HashMap<String, String>>,
) -> Response {
    use crate::content::schema::FieldKind;
    use serde_json::Value;
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    let (fields, _) = match super::settings::values(&state.db, &name).await {
        Ok(v) => v,
        Err(e) => return gate::api_problem(e),
    };
    let mut values = serde_json::Map::new();
    let mut errors = baseline_ui::FormErrors::new();
    for fd in &fields {
        let raw = f.get(&fd.name).map(|s| s.trim()).unwrap_or("");
        let v = match &fd.kind {
            FieldKind::Boolean => Value::Bool(f.contains_key(&fd.name)),
            _ if raw.is_empty() => Value::Null,
            FieldKind::Number { .. } => match raw.replace(',', "").parse::<f64>() {
                Ok(n) => serde_json::json!(n),
                Err(_) => {
                    errors.add(&fd.name, format!("Enter a number for {}.", fd.label));
                    Value::String(raw.to_owned())
                }
            },
            _ => Value::String(raw.to_owned()),
        };
        values.insert(fd.name.clone(), v);
    }
    if !errors.any() {
        match super::settings::set(&state.db, me.id, &name, values.clone()).await {
            Ok(Ok(_)) => return gate::see_other(&format!("/admin/extend/{name}?done=settings")),
            Ok(Err(problems)) => {
                for (field, message) in problems {
                    errors.add(&field, message);
                }
            }
            Err(e) => return gate::api_problem(e),
        }
    }
    let form = SettingsForm {
        values,
        errors: errors.finish(),
    };
    page(&state, &me, &name, &None, false, None, Some(form)).await
}

/// `POST /admin/extend/{name}/jobs/{job}/run`: E02's Run now. Queues the job once.
async fn run_job(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Path((name, job)): Path<(String, String)>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    let site = match crate::sites::id(&state.db).await {
        Ok(s) => s,
        Err(e) => return gate::internal(e),
    };
    match super::cron::run_now(&state.db, site, &name, &job).await {
        Ok(queued) => gate::see_other(&format!(
            "/admin/extend/{name}?done={}#jobs",
            if queued { "queued" } else { "waiting" }
        )),
        Err(e) => gate::api_problem(e),
    }
}

/// The Remove dialog's words (E03-remove): what comes off the site and is kept for 30 days,
/// which sections stop showing, what is removed; then how to bring it back.
async fn remove_words(
    db: &sqlx::PgPool,
    site: uuid::Uuid,
    v: &View,
) -> sqlx::Result<(Vec<String>, String)> {
    use crate::admin::content::fmt::{count, num};
    let mut lines = Vec::new();
    let types: Vec<&super::Adds> = v.adds.iter().filter(|a| a.kind == "content_type").collect();
    let names: Vec<String> = types.iter().map(|a| a.name.clone()).collect();
    let per: Vec<(String, i64)> = if names.is_empty() {
        Vec::new()
    } else {
        crate::timing::db(
            sqlx::query_as(
                "SELECT type, count(*) FROM content_item
                  WHERE site_id = $1 AND type = ANY ($2) AND trashed_at IS NULL
                  GROUP BY type ORDER BY type",
            )
            .bind(site)
            .bind(&names)
            .fetch_all(db),
        )
        .await?
    };
    let label = |t: &str, n: i64| {
        let l = types
            .iter()
            .find(|a| a.name == t)
            .map_or(t.to_owned(), |a| a.label.clone());
        if n == 1 { l } else { super::plural(&l) }
    };
    let items: i64 = per.iter().map(|(_, n)| n).sum();
    if items > 0 {
        let parts: Vec<String> = per
            .iter()
            .map(|(t, n)| format!("{} {}", num(*n), label(t, *n)))
            .collect();
        lines.push(if items == 1 {
            format!(
                "{} comes off the site and is kept, hidden, for {} days.",
                super::and_list(&parts),
                super::HOLD_DAYS
            )
        } else {
            format!(
                "{} come off the site and are kept, hidden, for {} days.",
                super::and_list(&parts),
                super::HOLD_DAYS
            )
        });
    }
    let sections: Vec<String> = v
        .adds
        .iter()
        .filter(|a| a.kind == "section")
        .map(|a| a.label.clone())
        .collect();
    if !sections.is_empty() {
        let pages = super::usage(db, site, &v.name).await?;
        if pages > 0 {
            let (what, verb) = if sections.len() == 1 {
                (format!("The {} section", sections[0]), "stops")
            } else {
                (format!("{} sections", super::and_list(&sections)), "stop")
            };
            lines.push(format!(
                "{what} {verb} showing on {}. The rest of each page stays.",
                count(pages, "page", "pages")
            ));
        }
    }
    let listings: Vec<String> = v
        .adds
        .iter()
        .filter(|a| a.kind == "listing")
        .map(|a| a.label.clone())
        .collect();
    let tools = v.adds.iter().filter(|a| a.kind == "tool").count() as i64;
    let mut gone = Vec::new();
    if !listings.is_empty() {
        gone.push(format!(
            "The {} {}",
            super::and_list(&listings),
            if listings.len() == 1 {
                "listing"
            } else {
                "listings"
            }
        ));
    }
    if tools > 0 {
        gone.push(count(tools, "agent tool", "agent tools"));
    }
    let pages = v.adds.iter().filter(|a| a.kind == "page").count() as i64;
    if pages > 0 {
        gone.push(count(pages, "page", "pages"));
    }
    if !gone.is_empty() {
        let one = listings.len() + tools as usize + pages as usize == 1;
        lines.push(format!(
            "{} {} removed.",
            super::and_list(&gone),
            if one { "is" } else { "are" }
        ));
    }
    if lines.is_empty() {
        lines.push("Nothing on the site uses it yet.".into());
    }
    let mut after = format!(
        "Install it again within {} days and everything comes back.",
        super::HOLD_DAYS
    );
    if items > 0 {
        let what: Vec<String> = per.iter().map(|(t, _)| label(t, 2)).collect();
        after.push_str(&format!(
            " After that the {} are deleted for good.",
            super::and_list(&what)
        ));
    }
    Ok((lines, after))
}
