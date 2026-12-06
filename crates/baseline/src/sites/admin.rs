//! H05: the site switcher's actions and the Sites pages (add a site, its addresses).
//!
//! | Route | |
//! |---|---|
//! | `POST /admin/sites/switch` | Switch to another site you can reach, staying signed in |
//! | `GET /admin/sites/arrive?code=` | The other site's end of a switch (`super::handoff`) |
//! | `GET /admin/sites` | Every site (install administrators) |
//! | `GET /admin/sites/new`, `POST /admin/sites` | Add a site |
//! | `GET /admin/sites/{id}` | A site and its addresses |
//! | `POST /admin/sites/{id}/domains`, `POST /admin/sites/{id}/domains/remove` | Add or remove an address |
//!
//! The switcher itself is drawn by the kit's band (`baseline_ui::Shell::sites`) from
//! [`shell_sites`], and only on installs with more than one site.
use super::manage::{self, Domain, SiteRow};
use crate::AppState;
use crate::admin::account::form;
use crate::admin::gate::{self, SignedIn};
use crate::auth::{CurrentPrincipal, PrincipalKind, session::ClientInfo};
use crate::manifest::{Auth, Route, Routes};
use askama::Template;
use axum::{
    Form,
    extract::{Path, Query, RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use baseline_ui::{Choice, Crumb, Shell, SiteChoice};
use serde::Deserialize;
use uuid::Uuid;

const T_LIST: &[&str] = &[
    "crates/baseline/templates/admin/sites/list.html",
    "crates/baseline/templates/admin/sites/frame.html",
];
const T_NEW: &[&str] = &[
    "crates/baseline/templates/admin/sites/new.html",
    "crates/baseline/templates/admin/sites/frame.html",
];
const T_SITE: &[&str] = &[
    "crates/baseline/templates/admin/sites/site.html",
    "crates/baseline/templates/admin/sites/frame.html",
];
const T_ARRIVE: &[&str] = &["crates/baseline/templates/admin/sites/arrive.html"];
/// The reference seed's site (`baseline-loadtest seed`): any id answers, a wrong one 404s.
const NO_SUCH: &[(&str, &str)] = &[("id", "01938a00-0000-7000-8000-0000000000ff")];

pub fn routes(r: Routes) -> Routes {
    const GET: Route = Route {
        auth: Auth::Admin,
        ..Route::GET
    };
    const POST: Route = Route {
        auth: Auth::Admin,
        load_test: false, // changes sites
        ..Route::POST
    };
    r.add(
        Route {
            path: "/admin/sites/switch",
            body: form("site=01938a00-0000-7000-8000-0000000000ff"),
            ..POST
        },
        post(switch),
    )
    .add(
        Route {
            path: "/admin/sites/arrive",
            query: "code=nothing",
            auth: Auth::Public,
            templates: T_ARRIVE,
            kind: crate::manifest::Kind::Redirect,
            expect_status: 303,
            load_test: false, // trades a one-time code for a session
            ..Route::GET
        },
        get(arrive),
    )
    .add(
        Route {
            path: "/admin/sites",
            templates: T_LIST,
            ..GET
        },
        get(list),
    )
    .add(
        Route {
            path: "/admin/sites/new",
            templates: T_NEW,
            ..GET
        },
        get(new_page),
    )
    .add(
        Route {
            path: "/admin/sites",
            body: form("name=&address="),
            templates: T_NEW,
            expect_status: 422,
            ..POST
        },
        post(create),
    )
    .add(
        Route {
            path: "/admin/sites/{id}",
            params: NO_SUCH,
            templates: T_SITE,
            expect_status: 404,
            ..GET
        },
        get(site_page),
    )
    .add(
        Route {
            path: "/admin/sites/{id}/domains",
            params: NO_SUCH,
            body: form("host=www.example.org"),
            expect_status: 404,
            ..POST
        },
        post(add_domain),
    )
    .add(
        Route {
            path: "/admin/sites/{id}/domains/remove",
            params: NO_SUCH,
            body: form("host=www.example.org"),
            expect_status: 404,
            ..POST
        },
        post(remove_domain),
    )
    .add(
        Route {
            path: "/admin/sites/{id}/remove",
            params: NO_SUCH,
            templates: T_SITE,
            expect_status: 404,
            ..GET
        },
        get(remove_page),
    )
    .add(
        Route {
            path: "/admin/sites/{id}/remove",
            params: NO_SUCH,
            body: form("confirm=Nothing"),
            expect_status: 404,
            ..POST
        },
        post(remove),
    )
}

/// The band's switcher for `me`: the sites they can reach (empty with fewer than two, so a
/// one-site install draws the band as before), and "Add a site" for those who may.
pub async fn shell_sites(
    state: &AppState,
    me: &CurrentPrincipal,
    install_admin: bool,
) -> (Vec<SiteChoice>, Option<String>) {
    if !super::several(&state.db).await.unwrap_or(false) {
        return (Vec::new(), None);
    }
    let here = super::current();
    let sites = manage::reachable(&state.db, me).await.unwrap_or_default();
    if sites.len() < 2 {
        return (Vec::new(), None);
    }
    let add = (install_admin && me.can(crate::auth::permissions::SETTINGS_CHANGE))
        .then(|| "/admin/sites/new".to_owned());
    let choices = sites
        .into_iter()
        .map(|s| SiteChoice {
            current: Some(s.id) == here,
            id: s.id.to_string(),
            name: s.name,
            host: s.host,
        })
        .collect();
    (choices, add)
}

// ---- Switching ------------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct SwitchForm {
    #[serde(default)]
    site: String,
}

/// `POST /admin/sites/switch`: to the chosen site's address, still signed in.
async fn switch(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Form(f): Form<SwitchForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    let Ok(target) = Uuid::parse_str(f.site.trim()) else {
        return gate::not_found();
    };
    if Some(target) == super::current() {
        return gate::see_other(gate::DEFAULT_NEXT);
    }
    let reachable = match manage::reachable(&state.db, &me).await {
        Ok(r) => r,
        Err(e) => return gate::internal(e),
    };
    // A site you can't reach looks like one that doesn't exist.
    let Some(site) = reachable.into_iter().find(|s| s.id == target) else {
        return gate::not_found();
    };
    if me.kind != PrincipalKind::Person {
        return gate::not_found();
    }
    match super::handoff::issue(&state.db, &me, site.id).await {
        Ok(code) => gate::see_other(&super::handoff::arrive_url(&site.origin, &code)),
        Err(e) => gate::internal(e),
    }
}

#[derive(Deserialize)]
pub struct ArriveQuery {
    #[serde(default)]
    code: String,
}

/// `GET /admin/sites/arrive?code=`: signed in here too, then the admin home.
async fn arrive(
    State(state): State<AppState>,
    client: ClientInfo,
    Query(q): Query<ArriveQuery>,
) -> Response {
    if q.code.is_empty() || q.code.len() > 200 {
        return gate::see_other("/sign-in");
    }
    match super::handoff::redeem(&state, &q.code, &client).await {
        Ok(Some(token)) => {
            let name = gate::site(&state).await.name;
            super::handoff::signed_in(&state, &token, &name)
        }
        Ok(None) => gate::see_other("/sign-in"),
        Err(e) => gate::internal(e),
    }
}

// ---- The Sites pages ------------------------------------------------------------------------

async fn allowed(state: &AppState, me: &CurrentPrincipal) -> Result<(), Response> {
    match manage::may_manage(&state.db, me).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(gate::forbidden(state, me, "Sites").await),
        Err(e) => Err(gate::internal(e)),
    }
}

fn crumbs(here: Option<&str>) -> Vec<Crumb> {
    let mut c = vec![Crumb::link("Settings", "/admin/settings")];
    match here {
        Some(h) => {
            c.push(Crumb::link("Sites", "/admin/sites"));
            c.push(Crumb::here(h));
        }
        None => c.push(Crumb::here("Sites")),
    }
    c
}

/// What every Sites page has: the shell, Settings' page list with Sites current, its title and
/// a message after a change.
struct Frame {
    shell: Shell,
    side: Vec<crate::admin::sso::SideLink>,
    title: String,
    done: String,
}

async fn frame(state: &AppState, me: &CurrentPrincipal, here: Option<&str>, done: String) -> Frame {
    let shell = gate::shell(state, me)
        .await
        .at(baseline_ui::Section::Settings, baseline_ui::SITES_PAGE)
        .crumbs(crumbs(here));
    Frame {
        side: crate::admin::sso::side_nav(&shell, baseline_ui::SITES_PAGE),
        shell,
        title: here.unwrap_or("Sites").to_owned(),
        done,
    }
}

#[derive(Template)]
#[template(path = "admin/sites/list.html")]
struct ListPage {
    shell: Shell,
    side: Vec<crate::admin::sso::SideLink>,
    title: String,
    done: String,
    sites: Vec<SiteRow>,
    current: Option<Uuid>,
}

async fn list(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    RawQuery(q): RawQuery,
) -> Response {
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    let sites = match manage::all(&state.db).await {
        Ok(s) => s,
        Err(e) => return gate::internal(e),
    };
    let done = match done_of(&q).as_str() {
        "removing" => "Removing the site. It is gone from this list now; its content and files are deleted in the background.".to_owned(),
        _ => String::new(),
    };
    let f = frame(&state, &me, None, done).await;
    gate::render(&ListPage {
        shell: f.shell,
        side: f.side,
        title: f.title,
        done: f.done,
        sites,
        current: super::current(),
    })
}

fn done_of(q: &Option<String>) -> String {
    q.as_deref()
        .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("done=")))
        .unwrap_or("")
        .to_owned()
}

#[derive(Template)]
#[template(path = "admin/sites/new.html")]
struct NewPage {
    shell: Shell,
    side: Vec<crate::admin::sso::SideLink>,
    title: String,
    done: String,
    name: String,
    address: String,
    zones: Vec<Choice>,
    errors: baseline_ui::FormErrors,
    copy_from: String,
}

fn zones(chosen: &str) -> Vec<Choice> {
    crate::admin::settings::pages::ZONES
        .iter()
        .map(|(z, label)| Choice::new(z, label, "", *z == chosen))
        .collect()
}

/// This site's name and time zone: what a new site starts from.
async fn this_site(state: &AppState) -> (String, String) {
    match super::current() {
        Some(id) => manage::get(&state.db, id)
            .await
            .ok()
            .flatten()
            .map(|s| (s.name, s.time_zone))
            .unwrap_or_else(|| (String::new(), "UTC".into())),
        None => (String::new(), "UTC".into()),
    }
}

async fn new_page(State(state): State<AppState>, SignedIn(me): SignedIn) -> Response {
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    let (copy_from, zone) = this_site(&state).await;
    let f = frame(&state, &me, Some("Add a site"), String::new()).await;
    gate::render(&NewPage {
        shell: f.shell,
        side: f.side,
        title: f.title,
        done: f.done,
        name: String::new(),
        address: String::new(),
        zones: zones(&zone),
        errors: baseline_ui::FormErrors::new(),
        copy_from,
    })
}

#[derive(Deserialize)]
pub struct NewForm {
    #[serde(default)]
    name: String,
    #[serde(default)]
    address: String,
    #[serde(default)]
    time_zone: String,
}

async fn create(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Form(f): Form<NewForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    let (copy_from, here_zone) = this_site(&state).await;
    let zone = if crate::admin::settings::pages::ZONES
        .iter()
        .any(|(z, _)| *z == f.time_zone)
    {
        f.time_zone.clone()
    } else {
        here_zone
    };
    let mut errors = baseline_ui::FormErrors::new();
    let name = f.name.trim();
    if name.is_empty() || name.chars().count() > 120 {
        errors.add("name", "Enter the site's name, as visitors know it.");
    }
    let address = f.address.trim();
    let full = if address.contains("://") {
        address.to_owned()
    } else {
        format!("https://{address}")
    };
    if super::origin_and_host(&full).is_none() || address.is_empty() {
        errors.add(
            "address",
            "Enter the site's address, like parks.portalder.gov.",
        );
    } else if !errors.any() {
        match api_create(&state, &me, name, &full, &zone).await {
            Ok(id) => return gate::see_other(&format!("/admin/sites/{id}?done=created")),
            Err(super::CreateError::HostTaken(_)) => {
                errors.add("address", "A site already answers at this address.");
            }
            Err(super::CreateError::BadAddress) => {
                errors.add(
                    "address",
                    "Enter the site's address, like parks.portalder.gov.",
                );
            }
            Err(super::CreateError::Db(e)) => return gate::internal(e),
        }
    }
    let fr = frame(&state, &me, Some("Add a site"), String::new()).await;
    gate::render_status(
        StatusCode::UNPROCESSABLE_ENTITY,
        &NewPage {
            shell: fr.shell,
            side: fr.side,
            title: fr.title,
            done: fr.done,
            name: f.name.clone(),
            address: f.address.clone(),
            zones: zones(&zone),
            errors: errors.finish(),
            copy_from,
        },
    )
}

/// Makes the site, copying this site's content types and workflows, and makes its maker an
/// administrator of it. Shared by the page and the API.
pub(super) async fn api_create(
    state: &AppState,
    me: &CurrentPrincipal,
    name: &str,
    address: &str,
    zone: &str,
) -> Result<Uuid, super::CreateError> {
    let from = super::id(&state.db).await.map_err(|e| match e {
        super::IdError::Db(e) => super::CreateError::Db(e),
        super::IdError::NoSite(_) => super::CreateError::BadAddress,
    })?;
    let id = super::create(&state.db, name, address, zone, from).await?;
    manage::make_admin(&state.db, id, me.id).await?;
    // Recorded on the new site's log.
    let logged = super::scope(
        id,
        crate::auth::audit::record(
            &state.db,
            me.id,
            "site.create",
            "site",
            id,
            Some(serde_json::json!({"name": name, "address": address})),
        ),
    )
    .await;
    if let Err(e) = logged {
        tracing::warn!(error = %e.message, "sites: could not record the new site");
    }
    Ok(id)
}

/// One line of "Who can reach it".
pub struct Who {
    pub name: String,
    pub agent: bool,
    pub roles: String,
    /// The person's or agent's page, on the site's own address when it is not this one.
    pub href: String,
}

async fn who(db: &sqlx::PgPool, site: Uuid, base: &str) -> sqlx::Result<Vec<Who>> {
    let rows: Vec<(String, bool, String, Uuid)> = crate::timing::db(
        sqlx::query_as(
            "SELECT COALESCE(NULLIF(pe.name, ''), pe.email, a.name, 'Someone'), p.kind = 'agent',
                    string_agg(r.name, ', ' ORDER BY r.name), p.id
               FROM principal_role pr
               JOIN principal p ON p.id = pr.principal_id
               JOIN role r ON r.id = pr.role_id
               LEFT JOIN person pe ON pe.id = p.id
               LEFT JOIN agent a ON a.id = p.id
              WHERE pr.site_id = $1 AND COALESCE(pe.status, a.status) = 'active'
              GROUP BY p.id, pe.name, pe.email, a.name, p.kind
             UNION ALL
             SELECT COALESCE(NULLIF(pe.name, ''), pe.email), false, 'Install administrator', pe.id
               FROM person pe
              WHERE pe.install_admin AND pe.status = 'active'
                AND NOT EXISTS (SELECT 1 FROM principal_role pr
                                 WHERE pr.principal_id = pe.id AND pr.site_id = $1)
              ORDER BY 2, 1
              LIMIT 200",
        )
        .bind(site)
        .fetch_all(db),
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|(name, agent, roles, id)| Who {
            href: if agent {
                format!("{base}/admin/people/agents/{id}")
            } else {
                format!("{base}/admin/people/{id}")
            },
            name,
            agent,
            roles,
        })
        .collect())
}

#[derive(Template)]
#[template(path = "admin/sites/site.html")]
struct SitePage {
    shell: Shell,
    side: Vec<crate::admin::sso::SideLink>,
    title: String,
    done: String,
    site: SiteRow,
    domains: Vec<Domain>,
    people: Vec<Who>,
    host: String,
    host_error: String,
    is_current: bool,
    only_site: bool,
    remove_href: String,
    confirm_remove: bool,
    remove_title: String,
    confirm: String,
    confirm_error: String,
}

/// What the site page draws beyond the site itself.
#[derive(Default)]
struct SiteExtras {
    done: String,
    host: String,
    host_error: String,
    confirm_remove: bool,
    confirm: String,
    confirm_error: String,
}

async fn site_page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Path(id): Path<String>,
    RawQuery(q): RawQuery,
) -> Response {
    let x = SiteExtras {
        done: done_of(&q),
        ..SiteExtras::default()
    };
    render_site(&state, &me, &id, x, StatusCode::OK).await
}

async fn render_site(
    state: &AppState,
    me: &CurrentPrincipal,
    id: &str,
    x: SiteExtras,
    status: StatusCode,
) -> Response {
    if let Err(r) = allowed(state, me).await {
        return r;
    }
    let Ok(id) = Uuid::parse_str(id) else {
        return gate::not_found();
    };
    let site = match manage::get(&state.db, id).await {
        Ok(Some(s)) => s,
        Ok(None) => return gate::not_found(),
        Err(e) => return gate::internal(e),
    };
    // People pages belong to a site, so another site's people link to that site's own address.
    let base = if super::current() == Some(site.id) {
        String::new()
    } else {
        format!("//{}", site.host)
    };
    let (domains, people, several) = match tokio::try_join!(
        manage::domains(&state.db, id),
        who(&state.db, id, &base),
        super::several(&state.db)
    ) {
        Ok(v) => v,
        Err(e) => return gate::internal(e),
    };
    let done = match x.done.as_str() {
        "created" => format!(
            "{} is ready. It starts with this site's content types and workflows, and you are its administrator.",
            site.name
        ),
        "added" => "Address added.".to_owned(),
        "removed" => "Address removed.".to_owned(),
        _ => String::new(),
    };
    let here = site.name.clone();
    let f = frame(state, me, Some(&here), done).await;
    gate::render_status(
        status,
        &SitePage {
            shell: f.shell,
            side: f.side,
            title: f.title,
            done: f.done,
            is_current: super::current() == Some(site.id),
            only_site: !several,
            remove_href: format!("/admin/sites/{}/remove", site.id),
            remove_title: format!("Remove {}?", site.name),
            site,
            domains,
            people,
            host: x.host,
            host_error: x.host_error,
            confirm_remove: x.confirm_remove,
            confirm: x.confirm,
            confirm_error: x.confirm_error,
        },
    )
}

#[derive(Deserialize)]
pub struct HostForm {
    #[serde(default)]
    host: String,
}

async fn add_domain(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Path(id): Path<String>,
    headers: HeaderMap,
    Form(f): Form<HostForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    let Ok(site) = Uuid::parse_str(&id) else {
        return gate::not_found();
    };
    match manage::get(&state.db, site).await {
        Ok(Some(_)) => {}
        Ok(None) => return gate::not_found(),
        Err(e) => return gate::internal(e),
    }
    match manage::add_domain(&state.db, site, &f.host).await {
        Ok(Ok(_)) => gate::see_other(&format!("/admin/sites/{site}?done=added")),
        Ok(Err(e)) => {
            let x = SiteExtras {
                host: f.host.clone(),
                host_error: e.words().to_owned(),
                ..SiteExtras::default()
            };
            render_site(&state, &me, &id, x, StatusCode::UNPROCESSABLE_ENTITY).await
        }
        Err(e) => gate::api_problem(e),
    }
}

async fn remove_domain(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Path(id): Path<String>,
    headers: HeaderMap,
    Form(f): Form<HostForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    let Ok(site) = Uuid::parse_str(&id) else {
        return gate::not_found();
    };
    match manage::remove_domain(&state.db, site, f.host.trim()).await {
        Ok(Ok(())) => gate::see_other(&format!("/admin/sites/{site}?done=removed")),
        Ok(Err(manage::DomainError::NotFound)) => gate::not_found(),
        Ok(Err(e)) => {
            let x = SiteExtras {
                host_error: e.words().to_owned(),
                ..SiteExtras::default()
            };
            render_site(&state, &me, &id, x, StatusCode::UNPROCESSABLE_ENTITY).await
        }
        Err(e) => gate::api_problem(e),
    }
}

// ---- Removing a site ------------------------------------------------------------------------

/// `GET /admin/sites/{id}/remove`: the site page with the confirmation over it.
async fn remove_page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Path(id): Path<String>,
) -> Response {
    let x = SiteExtras {
        confirm_remove: true,
        ..SiteExtras::default()
    };
    render_site(&state, &me, &id, x, StatusCode::OK).await
}

#[derive(Deserialize)]
pub struct RemoveForm {
    #[serde(default)]
    confirm: String,
}

/// `POST /admin/sites/{id}/remove`: the name typed exactly, then the removal is queued.
async fn remove(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Path(id): Path<String>,
    headers: HeaderMap,
    Form(f): Form<RemoveForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    let Ok(site) = Uuid::parse_str(&id) else {
        return gate::not_found();
    };
    match manage::queue_removal(&state.db, &me, site, &f.confirm).await {
        Ok(()) => gate::see_other("/admin/sites?done=removing"),
        Err(manage::RemoveError::NotFound) => gate::not_found(),
        Err(manage::RemoveError::Db(e)) => gate::internal(e),
        Err(e) => {
            let x = SiteExtras {
                confirm_remove: true,
                confirm: f.confirm.clone(),
                confirm_error: e.words().to_owned(),
                ..SiteExtras::default()
            };
            render_site(&state, &me, &id, x, StatusCode::UNPROCESSABLE_ENTITY).await
        }
    }
}
