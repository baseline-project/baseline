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

use crate::AppState;
use crate::auth::CurrentPrincipal;
use crate::content::Problem;
use crate::manifest::{Auth, Body, Route, Routes};
use axum::extract::{FromRequestParts, OptionalFromRequestParts};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use baseline_ui::{Crumb, Section, Shell};
use sqlx::PgConnection;
use uuid::Uuid;

pub use form::Form;

pub(crate) type PageResult = Result<Response, Problem>;

/// The admin's own base for these screens.
pub const BASE: &str = "/admin/structure";

/// Every template these screens render (for the gates' PR scoping).
const TEMPLATES: &[&str] = &[
    "crates/baseline/templates/admin/structure/_style.html",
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
    api::routes(r)
}

// --- Who is acting --------------------------------------------------------------------------

/// The signed-in person or agent, allowed to change the site's structure.
pub struct Editor {
    pub id: Uuid,
    pub name: String,
}

/// The permission every Structure screen and write needs.
pub const PERMISSION: &str = crate::auth::permissions::STRUCTURE_CHANGE;

/// Why a request was turned away: signed out, or without [`PERMISSION`].
pub enum Refused {
    SignedOut,
    Forbidden,
    Error(Problem),
}

/// The one place these screens learn who is acting: the session's [`CurrentPrincipal`], which
/// must hold [`PERMISSION`]. In tests and with the `dev-principal` feature, content's
/// `x-baseline-principal` header is accepted as well (as `content::Actor` does), standing for
/// an editor with every permission.
async fn editor(parts: &mut Parts, state: &AppState) -> Result<Editor, Refused> {
    #[cfg(any(test, feature = "dev-principal"))]
    if let Some(id) = parts
        .headers
        .get(crate::content::actor::PRINCIPAL_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| Uuid::parse_str(v).ok())
    {
        return Ok(Editor {
            id,
            name: "Editor".into(),
        });
    }
    match <CurrentPrincipal as OptionalFromRequestParts<AppState>>::from_request_parts(parts, state)
        .await
    {
        Ok(Some(p)) if p.can(PERMISSION) => Ok(Editor {
            id: p.id,
            name: p.name,
        }),
        Ok(Some(_)) => Err(Refused::Forbidden),
        Ok(None) => Err(Refused::SignedOut),
        Err(e) => Err(Refused::Error(Problem::new(e.status, e.code, e.message))),
    }
}

/// For the screens: signed out goes to sign-in; no permission is a 403.
impl FromRequestParts<AppState> for Editor {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        match editor(parts, state).await {
            Ok(e) => Ok(e),
            Err(Refused::SignedOut) => {
                let back = parts.uri.path_and_query().map_or("/admin", |p| p.as_str());
                Err(see_other(&format!("/sign-in?next={}", form::encode(back))))
            }
            Err(Refused::Forbidden) => Err(forbidden().into_response()),
            Err(Refused::Error(p)) => Err(p.into_response()),
        }
    }
}

/// For the JSON API: problems, never redirects.
pub struct ApiEditor(pub Uuid);

impl FromRequestParts<AppState> for ApiEditor {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Problem> {
        match editor(parts, state).await {
            Ok(e) => Ok(ApiEditor(e.id)),
            Err(Refused::SignedOut) => Err(Problem::new(
                StatusCode::UNAUTHORIZED,
                "unauthenticated",
                "Sign in first",
            )),
            Err(Refused::Forbidden) => Err(forbidden()),
            Err(Refused::Error(p)) => Err(p),
        }
    }
}

fn forbidden() -> Problem {
    Problem::new(
        StatusCode::FORBIDDEN,
        "missing_permission",
        format!("You do not have permission to do this ({PERMISSION})."),
    )
}

// --- Shell ---------------------------------------------------------------------------------

/// The admin shell for a Structure page, plus the site's id.
pub(crate) async fn shell(
    conn: &mut PgConnection,
    user: &str,
    page: &str,
    crumbs: Vec<Crumb>,
) -> Result<(Shell, Uuid), Problem> {
    let (id, name, origin): (Uuid, String, String) = crate::timing::db(
        sqlx::query_as("SELECT id, name, origin FROM site ORDER BY created_at, id LIMIT 1")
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
    let host = origin
        .split_once("://")
        .map_or(origin.as_str(), |(_, h)| h)
        .trim_end_matches('/')
        .to_owned();
    let mut s = Shell::new(name, user)
        .site(host, origin)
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
mod tests;
