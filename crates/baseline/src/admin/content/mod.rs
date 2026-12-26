//! The Content admin screens, server-rendered with the admin kit and no JavaScript.
//!
//! | Screen | Route |
//! |---|---|
//! | C01 content list, C03 bulk actions, X04 confirm | `GET /admin/content`, `POST /admin/content/bulk` |
//! | C02 saved views and the phone filter sheet | `POST /admin/content/views`, `.../views/{id}`, `.../views/{id}/delete`, `POST /admin/content/filters` |
//! | C04 new content: choose a type | `GET /admin/content/new`, `GET, POST /admin/content/new/{type}` |
//! | C09 edit as a form, with C16 accessibility problems inline | `GET, POST /admin/content/{id}` |
//! | C07 section settings | `GET, POST /admin/content/{id}/sections/{section}` |
//! | C10 page settings | `GET, POST /admin/content/{id}/settings` |
//! | C12 revisions and compare, restore with X04 | `GET /admin/content/{id}/revisions`, `POST .../revisions/{n}/restore` |
//! | C14 review queue | `GET /admin/content/review-queue`, `POST .../review-queue/{id}/moves/{move}` |
//! | C15 trash, delete for good with X04 | `GET /admin/content/trash`, `POST .../trash/{id}/restore`, `.../delete` |
//! | C13 translate, side by side | `GET, POST /admin/content/{id}/translate/{lang}`, `.../request`, `.../suggestions/{sid}/accept`, `.../dismiss` |
//! | R04 accessibility checks | `GET /admin/reports/accessibility`, `POST .../run` |
//!
//! API-first: every screen reads and writes through the same service functions as the JSON API
//! (`content::items`, `content::types`, `content::redirects`), in-process. The only SQL of its
//! own is the accessibility check results (`checks`), which this module owns (migration 0300).
//!
//! Forms post back to the page and redirect (303) on success; a validation problem renders the
//! form again with the messages beside the fields (422). Confirmations (X04) are the page again
//! with a dialog over it, reached by a plain link or a GET form, so nothing needs a script.

pub(crate) mod checks;
mod edit;
/// In `crate::fmt`, so code the public edition keeps can use it.
pub(crate) use crate::fmt;
mod form;
mod list;
mod new;
mod review;
mod revisions;
mod settings;
mod translate;
mod trash;

#[cfg(test)]
mod live_status_tests;
#[cfg(test)]
mod review_tests;
#[cfg(test)]
pub(crate) mod site_tests;
#[cfg(test)]
mod tests;

pub use checks::{forget as forget_checks, record as record_checks};
pub(crate) use settings::time_choices;

use crate::AppState;
use crate::auth::CurrentPrincipal;
use crate::content::{Actor, Problem};
use crate::manifest::{Auth, Body, Route, Routes};
use askama::Template;
use axum::{
    extract::FromRequestParts,
    http::{StatusCode, request::Parts},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use baseline_ui::{Section, Shell};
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
    /// What the service layer checks permissions against.
    pub actor: Actor,
}

impl Editor {
    pub fn can(&self, permission: &str) -> bool {
        self.actor.can(permission)
    }

    /// The screen's own permission, checked before any work so a refusal is a whole X03 page.
    /// (The service layer checks again: that is the rule; this is the courtesy.)
    pub fn need(&self, permission: &str) -> Result<(), AdminError> {
        if self.can(permission) {
            Ok(())
        } else {
            Err(AdminError::Forbidden {
                user: self.name.clone(),
                permission: permission.to_string(),
                why: String::new(),
            })
        }
    }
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
                actor: Actor::from_principal(&p),
                name: p.name,
            });
        }
        if let Some(actor) = dev_principal(parts) {
            return Ok(Editor {
                id: actor.id,
                name: "Dev editor".into(),
                actor,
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

/// Dev and test builds only: content's placeholder headers, or a `baseline_principal` cookie
/// (every permission) for a browser.
#[cfg(any(test, feature = "dev-principal"))]
fn dev_principal(parts: &Parts) -> Option<Actor> {
    use axum::http::header;
    crate::content::actor::dev_actor(&parts.headers).or_else(|| {
        parts
            .headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(';'))
            .find_map(|c| c.trim().strip_prefix("baseline_principal="))
            .and_then(|v| Uuid::parse_str(v.trim()).ok())
            .map(Actor::system)
    })
}

#[cfg(not(any(test, feature = "dev-principal")))]
fn dev_principal(_parts: &Parts) -> Option<Actor> {
    None
}

// --- Errors as pages -----------------------------------------------------------------------

/// A service `Problem`, shown as an admin page instead of problem+json, or the way to sign in.
#[derive(Debug)]
pub enum AdminError {
    Problem(Problem),
    /// Signed out: 303 here.
    SignIn(String),
    /// Missing a permission: X03. `why` is the service's own reason when the permission alone
    /// does not say it ("This page was live when it went to the trash, so restoring it needs
    /// someone who can publish.").
    Forbidden {
        user: String,
        permission: String,
        why: String,
    },
}

impl From<Problem> for AdminError {
    fn from(p: Problem) -> Self {
        if p.status == StatusCode::FORBIDDEN {
            // From the service layer: the permission is named in the detail, after the reason
            // when it is about this page (`content::actor::forbidden_live`).
            let detail = p.detail.as_deref().unwrap_or("");
            let permission = detail
                .split_once("needs the ")
                .and_then(|(_, d)| d.split(' ').next())
                .unwrap_or("")
                .to_string();
            // The API names the permission in that sentence; a person reads who can.
            let why = match detail.split_once("needs the ") {
                Some((reason, _))
                    if detail.starts_with("This page ")
                        && permission == crate::permissions::CONTENT_PUBLISH =>
                {
                    format!("{reason}needs someone who can publish.")
                }
                _ => String::new(),
            };
            return AdminError::Forbidden {
                user: String::new(),
                permission,
                why,
            };
        }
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
            AdminError::Forbidden {
                user,
                permission,
                why,
            } => return no_permission(&user, &permission, why),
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

/// X03 No permission: what you can't do, and who can give you access.
#[derive(Template)]
#[template(path = "admin/content/no_permission.html")]
struct NoPermission {
    shell: Shell,
    what: &'static str,
    /// Why this page needs the permission; empty when `what` says it.
    why: String,
    permission: String,
}

fn no_permission(user: &str, permission: &str, why: String) -> Response {
    use crate::permissions as perm;
    let what = match permission {
        _ if !why.is_empty() => "do this",
        perm::CONTENT_VIEW => "see content",
        perm::CONTENT_EDIT => "change content",
        perm::CONTENT_REVIEW => "send content back from review",
        perm::CONTENT_PUBLISH => "publish, schedule or archive content",
        perm::CONTENT_DELETE => "delete content for good",
        perm::STRUCTURE_CHANGE => "change addresses and redirects",
        _ => "do this",
    };
    let site = SITE_NAME.read().map(|s| s.clone()).unwrap_or_default();
    let mut shell = Shell::new(
        if site.0.is_empty() {
            "Baseline"
        } else {
            site.0.as_str()
        },
        if user.is_empty() { "You" } else { user },
    )
    .at(Section::Content, "All content");
    if !site.1.is_empty() {
        shell = shell.site(&site.1, &site.2);
    }
    let page = NoPermission {
        shell,
        what,
        why,
        permission: permission.to_string(),
    };
    match crate::timing::render(&page) {
        Ok(html) => (StatusCode::FORBIDDEN, Html(html)).into_response(),
        Err(_) => crate::content::actor::forbidden(permission).into_response(),
    }
}

/// The site's name and address, kept from the last `site()` read for pages drawn without one.
static SITE_NAME: std::sync::RwLock<(String, String, String)> =
    std::sync::RwLock::new((String::new(), String::new(), String::new()));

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

// --- This site's items only ---------------------------------------------------------------

/// Another site's item looks exactly like a missing one.
fn not_here() -> Problem {
    Problem::not_found("Content item")
}

/// `items::get`, for an item on this request's site (`crate::sites`); another site's is 404.
pub async fn get_here(
    conn: &mut sqlx::PgConnection,
    actor: &Actor,
    id: Uuid,
) -> Result<crate::content::items::ItemView, Problem> {
    let item = crate::content::items::get(&mut *conn, actor, id).await?;
    if item.site_id != crate::sites::id(&mut *conn).await? {
        return Err(not_here());
    }
    Ok(item)
}

/// 404 unless item `id` is on this request's site: the screens that change an item by id
/// check before they call `content::items`.
pub async fn on_this_site(db: &sqlx::PgPool, id: Uuid) -> Result<(), Problem> {
    let here: bool = crate::timing::db(
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM content_item
                             WHERE id = $1 AND site_id = COALESCE($2::uuid, site_only()))",
        )
        .bind(id)
        .bind(crate::sites::current())
        .fetch_one(db),
    )
    .await?;
    if here { Ok(()) } else { Err(not_here()) }
}

/// 404 unless redirect `id` is on this request's site (`content::redirects` reads by id).
pub async fn redirect_on_this_site<'e>(
    db: impl sqlx::PgExecutor<'e>,
    id: Uuid,
) -> Result<(), Problem> {
    let here: bool = crate::timing::db(
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM redirect
                             WHERE id = $1 AND site_id = COALESCE($2::uuid, site_only()))",
        )
        .bind(id)
        .bind(crate::sites::current())
        .fetch_one(db),
    )
    .await?;
    if here {
        Ok(())
    } else {
        Err(Problem::not_found("Redirect"))
    }
}

/// The ones of `ids` on this request's site, in their order.
pub async fn only_here(db: &sqlx::PgPool, ids: &[Uuid]) -> Result<Vec<Uuid>, Problem> {
    let here: Vec<Uuid> = crate::timing::db(
        sqlx::query_scalar(
            "SELECT id FROM content_item
              WHERE id = ANY($1) AND site_id = COALESCE($2::uuid, site_only())",
        )
        .bind(ids)
        .bind(crate::sites::current())
        .fetch_all(db),
    )
    .await?;
    Ok(ids.iter().copied().filter(|i| here.contains(i)).collect())
}

// --- The shell -----------------------------------------------------------------------------

/// The request's site (`crate::sites`), for the band.
pub struct Site {
    pub name: String,
    /// `portalder.gov`
    pub host: String,
    pub origin: String,
    /// IANA name, e.g. `America/Toronto`; dates editors type are in this zone.
    pub time_zone: String,
}

pub async fn site(db: &sqlx::PgPool) -> AdminResult<Site> {
    let row: Option<(String, String, String)> = crate::timing::db(
        sqlx::query_as(
            "SELECT name, origin, time_zone FROM site WHERE id = COALESCE($1::uuid, site_only())",
        )
        .bind(crate::sites::current())
        .fetch_optional(db),
    )
    .await?;
    let (name, origin, time_zone) = row.ok_or_else(|| {
        Problem::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "not_installed",
            "Baseline is not installed yet",
        )
    })?;
    let host = crate::admin::gate::band_host(&origin);
    if SITE_NAME.read().is_ok_and(|r| r.0 != name)
        && let Ok(mut w) = SITE_NAME.write()
    {
        *w = (name.clone(), host.clone(), origin.clone());
    }
    Ok(Site {
        name,
        host,
        origin,
        time_zone,
    })
}

/// The band, menu and crumbs for a Content page.
pub fn shell(site: &Site, me: &Editor, section: Section, page: &str) -> Shell {
    crate::admin::gate::menu(
        Shell::new(&site.name, &me.name).site(&site.host, &site.origin),
        &|p| me.can(p),
    )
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

// --- Routes --------------------------------------------------------------------------------

/// `baseline-loadtest id content 0`: the seeded, published `/about` page (two revisions).
const ITEM: (&str, &str) = ("id", "1d9dc733-42e5-82ce-b02b-28714b1d0889");
/// The text section of `id content 0` (`content_section` 1 in the seed).
const SECTION: (&str, &str) = ("section", "7e7be4bb-09eb-8d6d-b352-6dcd204e8e82");
/// No saved view is in the reference seed: the route check gets the 404 page.
const VIEW: (&str, &str) = ("id", "01938a00-0000-7000-8000-0000000000c2");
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
const T_REVIEW: &[&str] = &["crates/baseline/templates/admin/content/review_queue.html"];
const T_TRASH: &[&str] = &["crates/baseline/templates/admin/content/trash.html"];
const T_CHECKS: &[&str] = &["crates/baseline/templates/admin/content/checks.html"];
const T_TRANSLATE: &[&str] = &["crates/baseline/templates/admin/content/translate.html"];
/// `id content 0` in Spanish: the reference seed translates `/about`.
const TRANSLATION: &[(&str, &str)] = &[ITEM, ("lang", "es")];
/// A move from the review queue, on `id content 0`: the built-in workflow's "Approve and
/// publish". That page is published, not in review, so the route check is sent back to the queue.
const REVIEW_MOVE: &[(&str, &str)] = &[ITEM, ("move", "01938a00-0000-7000-8000-0000000f0202")];
/// No translation suggestion is in the reference seed: the route check gets the 404 page.
const TRANSLATION_SUGGESTION: &[(&str, &str)] = &[
    ITEM,
    ("lang", "es"),
    ("sid", "01938a00-0000-7000-8000-0000000000c4"),
];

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
        write("/admin/content/filters", &[]),
        post(list::apply_sheet),
    )
    .add(write("/admin/content/views", &[]), post(list::save_view))
    .add(
        write("/admin/content/views/{id}", &[VIEW]),
        post(list::change_view),
    )
    .add(
        write("/admin/content/views/{id}/delete", &[VIEW]),
        post(list::delete_view),
    )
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
    // Static, like `new` and `trash`: the router takes it before `/admin/content/{id}`.
    .add(
        Route {
            path: "/admin/content/review-queue",
            templates: T_REVIEW,
            ..SCREEN
        },
        get(review::page),
    )
    .add(
        write("/admin/content/review-queue/{id}/moves/{move}", REVIEW_MOVE),
        post(review::decide),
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
            path: "/admin/content/{id}/translate",
            params: item,
            kind: crate::manifest::Kind::Redirect,
            expect_status: 303,
            ..SCREEN
        },
        get(translate::first),
    )
    .add(
        Route {
            path: "/admin/content/{id}/translate/{lang}",
            params: TRANSLATION,
            templates: T_TRANSLATE,
            ..SCREEN
        },
        get(translate::page),
    )
    .add(
        write("/admin/content/{id}/translate/{lang}", TRANSLATION),
        post(translate::save),
    )
    .add(
        write("/admin/content/{id}/translate/{lang}/request", TRANSLATION),
        post(translate::ask),
    )
    .add(
        Route {
            expect_status: 404,
            kind: crate::manifest::Kind::Html,
            ..write(
                "/admin/content/{id}/translate/{lang}/suggestions/{sid}/accept",
                TRANSLATION_SUGGESTION,
            )
        },
        post(translate::accept),
    )
    .add(
        Route {
            expect_status: 404,
            kind: crate::manifest::Kind::Html,
            ..write(
                "/admin/content/{id}/translate/{lang}/suggestions/{sid}/dismiss",
                TRANSLATION_SUGGESTION,
            )
        },
        post(translate::dismiss),
    )
}
