//! Baseline server.
//!
//! Module ownership (one owner per module, so parallel work doesn't collide):
//! - `config`, `db`: core; `net`: the guard on outbound requests to addresses someone else chose
//! - `timing`, `manifest`, `routes::health`: performance (Server-Timing, route manifest)
//! - `admin::content`: the Content admin screens (C01–C16) and the accessibility report (R04)
//! - `admin::account`, `admin::install`, `admin::sso`: sign-in, install, problem pages, My account
//!   and single sign-on screens (G01–G08, H04, T12, P12); `admin::gate` is shared by every admin module
//! - `admin::structure`: the Structure screens (S01–S06, S14) and their JSON additions
//! - `admin::people`, `admin::agents`: the People and Agents screens (P01–P11, R07, the OAuth
//!   consent page), the audit log and who-can APIs
//! - `media`, `admin::media`, `jobs`: the media library (M01–M06), its JSON API and files, and
//!   the background job queue it uses for image derivatives
//! - `auth` and `routes::auth`: sign-in (passkey, password + TOTP, OIDC), sessions, invitations
//! - `agents`, `mcp`: agent tokens and policies, approvals, the call log, the MCP server and
//!   the operation registry, OAuth for MCP clients
//! - `extensions`: extensions per site, their sections in the page store, Extend (E01, E02)
//! - `admin::home`, `admin::settings`, `admin::reports`, `search`, `notifications`, `checks`:
//!   Home, search and notifications (H01–H03), Settings (T01–T11), Reports (R01–R09), live
//!   timing and the TTFB beacon, and the scheduled checks behind them
//!
//! Migrations live in `migrations/` and use number ranges per area:
//! 0001–0099 core and install, 0100–0199 auth and people, 0200–0299 content,
//! 0300–0319 content admin (accessibility check results), 0340–0359 the account screens.
//! 0320–0339 structure (`admin::structure`), 0360–0379 MCP and agents, 0400–0419 media and
//! the job queue, 0420–0439 the inline editor (`admin::editor`), 0440–0459 the People and
//! Agents screens (`admin::people`, `admin::agents`).
//! 0500–0539 site building: `taxonomy`, `menus`, `listings`, `theme` (the public theme and the
//! page frame) and their screens in `admin::sitebuild` (S07–S13).
//! 0540–0579 home, search, notifications, settings and reports (`checks` and friends).
//! 0600–0619 forms (`forms`, `admin::forms`).
//! 0620–0639 import from Drupal (`import`, `admin::import`).
//! 0720–0749 the items owed before release: the alert bar (`theme::alert`), email templates
//! (`auth::templates`), page settings and moves (`content::page`).
//! 0880–0899 more than one site per install (`sites`, H05).
//! 0900–0919 v1.1 operations: search terms (`search::terms`, R06), configuration sync
//! (`configsync`, T09), backups and environments (`backups`, T10).
//! 0920–0939 SCIM provisioning (`scim`): `/scim/v2` and its section on T12.
//! 0940–0959 extensions (`extensions` and the `baseline-ext` crate, E01–E04).
//! 1000–1019 a site's own stylesheet and fonts (`theme::stylesheet`, Settings › Stylesheet), and
//! the not-found page drawn in the site's frame (`content::render`).
//! 1020–1039 signed one-way snapshots for the public edition (`snapshot`): the publish log on the
//! management side, what a public database holds on the other; the sitemap and feed as drawn
//! (`routes::feeds`).
//! 1060–1079 search (`search`): the index visitors' search reads, built from published
//! revisions only.
//! 1080–1099 listings (`listings`): the published title on the item, which a public listing
//! sorted by title orders by.
//! 1200–1219 parts of a public page every town can use: the Table section (`content::table`),
//! the search box (`theme::search_box`), the header's menu button (`theme::frame`).
//! 1220–1239 calendars (`listings::calendar`): an item's date where an index holds it in order,
//! and until when a stored page that says which day it is stays right.
//!
//! **Editions.** The `manage` feature (on by default) is everything above: the `baseline`
//! binary. Without it the library is the read-only public edition (`baseline-public`,
//! docs/public-edition.md): the modules that sign people in, change things or run work in the
//! background are not compiled at all, and the code they share with the public pages is kept
//! (`public`). With `manage` off, write-side service code the public router never reaches is
//! still compiled (and left out of the binary by the linker), so dead code is allowed there.
//!
//! `demo` loads the Cabot Cove demo site (`baseline demo load`, docs/demo.md); it has no
//! migrations and no routes.

#![cfg_attr(not(feature = "manage"), allow(dead_code, unused_imports))]

#[cfg(feature = "manage")]
pub mod admin;
#[cfg(feature = "manage")]
pub mod agents;
#[cfg(feature = "manage")]
pub mod auth;
#[cfg(feature = "manage")]
pub mod backups;
#[cfg(feature = "manage")]
pub mod checks;
pub mod config;
#[cfg(feature = "manage")]
pub mod configsync;
pub mod content;
pub mod db;
#[cfg(feature = "manage")]
pub mod demo;
#[cfg(feature = "manage")]
pub mod extensions;
/// The public edition's read-only stand-in: stored fragments, no runtime.
#[cfg(not(feature = "manage"))]
#[path = "extensions/public.rs"]
pub mod extensions;
pub mod fmt;
#[cfg(feature = "manage")]
pub mod forms;
#[cfg(feature = "manage")]
pub mod import;
#[cfg(feature = "manage")]
pub mod jobs;
pub mod listings;
pub mod manifest;
#[cfg(feature = "manage")]
pub mod mcp;
pub mod media;
pub mod menus;
#[cfg(feature = "manage")]
pub mod net;
#[cfg(feature = "manage")]
pub mod notifications;
pub mod permissions;
#[cfg(not(feature = "manage"))]
pub mod public;
/// In the manage build, `baseline-public` is a stub that refuses to run: the public edition
/// must be built on its own (`cargo build -p baseline-public`), or the `manage` feature (turned
/// on by other packages in a workspace build) would be compiled into it.
#[cfg(feature = "manage")]
pub mod public {
    pub async fn main() -> anyhow::Result<()> {
        eprintln!(
            "this baseline-public was built with the manage feature (a workspace build) and will \
             not run: build it on its own with `cargo build -p baseline-public`"
        );
        std::process::exit(2);
    }
}
pub mod routes;
#[cfg(feature = "manage")]
pub mod scim;
pub mod search;
pub mod serve;
pub mod settings;
pub mod sites;
pub mod snapshot;
pub mod taxonomy;
pub mod theme;
pub mod timing;

pub use config::Config;

use axum::Router;

#[derive(Clone)]
pub struct AppState {
    pub db: sqlx::PgPool,
    pub config: std::sync::Arc<Config>,
    #[cfg(feature = "manage")]
    pub auth: auth::AuthState,
}

#[cfg(feature = "manage")]
pub async fn app(config: Config) -> anyhow::Result<Router> {
    let db = db::connect(&config.database_url).await?;
    db::migrate(&db).await?;
    theme::forget_stale_pages(&db).await?;
    content::spawn_scheduler(db.clone());
    admin::editor::spawn_sweeper(db.clone());
    let auth = auth::AuthState::from_env(&config)?;
    let handlers = import::handlers(
        checks::handlers(media::handlers(jobs::Handlers::new()), &config),
        auth.config.secret_key,
    );
    let handlers = forms::work::handlers(handlers, auth.mailer.clone(), auth.config.base());
    let handlers = content::page::handlers(theme::alert::handlers(handlers));
    let handlers = sites::manage::handlers(handlers);
    let handlers = backups::handlers(handlers, auth.config.secret_key);
    let handlers = extensions::handlers(handlers);
    jobs::spawn_worker(db.clone(), handlers, jobs::WorkerConfig::default());
    checks::spawn(db.clone());
    let state = AppState {
        db,
        config: std::sync::Arc::new(config),
        auth,
    };
    Ok(routes::router(state))
}
