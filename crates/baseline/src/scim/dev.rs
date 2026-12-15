//! Provisioning for the load test: `baseline scim-token` makes sure the load-test provider
//! provisions the only site, with a sample user and group (the manifest's sample ids), and
//! prints a fresh token for `BASELINE_SCIM_TOKEN`. Like `baseline agent-token`, it needs
//! `DATABASE_URL`, so it grants nothing an operator could not do in SQL.
use crate::auth::dev::{LOADTEST_PROVIDER_ID, ensure_loadtest_admin};
use sqlx::PgPool;
use uuid::Uuid;

pub const LOADTEST_PERSON_ID: Uuid = Uuid::from_u128(0x01938a00_0000_7000_8000_00000000a920);
pub const LOADTEST_USER_ID: Uuid = Uuid::from_u128(0x01938a00_0000_7000_8000_00000000a921);
pub const LOADTEST_USER_ID_STR: &str = "01938a00-0000-7000-8000-00000000a921";
pub const LOADTEST_GROUP_ID: Uuid = Uuid::from_u128(0x01938a00_0000_7000_8000_00000000a922);
pub const LOADTEST_GROUP_ID_STR: &str = "01938a00-0000-7000-8000-00000000a922";
pub const LOADTEST_EMAIL: &str = "loadtest-scim@baseline.invalid";

/// A fresh token for the load-test provider on the only site (or the scoped one).
pub async fn loadtest_token(db: &PgPool) -> anyhow::Result<String> {
    crate::auth::dev::refuse_on_this_site_if_live()?;
    ensure_loadtest_admin(db).await?;
    let site = crate::sites::id(db).await?;
    let mut tx = db.begin().await?;
    let token = super::mint(
        &mut tx,
        LOADTEST_PROVIDER_ID,
        "Load test provider",
        site,
        None,
    )
    .await?;
    sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'person') ON CONFLICT DO NOTHING")
        .bind(LOADTEST_PERSON_ID)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO person (id, name, email, status) VALUES ($1, 'Load Test', $2, 'active')
         ON CONFLICT DO NOTHING",
    )
    .bind(LOADTEST_PERSON_ID)
    .bind(LOADTEST_EMAIL)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO scim_user (id, provider_id, site_id, person_id, user_name, active)
         VALUES ($1, $2, $3, $4, $5, true)
         ON CONFLICT (id) DO UPDATE SET deleted_at = NULL, active = true",
    )
    .bind(LOADTEST_USER_ID)
    .bind(LOADTEST_PROVIDER_ID)
    .bind(site)
    .bind(LOADTEST_PERSON_ID)
    .bind(LOADTEST_EMAIL)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO scim_group (id, provider_id, site_id, display_name)
         VALUES ($1, $2, $3, 'Load test group') ON CONFLICT DO NOTHING",
    )
    .bind(LOADTEST_GROUP_ID)
    .bind(LOADTEST_PROVIDER_ID)
    .bind(site)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO scim_member (group_id, user_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(LOADTEST_GROUP_ID)
    .bind(LOADTEST_USER_ID)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(token)
}
