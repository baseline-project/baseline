//! The public edition (`baseline-public`, docs/public-edition.md): what only it has.
//!
//! Compiled only without the `manage` feature. The management side (the `baseline` binary)
//! stays on its own network; this serves the published site from a copy of its database, and
//! cannot change it:
//!
//! - **Routes** ([`register`]): the public pages (`/`, `/{*path}`, which also answer
//!   redirects, calendar files (`content::ics`) and the not-found page), the sitemap and RSS feed, media files, the site's stylesheet and fonts, the site
//!   search, health, the read-only content API ([`api`]) and the read-only MCP endpoint
//!   ([`mcp`]). GET and HEAD only, except `POST /mcp` (JSON-RPC needs a body). Anything else
//!   answers 404 or 405.
//! - **No sessions and no cookies.** Nothing here looks one up or sets one; [`no_cookies`]
//!   drops a `Set-Cookie` should one ever appear. The security headers stay (`routes::guard`).
//! - **Read-only twice over** ([`connect`]): the role in `DATABASE_URL` should have SELECT
//!   grants only (deploy/public-readonly-role.sql), and every connection also sets
//!   `default_transaction_read_only = on`. Pages are drawn on request and never stored.
//! - **No migrations.** It checks the database's schema version against its own
//!   ([`check_schema`]) and refuses to start on a mismatch.
//! - **Limits** ([`limits`]): per-address request rates for search, the API and MCP, a cap on
//!   query length and result size, and on the MCP request body. The API, MCP and the site
//!   search share a limited number of the database connections; pages have the rest.

pub mod api;
pub mod limits;
pub mod mcp;
pub mod read;
#[cfg(test)]
mod tests;

use crate::manifest::{Route, Routes};
use crate::{AppState, Config};
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::{Router, routing::get};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

/// The newest migration this build knows (build.rs, from `migrations/`). The database must be
/// at exactly this version: the public edition never migrates.
pub const SCHEMA_VERSION: i64 = match i64::from_str_radix(env!("BASELINE_SCHEMA_VERSION"), 10) {
    Ok(v) => v,
    Err(_) => panic!("BASELINE_SCHEMA_VERSION is not a number"),
};

// ---- Pages for addresses it doesn't answer ------------------------------------------------

/// 404 for an address the public edition doesn't answer: the plain not-found page.
pub fn not_found() -> Response {
    crate::content::render::not_found()
}

/// 500, logged with a reference code; the page says only that something went wrong.
pub fn internal(err: impl std::fmt::Display) -> Response {
    let r: u64 = rand::random();
    let reference = format!("bl-{:012x}", r >> 16);
    tracing::error!(error = %err, reference, "public: request failed");
    let mut res = (
        StatusCode::INTERNAL_SERVER_ERROR,
        axum::response::Html(format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Something went wrong</title></head>\
             <body><main><h1>Something went wrong</h1><p>Try again in a minute. Reference: {reference}.</p></main></body></html>"
        )),
    )
        .into_response();
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    res
}

// ---- The database --------------------------------------------------------------------------

/// How many connections the server keeps to its database ([`connect`]). The content API, MCP
/// and the site search share half of them ([`limits::SHARED_CONNECTIONS`]).
pub const POOL_CONNECTIONS: u32 = 16;

/// How long a request waits for one of them when all are in use. Past that it answers 503
/// with `Retry-After` ([`unread`]).
pub const POOL_WAIT: Duration = Duration::from_secs(2);

/// Whether a read failed because every connection stayed in use for [`POOL_WAIT`].
pub fn busy(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::PoolTimedOut)
}

/// What a request answers when the database could not be read: 503 with `Retry-After` when it
/// was only busy ([`busy`]), else the 500 page ([`internal`]).
pub fn unread(err: sqlx::Error) -> Response {
    if busy(&err) {
        tracing::warn!("public: every database connection is in use");
        limits::busy()
    } else {
        internal(err)
    }
}

/// A pool whose every connection is read-only (`default_transaction_read_only = on`), whatever
/// the role may do. A write through it fails with "cannot execute … in a read-only transaction".
pub async fn connect(url: &str) -> anyhow::Result<PgPool> {
    connect_waiting(url, POOL_WAIT).await
}

/// [`connect`], with this long to wait for a connection (tests).
pub async fn connect_waiting(url: &str, wait: Duration) -> anyhow::Result<PgPool> {
    let opts = PgConnectOptions::from_str(url)?.application_name("baseline-public");
    Ok(PgPoolOptions::new()
        .max_connections(POOL_CONNECTIONS)
        .acquire_timeout(wait)
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                sqlx::query("SET default_transaction_read_only = on")
                    .execute(&mut *conn)
                    .await?;
                Ok(())
            })
        })
        .connect_with(opts)
        .await?)
}

/// What [`check_schema`] found wrong.
#[derive(Debug, PartialEq, Eq)]
pub enum SchemaError {
    /// No `_sqlx_migrations`: not a Baseline database, or never migrated.
    Missing,
    /// The newest migration applied differs from this build's; or one failed.
    Mismatch {
        database: i64,
        build: i64,
    },
    Failed {
        version: i64,
    },
}

impl std::fmt::Display for SchemaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SchemaError::Missing => write!(
                f,
                "the database has no schema version (_sqlx_migrations): copy a Baseline database to it first"
            ),
            SchemaError::Mismatch { database, build } => write!(
                f,
                "the database is at schema version {database} and this build expects {build}: \
                 run the baseline-public that matches the management side's release"
            ),
            SchemaError::Failed { version } => write!(
                f,
                "migration {version} did not complete on the database: fix the management side first"
            ),
        }
    }
}

impl std::error::Error for SchemaError {}

/// The database's schema version must be this build's ([`SCHEMA_VERSION`]), with every
/// migration complete. Reads only.
pub async fn check_schema(db: &PgPool) -> anyhow::Result<()> {
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
        .fetch_one(db)
        .await?;
    if !exists {
        return Err(SchemaError::Missing.into());
    }
    let failed: Option<i64> =
        sqlx::query_scalar("SELECT min(version) FROM _sqlx_migrations WHERE NOT success")
            .fetch_one(db)
            .await?;
    if let Some(version) = failed {
        return Err(SchemaError::Failed { version }.into());
    }
    let newest: Option<i64> = sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations")
        .fetch_one(db)
        .await?;
    match newest {
        None => Err(SchemaError::Missing.into()),
        Some(v) if v == SCHEMA_VERSION => Ok(()),
        Some(database) => Err(SchemaError::Mismatch {
            database,
            build: SCHEMA_VERSION,
        }
        .into()),
    }
}

// ---- The router ----------------------------------------------------------------------------

/// Every route the public edition answers, for the router and its manifest.
pub fn register(r: Routes, limits: &limits::Limits) -> Routes {
    let r = crate::routes::health::routes(r);
    let r = crate::media::serve::routes(r);
    let r = crate::theme::stylesheet::file_routes(r);
    let r = crate::routes::feeds::routes(r);
    let r = r
        .add(
            Route {
                path: "/search",
                query: "q=permit",
                templates: &["crates/baseline/templates/theme/default/page.html"],
                ..Route::GET
            },
            get(crate::search::terms::page)
                .layer(middleware::from_fn(crate::extensions::builtin::gate_search))
                .layer(middleware::from_fn_with_state(
                    limits.shared.clone(),
                    limits::share,
                ))
                .layer(middleware::from_fn(limits::cap_query))
                .layer(middleware::from_fn_with_state(
                    limits.search.clone(),
                    limits::rate,
                )),
        )
        .sample(crate::search::terms::ONE_TYPE)
        .sample(crate::search::terms::NARROWED);
    let r = api::routes(r, limits);
    let r = mcp::routes(r, limits);
    // The pages too: a page missing from the store is drawn on request (RT-PUB-11).
    let pages = || middleware::from_fn_with_state(limits.pages.clone(), limits::rate);
    // Last: the catch-all for the site's pages, redirects and the not-found page.
    r.add(
        Route {
            path: "/",
            templates: &["crates/baseline/templates/theme/default/page.html"],
            ..Route::GET
        },
        get(crate::content::render::serve).layer(pages()),
    )
    .add(
        Route {
            path: "/{*path}",
            params: &[("path", "about")],
            templates: &["crates/baseline/templates/theme/default/page.html"],
            ..Route::GET
        },
        get(crate::content::render::serve).layer(pages()),
    )
    .drawn_on_request()
}

/// The route manifest, as `baseline-public routes` prints it.
pub fn manifest() -> Vec<Route> {
    register(Routes::new(), &limits::Limits::default()).into_list()
}

/// The public router: [`register`]'s routes, in the site of the request's host, with the
/// security headers, and no cookies.
pub fn router(state: AppState, limits: limits::Limits) -> Router {
    let https = state.config.origin.starts_with("https://");
    let headers = Arc::new(crate::routes::guard::Headers::new(https));
    register(Routes::new(), &limits)
        .into_router()
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::sites::middleware,
        ))
        .with_state(state)
        .layer(middleware::from_fn_with_state(
            headers,
            crate::routes::guard::public_guard,
        ))
        .layer(middleware::from_fn(no_cookies))
    // No Server-Timing: how long its queries took is nobody's business here (RT-PUB-10).
}

/// Nothing here sets a cookie. Should a handler ever try, the header is dropped and logged.
pub async fn no_cookies(req: Request, next: Next) -> Response {
    let path = req.uri().path().to_owned();
    let mut res = next.run(req).await;
    if res.headers().contains_key(header::SET_COOKIE) {
        tracing::error!(path, "public: a response tried to set a cookie; dropped");
        res.headers_mut().remove(header::SET_COOKIE);
    }
    res
}

// ---- Which database: live.json, and swapping on SIGHUP (RT-PUB-1) ------------------------

/// Where the snapshot import keeps `live.json` (`BASELINE_PUBLIC_STATE_DIR`).
pub fn state_dir() -> std::path::PathBuf {
    std::env::var("BASELINE_PUBLIC_STATE_DIR")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(crate::snapshot::live::DEFAULT_STATE_DIR))
}

/// The database name in a connection URL ("" when it names none).
fn database_of(url: &str) -> String {
    url::Url::parse(url)
        .map(|u| u.path().trim_start_matches('/').to_owned())
        .unwrap_or_default()
}

/// The URL to serve from now: `DATABASE_URL` (the SELECT-only role) pointed at the database
/// `live.json` names, when the snapshot import keeps one. A `DATABASE_URL` that names another
/// database is refused: leave the database out of it, and the server follows `live.json`.
pub fn serving_url(url: &str, dir: &std::path::Path) -> anyhow::Result<String> {
    let Some(l) = crate::snapshot::live::read(dir)? else {
        return Ok(url.to_owned());
    };
    let named = database_of(url);
    anyhow::ensure!(
        named.is_empty() || named == l.live,
        "DATABASE_URL names the database {named:?}, but {} says {:?} is live: leave the \
         database out of DATABASE_URL so the server follows the snapshot import",
        dir.join(crate::snapshot::live::FILE).display(),
        l.live
    );
    Ok(crate::snapshot::live::database_url(url, &l.live)?)
}

/// One database being served: its pool and the router over it.
struct Generation {
    database: String,
    db: PgPool,
    router: Router,
}

/// The server's database, swappable while it runs ([`Serving::reload`]). Requests are answered
/// by whichever database is current when they arrive; a request already running finishes on
/// the one it started on.
#[derive(Clone)]
pub struct Serving {
    current: Arc<std::sync::RwLock<Arc<Generation>>>,
    config: Arc<Config>,
    limits: limits::Limits,
    state_dir: std::path::PathBuf,
}

impl Serving {
    /// Connects (read-only) to the live database, checks its schema and loads the settings the
    /// pages read. Runs no migration.
    pub async fn open(
        config: Config,
        limits: limits::Limits,
        state_dir: std::path::PathBuf,
    ) -> anyhow::Result<Serving> {
        let config = Arc::new(config);
        let first = generation(&config, &limits, &state_dir).await?;
        Ok(Serving {
            current: Arc::new(std::sync::RwLock::new(Arc::new(first))),
            config,
            limits,
            state_dir,
        })
    }

    /// The database being served now.
    pub fn database(&self) -> String {
        self.now().database.clone()
    }

    pub fn db(&self) -> PgPool {
        self.now().db.clone()
    }

    fn now(&self) -> Arc<Generation> {
        self.current
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Reads `live.json` again. When it names another database: connects to it, checks it, and
    /// serves from it; the old pool takes no new requests, and is closed once the requests on it
    /// have finished (at most a minute). On any error the current database stays.
    /// `Ok(false)`: it was already being served.
    pub async fn reload(&self) -> anyhow::Result<bool> {
        let url = serving_url(&self.config.database_url, &self.state_dir)?;
        if database_of(&url) == self.database() {
            return Ok(false);
        }
        let next = generation(&self.config, &self.limits, &self.state_dir).await?;
        let old = std::mem::replace(
            &mut *self.current.write().unwrap_or_else(|e| e.into_inner()),
            Arc::new(next),
        );
        tracing::info!(from = %old.database, to = %self.database(), "public: now serving another database");
        tokio::spawn(async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
            while Arc::strong_count(&old) > 1 && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            old.db.close().await;
            tracing::info!(database = %old.database, "public: the previous database's connections are closed");
        });
        Ok(true)
    }

    /// The router: each request goes to the current database's.
    pub fn router(&self) -> Router {
        let me = self.clone();
        let svc = tower::service_fn(move |req: Request| {
            let generation = me.now();
            async move {
                let mut router = generation.router.clone();
                let res = tower::Service::call(&mut router, req).await;
                drop(generation);
                res
            }
        });
        Router::new().fallback_service(svc) // manifest: exempt — every route is in `register`, inside
    }
}

async fn generation(
    config: &Arc<Config>,
    limits: &limits::Limits,
    state_dir: &std::path::Path,
) -> anyhow::Result<Generation> {
    let url = serving_url(&config.database_url, state_dir)?;
    let db = connect(&url).await?;
    if let Err(e) = check_schema(&db).await {
        db.close().await;
        return Err(e);
    }
    crate::settings::runtime::refresh(&db).await;
    let state = AppState {
        db: db.clone(),
        config: config.clone(),
    };
    Ok(Generation {
        database: database_of(&url),
        db,
        router: router(state, limits.clone()),
    })
}

/// Connects (read-only) to the live database, checks the schema, loads the settings the pages
/// read, and builds the router. Runs no migration and starts no background work but the
/// settings refresh.
pub async fn app(config: Config) -> anyhow::Result<Router> {
    let serving = Serving::open(config, limits::Limits::from_env(), state_dir()).await?;
    spawn_refresh(serving.clone());
    Ok(serving.router())
}

/// Settings › Speed and cache, Text formats and the rest, as the management side last saved
/// them (in the copy this reads): once a minute, as the manage build does.
fn spawn_refresh(serving: Serving) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        tick.tick().await;
        loop {
            tick.tick().await;
            crate::settings::runtime::refresh(&serving.db()).await;
        }
    });
}

// ---- The command line ----------------------------------------------------------------------

const USAGE: &str = "\
usage: baseline-public [command]

The read-only public edition of Baseline (docs/public-edition.md). It serves the published
site from DATABASE_URL, which should be a role with SELECT grants only; it never writes and
never migrates.

commands:
  serve     run the server (default); with snapshots it serves the database live.json
            names, and on SIGHUP reads live.json again and moves to the new one
  check     connect, check the schema version, that writes are refused and that the role
            can only read (from the catalogs), and exit
  routes    print the route manifest as JSON
  version   print version, git sha and the schema version this build expects
  healthcheck
            ask the server on this machine (BASELINE_BIND's port) for /healthz.json and
            exit 0 only if it is healthy
  snapshot import|verify|rollback
            load a signed snapshot from the management side, check the live database
            against it, or go back to the previous one (docs/public-edition-snapshots.md);
            the import uses its own writer role, BASELINE_IMPORT_DATABASE_URL
";

/// `baseline-public`'s `main`.
pub async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Pages, the sitemap and the feed draw addresses with this box's own address, never the
    // management side's in the copied site row (RT-PUB-7). The import draws pages too.
    if matches!(
        args.first().map(String::as_str),
        None | Some("serve" | "snapshot")
    ) {
        set_origin()?;
    }
    match args.first().map(String::as_str) {
        None | Some("serve") => serve().await,
        Some("check") => {
            let config = Config::from_env()?;
            let url = serving_url(&config.database_url, &state_dir())?;
            let db = connect(&url).await?;
            check_schema(&db).await?;
            let refused = sqlx::query("CREATE TEMPORARY TABLE baseline_public_check (x int)")
                .execute(&db)
                .await
                .is_err();
            anyhow::ensure!(refused, "the connection accepted a write");
            // What the role itself may do, from the catalogs, not this connection's settings.
            let role: String = sqlx::query_scalar("SELECT session_user::text")
                .fetch_one(&db)
                .await?;
            // With snapshots, blue and green; else only this database.
            let served = crate::snapshot::live::served(&state_dir())?;
            let problems = crate::snapshot::roles::audit(&db, &role, Some(&served)).await?;
            if !problems.is_empty() {
                for p in &problems {
                    eprintln!("not read-only: {p}");
                }
                anyhow::bail!(
                    "the role {role} can do more than read {} (run deploy/public-readonly-role.sql \
                     as a superuser in that database)",
                    database_of(&url)
                );
            }
            println!(
                "schema version {SCHEMA_VERSION}: ok; database {}; role {role} can only read",
                database_of(&url)
            );
            Ok(())
        }
        Some("routes") => {
            println!("{}", serde_json::to_string_pretty(&manifest())?);
            Ok(())
        }
        Some("version" | "--version" | "-V") => {
            println!(
                "baseline-public {} ({}), schema {SCHEMA_VERSION}",
                crate::routes::health::VERSION,
                crate::routes::health::git_sha()
            );
            Ok(())
        }
        Some("healthcheck") => healthcheck(),
        Some("snapshot") => {
            // Import, verify and roll back only: keys and exports are the management side's.
            std::process::exit(crate::snapshot::cli::run(&args[1..], true).await?);
        }
        Some("help" | "--help" | "-h") => {
            print!("{USAGE}");
            Ok(())
        }
        Some(other) => {
            eprint!("unknown command {other:?}\n\n{USAGE}");
            std::process::exit(2);
        }
    }
}

/// `BASELINE_ORIGIN`, which the public edition needs: the address visitors reach it at.
fn set_origin() -> anyhow::Result<()> {
    let origin = std::env::var("BASELINE_ORIGIN").map_err(|_| {
        anyhow::anyhow!(
            "BASELINE_ORIGIN is not set: the public address of this site (https://www.example.gov), \
             which every absolute address on its pages, sitemap and feed starts with"
        )
    })?;
    let parsed = url::Url::parse(origin.trim())
        .map_err(|e| anyhow::anyhow!("BASELINE_ORIGIN {origin:?}: {e}"))?;
    anyhow::ensure!(
        matches!(parsed.scheme(), "http" | "https")
            && parsed.host_str().is_some()
            && parsed.path() == "/"
            && parsed.query().is_none(),
        "BASELINE_ORIGIN {origin:?} must be a scheme and host only, like https://www.example.gov"
    );
    crate::sites::set_public_origin(origin.trim());
    Ok(())
}

async fn serve() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,sqlx=warn".into()),
        )
        .init();
    let config = Config::from_env()?;
    let bind = config.bind.clone();
    // SIGHUP's default is to end the process: take it over before anything else.
    #[cfg(unix)]
    let mut hup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;
    let serving = Serving::open(config, limits::Limits::from_env(), state_dir()).await?;
    warn_on_reach(&serving.db(), &state_dir()).await;
    spawn_refresh(serving.clone());
    #[cfg(unix)]
    {
        let serving = serving.clone();
        tokio::spawn(async move {
            while hup.recv().await.is_some() {
                match serving.reload().await {
                    Ok(true) => {}
                    Ok(false) => tracing::info!(
                        database = %serving.database(),
                        "public: SIGHUP: live.json names the database already served"
                    ),
                    Err(e) => tracing::error!(
                        error = %e,
                        database = %serving.database(),
                        "public: SIGHUP: kept serving the current database"
                    ),
                }
            }
        });
    }
    let app = serving.router();
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!(%bind, schema = SCHEMA_VERSION, database = %serving.database(),
                   "baseline-public listening (read-only)");
    crate::serve::serve(listener, app, shutdown()).await?;
    Ok(())
}

/// At start: a warning, not a refusal, when the role can connect to a database it does not serve
/// (the finding `check` refuses on, RT-PUB-14).
async fn warn_on_reach(db: &PgPool, state_dir: &std::path::Path) {
    let role: String = match sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(db)
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, "public: could not read the session's role");
            return;
        }
    };
    let found = match crate::snapshot::live::served(state_dir) {
        Ok(served) => crate::snapshot::roles::reach(db, &role, &served)
            .await
            .map_err(anyhow::Error::from),
        Err(e) => Err(e.into()),
    };
    match found {
        Ok(Some(w)) => tracing::warn!(
            "public: {w}; run deploy/public-readonly-role.sql again or revoke CONNECT on them \
             (`baseline-public check` fails until then)"
        ),
        Ok(None) => {}
        Err(e) => {
            tracing::warn!(error = %e, "public: could not check which databases the role may reach")
        }
    }
}

/// Ctrl-C or SIGTERM.
async fn shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// `baseline-public healthcheck`: GET /healthz.json on this machine, for container checks.
fn healthcheck() -> anyhow::Result<()> {
    use std::io::{Read, Write};
    let bind = std::env::var("BASELINE_BIND").unwrap_or_else(|_| "127.0.0.1:8090".into());
    let port = bind.rsplit(':').next().unwrap_or("8090");
    let mut s = std::net::TcpStream::connect(format!("127.0.0.1:{port}"))?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    s.write_all(b"GET /healthz.json HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
    let mut out = String::new();
    s.read_to_string(&mut out)?;
    let body = out.split("\r\n\r\n").nth(1).unwrap_or("");
    println!("{body}");
    anyhow::ensure!(out.starts_with("HTTP/1.1 200") || out.starts_with("HTTP/1.0 200"));
    Ok(())
}
