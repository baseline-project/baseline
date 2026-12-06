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

const T_LIST: &[&str] = &["crates/baseline/templates/admin/sites/list.html"];
const T_NEW: &[&str] = &["crates/baseline/templates/admin/sites/new.html"];
const T_SITE: &[&str] = &["crates/baseline/templates/admin/sites/site.html"];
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
}

/// The band's switcher for `me`: the sites they can reach (empty with fewer than two, so a
/// one-site install draws the band as before), and "Add a site" for those who may.
pub async fn shell_sites(
    state: &AppState,
    me: &CurrentPrincipal,
) -> (Vec<SiteChoice>, Option<String>) {
    if !super::several(&state.db).await.unwrap_or(false) {
        return (Vec::new(), None);
    }
    let here = super::current();
    let sites = manage::reachable(&state.db, me).await.unwrap_or_default();
    if sites.len() < 2 {
        return (Vec::new(), None);
    }
    let add = manage::may_manage(&state.db, me)
        .await
        .unwrap_or(false)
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
        Ok(Some(token)) => super::handoff::signed_in(&state, &token),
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

async fn shell(state: &AppState, me: &CurrentPrincipal, here: Option<&str>) -> Shell {
    gate::shell(state, me)
        .await
        .at(baseline_ui::Section::Settings, "Sites")
        .crumbs(crumbs(here))
}

#[derive(Template)]
#[template(path = "admin/sites/list.html")]
struct ListPage {
    shell: Shell,
    sites: Vec<SiteRow>,
    current: Option<Uuid>,
}

async fn list(State(state): State<AppState>, SignedIn(me): SignedIn) -> Response {
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    let sites = match manage::all(&state.db).await {
        Ok(s) => s,
        Err(e) => return gate::internal(e),
    };
    gate::render(&ListPage {
        shell: shell(&state, &me, None).await,
        sites,
        current: super::current(),
    })
}

#[derive(Template)]
#[template(path = "admin/sites/new.html")]
struct NewPage {
    shell: Shell,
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

async fn this_site_name(state: &AppState) -> String {
    match super::current() {
        Some(id) => manage::get(&state.db, id)
            .await
            .ok()
            .flatten()
            .map(|s| s.name)
            .unwrap_or_default(),
        None => String::new(),
    }
}

async fn new_page(State(state): State<AppState>, SignedIn(me): SignedIn) -> Response {
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    let zone = crate::admin::content::fmt::site_zone_name();
    gate::render(&NewPage {
        shell: shell(&state, &me, Some("Add a site")).await,
        name: String::new(),
        address: String::new(),
        zones: zones(&zone),
        errors: baseline_ui::FormErrors::new(),
        copy_from: this_site_name(&state).await,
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
    let zone = if crate::admin::settings::pages::ZONES
        .iter()
        .any(|(z, _)| *z == f.time_zone)
    {
        f.time_zone.clone()
    } else {
        "UTC".to_owned()
    };
    let mut name_error = String::new();
    let mut address_error = String::new();
    let name = f.name.trim();
    if name.is_empty() || name.chars().count() > 120 {
        name_error = "Enter the site's name, as visitors know it.".into();
    }
    let address = f.address.trim();
    let full = if address.contains("://") {
        address.to_owned()
    } else {
        format!("https://{address}")
    };
    let mut made = None;
    if super::origin_and_host(&full).is_none() || address.is_empty() {
        address_error = "Enter the site's address, like parks.portalder.gov.".into();
    } else if name_error.is_empty() {
        match api_create(&state, &me, name, &full, &zone).await {
            Ok(id) => made = Some(id),
            Err(super::CreateError::HostTaken(_)) => {
                address_error = "A site already answers at this address.".into()
            }
            Err(super::CreateError::BadAddress) => {
                address_error = "Enter the site's address, like parks.portalder.gov.".into()
            }
            Err(super::CreateError::Db(e)) => return gate::internal(e),
        }
    }
    if let Some(id) = made {
        return gate::see_other(&format!("/admin/sites/{id}?done=created"));
    }
    gate::render_status(
        StatusCode::UNPROCESSABLE_ENTITY,
        &NewPage {
            shell: shell(&state, &me, Some("Add a site")).await,
            name: f.name.clone(),
            address: f.address.clone(),
            zones: zones(&zone),
            errors: {
                let mut e = baseline_ui::FormErrors::new();
                if !name_error.is_empty() {
                    e.add("name", name_error);
                }
                if !address_error.is_empty() {
                    e.add("address", address_error);
                }
                e.finish()
            },
            copy_from: this_site_name(&state).await,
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

#[derive(Template)]
#[template(path = "admin/sites/site.html")]
struct SitePage {
    shell: Shell,
    site: SiteRow,
    domains: Vec<Domain>,
    done: String,
    host: String,
    host_error: String,
    is_current: bool,
}

async fn site_page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Path(id): Path<String>,
    RawQuery(q): RawQuery,
) -> Response {
    let done = q
        .as_deref()
        .and_then(|q| q.strip_prefix("done="))
        .unwrap_or("")
        .to_owned();
    render_site(
        &state,
        &me,
        &id,
        done,
        String::new(),
        String::new(),
        StatusCode::OK,
    )
    .await
}

async fn render_site(
    state: &AppState,
    me: &CurrentPrincipal,
    id: &str,
    done: String,
    host: String,
    host_error: String,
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
    let domains = match manage::domains(&state.db, id).await {
        Ok(d) => d,
        Err(e) => return gate::internal(e),
    };
    let done = match done.as_str() {
        "created" => format!(
            "{} is ready. It starts with this site's content types and workflows, and you are its administrator.",
            site.name
        ),
        "added" => "Address added.".to_owned(),
        "removed" => "Address removed.".to_owned(),
        _ => String::new(),
    };
    let here = site.name.clone();
    gate::render_status(
        status,
        &SitePage {
            shell: shell(state, me, Some(&here)).await,
            is_current: super::current() == Some(site.id),
            site,
            domains,
            done,
            host,
            host_error,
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
            render_site(
                &state,
                &me,
                &id,
                String::new(),
                f.host.clone(),
                e.words().to_owned(),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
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
            render_site(
                &state,
                &me,
                &id,
                String::new(),
                String::new(),
                e.words().to_owned(),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
        Err(e) => gate::api_problem(e),
    }
}
