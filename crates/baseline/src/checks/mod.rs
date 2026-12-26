//! Site checks and the work behind the reports: what runs on a schedule, what is measured
//! live, and what the system tells people.
//!
//! - [`traffic`]: server time per route, visitors' TTFB (the beacon) and 404s, counted in
//!   memory and flushed once a minute (R01, R05, "Visits, 30 days").
//! - [`activity`]: the activity log (R02).
//! - [`links`]: the link checker (R03), a background job.
//! - [`pdf`]: the PDF accessibility check (R08), a background job.
//! - [`axe`]: axe-core scans of published pages in headless Chrome (R04, R09), when Chrome is
//!   there.
//! - [`retention`]: Privacy and retention (T11), enforced nightly.
//! - [`status`]: the site checks shown on Home (H01) and Site status (R01).
//!
//! The scheduler ([`spawn`]) enqueues each task on the job queue when it is due; the work
//! itself runs in the job worker (`crate::jobs`), so it never holds up a request.
use crate::jobs::{self, Handlers, Job};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use std::time::Duration;

pub mod activity;
pub mod axe;
pub mod links;
pub mod pdf;
pub mod retention;
#[cfg(test)]
mod site_tests;
pub mod status;
pub mod traffic;

/// When a task runs.
#[derive(Clone, Copy, Debug)]
pub enum When {
    Every(Duration),
    /// Each day at this hour and minute on the site's clock (its time zone, from Site basics).
    Daily(u32, u32),
}

/// A scheduled task: the job it enqueues and when.
#[derive(Clone, Copy, Debug)]
pub struct Task {
    pub name: &'static str,
    pub job: &'static str,
    pub when: When,
    /// Queued once for each site, and run in that site's scope (`crate::sites`). Otherwise
    /// once for the install.
    pub per_site: bool,
}

/// Every scheduled task.
pub const TASKS: &[Task] = &[
    Task {
        name: "search.sync",
        job: crate::search::SYNC_JOB,
        when: When::Every(Duration::from_secs(60)),
        per_site: true,
    },
    Task {
        name: "notifications.sweep",
        job: crate::notifications::SWEEP_JOB,
        when: When::Every(Duration::from_secs(20)),
        per_site: false,
    },
    Task {
        name: "traffic.rollup",
        job: traffic::ROLLUP_JOB,
        when: When::Every(Duration::from_secs(300)),
        per_site: false,
    },
    Task {
        name: "listings.new_day",
        job: crate::listings::NEW_DAY_JOB,
        when: When::Daily(0, 0),
        per_site: true,
    },
    Task {
        name: "links.check",
        job: links::JOB_ALL,
        when: When::Daily(2, 0),
        per_site: true,
    },
    Task {
        name: "pdf.check",
        job: pdf::JOB_ALL,
        when: When::Daily(2, 30),
        per_site: true,
    },
    Task {
        name: "axe.scan",
        job: axe::JOB_ALL,
        when: When::Daily(3, 0),
        per_site: true,
    },
    Task {
        name: "retention",
        job: retention::JOB,
        when: When::Daily(4, 0),
        per_site: false,
    },
    Task {
        name: "forms.retention",
        job: crate::forms::work::RETENTION_JOB,
        when: When::Daily(4, 15),
        per_site: false,
    },
    Task {
        name: "backups.tick",
        job: crate::backups::TICK_JOB,
        when: When::Every(Duration::from_secs(300)),
        per_site: true,
    },
    Task {
        name: "extensions.cron",
        job: crate::extensions::cron::TICK_JOB,
        when: When::Every(Duration::from_secs(60)),
        per_site: true,
    },
    Task {
        name: "extensions.sweep",
        job: crate::extensions::SWEEP_JOB,
        when: When::Every(Duration::from_secs(3600)),
        per_site: false,
    },
    Task {
        name: "extensions.registry",
        job: crate::extensions::registry::REFRESH_JOB,
        when: When::Every(Duration::from_secs(6 * 3600)),
        per_site: false,
    },
    Task {
        name: "forms.refresh",
        job: crate::forms::work::REFRESH_JOB,
        when: When::Daily(4, 30),
        per_site: false,
    },
];

/// Whether `task` is due at `now`, given when it last ran. Nightly tasks follow the site's clock.
pub fn due(when: When, last: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    let zone = crate::fmt::tz(&crate::fmt::site_zone_name());
    due_in(when, last, now, &zone)
}

/// [`due`], with nightly times on `zone`'s clock.
fn due_in(
    when: When,
    last: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    zone: &jiff::tz::TimeZone,
) -> bool {
    use crate::fmt::{from_local, local};
    let Some(last) = last else { return true };
    match when {
        When::Every(d) => now - last >= chrono::Duration::from_std(d).unwrap_or_default(),
        When::Daily(h, m) => {
            let at = |day: chrono::NaiveDate| {
                day.and_hms_opt(h, m, 0)
                    .and_then(|t| from_local(t, zone))
                    .unwrap_or(now)
            };
            let today = local(now, zone).date();
            let slot = if now >= at(today) {
                at(today)
            } else {
                today.pred_opt().map_or(now, at)
            };
            last < slot
        }
    }
}

/// Enqueues every due task (one server does each, by row lock). Returns the jobs enqueued. A
/// task that cannot be enqueued is tried at the next tick, and the others are not held up.
pub async fn tick(db: &PgPool) -> sqlx::Result<Vec<&'static str>> {
    let mut out = Vec::new();
    for t in TASKS {
        match tick_task(db, t).await {
            Ok(true) => out.push(t.job),
            Ok(false) => {}
            Err(e) => tracing::warn!(error = %e, task = t.name, "checks: could not queue a task"),
        }
    }
    Ok(out)
}

/// Enqueues `t` if it is due (and no other server is at it).
async fn tick_task(db: &PgPool, t: &Task) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    // A nightly task first waits for its night; a repeating one runs now.
    let first = match t.when {
        When::Daily(..) => "now()",
        When::Every(_) => "'-infinity'::timestamptz",
    };
    sqlx::query(&format!(
        "INSERT INTO ops_schedule (task, last_run_at) VALUES ($1, {first})
         ON CONFLICT (task) DO NOTHING"
    ))
    .bind(t.name)
    .execute(&mut *tx)
    .await?;
    let locked: bool =
        sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtext('ops_schedule:' || $1))")
            .bind(t.name)
            .fetch_one(&mut *tx)
            .await?;
    if !locked {
        return Ok(false);
    }
    let last: Option<DateTime<Utc>> = sqlx::query_scalar(
        "SELECT NULLIF(last_run_at, '-infinity') FROM ops_schedule WHERE task = $1",
    )
    .bind(t.name)
    .fetch_one(&mut *tx)
    .await?;
    let due = due(t.when, last, Utc::now());
    if due {
        let sites: Vec<Option<uuid::Uuid>> = if t.per_site {
            sqlx::query_scalar("SELECT id FROM site ORDER BY created_at, id")
                .fetch_all(&mut *tx)
                .await?
                .into_iter()
                .map(Some)
                .collect()
        } else {
            vec![None]
        };
        for site in sites {
            jobs::enqueue(
                &mut *tx,
                Job::new(t.job, serde_json::json!({}))
                    .dedupe(t.job)
                    .site(site),
            )
            .await?;
        }
        sqlx::query("UPDATE ops_schedule SET last_run_at = now() WHERE task = $1")
            .bind(t.name)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(due)
}

/// The job handlers for everything here, plus search and notifications.
pub fn handlers(h: Handlers, config: &crate::Config) -> Handlers {
    let h = crate::search::handlers(h);
    let h = crate::notifications::handlers(h);
    let h = traffic::handlers(h);
    let h = links::handlers(h);
    let h = pdf::handlers(h);
    let h = axe::handlers(h, config);
    let h = crate::listings::handlers(h);
    retention::handlers(h)
}

/// Starts the scheduler (every 15s) and the traffic flusher (every 60s). Settings that other
/// modules read on every request are refreshed with each flush.
pub fn spawn(db: PgPool) {
    let d = db.clone();
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(15));
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            if let Err(e) = tick(&d).await {
                tracing::warn!(error = %e, "checks: scheduler tick failed");
            }
        }
    });
    tokio::spawn(async move {
        crate::settings::runtime::refresh(&db).await;
        let mut every = tokio::time::interval(Duration::from_secs(60));
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        every.tick().await;
        loop {
            every.tick().await;
            if let Err(e) = traffic::flush(&db).await {
                tracing::warn!(error = %e, "checks: traffic flush failed");
            }
            crate::settings::runtime::refresh(&db).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn nightly_tasks_run_once_a_night() {
        let at = |d, h, m| Utc.with_ymd_and_hms(2026, 12, d, h, m, 0).unwrap();
        let w = When::Daily(2, 0);
        let utc = jiff::tz::TimeZone::UTC;
        let due = |w, last, now| due_in(w, last, now, &utc);
        assert!(!due(w, Some(at(4, 2, 0)), at(4, 9, 0)));
        assert!(due(w, Some(at(3, 2, 0)), at(4, 2, 1)));
        assert!(!due(w, Some(at(3, 23, 0)), at(4, 1, 59)));
        assert!(due(w, Some(at(3, 1, 0)), at(4, 1, 59)));
        assert!(due(w, None, at(4, 1, 0)));
        let e = When::Every(Duration::from_secs(60));
        assert!(due(e, Some(at(4, 1, 0)), at(4, 1, 1)));
        assert!(!due(e, Some(at(4, 1, 0)), at(4, 1, 0)));
    }

    #[test]
    fn nightly_tasks_follow_the_site_clock() {
        // 2:00 am in Los Angeles is 10:00 UTC in December.
        let la = crate::fmt::tz("America/Los_Angeles");
        let at = |d, h, m| Utc.with_ymd_and_hms(2026, 12, d, h, m, 0).unwrap();
        let w = When::Daily(2, 0);
        assert!(!due_in(w, Some(at(3, 10, 0)), at(4, 9, 59), &la));
        assert!(due_in(w, Some(at(3, 10, 0)), at(4, 10, 0), &la));
        assert!(!due_in(w, Some(at(4, 10, 0)), at(4, 23, 0), &la));
    }
}
