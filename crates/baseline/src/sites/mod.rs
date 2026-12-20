//! More than one site per install (H05). Every request is for one site, chosen by its `Host`.
//!
//! [`middleware`] (outermost, in `routes::router`) looks the host up in `site_domain` and runs
//! the rest of the request inside that site's scope. Everything that reads or writes a site's
//! rows asks [`current`] (or [`id`], which also covers work outside a request):
//!
//! ```ignore
//! let site = sites::id(&mut *tx).await?;            // the request's site
//! sqlx::query("SELECT … FROM menu WHERE site_id = $1 AND id = $2").bind(site).bind(id)
//! ```
//!
//! - A host no site claims, when the install has exactly one site, is that site: single-site
//!   installs answer on any address, as they always have.
//! - With two or more sites, an unknown host has no site. Pages that need one answer 404.
//! - In SQL, `COALESCE($n, site_only())` bound to [`current`] is "this site": the request's, or
//!   outside any scope the only one (NULL before install, matching rows made before install).
//! - Background work (jobs, the scheduler, nightly checks) runs in [`scope`] for the site it is
//!   about. Outside any scope, [`id`] answers the only site, or refuses when there are several,
//!   so nothing falls through to the wrong site.
#[cfg(feature = "manage")]
pub mod admin;
#[cfg(feature = "manage")]
pub mod api;
#[cfg(feature = "manage")]
pub mod handoff;
#[cfg(feature = "manage")]
pub mod manage;

use axum::{
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::Response,
};
use sqlx::PgExecutor;
use std::future::Future;
use uuid::Uuid;

use crate::AppState;

/// The nil site: the install's own rows in tables keyed by site (server timings).
pub const INSTALL: Uuid = Uuid::nil();

#[derive(Clone, Debug)]
struct Here {
    /// `None` in a request: no site answers at this host.
    site: Option<Uuid>,
    /// Whether the install runs more than one site, when the request already found out.
    several: Option<bool>,
}

tokio::task_local! {
    static HERE: Here;
}

/// The site this request (or [`scope`]) is for. `None` outside any scope, or in a request whose
/// host no site claims.
/// The address the public edition serves at (`BASELINE_ORIGIN`), set once at its start.
static PUBLIC_ORIGIN: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Makes every absolute address the pages, sitemap and feed draw start with `origin` instead of
/// the stored site's (the management side's address, in a public copy). Once per process;
/// `false` when already set. The manage build never calls it.
pub fn set_public_origin(origin: &str) -> bool {
    PUBLIC_ORIGIN
        .set(origin.trim_end_matches('/').to_owned())
        .is_ok()
}

/// The origin to draw addresses with: `stored` (the site's), unless [`set_public_origin`] said
/// otherwise.
pub fn shown_origin(stored: String) -> String {
    match PUBLIC_ORIGIN.get() {
        Some(o) => o.clone(),
        None => stored,
    }
}

pub fn current() -> Option<Uuid> {
    HERE.try_with(|h| h.site).ok().flatten()
}

/// Whether this runs inside a request or [`scope`].
pub fn scoped() -> bool {
    HERE.try_with(|_| ()).is_ok()
}

/// Runs `f` for `site`: what background work does for each site it touches.
pub async fn scope<F: Future>(site: Uuid, f: F) -> F::Output {
    HERE.scope(
        Here {
            site: Some(site),
            several: None,
        },
        f,
    )
    .await
}

/// Runs `f` with no site: a request whose host no site claims.
pub async fn scope_none<F: Future>(f: F) -> F::Output {
    HERE.scope(
        Here {
            site: None,
            several: Some(true),
        },
        f,
    )
    .await
}

/// Why there is no site to work on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoSite {
    /// No site exists yet.
    NotInstalled,
    /// This host is not one of the install's sites (several sites, none at this address).
    UnknownHost,
    /// Background work outside any [`scope`] on an install with several sites.
    Unscoped,
}

impl NoSite {
    pub fn status(self) -> StatusCode {
        match self {
            NoSite::NotInstalled => StatusCode::SERVICE_UNAVAILABLE,
            NoSite::UnknownHost => StatusCode::NOT_FOUND,
            NoSite::Unscoped => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
    pub fn code(self) -> &'static str {
        match self {
            NoSite::NotInstalled => "not_installed",
            NoSite::UnknownHost => "no_site",
            NoSite::Unscoped => "no_site_scope",
        }
    }
    pub fn message(self) -> &'static str {
        match self {
            NoSite::NotInstalled => "Baseline is not installed yet",
            NoSite::UnknownHost => "No site answers at this address",
            NoSite::Unscoped => "This work is not tied to a site",
        }
    }
}

impl std::fmt::Display for NoSite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for NoSite {}

impl From<NoSite> for crate::content::error::Problem {
    fn from(e: NoSite) -> Self {
        crate::content::error::Problem::new(e.status(), e.code(), e.message())
    }
}

#[cfg(feature = "manage")]
impl From<NoSite> for crate::auth::ApiError {
    fn from(e: NoSite) -> Self {
        crate::auth::ApiError::new(e.status(), e.code(), e.message())
    }
}

/// The site to work on: the request's (or [`scope`]'s); outside any scope, the only site.
pub async fn id<'e>(db: impl PgExecutor<'e>) -> Result<Uuid, IdError> {
    if let Ok(here) = HERE.try_with(|h| h.site) {
        return match here {
            Some(s) => Ok(s),
            None => Err(IdError::NoSite(NoSite::UnknownHost)),
        };
    }
    let (count, only): (i64, Option<Uuid>) = crate::timing::db(
        sqlx::query_as("SELECT count(*), (array_agg(id))[1] FROM site").fetch_one(db),
    )
    .await?;
    match (count, only) {
        (1, Some(s)) => Ok(s),
        (0, _) => Err(IdError::NoSite(NoSite::NotInstalled)),
        _ => Err(IdError::NoSite(NoSite::Unscoped)),
    }
}

/// [`id`]'s error: no site, or the database.
#[derive(Debug)]
pub enum IdError {
    NoSite(NoSite),
    Db(sqlx::Error),
}

impl From<sqlx::Error> for IdError {
    fn from(e: sqlx::Error) -> Self {
        IdError::Db(e)
    }
}

impl std::fmt::Display for IdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IdError::NoSite(n) => n.fmt(f),
            IdError::Db(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for IdError {}

impl From<IdError> for crate::content::error::Problem {
    fn from(e: IdError) -> Self {
        match e {
            IdError::NoSite(n) => n.into(),
            IdError::Db(e) => e.into(),
        }
    }
}

#[cfg(feature = "manage")]
impl From<IdError> for crate::auth::ApiError {
    fn from(e: IdError) -> Self {
        match e {
            IdError::NoSite(n) => n.into(),
            IdError::Db(e) => e.into(),
        }
    }
}

/// Whether the install runs more than one site. What every site shares (role definitions,
/// section types, sign-in, email, image sizes, privacy, people's accounts) is then the install
/// administrators' to change; with one site, nothing changes from v1.
pub async fn several<'e>(db: impl PgExecutor<'e>) -> sqlx::Result<bool> {
    // The request's lookup already counted (`middleware`): no second query.
    if let Ok(Some(known)) = HERE.try_with(|h| h.several) {
        return Ok(known);
    }
    crate::timing::db(
        sqlx::query_scalar("SELECT count(*) > 1 FROM (SELECT 1 FROM site LIMIT 2) s").fetch_one(db),
    )
    .await
}

/// Whether `principal` is an install administrator (`person.install_admin`).
pub async fn is_install_admin<'e>(db: impl PgExecutor<'e>, principal: Uuid) -> sqlx::Result<bool> {
    crate::timing::db(
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM person WHERE id = $1 AND install_admin AND status = 'active')",
        )
        .bind(principal)
        .fetch_one(db),
    )
    .await
}

/// Whether `principal` may change what every site shares: anyone the page already lets in
/// on a one-site install; with several sites, install administrators only.
pub async fn may_change_shared(db: &sqlx::PgPool, principal: Uuid) -> sqlx::Result<bool> {
    Ok(!several(db).await? || is_install_admin(db, principal).await?)
}

#[cfg(feature = "manage")]
/// The refusal for [`may_change_shared`], as API JSON.
pub fn shared_forbidden() -> crate::auth::ApiError {
    crate::auth::ApiError::forbidden(
        "install_admin_only",
        "This is shared by every site. Only an install administrator can change it.",
    )
}

/// The request's host as `site_domain` keeps it: lowercase, with the port, no trailing dot.
pub fn host_of(headers: &HeaderMap) -> Option<String> {
    let h = headers.get(header::HOST)?.to_str().ok()?.trim();
    if h.is_empty() || h.len() > 260 {
        return None;
    }
    let h = h.to_ascii_lowercase();
    let h = match h.rsplit_once(':') {
        Some((name, port)) if port.chars().all(|c| c.is_ascii_digit()) => {
            format!("{}:{port}", name.trim_end_matches('.'))
        }
        _ => h.trim_end_matches('.').to_owned(),
    };
    Some(h)
}

/// What a host resolves to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolved {
    Site(Uuid),
    /// Several sites, none at this host.
    Unknown,
    /// No site yet.
    NotInstalled,
}

/// The site at `host`: its domain, else the only site.
pub async fn resolve<'e>(db: impl PgExecutor<'e>, host: Option<&str>) -> sqlx::Result<Resolved> {
    Ok(lookup(db, host).await?.0)
}

/// [`resolve`], and whether the install runs more than one site.
async fn lookup<'e>(db: impl PgExecutor<'e>, host: Option<&str>) -> sqlx::Result<(Resolved, bool)> {
    let bare = host.map(|h| match h.rsplit_once(':') {
        Some((name, _)) => name,
        None => h,
    });
    let (by_host, only, any): (Option<Uuid>, Option<Uuid>, bool) = crate::timing::db(
        sqlx::query_as(
            "SELECT (SELECT site_id FROM site_domain WHERE host IN ($1, $2)
                      ORDER BY host = $1 DESC LIMIT 1),
                    site_only(),
                    EXISTS (SELECT 1 FROM site)",
        )
        .bind(host)
        .bind(bare)
        .fetch_one(db),
    )
    .await?;
    let resolved = match (by_host.or(only), any) {
        (Some(s), _) => Resolved::Site(s),
        (None, true) => Resolved::Unknown,
        (None, false) => Resolved::NotInstalled,
    };
    Ok((resolved, any && only.is_none()))
}

/// Why a site could not be made.
#[derive(Debug)]
pub enum CreateError {
    /// Another site already answers at this host.
    HostTaken(String),
    /// The address is not `http(s)://host[:port]`.
    BadAddress,
    Db(sqlx::Error),
}

impl From<sqlx::Error> for CreateError {
    fn from(e: sqlx::Error) -> Self {
        CreateError::Db(e)
    }
}

/// `https://Parks.PortAlder.gov/` → (`https://parks.portalder.gov`, `parks.portalder.gov`).
pub fn origin_and_host(address: &str) -> Option<(String, String)> {
    let u = url::Url::parse(address.trim()).ok()?;
    if !matches!(u.scheme(), "https" | "http") || u.host_str().is_none() {
        return None;
    }
    let origin = u.origin().ascii_serialization();
    let host = match (u.host_str(), u.port()) {
        (Some(h), Some(p)) => format!("{h}:{p}"),
        (Some(h), None) => h.to_owned(),
        _ => return None,
    };
    Some((origin, host.to_ascii_lowercase()))
}

/// Makes a site at `address`, starting with copies of `copy_from`'s workflows, content types
/// and their allowed sections (migration 0880, `site_copy_structure`). In one transaction.
pub async fn create(
    db: &sqlx::PgPool,
    name: &str,
    address: &str,
    time_zone: &str,
    copy_from: Uuid,
) -> Result<Uuid, CreateError> {
    let (origin, host) = origin_and_host(address).ok_or(CreateError::BadAddress)?;
    let mut tx = crate::timing::db(db.begin()).await?;
    let taken: bool = crate::timing::db(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM site_domain WHERE host = $1)")
            .bind(&host)
            .fetch_one(&mut *tx),
    )
    .await?;
    if taken {
        return Err(CreateError::HostTaken(host));
    }
    let id = Uuid::now_v7();
    crate::timing::db(
        sqlx::query("INSERT INTO site (id, name, origin, time_zone) VALUES ($1, $2, $3, $4)")
            .bind(id)
            .bind(name.trim())
            .bind(&origin)
            .bind(time_zone)
            .execute(&mut *tx),
    )
    .await?;
    crate::timing::db(
        sqlx::query("SELECT site_copy_structure($1, $2)")
            .bind(copy_from)
            .bind(id)
            .execute(&mut *tx),
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    Ok(id)
}

/// Paths that never touch a site's rows, so they skip the lookup. A site's stylesheet and
/// fonts are found by their hash alone (`crate::theme::stylesheet`), on any host.
fn site_free(path: &str) -> bool {
    path == "/healthz"
        || path.starts_with("/assets/")
        || path.starts_with("/_kit/")
        || path.starts_with(crate::theme::stylesheet::PREFIX)
}

/// Middleware (outermost): runs the request in the scope of the site at its host.
pub async fn middleware(State(app): State<AppState>, req: Request, next: Next) -> Response {
    if site_free(req.uri().path()) {
        return next.run(req).await;
    }
    let host = host_of(req.headers());
    match lookup(&app.db, host.as_deref()).await {
        Ok((Resolved::Site(site), several)) => {
            HERE.scope(
                Here {
                    site: Some(site),
                    several: Some(several),
                },
                next.run(req),
            )
            .await
        }
        // No site here: pages that need one answer 404.
        Ok((Resolved::Unknown, _)) => scope_none(next.run(req)).await,
        // Before install: as before, pages that need a site say Baseline is not installed.
        Ok((Resolved::NotInstalled, _)) => next.run(req).await,
        Err(e) => {
            tracing::error!(error = %e, "site lookup failed");
            #[cfg(feature = "manage")]
            {
                crate::admin::gate::internal(e)
            }
            #[cfg(not(feature = "manage"))]
            {
                crate::public::internal(e)
            }
        }
    }
}

#[cfg(all(test, feature = "manage"))]
mod h05_tests;
#[cfg(all(test, feature = "manage"))]
pub(crate) mod tests;
