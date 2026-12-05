//! Baseline server.
//!
//! Module ownership (one owner per module, so parallel work doesn't collide):
//! - `config`, `db`: core
//! - `timing`, `manifest`, `routes::health`: performance (Server-Timing, route manifest)
//! - `routes::install`, `routes::problem`: install and problem pages (G05–G08)
//! - `admin::content`: the Content admin screens (C01–C16) and the accessibility report (R04)
//! - `auth` and `routes::auth`: sign-in (passkey, password + TOTP, OIDC), sessions, invitations
//!
//! Migrations live in `migrations/` and use number ranges per area:
//! 0001–0099 core and install, 0100–0199 auth and people, 0200–0299 content, 0300–0319 content admin (accessibility check results).

pub mod admin;
pub mod auth;
pub mod config;
pub mod content;
pub mod db;
pub mod manifest;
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
