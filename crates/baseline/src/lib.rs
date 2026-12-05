//! Baseline server.
//!
//! Module ownership (one owner per module, so parallel work doesn't collide):
//! - `config`, `db`: core
//! - `timing`, `manifest`, `routes::health`: performance (Server-Timing, route manifest)
//! - `routes::install`, `routes::problem`: install and problem pages (G05–G08)
//! - `auth` and `routes::auth`: sign-in (passkey, password + TOTP, OIDC), sessions, invitations
//! - `agents`, `mcp`: agent tokens and policies, approvals, the call log, the MCP server and
//!   the operation registry, OAuth for MCP clients
//!
//! Migrations live in `migrations/` and use number ranges per area:
//! 0001–0099 core and install, 0100–0199 auth and people, 0200–0299 content,
//! 0360–0379 agents and MCP.

pub mod agents;
pub mod auth;
pub mod config;
pub mod content;
pub mod db;
pub mod manifest;
pub mod mcp;
pub mod routes;
pub mod timing;

pub use config::Config;

use axum::Router;

#[derive(Clone)]
pub struct AppState {
    pub db: sqlx::PgPool,
    pub config: std::sync::Arc<Config>,
    pub auth: auth::AuthState,
}

pub async fn app(config: Config) -> anyhow::Result<Router> {
    let db = db::connect(&config.database_url).await?;
    db::migrate(&db).await?;
    content::spawn_scheduler(db.clone());
    let auth = auth::AuthState::from_env(&config)?;
    let state = AppState {
        db,
        config: std::sync::Arc::new(config),
        auth,
    };
    Ok(routes::router(state))
}
