//! The activity log (R02): what the system did and what went wrong, in plain words.
//!
//! Anything may write a line: `activity::log(&db, Level::Warning, "Link checker", "…")`.
//! Lines are kept as long as Settings › Privacy and retention says (`retention`).
use sqlx::PgExecutor;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Warning,
    Failed,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Info => "info",
            Level::Warning => "warning",
            Level::Failed => "failed",
        }
    }
    pub fn parse(s: &str) -> Option<Level> {
        Some(match s {
            "info" => Level::Info,
            "warning" => Level::Warning,
            "failed" => Level::Failed,
            _ => return None,
        })
    }
    /// The status mark kind and the word beside it (rule 7).
    pub fn status(self) -> (&'static str, &'static str) {
        match self {
            Level::Info => ("off", "Information"),
            Level::Warning => ("warning", "Warning"),
            Level::Failed => ("failed", "Failed"),
        }
    }
}

/// The sources the filter offers, in this order.
pub const SOURCES: &[&str] = &[
    "Publishing",
    "Sign in",
    "Email",
    "Search",
    "Link checker",
    "PDF check",
    "Accessibility scan",
    "Media",
    "Agents",
    "Cache",
    "Settings",
    "Retention",
    "Jobs",
];

/// Writes one line. Never fails the caller: a log that cannot be written is logged to tracing.
pub async fn log<'e>(db: impl PgExecutor<'e>, level: Level, source: &str, message: &str) {
    let r = sqlx::query(
        "INSERT INTO activity_log (level, source, message, site_id) VALUES ($1, $2, $3, $4)",
    )
    .bind(level.as_str())
    .bind(source)
    .bind(message.chars().take(2000).collect::<String>())
    .bind(crate::sites::current())
    .execute(db)
    .await;
    if let Err(e) = r {
        tracing::warn!(error = %e, source, message, "activity: could not write the log");
    }
}

/// [`log`], at most once a day for the same line: for work that is tried again and again and
/// says the same each time.
pub async fn log_daily(db: &sqlx::PgPool, level: Level, source: &str, message: &str) {
    let said = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM activity_log
                         WHERE at > now() - interval '1 day' AND source = $1 AND message = $2
                           AND site_id IS NOT DISTINCT FROM $3)",
    )
    .bind(source)
    .bind(message.chars().take(2000).collect::<String>())
    .bind(crate::sites::current())
    .fetch_one(db)
    .await
    .unwrap_or(false);
    if !said {
        log(db, level, source, message).await;
    }
}

/// The lines (of `activity_log`, or any table with a nullable `site_id` kept the same way) a
/// viewer `$me` sees on site `$site` (`crate::sites::current()`): the site's own, and the
/// install's (no site) when the install has one site or the viewer is an install administrator.
pub fn visible(me: u8, site: u8) -> String {
    format!(
        "(site_id = COALESCE(${site}::uuid, site_only())
          OR (site_id IS NULL AND (NOT EXISTS (SELECT 1 FROM site OFFSET 1)
              OR EXISTS (SELECT 1 FROM person WHERE id = ${me} AND install_admin
                                                AND status = 'active'))))"
    )
}
