//! Shared by every admin module: the session gate, the same-origin check for
//! form posts, the page shell and the problem pages (G08).
//!
//! ```ignore
//! use crate::admin::gate::{self, SignedIn};
//!
//! async fn page(State(state): State<AppState>, SignedIn(me): SignedIn) -> Response {
//!     if let Err(res) = gate::require(&state, &me, permissions::SETTINGS_CHANGE, "Settings").await {
//!         return res; // the 403 page, naming who can give access
//!     }
//!     let shell = gate::shell(&state, &me).await.at(Section::Settings, "Email");
//!     gate::render(&MyPage { shell })
//! }
//! ```
//!
//! `SignedIn` sends a signed-out browser to `/sign-in?next=<this page>`; the
//! sign-in screens only follow a `next` that [`safe_next`] accepts.
use crate::AppState;
use crate::auth::{ApiError, CurrentPrincipal, permissions};
use askama::Template;
use axum::{
    extract::{FromRef, FromRequestParts, OptionalFromRequestParts},
    http::{HeaderMap, Method, StatusCode, Uri, header, request::Parts},
    response::{Html, IntoResponse, Response},
};
use baseline_ui::{Section, Shell};

/// Where a sign-in lands when no `next` is given.
pub const DEFAULT_NEXT: &str = "/admin";

/// `next` if it is a path on this site (`/admin/x?y`), else `None`.
/// Refuses `//host`, `/\host`, schemes, control characters and anything a
/// browser would resolve to another origin.
pub fn safe_next(s: &str) -> Option<String> {
    if !s.starts_with('/')
        || s.starts_with("//")
        || s.contains('\\')
        || s.chars().any(|c| c.is_control())
        || s.len() > 2000
    {
        return None;
    }
    let base = url::Url::parse("http://baseline.invalid/").ok()?;
    let joined = base.join(s).ok()?;
    (joined.host_str() == Some("baseline.invalid") && joined.scheme() == "http")
        .then(|| s.to_string())
}

/// [`safe_next`], or [`DEFAULT_NEXT`].
pub fn next_or_default(s: Option<&str>) -> String {
    s.and_then(safe_next)
        .unwrap_or_else(|| DEFAULT_NEXT.to_string())
}

/// Percent-encode a query value.
pub fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// `303 See Other` to `location`.
pub fn see_other(location: &str) -> Response {
    (StatusCode::SEE_OTHER, [(header::LOCATION, location)]).into_response()
}

/// `/sign-in?next=<next>`.
pub fn sign_in_url(next: &str) -> String {
    match safe_next(next) {
        Some(n) if n != DEFAULT_NEXT => format!("/sign-in?next={}", enc(&n)),
        _ => "/sign-in".to_string(),
    }
}

/// The signed-in person or agent. As an extractor it redirects a signed-out
/// browser to `/sign-in?next=<this page>` (for a GET; other methods come back
/// to the admin home).
pub struct SignedIn(pub CurrentPrincipal);

fn redirect_to_sign_in(method: &Method, uri: &Uri) -> Response {
    let here = uri
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or(DEFAULT_NEXT);
    let next = if method == Method::GET {
        here
    } else {
        DEFAULT_NEXT
    };
    see_other(&sign_in_url(next))
}

impl<S> FromRequestParts<S> for SignedIn
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Response> {
        match <CurrentPrincipal as OptionalFromRequestParts<S>>::from_request_parts(parts, state)
            .await
        {
            Ok(Some(p)) => Ok(SignedIn(p)),
            Ok(None) => Err(redirect_to_sign_in(&parts.method, &parts.uri)),
            Err(e) => Err(internal(e.message)),
        }
    }
}

/// Refuse a form post that a browser says came from another site. The JSON
/// API leans on `application/json` for this; HTML forms cannot, so every
/// form handler calls this first. Requests without `Origin` or
/// `Sec-Fetch-Site` (scripts, the load test) are let through: the session
/// cookie is `SameSite=Lax`, so a cross-site form never carries it anyway.
pub fn same_origin(headers: &HeaderMap, state: &AppState) -> Result<(), Response> {
    let cross = |reason: &str| {
        tracing::info!(reason, "cross-site form post refused");
        problem(
            StatusCode::FORBIDDEN,
            Problem {
                icon: "lock",
                title: "This form came from another site".into(),
                body: "Baseline only accepts forms sent from its own pages. Go back, reload the page and try again.".into(),
                code: "Error 403".into(),
                ..Problem::default()
            },
        )
    };
    if let Some(site) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok())
        && site == "cross-site"
    {
        return Err(cross("sec-fetch-site"));
    }
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let ours = state.auth.config.origin.origin().ascii_serialization();
        // Each site answers at its own address (`crate::sites`): a form from the address this
        // request came to is ours too.
        let here = crate::sites::host_of(headers);
        let same_host = url::Url::parse(origin).ok().is_some_and(|u| {
            let h = match (u.host_str(), u.port()) {
                (Some(h), Some(p)) => format!("{h}:{p}"),
                (Some(h), None) => h.to_owned(),
                _ => return false,
            };
            here.as_deref() == Some(h.as_str())
        });
        if origin != "null" && origin != ours && !same_host {
            return Err(cross("origin"));
        }
    }
    Ok(())
}

// ---- Site and shell ---------------------------------------------------------

/// The site's name and public address, for the band and the sign-in screens.
pub struct Site {
    pub name: String,
    /// `portalder.gov`.
    pub host: String,
    /// `https://portalder.gov`.
    pub origin: String,
}

/// The install's site, or the configured name and origin before install.
pub async fn site(state: &AppState) -> Site {
    let row: Option<(String, String)> = crate::timing::db(
        sqlx::query_as("SELECT name, origin FROM site WHERE id = COALESCE($1::uuid, site_only())")
            .bind(crate::sites::current())
            .fetch_optional(&state.db),
    )
    .await
    .ok()
    .flatten();
    let (name, origin) = row.unwrap_or_else(|| {
        (
            state.auth.config.site_name.clone(),
            state.auth.config.base(),
        )
    });
    let host = band_host(&origin);
    Site { name, host, origin }
}

/// The public site's address as the band shows it, the same on every screen: the host, with
/// the port when the address has one (`portalder.gov`, `localhost:8090`).
pub fn band_host(origin: &str) -> String {
    match url::Url::parse(origin) {
        Ok(u) => match (u.host_str(), u.port()) {
            (Some(h), Some(p)) => format!("{h}:{p}"),
            (Some(h), None) => h.to_owned(),
            _ => origin.to_owned(),
        },
        Err(_) => origin.trim_end_matches('/').to_owned(),
    }
}

/// The admin shell (band, menu, crumbs) for `me`. Set the section with `.at(…)`.
pub async fn shell(state: &AppState, me: &CurrentPrincipal) -> Shell {
    // The site's name and address, and whether `me` administers the install: one round trip.
    let row: Option<(Option<String>, Option<String>, bool)> = crate::timing::db(
        sqlx::query_as(
            "SELECT s.name, s.origin,
                    EXISTS (SELECT 1 FROM person WHERE id = $2 AND install_admin AND status = 'active')
               FROM (SELECT 1) one
               LEFT JOIN site s ON s.id = COALESCE($1::uuid, site_only())",
        )
        .bind(crate::sites::current())
        .bind(me.id)
        .fetch_optional(&state.db),
    )
    .await
    .ok()
    .flatten();
    let (name, origin, install_admin) = match row {
        Some((Some(n), Some(o), a)) => (n, o, a),
        Some((_, _, a)) => (
            state.auth.config.site_name.clone(),
            state.auth.config.base(),
            a,
        ),
        None => (
            state.auth.config.site_name.clone(),
            state.auth.config.base(),
            false,
        ),
    };
    let host = band_host(&origin);
    // H05: the switcher, only when this person can reach more than one site.
    let (sites, add) = crate::sites::admin::shell_sites(state, me, install_admin).await;
    let shell = Shell::new(name, me.name.clone())
        .site(host, origin)
        .sites(sites, add)
        // Settings › Sites: install administrators only, on every install.
        .sites_page(install_admin && me.can(permissions::SETTINGS_CHANGE));
    menu(shell, &|p| me.can(p))
}

/// Who may open Extend (E01–E04). Its handlers and the menu both ask this.
pub const EXTEND: &str = permissions::SETTINGS_CHANGE;

/// The permissions that open a built-in menu page: any one will do; none, anyone signed in.
/// Each is the check that page's handler makes, by the same constant; `tests/admin_menu.rs`
/// opens every page with each permission alone, so a handler and its entry here can't drift.
pub fn page_permissions(section: Section, page: &str) -> &'static [&'static str] {
    use crate::auth::permissions as p;
    match (section, page) {
        (Section::Content, "Import") => &[p::SETTINGS_CHANGE],
        (Section::Content, _) => &[p::CONTENT_VIEW],
        (Section::Media, _) => &[p::MEDIA_VIEW],
        (Section::Structure, "Alert bar") => &[p::CONTENT_PUBLISH],
        (Section::Structure, "Forms") => &[p::FORMS_CHANGE, p::FORMS_SUBMISSIONS_VIEW],
        (Section::Structure, _) => &[p::STRUCTURE_CHANGE],
        (Section::People, "Role mapping") => &[p::SETTINGS_CHANGE],
        (Section::People, "Waiting for approval") => &[p::AGENTS_REVIEW],
        (Section::People, "Audit log") => &[p::AUDIT_VIEW],
        (Section::People, _) => &[p::PEOPLE_VIEW],
        (Section::Reports, "Accessibility") => &[p::CONTENT_VIEW],
        (Section::Reports, "Agent activity") => &[p::AGENTS_REVIEW],
        (Section::Reports, _) => &[p::REPORTS_VIEW],
        (Section::Extend, _) => &[EXTEND],
        (Section::Settings, _) => &[p::SETTINGS_CHANGE],
    }
}

/// Whether someone whose permissions `can` answers may open a built-in menu page.
pub fn may_open(section: Section, page: &str, can: &dyn Fn(&str) -> bool) -> bool {
    let need = page_permissions(section, page);
    need.is_empty() || need.iter().any(|q| can(q))
}

/// The menu for someone whose permissions `can` answers: the built-in pages they can open, and
/// the pages extensions add that they may see (E05-menu, each gated on its page's permission).
pub fn menu(shell: Shell, can: &dyn Fn(&str) -> bool) -> Shell {
    shell
        .only(|s, p| may_open(s, p, can))
        .ext_pages(crate::extensions::pages::menu_for(can))
}

// ---- Rendering ----------------------------------------------------------------

/// Render a page (timed as `tpl`); a template error becomes the 500 page.
pub fn render<T: Template>(t: &T) -> Response {
    render_status(StatusCode::OK, t)
}

pub fn render_status<T: Template>(status: StatusCode, t: &T) -> Response {
    match crate::timing::render(t) {
        Ok(html) => (status, Html(html)).into_response(),
        Err(e) => internal(e),
    }
}

// ---- Problem pages (G08) ------------------------------------------------------

#[derive(Default)]
pub struct Problem {
    /// Lucide icon beside the title.
    pub icon: &'static str,
    pub title: String,
    pub body: String,
    /// "Error 404", "Offline".
    pub code: String,
    pub action_label: String,
    pub action_href: String,
    pub action_icon: &'static str,
    /// The 500 page's reference code.
    pub reference: String,
    /// "Try again" reloads this address (a GET form, so it works without script).
    pub retry: bool,
}

#[derive(Template)]
#[template(path = "admin/account/problem.html")]
struct ProblemPage<'a> {
    p: &'a Problem,
}

/// A problem page with `status`. Never fails: a broken template falls back to text.
pub fn problem(status: StatusCode, p: Problem) -> Response {
    match crate::timing::render(&ProblemPage { p: &p }) {
        Ok(html) => (status, Html(html)).into_response(),
        Err(_) => (status, format!("{}. {}", p.title, p.body)).into_response(),
    }
}

/// 404: "We cannot find that page".
pub fn not_found() -> Response {
    problem(
        StatusCode::NOT_FOUND,
        Problem {
            icon: "search-x",
            title: "We cannot find that page".into(),
            body: "It may have been moved or deleted. Check the address, or search from the top of any page.".into(),
            code: "Error 404".into(),
            action_label: "Search the site".into(),
            action_href: "/admin/search".into(),
            action_icon: "search",
            ..Problem::default()
        },
    )
}

/// 500: "Something broke on our side", with a reference code that is also logged.
pub fn internal(err: impl std::fmt::Display) -> Response {
    let r: u64 = rand::random();
    let h = format!("{r:016x}");
    let reference = format!("bl-{}-{}-{}", &h[0..4], &h[4..8], &h[8..12]);
    tracing::error!(error = %err, reference, "admin page failed");
    problem(
        StatusCode::INTERNAL_SERVER_ERROR,
        Problem {
            icon: "triangle-alert",
            title: "Something broke on our side".into(),
            body: "Your work is safe. Try again in a minute. If it keeps happening, send this reference code to your administrator.".into(),
            code: "Error 500".into(),
            reference: format!("ref {reference}"),
            ..Problem::default()
        },
    )
}

/// The offline page: shown by the browser when the admin cannot be reached.
pub fn offline() -> Response {
    problem(
        StatusCode::OK,
        Problem {
            icon: "wifi-off",
            title: "You are offline".into(),
            body: "Drafts are kept on this device and will save when you reconnect. You can keep editing.".into(),
            code: "Offline".into(),
            action_label: "Try again".into(),
            action_icon: "refresh-cw",
            retry: true,
            ..Problem::default()
        },
    )
}

pub(crate) fn article(word: &str) -> &'static str {
    match word.chars().next().map(|c| c.to_ascii_lowercase()) {
        Some('a' | 'e' | 'i' | 'o' | 'u') => "an",
        _ => "a",
    }
}

/// The 403 page for `area` ("Settings"), naming who can give access: the
/// people whose role on this site can change roles (X03's "who can").
pub async fn forbidden(state: &AppState, me: &CurrentPrincipal, area: &str) -> Response {
    let who: Vec<(String, String)> = crate::timing::db(
        sqlx::query_as(
            "SELECT pe.name, r.name FROM person pe
               JOIN principal_role pr ON pr.principal_id = pe.id
                    AND pr.site_id IS NOT DISTINCT FROM COALESCE($3::uuid, site_only())
               JOIN role r ON r.id = pr.role_id
              WHERE pe.status = 'active' AND pe.id <> $1 AND pe.name <> ''
                AND pe.email NOT LIKE '%.invalid'
                AND ($2 = ANY (r.permissions) OR '*' = ANY (r.permissions) OR 'people.*' = ANY (r.permissions))
              ORDER BY ('*' = ANY (r.permissions)) DESC, pe.last_sign_in_at DESC NULLS LAST, pe.name
              LIMIT 2",
        )
        .bind(me.id)
        .bind(permissions::PEOPLE_MANAGE)
        .bind(crate::sites::current())
        .fetch_all(&state.db),
    )
    .await
    .unwrap_or_default();
    let body = match who.as_slice() {
        [] => format!(
            "Your role does not include {area}. Ask a site administrator to give you access."
        ),
        [(name, role)] => format!(
            "Only {} {role} can give you access to {area}. Ask {name}, or reply to your invitation email.",
            article(role)
        ),
        [(a, role), (b, _), ..] => format!(
            "Only {} {role} can give you access to {area}. Ask {a} or {b}, or reply to your invitation email.",
            article(role)
        ),
    };
    problem(
        StatusCode::FORBIDDEN,
        Problem {
            icon: "lock",
            title: "You do not have access".into(),
            body,
            code: "Error 403".into(),
            action_label: "Go to Content".into(),
            action_href: "/admin/content".into(),
            ..Problem::default()
        },
    )
}

/// `Err(the 403 page)` unless `me` has `permission`.
pub async fn require(
    state: &AppState,
    me: &CurrentPrincipal,
    permission: &str,
    area: &str,
) -> Result<(), Response> {
    if me.can(permission) {
        Ok(())
    } else {
        Err(forbidden(state, me, area).await)
    }
}

/// `Err(the 403 page)` unless `me` may change what every site shares (role definitions,
/// people's accounts, sign-in, email, image sizes, privacy): anyone on a one-site install, an
/// install administrator once there are several (`crate::sites::may_change_shared`).
pub async fn require_shared(
    state: &AppState,
    me: &CurrentPrincipal,
    area: &str,
) -> Result<(), Response> {
    match crate::sites::may_change_shared(&state.db, me.id).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(shared_forbidden(state, me, area).await),
        Err(e) => Err(internal(e)),
    }
}

/// The 403 page for something every site shares, naming install administrators to ask.
pub async fn shared_forbidden(state: &AppState, me: &CurrentPrincipal, area: &str) -> Response {
    let who: Vec<String> = crate::timing::db(
        sqlx::query_scalar(
            "SELECT pe.name FROM person pe
              WHERE pe.install_admin AND pe.status = 'active' AND pe.id <> $1 AND pe.name <> ''
                AND pe.email NOT LIKE '%.invalid'
              ORDER BY pe.last_sign_in_at DESC NULLS LAST, pe.name
              LIMIT 2",
        )
        .bind(me.id)
        .fetch_all(&state.db),
    )
    .await
    .unwrap_or_default();
    let ask = match who.as_slice() {
        [] => "Ask an install administrator.".to_owned(),
        [a] => format!("Ask {a}."),
        [a, b, ..] => format!("Ask {a} or {b}."),
    };
    problem(
        StatusCode::FORBIDDEN,
        Problem {
            icon: "lock",
            title: "You do not have access".into(),
            body: format!(
                "{area} is shared by every site on this install. Only an install administrator can change it. {ask}"
            ),
            code: "Error 403".into(),
            action_label: "Go to Content".into(),
            action_href: "/admin/content".into(),
            ..Problem::default()
        },
    )
}

/// An API error on an HTML screen: 401 goes to sign-in, 404 and 5xx get their
/// problem pages, anything else is the caller's to show as a form message.
pub fn api_problem(e: ApiError) -> Response {
    match e.status.as_u16() {
        401 => see_other("/sign-in"),
        404 => not_found(),
        // 503 is "not now, and here is why" (no registry set up, mail not sent): its message
        // is for the person, so it gets the problem page below, not "Something broke".
        500..=502 | 504..=599 => internal(format!("{}: {}", e.code, e.message)),
        _ => problem(
            e.status,
            Problem {
                icon: "triangle-alert",
                title: "That did not work".into(),
                body: e.message,
                code: format!("Error {}", e.status.as_u16()),
                ..Problem::default()
            },
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_must_stay_on_this_site() {
        assert_eq!(safe_next("/admin/x?y=1").as_deref(), Some("/admin/x?y=1"));
        assert_eq!(safe_next("/"), Some("/".into()));
        for bad in [
            "//evil.example/",
            "/\\evil.example",
            "https://evil.example/",
            "javascript:alert(1)",
            "admin",
            "/\t/evil.example",
            "",
        ] {
            assert_ne!(safe_next(bad).as_deref(), Some(bad), "{bad:?}");
        }
        assert_eq!(next_or_default(Some("//x")), DEFAULT_NEXT);
        assert_eq!(
            sign_in_url("/admin/account"),
            "/sign-in?next=%2Fadmin%2Faccount"
        );
        assert_eq!(sign_in_url("https://x"), "/sign-in");
    }

    /// QA's cases for `?next=` on sign-in: a path here is followed, anything else is /admin.
    #[test]
    fn next_accepts_only_paths_on_this_site() {
        assert_eq!(next_or_default(Some("/admin/x")), "/admin/x");
        // Encoded slashes stay one path on this site: no browser reads them as `//host`.
        assert_eq!(next_or_default(Some("/%2F%2Fevil")), "/%2F%2Fevil");
        for bad in [
            "//evil.com",
            "/\\evil.com",
            "https://evil.com",
            "",
            "/admin\n/x",
            "/admin\r\nSet-Cookie: x=1",
        ] {
            assert_eq!(safe_next(bad), None, "{bad:?}");
            assert_eq!(next_or_default(Some(bad)), DEFAULT_NEXT, "{bad:?}");
        }
        assert_eq!(next_or_default(None), DEFAULT_NEXT);
    }

    #[test]
    fn articles() {
        assert_eq!(article("Administrator"), "an");
        assert_eq!(article("Site administrator"), "a");
    }
}
