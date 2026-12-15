//! The load-test agent: a fixed, read-only agent so the load test can drive `/mcp`.
//!
//! `baseline agent-token` makes sure it exists and prints a fresh token for
//! `BASELINE_AGENT_TOKEN`. Like `baseline session-cookie`, it needs `DATABASE_URL`, so it
//! grants nothing an operator could not do in SQL.
use super::tokens;
use sqlx::PgPool;
use uuid::Uuid;

pub const LOADTEST_AGENT_ID: Uuid = Uuid::from_u128(0x01938a00_0000_7000_8000_00000000a360);
pub const LOADTEST_AGENT_ID_STR: &str = "01938a00-0000-7000-8000-00000000a360";
/// Its role: reads content, nothing else.
pub const LOADTEST_ROLE_ID: Uuid = Uuid::from_u128(0x01938a00_0000_7000_8000_00000000a361);

/// Create the load-test agent and its role if missing. It is read only.
pub async fn ensure_loadtest_agent(db: &PgPool) -> anyhow::Result<Uuid> {
    let mut tx = db.begin().await?;
    sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'agent') ON CONFLICT DO NOTHING")
        .bind(LOADTEST_AGENT_ID)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO agent (id, name, connects_as, description, policy, site_id)
         SELECT $1, 'Load test agent', 'baseline-loadtest, API token',
                'Drives /mcp in the origin load test.', 'read_only', COALESCE($2, site_only())
          WHERE NOT EXISTS (SELECT 1 FROM agent WHERE id = $1)
         ON CONFLICT DO NOTHING",
    )
    .bind(LOADTEST_AGENT_ID)
    .bind(crate::sites::current())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO role (id, slug, name, description, permissions)
         VALUES ($1, 'loadtest_reader', 'Load test: read content',
                 'For the load-test agent. Reads content, changes nothing.', '{content.view}')
         ON CONFLICT DO NOTHING",
    )
    .bind(LOADTEST_ROLE_ID)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO principal_role (principal_id, role_id, site_id)
         SELECT $1, $2, COALESCE($3, site_only())
              -- Before install the first site claims it; with several, grant per site yourself.
              WHERE COALESCE($3, site_only()) IS NOT NULL OR NOT EXISTS (SELECT 1 FROM site)
             ON CONFLICT DO NOTHING",
    )
    .bind(LOADTEST_AGENT_ID)
    .bind(LOADTEST_ROLE_ID)
    .bind(crate::sites::current())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(LOADTEST_AGENT_ID)
}

/// A fresh one-day token for the load-test agent.
pub async fn loadtest_token(db: &PgPool) -> anyhow::Result<String> {
    crate::auth::dev::refuse_on_this_site_if_live()?;
    let id = ensure_loadtest_agent(db).await?;
    let (_, token, _) = tokens::mint(db, id, None, chrono::Duration::days(1), "api", None, None)
        .await
        .map_err(|e| anyhow::anyhow!("{}", e.message))?;
    Ok(token)
}
