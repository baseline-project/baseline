//! Sessions for the load test and browser gates.
//!
//! `baseline session-cookie` (or [`loadtest_cookie`]) makes sure a fixed
//! administrator exists and prints a fresh `name=value` session cookie for
//! `BASELINE_SESSION_COOKIE`. It needs `DATABASE_URL`, i.e. full database
//! access already, so it grants nothing an operator could not do in SQL.
use super::{AuthConfig, crypto, people::ADMIN_ROLE_ID, session};
use sqlx::PgPool;
use uuid::Uuid;

/// The load-test administrator. Route manifests use it as a sample `{id}`.
pub const LOADTEST_ADMIN_ID: Uuid = Uuid::from_u128(0x01938a00_0000_7000_8000_00000000a001);
pub const LOADTEST_ADMIN_ID_STR: &str = "01938a00-0000-7000-8000-00000000a001";
pub const LOADTEST_ADMIN_EMAIL: &str = "loadtest-admin@baseline.invalid";
/// A turned-off provider, so the provider and mapping routes have a sample.
pub const LOADTEST_PROVIDER_ID_STR: &str = "01938a00-0000-7000-8000-00000000a002";
pub const LOADTEST_PROVIDER_ID: Uuid = Uuid::from_u128(0x01938a00_0000_7000_8000_00000000a002);

/// The commands that print working credentials (`session-cookie`, `agent-token`,
/// `scim-token`) are for the test gates. On a site served over https they refuse, unless
/// `BASELINE_ALLOW_TEST_CREDENTIALS=1` says this really is a test server: one slip on a live
/// server would leave a "Load test" administrator with a session behind.
pub fn refuse_on_a_live_site(origin: &str) -> anyhow::Result<()> {
    let allowed = std::env::var("BASELINE_ALLOW_TEST_CREDENTIALS")
        .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes" | "on"));
    refuse_unless(origin, allowed)
}

fn refuse_unless(origin: &str, allowed: bool) -> anyhow::Result<()> {
    if origin.trim().to_ascii_lowercase().starts_with("https://") && !allowed {
        anyhow::bail!(
            "{origin} looks like a live site. This command makes test credentials (an administrator, an agent or a provisioning token) and is for the test gates. Set BASELINE_ALLOW_TEST_CREDENTIALS=1 if this is a test server."
        );
    }
    Ok(())
}

/// [`refuse_on_a_live_site`] for the site this environment configures (`BASELINE_ORIGIN`).
pub fn refuse_on_this_site_if_live() -> anyhow::Result<()> {
    match std::env::var("BASELINE_ORIGIN") {
        Ok(origin) => refuse_on_a_live_site(&origin),
        Err(_) => Ok(()),
    }
}

/// Create the load-test administrator and sample provider if missing.
pub async fn ensure_loadtest_admin(db: &PgPool) -> anyhow::Result<Uuid> {
    let mut tx = crate::timing::db(db.begin()).await?;
    crate::timing::db(
        sqlx::query!(
            "INSERT INTO principal (id, kind) VALUES ($1, 'person') ON CONFLICT DO NOTHING",
            LOADTEST_ADMIN_ID
        )
        .execute(&mut *tx),
    )
    .await?;
    crate::timing::db(
        sqlx::query!(
            "INSERT INTO person (id, name, email, status) VALUES ($1, 'Load test', $2, 'active')
         ON CONFLICT DO NOTHING",
            LOADTEST_ADMIN_ID,
            LOADTEST_ADMIN_EMAIL
        )
        .execute(&mut *tx),
    )
    .await?;
    crate::timing::db(
        sqlx::query(
            "INSERT INTO principal_role (principal_id, role_id, site_id)
             SELECT $1, $2, COALESCE($3, site_only())
              -- Before install the first site claims it; with several, grant per site yourself.
              WHERE COALESCE($3, site_only()) IS NOT NULL OR NOT EXISTS (SELECT 1 FROM site)
             ON CONFLICT DO NOTHING",
        )
        .bind(LOADTEST_ADMIN_ID)
        .bind(ADMIN_ROLE_ID)
        .bind(crate::sites::current())
        .execute(&mut *tx),
    )
    .await?;
    crate::timing::db(sqlx::query!(
        "INSERT INTO oidc_provider (id, name, issuer_url, client_id, redirect_url, enabled)
         VALUES ($1, 'Load test provider', 'https://idp.invalid', 'loadtest', 'https://localhost/sso/callback', false)
         ON CONFLICT DO NOTHING",
        LOADTEST_PROVIDER_ID
    )
    .execute(&mut *tx))
    .await?;
    crate::timing::db(tx.commit()).await?;
    Ok(LOADTEST_ADMIN_ID)
}

/// Start a session for any principal and return `name=value` for a Cookie header.
pub async fn mint_session_cookie(
    db: &PgPool,
    cfg: &AuthConfig,
    principal_id: Uuid,
) -> anyhow::Result<String> {
    let token = crypto::random_token();
    crate::timing::db(
        sqlx::query!(
        "INSERT INTO auth_session (id, principal_id, token_hash, method, user_agent, expires_at)
         VALUES ($1, $2, $3, 'password', 'baseline session-cookie', $4)",
        Uuid::now_v7(),
        principal_id,
        crypto::hash_token(&token),
        chrono::Utc::now() + cfg.session_max
    )
        .execute(db),
    )
    .await?;
    Ok(format!("{}={token}", session::cookie_name(cfg)))
}

/// The load-test administrator's cookie, for the server configured by this environment.
pub async fn loadtest_cookie(db: &PgPool, origin: &str) -> anyhow::Result<String> {
    refuse_on_a_live_site(origin)?;
    let cfg = AuthConfig::from_env(origin)?;
    let id = ensure_loadtest_admin(db).await?;
    mint_session_cookie(db, &cfg, id).await
}

/// Makes the load-test administrator an install administrator too, as the owner of a real
/// install is, so the load test reaches Settings › Sites. For the `session-cookie` command only:
/// tests keep a plain site administrator.
pub async fn make_loadtest_install_admin(db: &PgPool) -> anyhow::Result<()> {
    refuse_on_this_site_if_live()?;
    sqlx::query("UPDATE person SET install_admin = true WHERE id = $1")
        .bind(LOADTEST_ADMIN_ID)
        .execute(db)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::refuse_unless;

    #[test]
    fn test_credentials_are_refused_on_a_live_site() {
        assert!(refuse_unless("https://demo.example.org", false).is_err());
        assert!(refuse_unless(" HTTPS://demo.example.org", false).is_err());
        assert!(refuse_unless("https://staging.example.org", true).is_ok());
        assert!(refuse_unless("http://localhost:8090", false).is_ok());
        assert!(refuse_unless("http://127.0.0.1:18621", false).is_ok());
    }
}
