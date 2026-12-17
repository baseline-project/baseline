//! Pages extensions add (API 1.3): E05 (a list), E05-form, E05-menu, E05-failed and E05-off.
//!
//! | Route | |
//! |---|---|
//! | `GET /admin/x/{ext}/{page}` | The page: a list (filters, rows, pager) or a form |
//! | `POST /admin/x/{ext}/{page}` | A form's Save: checked here, then sent to the page's tool |
//! | `GET /admin/x/{ext}/{page}/confirm` | A red row action, asked about first (`?action=&id=`) |
//! | `POST /admin/x/{ext}/{page}/act` | A row action that runs a tool (`?action=&id=`) |
//!
//! Baseline draws all of every page, from the manifest's `[[page]]` and the kit: the menu
//! entry, the crumbs, the title row, "From the … extension", a list's columns, filters, pager
//! and Actions menus, a form's fields, its errors and its buttons. The extension only hands over
//! data (`pages.load`): rows and a total, or a form's values, choices and notices. Drawing the
//! data, the host checks it (statuses from the kit's marks, links inside the admin) and refuses
//! the page when it is wrong.
//!
//! - **Who sees it.** Each page names a permission, its own (`ext.<name>.<permission>`, on
//!   People › Roles) or Baseline's. Without it the page is not in the menu and its address is
//!   the 403 page.
//! - **When it goes wrong.** `load` runs in a fresh sandbox with [`Limits::PAGE`] and the person
//!   waits at most [`PAGE_DEADLINE`]: past either, or on a crash or a refusal, the page shows
//!   "This page could not be shown" with Try again. A form that fails on Save is drawn again
//!   from its declaration with what was typed, under the same notice.
//! - **Turned off** (E05-off): its pages leave the menu and the address says so, with Turn on
//!   for those who can manage extensions. **Removed**: the address is Not found.
//! - **Changes go through tools.** A form's Save and a row action call one of the extension's
//!   `[[tool]]`s, so the tool's permission, the audit log and the agent rules apply.
use super::{DbHost, tools};
use crate::AppState;
use crate::admin::content::fmt;
use crate::admin::gate::{self, SignedIn};
use crate::auth::{ApiError, CurrentPrincipal};
use crate::manifest::{Auth, Body, Route, Routes};
use askama::Template;
use axum::{
    Form,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use baseline_ext::manifest::{MARKS, PageDef, PageFieldDef};
use baseline_ext::runtime::{BoxFuture, PAGE_DEADLINE};
use baseline_ext::{ContentRead, ExtError, Item, Limits, Manifest, PageInput, Runtime};
use baseline_ui::{ActionItem, Chip, Choice, ExtPages, FormErrors, PageLink, Section};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};
use uuid::Uuid;

/// Where extensions' pages live: `/admin/x/<extension>/<page>`.
pub const BASE: &str = "/admin/x";
const T_PAGE: &[&str] = &["crates/baseline/templates/admin/extend/page.html"];

/// Query names a filter can't take.
pub const RESERVED_QUERY: &[&str] = &["page", "id", "done", "did", "action", "confirm"];

pub fn href(ext: &str, page: &str) -> String {
    format!("{BASE}/{ext}/{page}")
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// `see_packets` → `ext.meetings.see_packets`; a Baseline permission stays as it is.
pub fn permission_key(ext: &str, perm: &str) -> String {
    if perm.contains('.') {
        perm.to_owned()
    } else {
        format!("ext.{ext}.{perm}")
    }
}

pub fn routes(r: Routes) -> Routes {
    const GET: Route = Route {
        auth: Auth::Admin,
        templates: T_PAGE,
        ..Route::GET
    };
    const POST: Route = Route {
        auth: Auth::Admin,
        body: Some(Body {
            content_type: "application/x-www-form-urlencoded",
            data: "",
        }),
        expect_status: 404,
        load_test: false, // runs an extension's tool, which may change things
        ..Route::POST
    };
    r.add(
        Route {
            path: "/admin/x/{ext}/{page}",
            // The sample extension the load-test seed installs, with its seeded events.
            params: &[("ext", "hello"), ("page", "reminders")],
            ..GET
        },
        get(show),
    )
    .add(
        Route {
            path: "/admin/x/{ext}/{page}",
            params: &[("ext", "nosuch"), ("page", "nothing")],
            ..POST
        },
        post(submit),
    )
    .add(
        Route {
            path: "/admin/x/{ext}/{page}/confirm",
            params: &[("ext", "hello"), ("page", "reminders")],
            query: "action=forget&id=nosuch",
            ..GET
        },
        get(confirm),
    )
    .add(
        Route {
            path: "/admin/x/{ext}/{page}/act",
            params: &[("ext", "nosuch"), ("page", "nothing")],
            ..POST
        },
        post(act),
    )
}

// ---- The menu ---------------------------------------------------------------------------------

/// One extension's pages in the menu: (name, title, section, permission key), in order.
#[derive(Clone, Debug)]
struct MenuExt {
    name: String,
    title: String,
    pages: Vec<(String, String, Section, String)>,
}

/// Each site's extensions that are on and add pages, kept in memory so drawing the menu costs
/// nothing on any admin page. Read with the runtime settings, and at once when an extension
/// changes on this server (`tools::refresh_site`).
static MENU: LazyLock<RwLock<HashMap<Uuid, Vec<MenuExt>>>> = LazyLock::new(Default::default);

/// Reads this site's pages into memory. Runs in the site's scope.
pub async fn refresh_menu(db: &sqlx::PgPool, site: Uuid) {
    let rows: Vec<(String, String, Value)> = sqlx::query_as(
        "SELECT name, title, manifest -> 'page' FROM extension
          WHERE site_id = $1 AND enabled AND removed_at IS NULL
            AND jsonb_typeof(manifest -> 'page') = 'array'
          ORDER BY lower(title), name",
    )
    .bind(site)
    .fetch_all(db)
    .await
    .unwrap_or_default();
    let exts = rows
        .into_iter()
        .map(|(name, title, pages)| {
            let defs: Vec<PageDef> = serde_json::from_value(pages).unwrap_or_default();
            MenuExt {
                pages: defs
                    .iter()
                    .filter(|p| p.in_menu())
                    .filter_map(|p| {
                        Some((
                            p.name.clone(),
                            p.title.clone(),
                            Section::from_slug(&p.section)?,
                            permission_key(&name, &p.permission),
                        ))
                    })
                    .collect(),
                name,
                title,
            }
        })
        .filter(|e| !e.pages.is_empty())
        .collect();
    if let Ok(mut m) = MENU.write() {
        m.insert(site, exts);
    }
}

/// Drops an extension's pages from the menu at once (Baseline turned it off).
pub fn forget(site: Uuid, name: &str) {
    if let Ok(mut m) = MENU.write()
        && let Some(l) = m.get_mut(&site)
    {
        l.retain(|e| e.name != name);
    }
}

/// The pages someone may see (`can` answers for their permissions), for the menu: on this
/// request's site, each extension's pages in the menu (at most five) by section.
pub fn menu_for(can: &dyn Fn(&str) -> bool) -> Vec<ExtPages> {
    let Some(site) = crate::sites::current() else {
        return Vec::new();
    };
    let exts = MENU
        .read()
        .ok()
        .and_then(|m| m.get(&site).cloned())
        .unwrap_or_default();
    let mut out = Vec::new();
    for e in exts {
        for section in Section::ALL {
            let pages: Vec<(String, String)> = e
                .pages
                .iter()
                .filter(|p| p.2 == section && can(&p.3))
                .take(baseline_ext::manifest::MENU_PAGES)
                .map(|p| (p.1.clone(), href(&e.name, &p.0)))
                .collect();
            if !pages.is_empty() {
                out.push(ExtPages {
                    title: e.title.clone(),
                    section,
                    pages,
                });
            }
        }
    }
    out
}

// ---- Finding the page -------------------------------------------------------------------------

struct Ext {
    name: String,
    title: String,
    enabled: bool,
    manifest: Manifest,
}

/// The page asked for, its extension, and (for a sub-page) the page it hangs off.
struct Here {
    site: Uuid,
    x: Ext,
    p: PageDef,
    parent: Option<PageDef>,
}

impl Here {
    fn href(&self) -> String {
        href(&self.x.name, &self.p.name)
    }
    fn section(&self) -> Section {
        Section::from_slug(&self.p.section).unwrap_or(Section::Content)
    }
    /// Where Cancel and Back go: the page it hangs off, or the section.
    fn back(&self) -> (String, String) {
        match &self.parent {
            Some(pp) => (pp.title.clone(), href(&self.x.name, &pp.name)),
            None => {
                let s = self.section();
                let first = s.pages().first().copied().unwrap_or(s.label());
                (first.to_owned(), s.href())
            }
        }
    }
}

/// The page, if this person may see it: Not found for an extension that is not installed (or
/// was removed) or a page it doesn't have, the 403 page without its permission.
async fn resolve(
    state: &AppState,
    me: &CurrentPrincipal,
    ext: &str,
    page: &str,
) -> Result<Here, Response> {
    let site = crate::sites::id(&state.db).await.map_err(gate::internal)?;
    let row: Option<(String, bool, Value)> = crate::timing::db(
        sqlx::query_as(
            "SELECT title, enabled, manifest FROM extension
              WHERE site_id = $1 AND name = $2 AND removed_at IS NULL",
        )
        .bind(site)
        .bind(ext)
        .fetch_optional(&state.db),
    )
    .await
    .map_err(gate::internal)?;
    let Some((title, enabled, manifest)) = row else {
        return Err(gate::not_found());
    };
    let Ok(manifest) = serde_json::from_value::<Manifest>(manifest) else {
        return Err(gate::not_found());
    };
    let Some(p) = manifest.page(page).cloned() else {
        return Err(gate::not_found());
    };
    let parent = (!p.parent.is_empty())
        .then(|| manifest.page(&p.parent).cloned())
        .flatten();
    gate::require(state, me, &manifest.permission_key(&p.permission), &p.title).await?;
    Ok(Here {
        site,
        x: Ext {
            name: ext.to_owned(),
            title,
            enabled,
            manifest,
        },
        p,
        parent,
    })
}

// ---- Asking the extension ---------------------------------------------------------------------

/// Why a page's data didn't come.
#[derive(Debug)]
enum Failure {
    /// Past the deadline or its fuel.
    Late,
    /// It crashed or couldn't be run.
    Fault,
    /// It refused, with a reason of its own.
    Refused(String),
    /// What it sent breaks the page's rules (logged).
    Bad(String),
    /// Turned off meanwhile.
    Off,
}

impl Failure {
    fn words(&self, title: &str) -> String {
        match self {
            Failure::Late => format!("The {title} extension did not answer in time."),
            Failure::Fault | Failure::Off => {
                format!("The {title} extension stopped with an error.")
            }
            Failure::Refused(why) => {
                format!("The {title} extension said: {}", why.trim_end_matches('.')) + "."
            }
            Failure::Bad(_) => {
                format!("The {title} extension sent something this page can't show.")
            }
        }
    }
}

/// What a page's `load` may do: read content, its settings and its store, as a section does.
/// Writing and the network are refused (a page changes things through its tools).
struct ReadOnly(DbHost);

impl ContentRead for ReadOnly {
    fn get(&mut self, id: String) -> BoxFuture<'_, Option<Item>> {
        self.0.get(id)
    }
    fn list(&mut self, t: String, limit: u32) -> BoxFuture<'_, Vec<Item>> {
        self.0.list(t, limit)
    }
    fn settings(&mut self) -> BoxFuture<'_, String> {
        self.0.settings()
    }
    fn kv_get(&mut self, key: String) -> BoxFuture<'_, Option<String>> {
        self.0.kv_get(key)
    }
    fn kv_keys(&mut self, prefix: String) -> BoxFuture<'_, Vec<String>> {
        self.0.kv_keys(prefix)
    }
}

/// Runs `pages.load` for the page, with its limits and deadline.
async fn load(
    state: &AppState,
    me: &CurrentPrincipal,
    h: &Here,
    input: PageInput,
) -> Result<Value, Failure> {
    let mut conn = state.db.acquire().await.map_err(|e| {
        tracing::warn!(error = %e, "extensions: no connection for a page");
        Failure::Fault
    })?;
    let Some(live) = super::live(&mut conn, h.site, &h.x.name)
        .await
        .map_err(|_| Failure::Fault)?
    else {
        return Err(Failure::Off);
    };
    let loaded = match live.loaded(&mut conn, h.site).await {
        Ok(Ok(l)) => l,
        Ok(Err(e)) => {
            tracing::warn!(extension = %h.x.name, error = %e, "extensions: page could not be loaded");
            return Err(Failure::Fault);
        }
        Err(_) => return Err(Failure::Fault),
    };
    let host = ReadOnly(DbHost::new(
        &state.db,
        h.site,
        live.scope(),
        crate::content::actor::Actor::from_principal(me),
        live.settings.to_string(),
    ));
    let run = Runtime::global().load_page(&loaded, input, Box::new(host), Limits::PAGE);
    let out = match tokio::time::timeout(PAGE_DEADLINE, run).await {
        Err(_) => {
            tracing::warn!(extension = %h.x.name, page = %h.p.name, "extensions: page did not answer in time");
            return Err(Failure::Late);
        }
        Ok(out) => out,
    };
    match out {
        Ok(text) => {
            if live.traps > 0 {
                let _ =
                    sqlx::query("UPDATE extension SET traps = 0 WHERE site_id = $1 AND name = $2")
                        .bind(h.site)
                        .bind(&h.x.name)
                        .execute(&mut *conn)
                        .await;
            }
            serde_json::from_str::<Value>(&text)
                .ok()
                .filter(Value::is_object)
                .ok_or_else(|| Failure::Bad("not a JSON object".into()))
        }
        Err(ExtError::Guest(why)) => Err(Failure::Refused(why)),
        Err(e) => {
            tracing::warn!(extension = %h.x.name, page = %h.p.name, error = %e, "extensions: page failed");
            let late = e.to_string().contains("too long");
            if e.is_trap() {
                let _ = super::trapped(&mut conn, h.site, &h.x.name, &e.to_string()).await;
            }
            Err(if late { Failure::Late } else { Failure::Fault })
        }
    }
}

// ---- What the template draws ------------------------------------------------------------------

pub struct Button {
    pub label: String,
    pub icon: String,
    pub href: String,
}

pub struct Col {
    pub label: String,
}

pub struct Cell {
    /// text, link, time, status or muted.
    pub kind: &'static str,
    pub text: String,
    pub href: String,
    /// A status's mark kind.
    pub mark: &'static str,
}

pub struct RowView {
    pub id: String,
    /// The first cell's words: names the row ("Actions for Picnic").
    pub name: String,
    pub cells: Vec<Cell>,
    pub actions: Vec<ActionItem>,
}

pub struct FilterView {
    pub label: String,
    pub chips: Vec<Chip>,
}

pub struct ListView {
    pub cols: Vec<Col>,
    pub rows: Vec<RowView>,
    pub filters: Vec<FilterView>,
    pub pages: Vec<PageLink>,
    pub next_href: String,
    pub prev_href: String,
    /// "1–10 of 24".
    pub range: String,
    /// Under a one-page list: "Showing 1–5 of 5." (and the zone line).
    pub foot: String,
    pub empty: String,
    pub has_actions: bool,
}

pub struct OptView {
    pub id: String,
    pub value: String,
    pub label: String,
    pub hint: String,
    pub checked: bool,
}

pub struct FieldView {
    pub id: String,
    pub label: String,
    pub help: String,
    /// text, long_text, number, date, select, checkboxes, radios, switch or media.
    pub kind: &'static str,
    pub itype: &'static str,
    pub value: String,
    pub on: bool,
    pub options: Vec<OptView>,
    pub choices: Vec<Choice>,
    pub error: String,
}

pub struct Notice {
    pub mark: &'static str,
    pub text: String,
    pub link_label: String,
    pub link_href: String,
}

pub struct FormView {
    pub fields: Vec<FieldView>,
    pub notices: Vec<Notice>,
    pub errors: FormErrors,
    pub action: String,
    pub submit: String,
    pub submit_icon: String,
    pub cancel: String,
}

/// "This page could not be shown" (E05-failed) or "… is turned off" (E05-off).
pub struct Stop {
    /// warning (failed) or off.
    pub mark: &'static str,
    pub title: String,
    pub body: String,
    /// Try again (failed), or Turn on (off, for those who may).
    pub retry: String,
    pub turn_on: String,
    pub back_label: String,
    pub back_href: String,
    pub foot: String,
}

pub struct ConfirmView {
    pub title: String,
    pub body: String,
    pub action: String,
    pub label: String,
    pub icon: String,
    pub cancel: String,
}

#[derive(Template)]
#[template(path = "admin/extend/page.html")]
struct PageView {
    shell: baseline_ui::Shell,
    title: String,
    icon: String,
    ext_title: String,
    ext_href: String,
    /// "From the … extension" links to E02 only for those who may open it.
    ext_link: bool,
    buttons: Vec<Button>,
    /// A message after a change ("The reminder is marked as sent.").
    done: String,
    /// A row action that didn't work.
    alert: String,
    stop: Option<Stop>,
    list: Option<ListView>,
    form: Option<FormView>,
    confirm: Option<ConfirmView>,
    /// "Times are Los Angeles time." on a page that shows times.
    zone: String,
    /// This page's address (Turn on comes back here).
    here: String,
}

async fn view(state: &AppState, me: &CurrentPrincipal, h: &Here) -> PageView {
    let shell = gate::shell(state, me).await.at_ext(
        h.section(),
        &h.p.title,
        &h.href(),
        h.parent
            .as_ref()
            .map(|pp| (pp.title.as_str(), href(&h.x.name, &pp.name)))
            .as_ref()
            .map(|(t, u)| (*t, u.as_str())),
    );
    let buttons = if h.x.enabled {
        h.p.buttons
            .iter()
            .filter(|b| {
                h.x.manifest
                    .page(&b.page)
                    .is_some_and(|s| me.can(&h.x.manifest.permission_key(&s.permission)))
            })
            .map(|b| Button {
                label: b.label.clone(),
                icon: icon(&b.icon),
                href: href(&h.x.name, &b.page),
            })
            .collect()
    } else {
        Vec::new()
    };
    PageView {
        shell,
        title: h.p.title.clone(),
        // Every page has a title icon: its own, else the puzzle mark.
        icon: Some(icon(&h.p.icon))
            .filter(|i| !i.is_empty())
            .unwrap_or_else(|| "puzzle".into()),
        ext_title: h.x.title.clone(),
        ext_href: format!("/admin/extend/{}", h.x.name),
        ext_link: me.can(gate::EXTEND),
        buttons,
        done: String::new(),
        alert: String::new(),
        stop: None,
        list: None,
        form: None,
        confirm: None,
        zone: String::new(),
        here: h.href(),
    }
}

/// A Lucide name the admin has, else none.
fn icon(name: &str) -> String {
    if !name.is_empty() && baseline_ui::icon_body(name).is_some() {
        name.to_owned()
    } else {
        String::new()
    }
}

fn failed(h: &Here, f: &Failure, href: &str, loading: bool) -> Stop {
    if let Failure::Bad(why) = f {
        tracing::warn!(extension = %h.x.name, page = %h.p.name, why, "extensions: page data refused");
    }
    let (back_label, back_href) = h.back();
    let mut body = f.words(&h.x.title);
    if loading {
        body.push_str(" Nothing was changed.");
    } else {
        body.push_str(" What you typed is below.");
    }
    Stop {
        mark: "warning",
        title: "This page could not be shown".into(),
        body,
        retry: if loading {
            href.to_owned()
        } else {
            String::new()
        },
        turn_on: String::new(),
        back_label: format!("Back to {back_label}"),
        back_href,
        foot: if loading {
            "If this keeps happening, tell a site administrator.".into()
        } else {
            String::new()
        },
    }
}

/// E05-off: the address of a page whose extension is off.
async fn off(state: &AppState, me: &CurrentPrincipal, h: &Here) -> Response {
    let mut v = view(state, me, h).await;
    let (back_label, back_href) = {
        let s = h.section();
        let first = s.pages().first().copied().unwrap_or(s.label());
        (first.to_owned(), s.href())
    };
    let may = me.can(gate::EXTEND);
    v.stop = Some(Stop {
        mark: "off",
        title: format!("The {} extension is turned off", h.x.title),
        body: format!(
            "{} is a page from the {} extension. It comes back when the extension is turned on.{}",
            h.p.title,
            h.x.title,
            if may {
                ""
            } else {
                " Ask a site administrator to turn it on."
            }
        ),
        retry: String::new(),
        turn_on: if may {
            format!("Turn on {}", h.x.title)
        } else {
            String::new()
        },
        back_label: format!("Back to {back_label}"),
        back_href,
        foot: String::new(),
    });
    gate::render(&v)
}

// ---- Query --------------------------------------------------------------------------------

#[derive(Default)]
struct Q {
    pairs: Vec<(String, String)>,
}

impl Q {
    fn parse(q: &Option<String>) -> Q {
        Q {
            pairs: url::form_urlencoded::parse(q.as_deref().unwrap_or("").as_bytes())
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect(),
        }
    }
    fn get(&self, k: &str) -> &str {
        self.pairs
            .iter()
            .find(|(a, _)| a == k)
            .map_or("", |(_, v)| v.as_str())
    }
    fn id(&self) -> String {
        self.get("id").chars().take(200).collect()
    }
    fn page(&self) -> u32 {
        self.get("page")
            .parse::<u32>()
            .unwrap_or(1)
            .clamp(1, 10_000)
    }
}

/// The filters chosen, by name: declared ones and their options only.
fn chosen(p: &PageDef, q: &Q) -> Vec<(String, String)> {
    p.filters
        .iter()
        .filter_map(|f| {
            let v = q.get(&f.name);
            f.options
                .iter()
                .any(|o| o.value == v)
                .then(|| (f.name.clone(), v.to_owned()))
        })
        .collect()
}

fn list_href(base: &str, filters: &[(String, String)], page: u32) -> String {
    let mut parts: Vec<String> = filters
        .iter()
        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
        .collect();
    if page > 1 {
        parts.push(format!("page={page}"));
    }
    if parts.is_empty() {
        base.to_owned()
    } else {
        format!("{base}?{}", parts.join("&"))
    }
}

// ---- A list ----------------------------------------------------------------------------------

/// Admin addresses only: `/admin/…`, no scheme, host or `//`.
fn safe_href(s: &str) -> Option<String> {
    let ok = s.starts_with("/admin/")
        && !s.contains("//")
        && !s.contains('\\')
        && s.len() <= 500
        && !s.chars().any(|c| c.is_whitespace() || c.is_control());
    ok.then(|| s.to_owned())
}

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.chars().take(300).collect(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => if *b { "Yes" } else { "No" }.into(),
        _ => String::new(),
    }
}

/// "Dec 9, 7:00 pm" for an instant, "Dec 9" for a day, in the site's zone; else the text.
fn when(v: &Value) -> (String, bool) {
    let s = text_of(v);
    let now = chrono::Utc::now();
    if let Ok(at) = chrono::DateTime::parse_from_rfc3339(&s) {
        let at = at.to_utc();
        return (format!("{}, {}", fmt::day(at, now), fmt::clock(at)), true);
    }
    if let Ok(d) = chrono::NaiveDate::parse_from_str(&s, "%Y-%m-%d") {
        const M: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        use chrono::Datelike;
        let m = M[d.month0() as usize];
        return (
            if d.year() == now.year() {
                format!("{m} {}", d.day())
            } else {
                format!("{m} {}, {}", d.day(), d.year())
            },
            false,
        );
    }
    (s, false)
}

/// The mark kind as the kit knows it (a `'static` for the template), if the kit has it.
fn mark(kind: &str) -> Option<&'static str> {
    MARKS.iter().find(|m| **m == kind).copied()
}

/// Draws a list from what the extension sent, or says why it can't.
fn list_view(
    h: &Here,
    me: &CurrentPrincipal,
    q: &Q,
    v: &Value,
) -> Result<(ListView, bool), Failure> {
    let p = &h.p;
    let base = h.href();
    let filters = chosen(p, q);
    let page = q.page();
    let size = p.size.max(1);
    let rows_in = v["rows"].as_array().cloned().unwrap_or_default();
    let total = v["total"]
        .as_u64()
        .unwrap_or(rows_in.len() as u64)
        .min(1_000_000) as i64;
    let mut times = false;
    let may_tool = |t: &str| {
        h.x.manifest
            .tools
            .iter()
            .find(|x| x.name == t)
            .is_none_or(|x| {
                x.permission
                    .as_deref()
                    .is_none_or(|perm| me.can(&h.x.manifest.permission_key(perm)))
            })
    };
    let may_page = |name: &str| {
        h.x.manifest
            .page(name)
            .is_some_and(|s| me.can(&h.x.manifest.permission_key(&s.permission)))
    };
    let mut rows = Vec::new();
    for (i, r) in rows_in.iter().take(size as usize).enumerate() {
        let id = match &r["id"] {
            Value::String(s) => s.chars().take(200).collect(),
            Value::Number(n) => n.to_string(),
            _ => i.to_string(),
        };
        let mut cells = Vec::new();
        for c in &p.columns {
            let raw = &r["cells"][&c.name];
            let cell = match c.kind.as_str() {
                "link" => {
                    let (text, given) = match raw {
                        Value::Object(o) => (
                            text_of(o.get("text").unwrap_or(&Value::Null)),
                            o.get("href").and_then(Value::as_str).and_then(safe_href),
                        ),
                        other => (text_of(other), None),
                    };
                    let href = given
                        .or_else(|| {
                            (!c.page.is_empty() && may_page(&c.page))
                                .then(|| format!("{}?id={}", href(&h.x.name, &c.page), enc(&id)))
                        })
                        .unwrap_or_default();
                    Cell {
                        kind: "link",
                        text,
                        href,
                        mark: "",
                    }
                }
                "time" => {
                    let (text, clock) = when(raw);
                    times |= clock;
                    Cell {
                        kind: "time",
                        text,
                        href: String::new(),
                        mark: "",
                    }
                }
                "status" => {
                    if raw.is_null() {
                        Cell {
                            kind: "text",
                            text: String::new(),
                            href: String::new(),
                            mark: "",
                        }
                    } else {
                        let kind = raw["mark"].as_str().unwrap_or("");
                        let Some(m) = mark(kind) else {
                            return Err(Failure::Bad(format!(
                                "the status {kind:?} in column {} is not one of the kit's marks",
                                c.name
                            )));
                        };
                        let text = text_of(&raw["text"]);
                        Cell {
                            kind: "status",
                            text: if text.trim().is_empty() {
                                baseline_ui::status_label(m)
                            } else {
                                text
                            },
                            href: String::new(),
                            mark: m,
                        }
                    }
                }
                "muted" => Cell {
                    kind: "muted",
                    text: text_of(raw),
                    href: String::new(),
                    mark: "",
                },
                _ => Cell {
                    kind: "text",
                    text: text_of(raw),
                    href: String::new(),
                    mark: "",
                },
            };
            cells.push(cell);
        }
        let allowed: Option<Vec<String>> = r["actions"].as_array().map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        });
        let actions = p
            .actions
            .iter()
            .filter(|a| allowed.as_ref().is_none_or(|l| l.contains(&a.name)))
            .filter(|a| {
                if a.page.is_empty() {
                    may_tool(&a.tool)
                } else {
                    may_page(&a.page)
                }
            })
            .map(|a| {
                let ic = icon(&a.icon);
                if !a.page.is_empty() {
                    ActionItem::link(
                        &a.label,
                        &ic,
                        &format!("{}?id={}", href(&h.x.name, &a.page), enc(&id)),
                    )
                } else if a.danger {
                    ActionItem::link(
                        &a.label,
                        &ic,
                        &format!("{base}/confirm?action={}&id={}", enc(&a.name), enc(&id)),
                    )
                    .danger()
                } else {
                    ActionItem::post(
                        &a.label,
                        &ic,
                        &format!("{base}/act?action={}&id={}", enc(&a.name), enc(&id)),
                    )
                }
            })
            .collect();
        rows.push(RowView {
            id: id.clone(),
            name: cells.first().map(|c| c.text.clone()).unwrap_or_default(),
            cells,
            actions,
        });
    }
    let has_actions = rows.iter().any(|r| !r.actions.is_empty());
    let filter_views = p
        .filters
        .iter()
        .map(|f| {
            let current = filters
                .iter()
                .find(|(k, _)| *k == f.name)
                .map_or("", |(_, v)| v.as_str());
            let count = |value: &str| {
                v["counts"][&f.name][value]
                    .as_i64()
                    .map(fmt::num)
                    .unwrap_or_default()
            };
            let with = |value: &str| {
                let mut l: Vec<(String, String)> = filters
                    .iter()
                    .filter(|(k, _)| *k != f.name)
                    .cloned()
                    .collect();
                if !value.is_empty() {
                    l.push((f.name.clone(), value.to_owned()));
                }
                list_href(&base, &l, 1)
            };
            let mut chips = vec![Chip::new("All", &count(""), &with(""), current.is_empty())];
            chips.extend(f.options.iter().map(|o| {
                Chip::new(
                    &o.label,
                    &count(&o.value),
                    &with(&o.value),
                    current == o.value,
                )
            }));
            FilterView {
                label: f.label.clone(),
                chips,
            }
        })
        .collect();
    let last = ((total + size as i64 - 1) / size as i64).max(1);
    let page = (page as i64).min(last);
    let first = (page - 1) * size as i64 + 1;
    let shown_to = (first + rows.len() as i64 - 1).max(first);
    let range = if total == 0 {
        String::new()
    } else {
        format!(
            "{}–{} of {}",
            fmt::num(first),
            fmt::num(shown_to.min(total)),
            fmt::num(total)
        )
    };
    let (pages, next_href, prev_href) = if last > 1 {
        let lo = (page - 2).max(1);
        let hi = (lo + 4).min(last);
        (
            (lo..=hi)
                .map(|n| PageLink {
                    number: n as u32,
                    href: list_href(&base, &filters, n as u32),
                    current: n == page,
                    wide_only: (n - page).abs() > 1,
                })
                .collect(),
            if page < last {
                list_href(&base, &filters, page as u32 + 1)
            } else {
                String::new()
            },
            if page > 1 {
                list_href(&base, &filters, page as u32 - 1)
            } else {
                String::new()
            },
        )
    } else {
        (Vec::new(), String::new(), String::new())
    };
    let foot = if total > 0 && last == 1 {
        format!("Showing {range}.")
    } else {
        String::new()
    };
    let empty = if p.empty.trim().is_empty() {
        "Nothing here yet.".to_owned()
    } else {
        p.empty.trim().to_owned()
    };
    Ok((
        ListView {
            cols: p
                .columns
                .iter()
                .map(|c| Col {
                    label: c.label.clone(),
                })
                .collect(),
            rows,
            filters: filter_views,
            pages,
            next_href,
            prev_href,
            range,
            foot,
            empty: if filters.is_empty() {
                empty
            } else {
                "Nothing matches these filters.".into()
            },
            has_actions,
        },
        times,
    ))
}

async fn list_page(
    state: &AppState,
    me: &CurrentPrincipal,
    h: &Here,
    q: &Q,
    alert: String,
    confirm: Option<(String, String)>,
) -> Response {
    let mut v = view(state, me, h).await;
    v.done = match (q.get("did"), q.get("done")) {
        (a, _) if !a.is_empty() => {
            h.p.actions
                .iter()
                .find(|x| x.name == a)
                .map(|x| format!("{}: done.", x.label))
                .unwrap_or_default()
        }
        (_, d) if !d.is_empty() => {
            h.x.manifest
                .page(d)
                .filter(|s| s.parent == h.p.name)
                .map(|s| {
                    if s.done.trim().is_empty() {
                        "Saved.".to_owned()
                    } else {
                        s.done.trim().to_owned()
                    }
                })
                .unwrap_or_default()
        }
        _ => String::new(),
    };
    v.alert = alert;
    let input = PageInput {
        page: h.p.name.clone(),
        id: q.id(),
        filters: chosen(&h.p, q),
        page_number: q.page(),
        page_size: h.p.size.max(1),
        values: "{}".into(),
    };
    let data = load(state, me, h, input).await;
    let status = match data.and_then(|d| list_view(h, me, q, &d)) {
        Ok((l, times)) => {
            if let Some((action, id)) = confirm {
                let a = h.p.actions.iter().find(|a| a.name == action && a.danger);
                let Some(a) = a else {
                    return gate::not_found();
                };
                let row = l.rows.iter().find(|r| r.id == id).map(|r| r.name.clone());
                v.confirm = Some(ConfirmView {
                    title: format!("{}?", a.label),
                    body: match row {
                        Some(r) if !r.is_empty() => format!(
                            "For {r}. The {} extension does this at once, and it can't be undone here.",
                            h.x.title
                        ),
                        _ => format!(
                            "The {} extension does this at once, and it can't be undone here.",
                            h.x.title
                        ),
                    },
                    action: format!(
                        "{}/act?action={}&id={}&confirm=1",
                        h.href(),
                        enc(&a.name),
                        enc(&id)
                    ),
                    label: a.label.clone(),
                    icon: icon(&a.icon),
                    cancel: h.href(),
                });
            }
            if times {
                v.zone = fmt::zone_line();
            }
            v.list = Some(l);
            StatusCode::OK
        }
        Err(Failure::Off) => return off(state, me, h).await,
        Err(f) => {
            v.stop = Some(failed(
                h,
                &f,
                &format!("{}{}", h.href(), query_tail(q)),
                true,
            ));
            StatusCode::BAD_GATEWAY
        }
    };
    gate::render_status(status, &v)
}

fn query_tail(q: &Q) -> String {
    let keep: Vec<String> = q
        .pairs
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "done" | "did" | "action" | "confirm"))
        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
        .collect();
    if keep.is_empty() {
        String::new()
    } else {
        format!("?{}", keep.join("&"))
    }
}

// ---- A form ----------------------------------------------------------------------------------

fn field_id(name: &str) -> String {
    format!("f-{name}")
}

/// Where the error summary's link for a field goes (a group's first box).
fn anchor(f: &PageFieldDef) -> String {
    match f.kind.as_str() {
        "checkboxes" | "radios" => format!("{}-0", field_id(&f.name)),
        _ => field_id(&f.name),
    }
}

/// What was typed, as the form posted it (`f-<name>`, repeated for tick boxes).
fn typed_of(p: &PageDef, pairs: &[(String, String)]) -> Map<String, Value> {
    let mut out = Map::new();
    for f in &p.fields {
        let id = field_id(&f.name);
        let all: Vec<&str> = pairs
            .iter()
            .filter(|(k, _)| *k == id)
            .map(|(_, v)| v.as_str())
            .collect();
        let v = match f.kind.as_str() {
            "checkboxes" => Value::Array(all.iter().map(|s| json!(s)).collect()),
            "switch" => Value::Bool(!all.is_empty()),
            _ => Value::String(all.first().map_or("", |s| s.trim()).to_owned()),
        };
        out.insert(f.name.clone(), v);
    }
    out
}

/// The host's own checks of what was typed; problems by field anchor.
fn check_typed(p: &PageDef, typed: &Map<String, Value>) -> FormErrors {
    let mut e = FormErrors::new();
    for f in &p.fields {
        let v = typed.get(&f.name).cloned().unwrap_or(Value::Null);
        let text = v.as_str().unwrap_or("");
        let label = f.label.trim();
        let empty = match &v {
            Value::Array(a) => a.is_empty(),
            Value::Bool(_) => false,
            _ => text.is_empty(),
        };
        if f.required && empty {
            let words = match f.kind.as_str() {
                "select" | "radios" | "media" => format!("{label}: choose one."),
                "checkboxes" => format!("{label}: tick at least one."),
                _ => format!("{label}: fill this in."),
            };
            e.add(&anchor(f), words);
            continue;
        }
        if empty {
            continue;
        }
        if let Some(max) = f.max_length
            && text.chars().count() > max as usize
        {
            e.add(
                &anchor(f),
                format!(
                    "{label}: at most {max} characters (now {}).",
                    text.chars().count()
                ),
            );
        }
        match f.kind.as_str() {
            "number" => match text.replace(',', "").parse::<f64>() {
                Ok(n) => {
                    if f.min.is_some_and(|m| n < m) {
                        e.add(
                            &anchor(f),
                            format!("{label}: at least {}.", f.min.unwrap_or(0.0)),
                        );
                    } else if f.max.is_some_and(|m| n > m) {
                        e.add(
                            &anchor(f),
                            format!("{label}: at most {}.", f.max.unwrap_or(0.0)),
                        );
                    }
                }
                Err(_) => {
                    e.add(&anchor(f), format!("{label}: enter a number, like 12."));
                }
            },
            "date" => {
                if chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").is_err() {
                    e.add(
                        &anchor(f),
                        format!("{label}: enter a date, like 2027-01-31."),
                    );
                }
            }
            "select" | "radios" if !f.options.is_empty() => {
                if !f.options.iter().any(|o| o.value == text) {
                    e.add(&anchor(f), format!("{label}: choose one of the choices."));
                }
            }
            "checkboxes" if !f.options.is_empty() => {
                let ok = v.as_array().is_some_and(|a| {
                    a.iter().all(|x| {
                        f.options
                            .iter()
                            .any(|o| Some(o.value.as_str()) == x.as_str())
                    })
                });
                if !ok {
                    e.add(&anchor(f), format!("{label}: tick only the choices shown."));
                }
            }
            _ => {}
        }
    }
    e.finish()
}

/// What was typed as the tool's arguments, in the JSON types its input asks for.
fn args_of(m: &Manifest, p: &PageDef, typed: &Map<String, Value>, id: &str) -> Map<String, Value> {
    let tool = m.tools.iter().find(|t| t.name == p.tool);
    let ty = |n: &str| {
        tool.and_then(|t| t.input.get(n))
            .and_then(|v| v["type"].as_str())
            .unwrap_or("string")
            .to_owned()
    };
    let mut out = Map::new();
    for f in &p.fields {
        let v = typed.get(&f.name).cloned().unwrap_or(Value::Null);
        let arg = match (ty(&f.name).as_str(), &v) {
            (_, Value::String(s)) if s.is_empty() => continue,
            ("integer", Value::String(s)) => match s.replace(',', "").parse::<f64>() {
                Ok(n) if n.fract() == 0.0 => json!(n as i64),
                _ => v.clone(),
            },
            ("number", Value::String(s)) => s
                .replace(',', "")
                .parse::<f64>()
                .map(|n| json!(n))
                .unwrap_or(v.clone()),
            ("boolean", Value::String(s)) => json!(!s.is_empty()),
            ("array", Value::String(s)) => json!([s]),
            ("string", Value::Array(a)) => json!(
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            _ => v.clone(),
        };
        out.insert(f.name.clone(), arg);
    }
    if !id.is_empty() && tool.is_some_and(|t| t.input.contains_key("id")) {
        out.insert("id".into(), json!(id));
    }
    out
}

/// The site's newest files, for a "file from Media" field.
async fn media_choices(state: &AppState, site: Uuid) -> Vec<(String, String)> {
    crate::timing::db(
        sqlx::query_as(
            "SELECT id::text, filename FROM media WHERE site_id = $1 ORDER BY id DESC LIMIT 50",
        )
        .bind(site)
        .fetch_all(&state.db),
    )
    .await
    .unwrap_or_default()
}

/// The form drawn from its declaration: `values` from the extension the first time, or what
/// was typed; choices from the declaration or the extension (`data`, when it answered).
async fn form_view(
    state: &AppState,
    h: &Here,
    q: &Q,
    values: &Map<String, Value>,
    data: Option<&Value>,
    errors: FormErrors,
) -> FormView {
    let mut fields = Vec::new();
    for f in &h.p.fields {
        let id = field_id(&f.name);
        let v = values.get(&f.name).cloned().unwrap_or(Value::Null);
        let text = text_of(&v);
        let picked: Vec<String> = match &v {
            Value::Array(a) => a.iter().map(text_of).collect(),
            Value::Null => Vec::new(),
            other => vec![text_of(other)],
        };
        // (value, label, hint)
        let mut opts: Vec<(String, String, String)> = if !f.options.is_empty() {
            f.options
                .iter()
                .map(|o| (o.value.clone(), o.label.clone(), o.hint.clone()))
                .collect()
        } else if f.kind == "media" {
            media_choices(state, h.site)
                .await
                .into_iter()
                .map(|(v, l)| (v, l, String::new()))
                .collect()
        } else {
            data.and_then(|d| d["choices"][&f.name].as_array())
                .map(|a| {
                    a.iter()
                        .take(200)
                        .filter_map(|c| {
                            let value = text_of(&c["value"]);
                            let label = text_of(&c["label"]);
                            (!value.is_empty()).then(|| {
                                (
                                    value.clone(),
                                    if label.is_empty() { value } else { label },
                                    text_of(&c["hint"]),
                                )
                            })
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        // What was typed is never lost, even when the choices didn't come.
        for p in &picked {
            if !p.is_empty() && !opts.iter().any(|o| o.0 == *p) {
                opts.push((p.clone(), p.clone(), String::new()));
            }
        }
        let kind: &'static str = baseline_ext::manifest::FIELD_KINDS
            .iter()
            .find(|k| **k == f.kind)
            .copied()
            .unwrap_or("text");
        let mut choices = Vec::new();
        if matches!(kind, "select" | "media") {
            if !f.required || text.is_empty() {
                choices.push(Choice::new("", "Choose…", "", text.is_empty()));
            }
            choices.extend(
                opts.iter()
                    .map(|(val, l, _)| Choice::new(val, l, "", *val == text)),
            );
        }
        let options = if matches!(kind, "checkboxes" | "radios") {
            opts.iter()
                .enumerate()
                .map(|(i, (val, l, hint))| OptView {
                    id: format!("{id}-{i}"),
                    value: val.clone(),
                    label: l.clone(),
                    hint: hint.clone(),
                    checked: picked.iter().any(|p| p == val),
                })
                .collect()
        } else {
            Vec::new()
        };
        fields.push(FieldView {
            error: errors.get(&anchor(f)).to_owned(),
            label: f.label.clone(),
            help: f.help.clone(),
            kind,
            itype: if kind == "date" { "date" } else { "text" },
            on: v.as_bool() == Some(true),
            value: text,
            options,
            choices,
            id,
        });
    }
    let notices = data
        .and_then(|d| d["notices"].as_array())
        .map(|a| {
            a.iter()
                .take(5)
                .filter_map(|n| {
                    let text = text_of(&n["text"]);
                    if text.trim().is_empty() {
                        return None;
                    }
                    let href = n["link"]["href"].as_str().and_then(safe_href);
                    Some(Notice {
                        mark: mark(n["mark"].as_str().unwrap_or("warning")).unwrap_or("warning"),
                        text,
                        link_label: href
                            .as_ref()
                            .map(|_| text_of(&n["link"]["label"]))
                            .unwrap_or_default(),
                        link_href: href.unwrap_or_default(),
                    })
                })
                .filter(|n| n.link_href.is_empty() || !n.link_label.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let id = q.id();
    FormView {
        fields,
        notices,
        errors,
        action: if id.is_empty() {
            h.href()
        } else {
            format!("{}?id={}", h.href(), enc(&id))
        },
        submit: if h.p.submit.trim().is_empty() {
            "Save".into()
        } else {
            h.p.submit.trim().to_owned()
        },
        submit_icon: icon(&h.p.submit_icon),
        cancel: h.back().1,
    }
}

/// Draws a form: first time (`typed` None), or again with what was typed and its problems or
/// a failure.
async fn form_page(
    state: &AppState,
    me: &CurrentPrincipal,
    h: &Here,
    q: &Q,
    typed: Option<Map<String, Value>>,
    errors: FormErrors,
    failure: Option<Failure>,
) -> Response {
    let mut v = view(state, me, h).await;
    let input = PageInput {
        page: h.p.name.clone(),
        id: q.id(),
        filters: Vec::new(),
        page_number: 1,
        page_size: 0,
        values: Value::Object(typed.clone().unwrap_or_default()).to_string(),
    };
    let data = if failure.is_some() {
        // It just failed: don't make the person wait for it twice.
        Err(Failure::Fault)
    } else {
        load(state, me, h, input).await
    };
    let mut status = if errors.any() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    let values = match (&typed, &data) {
        (Some(t), _) => t.clone(),
        (None, Ok(d)) => d["values"].as_object().cloned().unwrap_or_default(),
        (None, Err(_)) => Map::new(),
    };
    match (&data, &failure) {
        (Err(Failure::Off), None) => return off(state, me, h).await,
        (_, Some(f)) => {
            v.stop = Some(failed(h, f, "", false));
            status = StatusCode::BAD_GATEWAY;
        }
        (Err(f), None) if typed.is_none() => {
            // Nothing typed yet: the page itself could not be shown.
            v.stop = Some(failed(
                h,
                f,
                &format!("{}{}", h.href(), query_tail(q)),
                true,
            ));
            return gate::render_status(StatusCode::BAD_GATEWAY, &v);
        }
        (Err(f), None) => {
            v.stop = Some(failed(h, f, "", false));
            status = StatusCode::BAD_GATEWAY;
        }
        (Ok(_), None) => {}
    }
    let form = form_view(state, h, q, &values, data.as_ref().ok(), errors).await;
    v.form = Some(form);
    gate::render_status(status, &v)
}

// ---- Handlers -------------------------------------------------------------------------------

async fn show(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Path((ext, page)): Path<(String, String)>,
    RawQuery(q): RawQuery,
) -> Response {
    let h = match resolve(&state, &me, &ext, &page).await {
        Ok(h) => h,
        Err(r) => return r,
    };
    if !h.x.enabled {
        return off(&state, &me, &h).await;
    }
    let q = Q::parse(&q);
    match h.p.kind.as_str() {
        "form" => form_page(&state, &me, &h, &q, None, FormErrors::new(), None).await,
        _ => list_page(&state, &me, &h, &q, String::new(), None).await,
    }
}

async fn confirm(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Path((ext, page)): Path<(String, String)>,
    RawQuery(q): RawQuery,
) -> Response {
    let h = match resolve(&state, &me, &ext, &page).await {
        Ok(h) => h,
        Err(r) => return r,
    };
    if !h.x.enabled {
        return off(&state, &me, &h).await;
    }
    let q = Q::parse(&q);
    let action = q.get("action").to_owned();
    let id = q.id();
    let list_q = Q {
        pairs: q
            .pairs
            .iter()
            .filter(|(k, _)| k != "action" && k != "id")
            .cloned()
            .collect(),
    };
    list_page(&state, &me, &h, &list_q, String::new(), Some((action, id))).await
}

/// What a tool's failure means on a page.
enum ToolOutcome {
    Problem(String),
    Failed(Failure),
    Page(Response),
}

fn tool_outcome(e: ApiError) -> ToolOutcome {
    match (e.status.as_u16(), e.code) {
        (422, _) => ToolOutcome::Problem(e.message),
        (400, "invalid_arguments") => ToolOutcome::Problem(e.message),
        (502, _) => ToolOutcome::Failed(if e.message.contains("too long") {
            Failure::Late
        } else {
            Failure::Fault
        }),
        _ => ToolOutcome::Page(gate::api_problem(e)),
    }
}

/// Runs one of its tools for `me`, as the API would (permission, limits, audit log).
async fn run(
    state: &AppState,
    me: &CurrentPrincipal,
    ext: &str,
    tool: &str,
    args: Map<String, Value>,
) -> Result<Value, ApiError> {
    super::run_tool(&state.db, me, ext, tool, args).await
}

async fn submit(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Path((ext, page)): Path<(String, String)>,
    RawQuery(q): RawQuery,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    let h = match resolve(&state, &me, &ext, &page).await {
        Ok(h) => h,
        Err(r) => return r,
    };
    if h.p.kind != "form" {
        return gate::not_found();
    }
    if !h.x.enabled {
        return off(&state, &me, &h).await;
    }
    let q = Q::parse(&q);
    let typed = typed_of(&h.p, &pairs);
    let errors = check_typed(&h.p, &typed);
    if errors.any() {
        return form_page(&state, &me, &h, &q, Some(typed), errors, None).await;
    }
    let args = args_of(&h.x.manifest, &h.p, &typed, &q.id());
    match run(&state, &me, &h.x.name, &h.p.tool, args).await {
        Ok(_) => {
            let to = match &h.parent {
                Some(pp) => href(&h.x.name, &pp.name),
                None => h.href(),
            };
            gate::see_other(&format!("{to}?done={}", enc(&h.p.name)))
        }
        Err(e) => match tool_outcome(e) {
            ToolOutcome::Problem(why) => {
                let mut errors = FormErrors::new();
                errors.add("", why);
                form_page(&state, &me, &h, &q, Some(typed), errors.finish(), None).await
            }
            ToolOutcome::Failed(f) => {
                form_page(&state, &me, &h, &q, Some(typed), FormErrors::new(), Some(f)).await
            }
            ToolOutcome::Page(r) => r,
        },
    }
}

async fn act(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Path((ext, page)): Path<(String, String)>,
    RawQuery(q): RawQuery,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    let h = match resolve(&state, &me, &ext, &page).await {
        Ok(h) => h,
        Err(r) => return r,
    };
    if !h.x.enabled {
        return off(&state, &me, &h).await;
    }
    let q = Q::parse(&q);
    let Some(a) =
        h.p.actions
            .iter()
            .find(|a| a.name == q.get("action") && !a.tool.is_empty())
            .cloned()
    else {
        return gate::not_found();
    };
    let id = q.id();
    if a.danger && q.get("confirm") != "1" {
        return gate::see_other(&format!(
            "{}/confirm?action={}&id={}",
            h.href(),
            enc(&a.name),
            enc(&id)
        ));
    }
    let mut args = Map::new();
    if h.x
        .manifest
        .tools
        .iter()
        .find(|t| t.name == a.tool)
        .is_some_and(|t| t.input.contains_key("id"))
    {
        args.insert("id".into(), json!(id));
    }
    let back = Q::default();
    match run(&state, &me, &h.x.name, &a.tool, args).await {
        Ok(_) => gate::see_other(&format!("{}?did={}", h.href(), enc(&a.name))),
        Err(e) => match tool_outcome(e) {
            ToolOutcome::Problem(why) => {
                let words =
                    format!("{} did not work: {}", a.label, why.trim_end_matches('.')) + ".";
                list_page(&state, &me, &h, &back, words, None).await
            }
            ToolOutcome::Failed(f) => {
                let words = format!(
                    "{} did not work. {} It may not have finished.",
                    a.label,
                    f.words(&h.x.title)
                );
                list_page(&state, &me, &h, &back, words, None).await
            }
            ToolOutcome::Page(r) => r,
        },
    }
}

// ---- Tools' own permissions -------------------------------------------------------------------

/// The interned `'static` name of an extension's permission, for the agent gate.
pub fn interned(key: &str) -> &'static str {
    use std::collections::HashSet;
    use std::sync::{LazyLock, Mutex};
    static SEEN: LazyLock<Mutex<HashSet<&'static str>>> = LazyLock::new(Default::default);
    let mut s = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(k) = s.get(key) {
        return k;
    }
    let k: &'static str = Box::leak(key.to_owned().into_boxed_str());
    s.insert(k);
    k
}

/// A tool's permission as the gate takes it: Baseline's, or the extension's own.
pub fn tool_permission(perm: &str) -> Option<&'static str> {
    if perm.starts_with("ext.") {
        Some(interned(perm))
    } else {
        tools::permission(perm)
    }
}

// ---- Permissions on People › Roles (P05-ext) -------------------------------------------------

/// One extension's permissions, as People › Roles shows them.
#[derive(Clone, Debug)]
pub struct PermGroup {
    pub name: String,
    pub title: String,
    /// Turned off: its boxes are shown but can't be changed.
    pub enabled: bool,
    /// (key, label, help), in the manifest's order.
    pub perms: Vec<(String, String, String)>,
}

/// The permissions of every extension installed on this site (on or off; not removed), one
/// group per extension, A to Z by title.
pub async fn perm_groups(db: &sqlx::PgPool) -> sqlx::Result<Vec<PermGroup>> {
    let rows: Vec<(String, String, bool, Value)> = crate::timing::db(
        sqlx::query_as(
            "SELECT name, title, enabled, COALESCE(manifest -> 'permission', '[]'::jsonb)
               FROM extension
              WHERE site_id = COALESCE($1::uuid, site_only()) AND removed_at IS NULL
                AND jsonb_typeof(manifest -> 'permission') = 'array'
                AND jsonb_array_length(manifest -> 'permission') > 0
              ORDER BY lower(title), name",
        )
        .bind(crate::sites::current())
        .fetch_all(db),
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|(name, title, enabled, perms)| {
            let defs: Vec<baseline_ext::PermissionDef> =
                serde_json::from_value(perms).unwrap_or_default();
            PermGroup {
                perms: defs
                    .into_iter()
                    .map(|d| (permission_key(&name, &d.name), d.label, d.help))
                    .collect(),
                name,
                title,
                enabled,
            }
        })
        .collect())
}

/// Takes `keys` off every role: an update dropped them, or the extension is gone for good.
/// A permission another site's copy of the extension still has is kept.
pub async fn drop_ticks(conn: &mut sqlx::PgConnection, keys: &[String]) -> sqlx::Result<()> {
    if keys.is_empty() {
        return Ok(());
    }
    crate::timing::db(
        sqlx::query(
            "UPDATE role SET permissions = ARRAY(
                    SELECT p FROM unnest(permissions) AS p
                     WHERE p <> ALL (SELECT k FROM unnest($1::text[]) AS k
                                      WHERE NOT EXISTS (
                                        SELECT 1 FROM extension e,
                                               jsonb_array_elements(COALESCE(e.manifest -> 'permission', '[]'::jsonb)) d
                                         WHERE 'ext.' || e.name || '.' || (d ->> 'name') = k)))
              WHERE permissions && $1::text[]",
        )
        .bind(keys)
        .execute(&mut *conn),
    )
    .await?;
    Ok(())
}
