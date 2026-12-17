//! Structure admin screens: content types, fields, sections, addresses and redirects.
//! Server-rendered, no script needed.
//!
//! | Screen | Path |
//! |---|---|
//! | S01 Content types | `GET /admin/structure` |
//! | S02 Content type | `GET, POST /admin/structure/content-types/{name}` (`new` to make one) |
//! | S03 Add field | `GET …/fields/new?q&kind` (a dialog over S02 or S06) |
//! | S04 Field settings | `GET …/fields/add?kind`, `GET, POST …/fields/{field}` |
//! | S05 Sections | `GET /admin/structure/sections` |
//! | S06 New or edit section | `GET, POST /admin/structure/sections/{name}` (`new` to make one) |
//! | S14 Addresses and redirects | `GET /admin/structure/addresses?show&page` |
//! | S17 Workflows | `GET, POST /admin/structure/workflows` (`?new` opens the name dialog) |
//! | S18 Workflow editor | `GET, POST /admin/structure/workflows/{id}`, `GET, POST …/{id}/delete` |
//! | X04 confirms | `GET, POST …/delete`, `GET, POST …/fields/{field}/kind` |
//!
//! `…` is `/admin/structure/content-types/{name}` or `/admin/structure/sections/{name}`: the
//! field screens are shared. Every change goes through the content service layer
//! (`content::types`, `content::fields`, `content::redirects`), the same code the JSON API uses.
//! Forms post back and redirect (303); a refused change renders the form again with its errors
//! (422).

mod addresses;
pub mod api;
mod dialog;
mod fields;
mod form;
mod icons;
mod kinds;
mod sections;
mod types;
pub mod workflow_api;
mod workflows;

use crate::AppState;
use crate::admin::gate::{self, SignedIn};
use crate::auth::CurrentPrincipal;
use crate::content::{Actor, Problem};
use crate::manifest::{Auth, Body, Route, Routes};
use axum::extract::{FromRequestParts, OptionalFromRequestParts};
use axum::http::request::Parts;
use axum::http::{Method, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use baseline_ui::{Crumb, Section, Shell};
use sqlx::PgConnection;
use uuid::Uuid;

pub use form::{Form, Query};

pub(crate) type PageResult = Result<Response, PageError>;

/// The admin's own base for these screens.
pub const BASE: &str = "/admin/structure";

/// Every template these screens render (for the gates' PR scoping).
const TEMPLATES: &[&str] = &[
    "crates/baseline/templates/admin/structure/_dialog.html",
    "crates/baseline/templates/admin/structure/_fields.html",
    "crates/baseline-ui/templates/kit/layout.html",
    "crates/baseline-ui/templates/kit/ui.html",
];

/// `baseline-loadtest id redirect 0`: `/about-us` → `/about`.
const REDIRECT: &str = "f1e1d608-fcf3-8d08-90cc-ae4f69518730";

const PAGE: Route = Route {
    auth: Auth::Editor,
    ..Route::GET
};

/// A form post: sent once by the route check, never by the load test (it would change the
/// reference site).
const fn post(path: &'static str, data: &'static str) -> Route {
    Route {
        path,
        auth: Auth::Editor,
        body: Some(Body {
            content_type: "application/x-www-form-urlencoded",
            data,
        }),
        load_test: false,
        ..Route::POST
    }
}

pub fn routes(r: Routes) -> Routes {
    let r = types::routes(r);
    let r = fields::routes(r);
    let r = sections::routes(r);
    let r = addresses::routes(r);
    let r = workflows::routes(r);
    let r = workflow_api::routes(r);
    api::routes(r)
}

// --- Who is acting --------------------------------------------------------------------------

/// The signed-in person or agent, allowed to change the site's structure.
pub struct Editor {
    pub id: Uuid,
    pub name: String,
    /// For the content services (redirects check `content.*` themselves).
    pub actor: Actor,
}

/// The permission every Structure screen and write needs.
pub const PERMISSION: &str = crate::auth::permissions::STRUCTURE_CHANGE;

/// The screens' gate, on main's shared helpers (`admin::gate`): signed out goes to sign-in
/// (`SignedIn`), without [`PERMISSION`] is the X03 page, and a form post must come from our
/// own pages (`same_origin`). In tests and with `dev-principal`, content's placeholder header
/// is accepted too (`content::actor::dev_actor`).
impl FromRequestParts<AppState> for Editor {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        if parts.method != Method::GET && parts.method != Method::HEAD {
            gate::same_origin(&parts.headers, state)?;
        }
        #[cfg(any(test, feature = "dev-principal"))]
        if let Some(actor) = crate::content::actor::dev_actor(&parts.headers) {
            if !actor.can(PERMISSION) {
                return Err(forbidden().into_response());
            }
            return Ok(Editor {
                id: actor.id,
                name: "Editor".into(),
                actor,
            });
        }
        let SignedIn(me) = SignedIn::from_request_parts(parts, state).await?;
        gate::require(state, &me, PERMISSION, "Structure").await?;
        Ok(Editor {
            id: me.id,
            name: me.name.clone(),
            actor: Actor::from_principal(&me),
        })
    }
}

/// For the JSON API: problems, never redirects or pages.
pub struct ApiEditor(pub Actor);

impl FromRequestParts<AppState> for ApiEditor {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Problem> {
        #[cfg(any(test, feature = "dev-principal"))]
        if let Some(actor) = crate::content::actor::dev_actor(&parts.headers) {
            return if actor.can(PERMISSION) {
                Ok(ApiEditor(actor))
            } else {
                Err(forbidden())
            };
        }
        match <CurrentPrincipal as OptionalFromRequestParts<AppState>>::from_request_parts(
            parts, state,
        )
        .await
        {
            Ok(Some(p)) if p.can(PERMISSION) => Ok(ApiEditor(Actor::from_principal(&p))),
            Ok(Some(_)) => Err(forbidden()),
            Ok(None) => Err(Problem::new(
                StatusCode::UNAUTHORIZED,
                "unauthenticated",
                "Sign in first",
            )),
            Err(e) => Err(Problem::new(e.status, e.code, e.message)),
        }
    }
}

fn forbidden() -> Problem {
    crate::content::actor::forbidden(PERMISSION)
}

/// Section types are shared by every site: with several, only install administrators change
/// them (`crate::sites::may_change_shared`). `Some(the 403 page)` when `who` may not.
pub(crate) async fn shared_gate(s: &AppState, who: Uuid) -> Result<Option<Response>, sqlx::Error> {
    if crate::sites::may_change_shared(&s.db, who).await? {
        return Ok(None);
    }
    Ok(Some(gate::problem(
        StatusCode::FORBIDDEN,
        gate::Problem {
            icon: "lock",
            title: "You do not have access".into(),
            body: "Section types are shared by every site. Only an install administrator can \
                   change them."
                .into(),
            code: "Error 403".into(),
            action_label: "Go to Sections".into(),
            action_href: format!("{BASE}/sections"),
            ..gate::Problem::default()
        },
    )))
}

/// [`shared_gate`] for the JSON API.
pub(crate) async fn shared_api(s: &AppState, who: Uuid) -> Result<(), Problem> {
    if crate::sites::may_change_shared(&s.db, who).await? {
        return Ok(());
    }
    let e = crate::sites::shared_forbidden();
    Err(Problem::new(e.status, e.code, e.message))
}

/// A screen's error: missing things get the 404 page and failures the 500 page (both from
/// `admin::gate`); a refused change (4xx) is shown as its problem.
pub struct PageError(pub Problem);

impl From<Problem> for PageError {
    fn from(p: Problem) -> Self {
        PageError(p)
    }
}

impl From<sqlx::Error> for PageError {
    fn from(e: sqlx::Error) -> Self {
        PageError(Problem::from(e))
    }
}

impl IntoResponse for PageError {
    fn into_response(self) -> Response {
        match self.0.status.as_u16() {
            404 => gate::not_found(),
            500..=599 => gate::internal(&self.0.title),
            _ => self.0.into_response(),
        }
    }
}

// --- Shell ---------------------------------------------------------------------------------

/// The admin shell for a Structure page, plus the site's id.
pub(crate) async fn shell(
    conn: &mut PgConnection,
    user: &str,
    actor: &Actor,
    page: &str,
    crumbs: Vec<Crumb>,
) -> Result<(Shell, Uuid), Problem> {
    let (id, name, origin): (Uuid, String, String) = crate::timing::db(
        sqlx::query_as(
            "SELECT id, name, origin FROM site WHERE id = COALESCE($1::uuid, site_only())",
        )
        .bind(crate::sites::current())
        .fetch_optional(&mut *conn),
    )
    .await?
    .ok_or_else(|| {
        Problem::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "not_installed",
            "Baseline is not installed yet",
        )
    })?;
    let host = crate::admin::gate::band_host(&origin);
    let mut s = Shell::new(name, user)
        .site(host, origin)
        .ext_pages(crate::extensions::pages::menu_for(&|p| actor.can(p)))
        .at(Section::Structure, page);
    if !crumbs.is_empty() {
        let mut all = vec![Crumb::link("Structure", Section::Structure.href())];
        all.extend(crumbs);
        s = s.crumbs(all);
    }
    Ok((s, id))
}

pub(crate) fn html(status: StatusCode, body: askama::Result<String>) -> PageResult {
    let body = body.map_err(|e| {
        tracing::error!(error = %e, "structure: template failed");
        Problem::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "Something went wrong on our side",
        )
    })?;
    Ok((status, [(header::CACHE_CONTROL, "no-store")], Html(body)).into_response())
}

/// A GET for an HTML page, compressed (the redirect list and icon grids are large).
pub(crate) fn page_get<H, T>(handler: H) -> axum::routing::MethodRouter<AppState>
where
    H: axum::handler::Handler<T, AppState>,
    T: 'static,
{
    axum::routing::get(handler).layer(tower_http::compression::CompressionLayer::new())
}

pub(crate) fn see_other(to: &str) -> Response {
    (StatusCode::SEE_OTHER, [(header::LOCATION, to.to_owned())]).into_response()
}

/// A Lucide icon the kit has, or a plain stand-in: stored names may come from elsewhere.
pub(crate) fn icon_or_default(name: &str, fallback: &'static str) -> String {
    if baseline_ui::icon_body(name).is_some() {
        name.to_owned()
    } else {
        fallback.to_owned()
    }
}

/// `1234` → `1,234`.
pub(crate) fn thousands(n: i64) -> String {
    let s = n.abs().to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 {
        out.insert(0, '-');
    }
    out
}

/// `n thing` / `n things`.
pub(crate) fn count(n: i64, one: &str, many: &str) -> String {
    format!("{} {}", thousands(n), if n == 1 { one } else { many })
}

/// Errors from a refused change, for a form: by field path, plus one line for the rest.
#[derive(Default)]
pub(crate) struct Errors {
    pub by_path: Vec<(String, String)>,
    pub summary: String,
}

impl Errors {
    pub fn from_problem(p: &Problem) -> Self {
        let mut e = Errors::default();
        for fe in &p.errors {
            e.by_path.push((fe.path.clone(), fe.message.clone()));
        }
        e.summary = match &p.detail {
            Some(d) => format!("{} {}", p.title, d),
            None => p.title.clone(),
        };
        e
    }
    /// The first message for `path` or anything under it (`fields[2].name` for `fields`).
    pub fn get(&self, path: &str) -> String {
        self.by_path
            .iter()
            .find(|(p, _)| {
                p == path
                    || p.strip_prefix(path)
                        .is_some_and(|r| r.starts_with('.') || r.starts_with('['))
            })
            .map(|(_, m)| m.clone())
            .unwrap_or_default()
    }
    pub fn any(&self) -> bool {
        !self.summary.is_empty()
    }

    /// For the kit's error summary: each problem linked to its field (the form's ids are the
    /// paths' first part: `fields[2].name` → `fields`), or the one line when none is placed.
    pub fn form(&self) -> baseline_ui::FormErrors {
        let mut out = baseline_ui::FormErrors::new();
        for (path, message) in &self.by_path {
            let id = path.split(['.', '[']).next().unwrap_or("");
            let id = if matches!(id, "rules" | "fields") {
                ""
            } else {
                id
            };
            // Name the field in the summary, as its label on the form reads.
            let label = match id {
                "label" => "Label",
                "name" | "machine_name" => "Machine name",
                "help" => "Help text",
                "description" => "Description",
                "min" => "Minimum",
                "max" => "Maximum",
                "min_length" => "Fewest characters",
                "max_length" => "Most characters",
                "decimals" => "Decimal places",
                "cardinality" => "How many values",
                "default" => "Default value",
                "options" => "Choices",
                "icon" => "Icon",
                "url_pattern" => "Address pattern",
                "from_path" => "From",
                "to_path" => "To",
                _ => "",
            };
            if label.is_empty() {
                out.add(id, message.clone());
            } else {
                out.add(id, format!("{label}: {message}"));
            }
        }
        if !out.any() && self.any() {
            out.add("", self.summary.clone());
        }
        out.finish()
    }
}

/// True for problems a person can fix in the form (validation, a clash); anything else is a
/// real error and is passed on.
pub(crate) fn fixable(p: &Problem) -> bool {
    matches!(
        p.status,
        StatusCode::UNPROCESSABLE_ENTITY | StatusCode::CONFLICT | StatusCode::BAD_REQUEST
    )
}

#[cfg(test)]
mod site_tests;
#[cfg(test)]
mod tests;
