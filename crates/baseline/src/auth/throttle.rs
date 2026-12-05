//! Sign-in rate limits, kept in Postgres so they hold across app servers.
//!
//! Only failures count. A key is `acct:<email>` or `ip:<address>`.
use super::{ApiError, ApiResult};
use chrono::Duration;
use sqlx::PgPool;

pub fn account_key(email: &str) -> String {
    format!("acct:{}", email.to_lowercase())
}

pub fn ip_key(ip: Option<&str>) -> Option<String> {
    ip.map(|ip| format!("ip:{ip}"))
}

/// Refuse with 429 if the key has `limit` or more failures in the window.
pub async fn check(db: &PgPool, key: &str, limit: i32, window: Duration) -> ApiResult<()> {
    let secs = window.num_seconds() as f64;
    let row = crate::timing::db(sqlx::query!(
        r#"SELECT failures, EXTRACT(EPOCH FROM (window_start + make_interval(secs => $2) - now()))::bigint AS "retry!"
           FROM auth_throttle
           WHERE key = $1 AND window_start > now() - make_interval(secs => $2)"#,
        key,
        secs
    )
    .fetch_optional(db))
    .await?;
    match row {
        Some(r) if r.failures >= limit => Err(ApiError::too_many(r.retry)),
        _ => Ok(()),
    }
}

pub async fn fail(db: &PgPool, key: &str, window: Duration) -> ApiResult<()> {
    let secs = window.num_seconds() as f64;
    crate::timing::db(sqlx::query!(
        r#"INSERT INTO auth_throttle (key, window_start, failures) VALUES ($1, now(), 1)
           ON CONFLICT (key) DO UPDATE SET
             failures = CASE WHEN auth_throttle.window_start <= now() - make_interval(secs => $2)
                             THEN 1 ELSE auth_throttle.failures + 1 END,
             window_start = CASE WHEN auth_throttle.window_start <= now() - make_interval(secs => $2)
                                 THEN now() ELSE auth_throttle.window_start END"#,
        key,
        secs
    )
    .execute(db))
    .await?;
    Ok(())
}

pub async fn clear(db: &PgPool, key: &str) -> ApiResult<()> {
    crate::timing::db(sqlx::query!("DELETE FROM auth_throttle WHERE key = $1", key).execute(db))
        .await?;
    Ok(())
}

/// Check the account and IP keys together.
pub async fn check_both(
    state: &crate::AppState,
    email: Option<&str>,
    ip: Option<&str>,
) -> ApiResult<()> {
    let c = &state.auth.config;
    if let Some(e) = email {
        check(
            &state.db,
            &account_key(e),
            c.throttle_per_account,
            c.throttle_window,
        )
        .await?;
    }
    if let Some(k) = ip_key(ip) {
        check(&state.db, &k, c.throttle_per_ip, c.throttle_window).await?;
    }
    Ok(())
}

pub async fn fail_both(
    state: &crate::AppState,
    email: Option<&str>,
    ip: Option<&str>,
) -> ApiResult<()> {
    let w = state.auth.config.throttle_window;
    if let Some(e) = email {
        fail(&state.db, &account_key(e), w).await?;
    }
    if let Some(k) = ip_key(ip) {
        fail(&state.db, &k, w).await?;
    }
    Ok(())
}
