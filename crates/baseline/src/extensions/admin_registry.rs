//! Extend › Extensions, Available (E01) with its install dialog (E03), and Extend › Updates
//! (E04), phase 3.
//!
//! | Route | |
//! |---|---|
//! | `GET /admin/extend/available` | E01 Available: the registry's extensions not installed here |
//! | `GET /admin/extend/available/{name}/install` | E03 over it: This will add, This can access, the tick box |
//! | `POST /admin/extend/available/{name}/install` | Install it: `read=1` (the tick, checked here) and `version` (the one shown) |
//! | `GET /admin/extend/updates` | E04: the backup banner, each update with what changes and its access changes |
//! | `POST /admin/extend/updates` | `only=<name>` updates one; no `only` is Update all. `read=<name>` for each ticked box |
//!
//! Everything is a plain form: E04's rows open and close with `<details>`, and each tick box
//! belongs to the page's one form, so Update and Update all work without JavaScript.
use super::admin::{AddsLine, adds_lines_of};
use super::updates::{self, Listed, UpdateRow};
use super::{AccessLine, registry::Kept};
use crate::AppState;
use crate::admin::account::form;
use crate::admin::gate::{self, SignedIn};
use crate::auth::{CurrentPrincipal, permissions};
use crate::manifest::{Auth, Route, Routes};
use askama::Template;
use axum::{
    Form,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use baseline_ui::{Chip, Crumb, Section, Shell};
use serde::Deserialize;
use uuid::Uuid;

const T_AVAILABLE: &[&str] = &["crates/baseline/templates/admin/extend/available.html"];
const T_LISTED: &[&str] = &["crates/baseline/templates/admin/extend/listed.html"];
const T_UPDATES: &[&str] = &["crates/baseline/templates/admin/extend/updates.html"];

pub fn routes(r: Routes) -> Routes {
    const GET: Route = Route {
        auth: Auth::Admin,
        ..Route::GET
    };
    const POST: Route = Route {
        auth: Auth::Admin,
        load_test: false, // installs or updates extensions
        ..Route::POST
    };
    r.add(
        Route {
            path: "/admin/extend/available",
            templates: T_AVAILABLE,
            ..GET
        },
        get(available),
    )
    .add(
        Route {
            path: "/admin/extend/available/{name}",
            params: &[("name", "nosuch")],
            templates: T_LISTED,
            expect_status: 404,
            ..GET
        },
        get(listed_page),
    )
    .add(
        Route {
            path: "/admin/extend/available/{name}/install",
            params: &[("name", "nosuch")],
            templates: T_AVAILABLE,
            expect_status: 404,
            ..GET
        },
        get(install_page),
    )
    .add(
        Route {
            path: "/admin/extend/available/{name}/install",
            params: &[("name", "nosuch")],
            body: form("read=1"),
            templates: T_AVAILABLE,
            expect_status: 503,
            ..POST
        },
        post(install),
    )
    .add(
        Route {
            path: "/admin/extend/updates",
            templates: T_UPDATES,
            ..GET
        },
        get(updates_page),
    )
    .add(
        Route {
            path: "/admin/extend/updates/backup",
            body: form(""),
            ..POST
        },
        post(backup_now),
    )
    .add(
        Route {
            path: "/admin/extend/updates",
            body: form("only=nosuch"),
            templates: T_UPDATES,
            expect_status: 503,
            ..POST
        },
        post(update),
    )
}

async fn allowed(state: &AppState, me: &CurrentPrincipal) -> Result<(), Response> {
    gate::require(state, me, permissions::SETTINGS_CHANGE, "Extend").await
}

/// The three tabs: Installed, Available, Updates, with their counts.
pub(crate) async fn tabs(db: &sqlx::PgPool, site: Uuid, current: &str) -> sqlx::Result<Vec<Chip>> {
    let (installed, available, updates) = updates::counts(db, site).await?;
    let installed = installed + super::builtin::BUILTINS.len();
    Ok(vec![
        Chip::new(
            "Installed",
            &installed.to_string(),
            "/admin/extend",
            current == "installed",
        ),
        Chip::new(
            "Available",
            &available.to_string(),
            "/admin/extend/available",
            current == "available",
        ),
        Chip::new(
            "Updates",
            &updates.to_string(),
            "/admin/extend/updates",
            current == "updates",
        ),
    ])
}

/// A line under the list when the registry can't be read or isn't set up.
/// The line under the Updates list, when Update all leaves something out: "Update all updates
/// Search now. Forms waits until its box is ticked. Maps cannot update yet." Empty when Update
/// all would update nothing, or everything.
fn foot_line(go: &[String], waits: &[String], stuck: &[String]) -> String {
    if go.is_empty() || (waits.is_empty() && stuck.is_empty()) {
        return String::new();
    }
    let mut line = format!("Update all updates {} now.", super::and_list(go));
    if !waits.is_empty() {
        let one = waits.len() == 1;
        line.push_str(&format!(
            " {} {} until {} ticked.",
            super::and_list(waits),
            if one { "waits" } else { "wait" },
            if one { "its box is" } else { "their boxes are" },
        ));
    }
    if !stuck.is_empty() {
        line.push_str(&format!(" {} cannot update yet.", super::and_list(stuck)));
    }
    line
}

#[cfg(test)]
mod foot_tests {
    use super::foot_line;

    fn v(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    #[test]
    fn the_line_names_what_update_all_leaves_out() {
        assert_eq!(
            foot_line(
                &v(&["Calendar feeds"]),
                &v(&["Meeting agendas"]),
                &v(&["Public notices"])
            ),
            "Update all updates Calendar feeds now. Meeting agendas waits until its box is ticked. Public notices cannot update yet."
        );
        assert_eq!(
            foot_line(&v(&["Search"]), &[], &v(&["Maps"])),
            "Update all updates Search now. Maps cannot update yet."
        );
        assert_eq!(foot_line(&v(&["Search"]), &[], &[]), "");
        assert_eq!(foot_line(&[], &v(&["Forms"]), &v(&["Maps"])), "");
    }
}

fn registry_note(k: &Kept) -> String {
    if k.none {
        "No extension registry is set up on this server, so there is nothing to install or update from it. A server administrator sets one with BASELINE_EXT_REGISTRY.".into()
    } else if !k.error.is_empty() {
        format!("The registry could not be checked: {}", k.error)
    } else if k.index.is_none() {
        "Baseline is checking the registry. Reload this page in a moment.".into()
    } else {
        String::new()
    }
}

fn checked_words(k: &Kept) -> String {
    use crate::admin::content::fmt::{clock, day};
    match k.fetched_at {
        Some(t) => {
            let now = chrono::Utc::now();
            format!("Last checked {}, {}.", day(t, now), clock(t))
        }
        None => String::new(),
    }
}

async fn shell(state: &AppState, me: &CurrentPrincipal, page: &str, crumbs: Vec<Crumb>) -> Shell {
    gate::shell(state, me)
        .await
        .at(Section::Extend, page)
        .crumbs(crumbs)
}

// ---- Available and E03 ---------------------------------------------------------------------

#[derive(Template)]
#[template(path = "admin/extend/available.html")]
struct AvailablePage {
    shell: Shell,
    chips: Vec<Chip>,
    rows: Vec<Listed>,
    note: String,
    install: Option<InstallDialog>,
}

/// E03: "Install Maps?"
pub struct InstallDialog {
    pub name: String,
    pub title: String,
    pub version: String,
    /// "Install Maps?"
    pub heading: String,
    /// "Install Maps"
    pub label: String,
    pub held: bool,
    pub adds: Vec<AddsLine>,
    pub access: Vec<AccessLine>,
    pub errors: baseline_ui::FormErrors,
}

async fn available(State(state): State<AppState>, SignedIn(me): SignedIn) -> Response {
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    available_page(&state, &me, None, StatusCode::OK).await
}

async fn available_page(
    state: &AppState,
    me: &CurrentPrincipal,
    install: Option<InstallDialog>,
    status: StatusCode,
) -> Response {
    let site = match crate::sites::id(&state.db).await {
        Ok(s) => s,
        Err(e) => return gate::internal(e),
    };
    let (rows, kept) = match updates::available(&state.db, site, false).await {
        Ok(r) => r,
        Err(e) => return gate::api_problem(e),
    };
    let chips = match tabs(&state.db, site, "available").await {
        Ok(c) => c,
        Err(e) => return gate::internal(e),
    };
    let mut note = registry_note(&kept);
    if note.is_empty() && rows.is_empty() {
        note = format!(
            "Every extension in the registry is installed. {}",
            checked_words(&kept)
        );
    }
    gate::render_status(
        status,
        &AvailablePage {
            shell: shell(
                state,
                me,
                "Extensions",
                vec![
                    Crumb::link("Extend", "/admin/extend"),
                    Crumb::here("Extensions"),
                ],
            )
            .await,
            chips,
            rows,
            note,
            install,
        },
    )
}

async fn dialog(
    state: &AppState,
    name: &str,
    errors: baseline_ui::FormErrors,
) -> Result<InstallDialog, Response> {
    let site = crate::sites::id(&state.db).await.map_err(gate::internal)?;
    let l = updates::listed_one(&state.db, site, name)
        .await
        .map_err(|e| {
            if e.status == StatusCode::NOT_FOUND {
                gate::not_found()
            } else {
                gate::api_problem(e)
            }
        })?;
    Ok(InstallDialog {
        heading: format!("Install {}?", l.title),
        label: format!("Install {}", l.title),
        adds: adds_lines_of(&l.adds),
        name: l.name,
        title: l.title,
        version: l.version,
        held: l.held,
        access: l.access,
        errors,
    })
}

#[derive(Template)]
#[template(path = "admin/extend/listed.html")]
struct ListedPage {
    shell: Shell,
    l: Listed,
    adds: Vec<AddsLine>,
    install_href: String,
}

/// `GET /admin/extend/available/{name}`: what an extension that isn't installed adds and can
/// access, before its install dialog (E02's layout).
async fn listed_page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Path(name): Path<String>,
) -> Response {
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    let site = match crate::sites::id(&state.db).await {
        Ok(s) => s,
        Err(e) => return gate::internal(e),
    };
    let l = match updates::listed_one(&state.db, site, &name).await {
        Ok(l) => l,
        Err(e) if e.status == StatusCode::NOT_FOUND => return gate::not_found(),
        Err(e) => return gate::api_problem(e),
    };
    let title = l.title.clone();
    gate::render(&ListedPage {
        shell: shell(
            &state,
            &me,
            "Extensions",
            vec![
                Crumb::link("Extend", "/admin/extend"),
                Crumb::link("Available", "/admin/extend/available"),
                Crumb::here(&title),
            ],
        )
        .await,
        adds: adds_lines_of(&l.adds),
        install_href: format!("/admin/extend/available/{}/install", l.name),
        l,
    })
}

async fn install_page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Path(name): Path<String>,
) -> Response {
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    match dialog(&state, &name, baseline_ui::FormErrors::new()).await {
        Ok(d) => available_page(&state, &me, Some(d), StatusCode::OK).await,
        Err(r) => r,
    }
}

#[derive(Deserialize)]
pub struct InstallForm {
    /// `1` when "I have read what this extension can access" is ticked.
    #[serde(default)]
    read: String,
    /// The version the dialog showed.
    #[serde(default)]
    version: String,
}

async fn install(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Path(name): Path<String>,
    Form(f): Form<InstallForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    let read = f.read == "1";
    match updates::install_listed(&state.db, me.id, &name, read, Some(&f.version)).await {
        Ok(v) => gate::see_other(&format!("/admin/extend/{}?done=installed", v.name)),
        Err(e) if e.code == "access_not_read" => {
            let mut errs = baseline_ui::FormErrors::new();
            errs.add(
                "read-access",
                "Tick the box to say you have read what it can access.",
            );
            match dialog(&state, &name, errs).await {
                Ok(mut d) => {
                    d.errors.title = format!("{} was not installed. Fix this:", d.title);
                    d.errors = std::mem::take(&mut d.errors).finish();
                    available_page(&state, &me, Some(d), StatusCode::UNPROCESSABLE_ENTITY).await
                }
                Err(r) => r,
            }
        }
        Err(e) => gate::api_problem(e),
    }
}

// ---- Updates (E04) -------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "admin/extend/updates.html")]
struct UpdatesPage {
    shell: Shell,
    chips: Vec<Chip>,
    rows: Vec<Row>,
    /// "Update all 3".
    all_label: String,
    /// "Update all updates Search now. Forms waits until its box is ticked. Maps cannot update yet."
    foot: String,
    note: String,
    errors: baseline_ui::FormErrors,
    /// How the latest Update went, or is going.
    run_kind: &'static str,
    run_words: String,
}

/// One row of E04 with its page state.
pub struct Row {
    pub u: UpdateRow,
    /// "Core" or "Extension".
    pub kind_label: &'static str,
    /// Its "What changes" opens by default (it asks for access, or is blocked, or an error).
    pub open: bool,
    pub ticked: bool,
    pub added: Vec<updates::AccessChange>,
    pub removed: Vec<updates::AccessChange>,
}

async fn updates_page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    RawQuery(q): RawQuery,
) -> Response {
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    let arg = |k: &str| -> String {
        q.as_deref()
            .unwrap_or("")
            .split('&')
            .find_map(|kv| kv.strip_prefix(&format!("{k}=")))
            .unwrap_or("")
            .to_owned()
    };
    render_updates(
        &state,
        &me,
        &[],
        baseline_ui::FormErrors::new(),
        StatusCode::OK,
        &arg("open"),
        &arg("done"),
    )
    .await
}

/// `POST /admin/extend/updates/backup`: the core row's "Take a backup now".
async fn backup_now(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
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
    match crate::backups::start(&state.db, site, "manual", Some(me.id)).await {
        Ok(_) => gate::see_other("/admin/extend/updates?open=core&done=backup#up-core"),
        Err(e) => gate::internal(e),
    }
}

async fn titles(db: &sqlx::PgPool, site: Uuid, names: &[String]) -> sqlx::Result<Vec<String>> {
    let rows: Vec<(String, String)> = crate::timing::db(
        sqlx::query_as("SELECT name, title FROM extension WHERE site_id = $1 AND name = ANY ($2)")
            .bind(site)
            .bind(names)
            .fetch_all(db),
    )
    .await?;
    Ok(names
        .iter()
        .map(|n| {
            if n == updates::CORE {
                "Baseline".to_owned()
            } else {
                rows.iter()
                    .find(|(m, _)| m == n)
                    .map_or(n.clone(), |(_, t)| t.clone())
            }
        })
        .collect())
}

async fn render_updates(
    state: &AppState,
    me: &CurrentPrincipal,
    ticked: &[String],
    errors: baseline_ui::FormErrors,
    status: StatusCode,
    open: &str,
    done: &str,
) -> Response {
    let site = match crate::sites::id(&state.db).await {
        Ok(s) => s,
        Err(e) => return gate::internal(e),
    };
    let (rows, kept) = match updates::updates(&state.db, site).await {
        Ok(r) => r,
        Err(e) => return gate::api_problem(e),
    };
    let chips = match tabs(&state.db, site, "updates").await {
        Ok(c) => c,
        Err(e) => return gate::internal(e),
    };
    let run = match updates::latest_run(&state.db, site).await {
        Ok(r) => r,
        Err(e) => return gate::internal(e),
    };
    let (run_kind, run_words) = match &run {
        Some(r) => {
            let names = match titles(&state.db, site, &r.names).await {
                Ok(t) => t,
                Err(e) => return gate::internal(e),
            };
            let what = super::and_list(&names);
            let recent = r
                .finished_at
                .is_none_or(|t| chrono::Utc::now() - t < chrono::Duration::hours(1));
            match r.status.as_str() {
                "waiting" | "backing_up" => (
                    "working",
                    format!("Taking a backup of the whole site, then updating {what}."),
                ),
                "updating" => ("working", format!("Backup made. Updating {what}.")),
                "done" if recent => {
                    let core = if r.names.iter().any(|n| n == updates::CORE) {
                        " Baseline itself is installed by whoever runs your server."
                    } else {
                        ""
                    };
                    ("passed", format!("Backup made, then updated {what}.{core}"))
                }
                "failed" if recent => ("failed", r.error.clone()),
                _ => ("", String::new()),
            }
        }
        None => ("", String::new()),
    };
    let (run_kind, run_words) = if done == "backup" {
        (
            "working",
            "Baseline is making a backup of the whole site. When it is done, follow the release notes."
                .to_owned(),
        )
    } else {
        (run_kind, run_words)
    };
    let running = run.as_ref().is_some_and(|r| r.running());
    let go: Vec<&UpdateRow> = rows
        .iter()
        .filter(|r| r.kind != "core")
        .filter(|r| r.blocked.is_empty() && (!r.adds_access || ticked.contains(&r.name)))
        .collect();
    let waits: Vec<&UpdateRow> = rows
        .iter()
        .filter(|r| r.kind != "core")
        .filter(|r| r.blocked.is_empty() && r.adds_access && !ticked.contains(&r.name))
        .collect();
    let stuck: Vec<String> = rows
        .iter()
        .filter(|r| r.kind != "core" && !r.blocked.is_empty())
        .map(|r| r.title.clone())
        .collect();
    let foot = if running {
        String::new()
    } else {
        let names = |v: &[&UpdateRow]| v.iter().map(|r| r.title.clone()).collect::<Vec<_>>();
        foot_line(&names(&go), &names(&waits), &stuck)
    };
    let mut note = registry_note(&kept);
    if note.is_empty() && rows.is_empty() {
        note = format!("Everything is up to date. {}", checked_words(&kept));
    }
    // Baseline itself is never part of Update all (it can't replace itself).
    let extensions = rows.iter().filter(|r| r.kind != "core").count();
    let all_label = if extensions == 0 {
        String::new()
    } else {
        format!("Update all {extensions}")
    };
    let rows = rows
        .into_iter()
        .map(|u| Row {
            kind_label: if u.kind == "core" {
                "Core"
            } else {
                "Extension"
            },
            open: u.adds_access
                || u.name == open
                || !u.blocked.is_empty()
                || !errors.get(&format!("read-{}", u.name)).is_empty(),
            ticked: ticked.contains(&u.name),
            added: u
                .access
                .iter()
                .filter(|a| a.change == "added")
                .cloned()
                .collect(),
            removed: u
                .access
                .iter()
                .filter(|a| a.change == "removed")
                .cloned()
                .collect(),
            u,
        })
        .collect();
    gate::render_status(
        status,
        &UpdatesPage {
            shell: shell(
                state,
                me,
                "Updates",
                vec![
                    Crumb::link("Extend", "/admin/extend"),
                    Crumb::here("Updates"),
                ],
            )
            .await,
            chips,
            rows,
            all_label,
            foot,
            note,
            errors,
            run_kind,
            run_words,
        },
    )
}

async fn update(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Form(f): Form<Vec<(String, String)>>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    let only: String = f
        .iter()
        .find(|(k, _)| k == "only")
        .map(|(_, v)| v.trim().to_owned())
        .unwrap_or_default();
    let ticked: Vec<String> = f
        .iter()
        .filter(|(k, _)| k == "read")
        .map(|(_, v)| v.clone())
        .collect();
    let all = only.is_empty();
    let names = if all { Vec::new() } else { vec![only.clone()] };
    match updates::start(&state.db, me.id, &names, all, &ticked).await {
        Ok(_) => gate::see_other("/admin/extend/updates?done=started"),
        Err(e) if e.code == "access_not_read" => {
            let mut errs = baseline_ui::FormErrors::new();
            errs.add(
                &format!("read-{only}"),
                "Tick the box to say you have read what this update can access.",
            );
            let site = crate::sites::id(&state.db).await.unwrap_or_default();
            let title = titles(&state.db, site, std::slice::from_ref(&only))
                .await
                .ok()
                .and_then(|t| t.into_iter().next())
                .unwrap_or_else(|| only.clone());
            errs.title = format!("{title} was not updated. Fix this:");
            render_updates(
                &state,
                &me,
                &ticked,
                errs.finish(),
                StatusCode::UNPROCESSABLE_ENTITY,
                &only,
                "",
            )
            .await
        }
        Err(e) => gate::api_problem(e),
    }
}
