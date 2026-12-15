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

/// Counts in this process's memory, for anonymous endpoints where a database round trip per
/// request would itself be the cost: so many per key in a window, and a cap on how many
/// keys are remembered. With several app servers each keeps its own count.
pub struct Window {
    max: u32,
    per: std::time::Duration,
    seen: std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, u32)>>,
}

impl Window {
    /// The most keys remembered; past it the table starts again rather than grow.
    const KEYS: usize = 20_000;

    pub fn new(max: u32, per: std::time::Duration) -> Self {
        Self {
            max,
            per,
            seen: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// Counts one for `key`; `Err(seconds to wait)` once it is over the limit.
    pub fn count(&self, key: &str) -> Result<(), i64> {
        let now = std::time::Instant::now();
        let Ok(mut seen) = self.seen.lock() else {
            return Ok(());
        };
        if seen.len() >= Self::KEYS {
            seen.retain(|_, (start, _)| now.duration_since(*start) < self.per);
            if seen.len() >= Self::KEYS {
                seen.clear();
            }
        }
        let e = seen.entry(key.to_owned()).or_insert((now, 0));
        if now.duration_since(e.0) >= self.per {
            *e = (now, 0);
        }
        e.1 += 1;
        if e.1 <= self.max {
            Ok(())
        } else {
            Err((self.per.saturating_sub(now.duration_since(e.0)).as_secs() as i64).max(1))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Window;
    use std::time::Duration;

    #[test]
    fn a_window_counts_per_key_and_starts_again() {
        let w = Window::new(2, Duration::from_millis(40));
        assert!(w.count("a").is_ok());
        assert!(w.count("a").is_ok());
        assert!(w.count("a").is_err());
        assert!(w.count("b").is_ok());
        std::thread::sleep(Duration::from_millis(60));
        assert!(w.count("a").is_ok());
    }

    #[test]
    fn a_window_does_not_grow_without_end() {
        let w = Window::new(1, Duration::from_secs(600));
        for i in 0..(Window::KEYS + 10) {
            let _ = w.count(&i.to_string());
        }
        assert!(w.seen.lock().unwrap().len() <= Window::KEYS);
    }
}
