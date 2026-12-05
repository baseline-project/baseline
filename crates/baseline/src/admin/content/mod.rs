//! The Content admin screens, server-rendered with the admin kit and no JavaScript.
//!
//! | Screen | Route |
//! |---|---|
//! | C01 content list, C02 phone filter sheet, C03 bulk actions, X04 confirm | `GET /admin/content`, `POST /admin/content/bulk` |
//! | C04 new content: choose a type | `GET /admin/content/new`, `GET, POST /admin/content/new/{type}` |
//! | C09 edit as a form, with C16 accessibility problems inline | `GET, POST /admin/content/{id}` |
//! | C07 section settings | `GET, POST /admin/content/{id}/sections/{section}` |
//! | C10 page settings | `GET, POST /admin/content/{id}/settings` |
//! | C12 revisions and compare, restore with X04 | `GET /admin/content/{id}/revisions`, `POST .../revisions/{n}/restore` |
//! | C15 trash, delete for good with X04 | `GET /admin/content/trash`, `POST .../trash/{id}/restore`, `.../delete` |
//! | R04 accessibility checks | `GET /admin/reports/accessibility`, `POST .../run` |
//!
//! API-first: every screen reads and writes through the same service functions as the JSON API
//! (`content::items`, `content::types`, `content::redirects`), in-process. The only SQL of its
//! own is the accessibility check results (`checks`), which this module owns (migration 0300).
//!
//! Forms post back to the page and redirect (303) on success; a validation problem renders the
//! form again with the messages beside the fields (422). Confirmations (X04) are the page again
//! with a dialog over it, reached by a plain link or a GET form, so nothing needs a script.

mod checks;
mod edit;
mod fmt;
mod form;
mod list;
mod new;
mod revisions;
mod settings;
mod trash;

#[cfg(test)]
mod tests;

pub use checks::{forget as forget_checks, record as record_checks};

use crate::AppState;
use crate::auth::CurrentPrincipal;
use crate::content::Problem;
use crate::manifest::{Auth, Body, Kind, Route, Routes};
use askama::Template;
use axum::{
    extract::{FromRequestParts, Path},
    http::{StatusCode, header, request::Parts},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use baseline_ui::{Section, Shell};
use std::sync::LazyLock;
use uuid::Uuid;

// --- Who is acting -------------------------------------------------------------------------

/// The person or agent using the admin, from the session (`auth::CurrentPrincipal`).
///
/// Signed-out requests go to `/sign-in?next=<this page>`. In tests and `dev-principal`
/// builds, content's `x-baseline-principal` header (or a `baseline_principal` cookie, for a
/// browser) also works, as it does for the JSON API.
#[derive(Clone, Debug)]
pub struct Editor {
    pub id: Uuid,
    pub name: String,
}

impl FromRequestParts<AppState> for Editor {
    type Rejection = AdminError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        use axum::extract::OptionalFromRequestParts;
        let found = <CurrentPrincipal as OptionalFromRequestParts<AppState>>::from_request_parts(
            parts, state,
        )
        .await
        .map_err(|e| AdminError::Problem(Problem::new(e.status, e.code, e.message)))?;
        if let Some(p) = found {
            return Ok(Editor {
                id: p.id,
                name: p.name,
            });
        }
        if let Some(id) = dev_principal(parts) {
            return Ok(Editor {
                id,
                name: "Dev editor".into(),
            });
        }
        let next = parts
            .uri
            .path_and_query()
            .map_or("/admin/content", |p| p.as_str());
        Err(AdminError::SignIn(format!(
            "/sign-in?next={}",
            fmt::q(next)
        )))
    }
}

/// Dev and test builds only: content's placeholder header, or the same as a cookie.
#[cfg(any(test, feature = "dev-principal"))]
fn dev_principal(parts: &Parts) -> Option<Uuid> {
    use crate::content::actor::PRINCIPAL_HEADER;
    let header = parts
        .headers
        .get(PRINCIPAL_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let cookie = || {
        parts
            .headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(';'))
            .find_map(|c| {
                c.trim()
                    .strip_prefix("baseline_principal=")
                    .map(str::to_owned)
            })
    };
    header
        .or_else(cookie)
        .and_then(|v| Uuid::parse_str(v.trim()).ok())
}

#[cfg(not(any(test, feature = "dev-principal")))]
fn dev_principal(_parts: &Parts) -> Option<Uuid> {
    None
}

// --- Errors as pages -----------------------------------------------------------------------

/// A service `Problem`, shown as an admin page instead of problem+json, or the way to sign in.
#[derive(Debug)]
pub enum AdminError {
    Problem(Problem),
    /// Signed out: 303 here.
    SignIn(String),
}

impl From<Problem> for AdminError {
    fn from(p: Problem) -> Self {
        AdminError::Problem(p)
    }
}

impl From<sqlx::Error> for AdminError {
    fn from(e: sqlx::Error) -> Self {
        AdminError::Problem(Problem::from(e))
    }
}

impl From<serde_json::Error> for AdminError {
    fn from(e: serde_json::Error) -> Self {
        AdminError::Problem(Problem::from(e))
    }
}

impl From<askama::Error> for AdminError {
    fn from(e: askama::Error) -> Self {
        tracing::error!(error = %e, "admin: template failed");
        AdminError::Problem(Problem::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "render",
            "This page could not be drawn",
        ))
    }
}

#[derive(Template)]
#[template(path = "admin/content/error.html")]
struct ErrorPage<'a> {
    status: u16,
    title: &'a str,
    detail: &'a str,
}

impl IntoResponse for AdminError {
    fn into_response(self) -> Response {
        let p = match self {
            AdminError::Problem(p) => p,
            AdminError::SignIn(to) => return see_other(&to),
        };
        let detail = p
            .detail
            .clone()
            .or_else(|| p.errors.first().map(|e| e.message.clone()))
            .unwrap_or_default();
        let page = ErrorPage {
            status: p.status.as_u16(),
            title: &p.title,
            detail: &detail,
        };
        match crate::timing::render(&page) {
            Ok(html) => (p.status, Html(html)).into_response(),
            Err(_) => p.into_response(),
        }
    }
}

pub type AdminResult<T = Response> = Result<T, AdminError>;

/// An HTML page from a template, timed as `tpl`.
pub fn render_page<T: Template>(t: &T) -> AdminResult {
    Ok(Html(crate::timing::render(t)?).into_response())
}

/// A page with a status other than 200 (422 for a form with problems).
pub fn page_with<T: Template>(status: StatusCode, t: &T) -> AdminResult {
    Ok((status, Html(crate::timing::render(t)?)).into_response())
}

/// 303 to `to`.
pub fn see_other(to: &str) -> Response {
    Redirect::to(to).into_response()
}

// --- The shell -----------------------------------------------------------------------------

/// The install's site, for the band. TODO(sites): one site per install for now.
pub struct Site {
    pub name: String,
    /// `portalder.gov`
    pub host: String,
    pub origin: String,
}

pub async fn site(db: &sqlx::PgPool) -> AdminResult<Site> {
    let row: Option<(String, String)> = crate::timing::db(
        sqlx::query_as("SELECT name, origin FROM site ORDER BY created_at, id LIMIT 1")
            .fetch_optional(db),
    )
    .await?;
    let (name, origin) = row.ok_or_else(|| {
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
        .to_string();
    Ok(Site { name, host, origin })
}

/// The band, menu and crumbs for a Content page.
pub fn shell(site: &Site, me: &Editor, section: Section, page: &str) -> Shell {
    Shell::new(&site.name, &me.name)
        .site(&site.host, &site.origin)
        .at(section, page)
}

/// A Lucide icon name the kit has, or `fallback` (type icons are chosen by site builders).
pub fn icon_or(name: &str, fallback: &str) -> String {
    if baseline_ui::icon_body(name).is_some() {
        name.to_string()
    } else {
        fallback.to_string()
    }
}

// --- The stylesheet ------------------------------------------------------------------------

/// Styles for these screens that the kit doesn't have yet. Served with a content hash.
const CSS: &str = include_str!("content.css");

static CSS_NAME: LazyLock<String> = LazyLock::new(|| {
    let h = CSS.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("content.{:012x}.css", h >> 16)
});

/// The stylesheet's address, for templates.
pub fn css_href() -> String {
    format!("/admin/content/assets/{}", *CSS_NAME)
}

async fn css(Path(file): Path<String>) -> Response {
    let cache = if file == *CSS_NAME {
        baseline_ui::assets::CACHE_CONTROL
    } else if file == "content.css" {
        "no-cache"
    } else {
        return StatusCode::NOT_FOUND.into_response();
    };
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, cache),
        ],
        CSS,
    )
        .into_response()
}

// --- Routes --------------------------------------------------------------------------------

/// `baseline-loadtest id content 0`: the seeded, published `/about` page (two revisions).
const ITEM: (&str, &str) = ("id", "1d9dc733-42e5-82ce-b02b-28714b1d0889");
/// The text section of `id content 0` (`content_section` 1 in the seed).
const SECTION: (&str, &str) = ("section", "7e7be4bb-09eb-8d6d-b352-6dcd204e8e82");
/// `baseline-loadtest id redirect 0`: `/about-us` → `/about`.
const REDIRECT: (&str, &str) = ("redirect", "f1e1d608-fcf3-8d08-90cc-ae4f69518730");

const SCREEN: Route = Route {
    auth: Auth::Editor,
    ..Route::GET
};
const FORM: &str = "application/x-www-form-urlencoded";

/// A form post that changes the site: sent once by the route check, never by the load test.
const fn write(path: &'static str, params: &'static [(&'static str, &'static str)]) -> Route {
    Route {
        path,
        params,
        auth: Auth::Editor,
        body: Some(Body {
            content_type: FORM,
            data: "",
        }),
        load_test: false, // writes would change the reference site on every run
        ..Route::POST
    }
}

const T_LIST: &[&str] = &["crates/baseline/templates/admin/content/list.html"];
const T_NEW: &[&str] = &["crates/baseline/templates/admin/content/new.html"];
const T_NEW_TYPE: &[&str] = &["crates/baseline/templates/admin/content/new_type.html"];
const T_EDIT: &[&str] = &[
    "crates/baseline/templates/admin/content/edit.html",
    "crates/baseline/templates/admin/content/fields.html",
];
const T_SECTION: &[&str] = &[
    "crates/baseline/templates/admin/content/section.html",
    "crates/baseline/templates/admin/content/band.html",
    "crates/baseline/templates/admin/content/fields.html",
];
const T_SETTINGS: &[&str] = &[
    "crates/baseline/templates/admin/content/settings.html",
    "crates/baseline/templates/admin/content/band.html",
];
const T_REVISIONS: &[&str] = &["crates/baseline/templates/admin/content/revisions.html"];
const T_TRASH: &[&str] = &["crates/baseline/templates/admin/content/trash.html"];
const T_CHECKS: &[&str] = &["crates/baseline/templates/admin/content/checks.html"];

pub fn routes(r: Routes) -> Routes {
    let item = &[ITEM][..];
    r.add(
        Route {
            path: "/admin/content",
            templates: T_LIST,
            ..SCREEN
        },
        get(list::page),
    )
    .add(write("/admin/content/bulk", &[]), post(list::bulk))
    .add(
        Route {
            path: "/admin/content/new",
            templates: T_NEW,
            ..SCREEN
        },
        get(new::choose),
    )
    .add(
        Route {
            path: "/admin/content/new/{type}",
            params: &[("type", "page")],
            templates: T_NEW_TYPE,
            ..SCREEN
        },
        get(new::form),
    )
    .add(
        write("/admin/content/new/{type}", &[("type", "page")]),
        post(new::create),
    )
    .add(
        Route {
            path: "/admin/content/{id}",
            params: item,
            templates: T_EDIT,
            ..SCREEN
        },
        get(edit::page),
    )
    .add(write("/admin/content/{id}", item), post(edit::save))
    .add(
        Route {
            path: "/admin/content/{id}/sections/{section}",
            params: &[ITEM, SECTION],
            templates: T_SECTION,
            ..SCREEN
        },
        get(edit::section_page),
    )
    .add(
        write("/admin/content/{id}/sections/{section}", &[ITEM, SECTION]),
        post(edit::section_save),
    )
    .add(
        Route {
            path: "/admin/content/{id}/settings",
            params: item,
            templates: T_SETTINGS,
            ..SCREEN
        },
        get(settings::page),
    )
    .add(
        write("/admin/content/{id}/settings", item),
        post(settings::save),
    )
    .add(
        write(
            "/admin/content/{id}/redirects/{redirect}/remove",
            &[ITEM, REDIRECT],
        ),
        post(settings::remove_redirect),
    )
    .add(
        Route {
            path: "/admin/content/{id}/revisions",
            params: item,
            query: "from=1&to=2",
            templates: T_REVISIONS,
            ..SCREEN
        },
        get(revisions::page),
    )
    .add(
        write(
            "/admin/content/{id}/revisions/{n}/restore",
            &[ITEM, ("n", "1")],
        ),
        post(revisions::restore),
    )
    .add(
        Route {
            path: "/admin/content/trash",
            templates: T_TRASH,
            ..SCREEN
        },
        get(trash::page),
    )
    .add(
        write("/admin/content/trash/{id}/restore", item),
        post(trash::restore),
    )
    .add(
        write("/admin/content/trash/{id}/delete", item),
        post(trash::delete),
    )
    .add(
        Route {
            path: "/admin/reports/accessibility",
            templates: T_CHECKS,
            ..SCREEN
        },
        get(checks::report),
    )
    .add(
        write("/admin/reports/accessibility/run", &[]),
        post(checks::run),
    )
    .add(
        Route {
            path: "/admin/content/assets/{file}",
            params: &[("file", "content.css")],
            kind: Kind::Asset,
            ..Route::GET
        },
        get(css),
    )
}
