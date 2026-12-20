//! The public edition (`baseline-public`, docs/public-edition.md): what only it has.
//!
//! Compiled only without the `manage` feature. The management side (the `baseline` binary)
//! stays on its own network; this serves the published site from a copy of its database, and
//! cannot change it:
//!
//! - **Routes** ([`register`]): the public pages (`/`, `/{*path}`, which also answer
//!   redirects and the not-found page), the sitemap and RSS feed, media files, the site's stylesheet and fonts, the site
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
//!   query length and result size, and on the MCP request body.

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

/// A pool whose every connection is read-only (`default_transaction_read_only = on`), whatever
/// the role may do. A write through it fails with "cannot execute … in a read-only transaction".
pub async fn connect(url: &str) -> anyhow::Result<PgPool> {
    let opts = PgConnectOptions::from_str(url)?.application_name("baseline-public");
    Ok(PgPoolOptions::new()
        .max_connections(16)
        .acquire_timeout(Duration::from_secs(10))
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
    let r = r.add(
        Route {
            path: "/search",
            query: "q=permit",
            templates: &["crates/baseline/templates/theme/default/page.html"],
            ..Route::GET
        },
        get(crate::search::terms::page)
            .layer(middleware::from_fn(crate::extensions::builtin::gate_search))
            .layer(middleware::from_fn(limits::cap_query))
            .layer(middleware::from_fn_with_state(
                limits.search.clone(),
                limits::rate,
            )),
    );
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

/// Connects (read-only), checks the schema, loads the settings the pages read, and builds the
/// router. Runs no migration and starts no background work but the settings refresh.
pub async fn app(config: Config) -> anyhow::Result<Router> {
    let db = connect(&config.database_url).await?;
    check_schema(&db).await?;
    crate::settings::runtime::refresh(&db).await;
    // Settings › Speed and cache, Text formats and the rest, as the management side last saved
    // them (in the copy this reads): once a minute, as the manage build does.
    let refresh = db.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        tick.tick().await;
        loop {
            tick.tick().await;
            crate::settings::runtime::refresh(&refresh).await;
        }
    });
    let state = AppState {
        db,
        config: Arc::new(config),
    };
    Ok(router(state, limits::Limits::from_env()))
}

// ---- The command line ----------------------------------------------------------------------

const USAGE: &str = "\
usage: baseline-public [command]

The read-only public edition of Baseline (docs/public-edition.md). It serves the published
site from DATABASE_URL, which should be a role with SELECT grants only; it never writes and
never migrates.

commands:
  serve     run the server (default)
  check     connect, check the schema version and that writes are refused, and exit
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
            let db = connect(&config.database_url).await?;
            check_schema(&db).await?;
            let refused = sqlx::query("CREATE TEMPORARY TABLE baseline_public_check (x int)")
                .execute(&db)
                .await
                .is_err();
            anyhow::ensure!(refused, "the connection accepted a write");
            println!("schema version {SCHEMA_VERSION}: ok; writes are refused");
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
    let app = app(config).await?;
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!(%bind, schema = SCHEMA_VERSION, "baseline-public listening (read-only)");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    Ok(())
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
