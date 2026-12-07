//! Scheduled jobs (API 1.2): each `[[job]]` runs on its schedule, on the site's clock, through
//! the existing job queue.
//!
//! - [`TICK_JOB`] runs every minute for each site (`checks::TASKS`). It queues
//!   [`RUN_JOB`] for every job of an extension that is on whose time has come, and moves its
//!   `next_at` on, so a job never runs twice for one slot (and a slot missed while the server
//!   was down runs once, not once per missed slot).
//! - [`RUN_JOB`] calls the extension's `jobs.run` in a sandbox with the job limits (fuel for
//!   about thirty seconds, 64 MB, the network to its declared hosts, its store, drafts as the
//!   person who installed it) and a thirty-second deadline on top. It is not retried: the next
//!   slot is the retry. How it went is kept on `extension_job` and shown on E02.
use super::{DbHost, live};
use crate::jobs::{self, Handlers, Job};
use crate::timing;
use baseline_ext::{Limits, Runtime};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::json;
use sqlx::{PgConnection, PgPool};
use std::time::Duration;
use uuid::Uuid;

pub const TICK_JOB: &str = "extensions.cron";
pub const RUN_JOB: &str = "extensions.job";
/// On top of fuel: a job waiting on the network gives up after this.
pub const DEADLINE: Duration = Duration::from_secs(30);

/// When `schedule` next fires after `now`, on the site's clock.
pub fn next_at(schedule: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    use crate::admin::content::fmt::{from_local, local, site_zone_name, tz};
    let zone = tz(&site_zone_name());
    let s = baseline_ext::cron::Schedule::parse(schedule).ok()?;
    let next = s.next_after(local(now, &zone))?;
    from_local(next, &zone)
}

/// Writes an extension's jobs at install.
pub async fn install(
    conn: &mut PgConnection,
    site: Uuid,
    ext: &str,
    jobs: &[baseline_ext::manifest::JobDef],
) -> sqlx::Result<()> {
    let now = Utc::now();
    for j in jobs {
        timing::db(
            sqlx::query(
                "INSERT INTO extension_job (site_id, extension, name, title, schedule, next_at)
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(site)
            .bind(ext)
            .bind(&j.name)
            .bind(j.title.trim())
            .bind(&j.schedule)
            .bind(next_at(&j.schedule, now))
            .execute(&mut *conn),
        )
        .await?;
    }
    Ok(())
}

/// Brings an extension's jobs up to date after an update: dropped jobs go, kept ones keep how
/// they last went (and their next slot, unless the schedule changed), new ones are added.
pub async fn sync(
    conn: &mut PgConnection,
    site: Uuid,
    ext: &str,
    jobs: &[baseline_ext::manifest::JobDef],
) -> sqlx::Result<()> {
    let keep: Vec<String> = jobs.iter().map(|j| j.name.clone()).collect();
    timing::db(
        sqlx::query(
            "DELETE FROM extension_job WHERE site_id = $1 AND extension = $2 AND name <> ALL ($3)",
        )
        .bind(site)
        .bind(ext)
        .bind(&keep)
        .execute(&mut *conn),
    )
    .await?;
    let now = Utc::now();
    let mut new = Vec::new();
    for j in jobs {
        let n = timing::db(
            sqlx::query(
                "UPDATE extension_job SET title = $4,
                        next_at = CASE WHEN schedule = $5 THEN next_at ELSE $6 END, schedule = $5
                  WHERE site_id = $1 AND extension = $2 AND name = $3",
            )
            .bind(site)
            .bind(ext)
            .bind(&j.name)
            .bind(j.title.trim())
            .bind(&j.schedule)
            .bind(next_at(&j.schedule, now))
            .execute(&mut *conn),
        )
        .await?
        .rows_affected();
        if n == 0 {
            new.push(j.clone());
        }
    }
    install(conn, site, ext, &new).await
}

/// One job as E02 and `extensions.get` show it.
#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct JobView {
    pub name: String,
    pub title: String,
    pub schedule: String,
    pub next_at: Option<DateTime<Utc>>,
    pub last_started_at: Option<DateTime<Utc>>,
    pub last_finished_at: Option<DateTime<Utc>>,
    /// never, running, ok or failed.
    pub last_status: String,
    pub last_note: String,
    pub last_error: String,
    pub failures: i32,
    /// Waiting in the job queue to run (its slot came, or someone pressed Run now).
    pub queued: bool,
}

pub async fn list(db: &PgPool, site: Uuid, ext: &str) -> sqlx::Result<Vec<JobView>> {
    timing::db(
        sqlx::query_as(
            "SELECT j.name, j.title, j.schedule, j.next_at, j.last_started_at, j.last_finished_at,
                    j.last_status, j.last_note, j.last_error, j.failures,
                    EXISTS (SELECT 1 FROM job q
                             WHERE q.kind = 'extensions.job' AND q.failed_at IS NULL
                               AND q.locked_at IS NULL
                               AND q.dedupe_key = 'extensions.job:' || j.extension || ':'
                                                  || j.name || '@' || j.site_id) AS queued
               FROM extension_job j WHERE j.site_id = $1 AND j.extension = $2 ORDER BY j.name",
        )
        .bind(site)
        .bind(ext)
        .fetch_all(db),
    )
    .await
}

pub fn handlers(h: Handlers) -> Handlers {
    h.on(TICK_JOB, |db, _| {
        Box::pin(async move { tick(&db).await.map(|_| ()) })
    })
    .on(RUN_JOB, |db, payload| {
        Box::pin(async move {
            let ext = payload["extension"].as_str().unwrap_or("").to_owned();
            let job = payload["job"].as_str().unwrap_or("").to_owned();
            run(&db, &ext, &job).await
        })
    })
}

/// The queue's dedupe key for a job (the queue adds `@<site>` itself).
fn queued_key(ext: &str, name: &str) -> String {
    format!("{RUN_JOB}:{ext}:{name}")
}

/// Queues one job now (E02's Run now, `extensions.jobs.run`), once: pressing again while it
/// waits does nothing. `Ok(false)` when it was already waiting.
pub async fn run_now(
    db: &PgPool,
    site: Uuid,
    ext: &str,
    name: &str,
) -> Result<bool, crate::auth::ApiError> {
    use crate::auth::ApiError;
    let row: Option<bool> = timing::db(
        sqlx::query_scalar(
            "SELECT e.enabled FROM extension_job j
               JOIN extension e ON e.site_id = j.site_id AND e.name = j.extension
              WHERE j.site_id = $1 AND j.extension = $2 AND j.name = $3",
        )
        .bind(site)
        .bind(ext)
        .bind(name)
        .fetch_optional(db),
    )
    .await?;
    match row {
        None => Err(ApiError::not_found("Job")),
        Some(false) => Err(ApiError::conflict(
            "extension_off",
            "The extension is off. Turn it on to run its jobs.",
        )),
        Some(true) => {
            let id = jobs::enqueue(
                db,
                Job::new(RUN_JOB, json!({"extension": ext, "job": name}))
                    .site(Some(site))
                    .attempts(1)
                    .dedupe(queued_key(ext, name)),
            )
            .await?;
            Ok(id.is_some())
        }
    }
}

/// Queues the jobs that are due on this site. Returns how many.
pub async fn tick(db: &PgPool) -> anyhow::Result<usize> {
    let site = crate::sites::id(db).await?;
    let now = Utc::now();
    let mut tx = db.begin().await?;
    let due: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT j.extension, j.name, j.schedule FROM extension_job j
           JOIN extension e ON e.site_id = j.site_id AND e.name = j.extension
          WHERE j.site_id = $1 AND e.enabled AND j.next_at <= $2
          FOR UPDATE OF j SKIP LOCKED",
    )
    .bind(site)
    .bind(now)
    .fetch_all(&mut *tx)
    .await?;
    for (ext, name, schedule) in &due {
        jobs::enqueue(
            &mut *tx,
            Job::new(RUN_JOB, json!({"extension": ext, "job": name}))
                .site(Some(site))
                .attempts(1)
                .dedupe(queued_key(ext, name)),
        )
        .await?;
        sqlx::query(
            "UPDATE extension_job SET next_at = $4 WHERE site_id = $1 AND extension = $2 AND name = $3",
        )
        .bind(site)
        .bind(ext)
        .bind(name)
        .bind(next_at(schedule, now))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(due.len())
}

/// Runs one job now and records how it went. Never fails the queue's job: the next slot retries.
pub async fn run(db: &PgPool, ext: &str, job: &str) -> anyhow::Result<()> {
    let site = crate::sites::id(db).await?;
    let mut conn = db.acquire().await?;
    let Some(live) = live(&mut conn, site, ext)
        .await
        .map_err(|p| anyhow::anyhow!("{}", p.title))?
    else {
        return Ok(()); // turned off or removed since it was queued
    };
    let n = sqlx::query(
        "UPDATE extension_job SET last_status = 'running', last_started_at = now()
          WHERE site_id = $1 AND extension = $2 AND name = $3",
    )
    .bind(site)
    .bind(ext)
    .bind(job)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if n == 0 {
        return Ok(());
    }
    let installer: Option<Uuid> =
        sqlx::query_scalar("SELECT installed_by FROM extension WHERE site_id = $1 AND name = $2")
            .bind(site)
            .bind(ext)
            .fetch_one(&mut *conn)
            .await?;
    let out = match live
        .loaded(&mut conn, site)
        .await
        .map_err(|p| anyhow::anyhow!("{}", p.title))?
    {
        Ok(loaded) => {
            let host = DbHost::new(
                db,
                site,
                live.scope(),
                crate::content::actor::Actor::system(installer.unwrap_or(Uuid::nil())),
                live.settings.to_string(),
            );
            match tokio::time::timeout(
                DEADLINE,
                Runtime::global().run_job(&loaded, job, Box::new(host), Limits::JOB),
            )
            .await
            {
                Ok(r) => r,
                Err(_) => Err(baseline_ext::ExtError::Trap(format!(
                    "It ran for more than {} seconds and was stopped.",
                    DEADLINE.as_secs()
                ))),
            }
        }
        Err(e) => Err(e),
    };
    match &out {
        Ok(note) => {
            sqlx::query(
                "UPDATE extension_job SET last_status = 'ok', last_finished_at = now(),
                        last_note = $4, last_error = '', failures = 0
                  WHERE site_id = $1 AND extension = $2 AND name = $3",
            )
            .bind(site)
            .bind(ext)
            .bind(job)
            .bind(note.chars().take(300).collect::<String>())
            .execute(&mut *conn)
            .await?;
        }
        Err(e) => {
            tracing::warn!(extension = ext, job, error = %e, "extensions: a scheduled job failed");
            sqlx::query(
                "UPDATE extension_job SET last_status = 'failed', last_finished_at = now(),
                        last_error = $4, failures = failures + 1
                  WHERE site_id = $1 AND extension = $2 AND name = $3",
            )
            .bind(site)
            .bind(ext)
            .bind(job)
            // The extension's own words when it gave a reason; ours otherwise.
            .bind(
                match e {
                    baseline_ext::ExtError::Guest(why) => why.clone(),
                    other => other.to_string(),
                }
                .trim_end_matches('.')
                .chars()
                .take(300)
                .collect::<String>(),
            )
            .execute(&mut *conn)
            .await?;
            if e.is_trap() {
                let _ = super::trapped(&mut conn, site, ext, &e.to_string()).await;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::sites::scope;
    use crate::sites::tests::two;
    use base64::Engine;
    use chrono::{TimeZone, Utc};
    use serde_json::json;

    #[test]
    fn the_next_slot_follows_the_schedule() {
        let now = Utc.with_ymd_and_hms(2026, 12, 6, 13, 10, 0).unwrap();
        assert_eq!(
            super::next_at("0 2 * * *", now),
            Some(Utc.with_ymd_and_hms(2026, 12, 7, 2, 0, 0).unwrap())
        );
        assert_eq!(
            super::next_at("@hourly", now),
            Some(Utc.with_ymd_and_hms(2026, 12, 6, 14, 0, 0).unwrap())
        );
        assert_eq!(super::next_at("nonsense", now), None);
    }

    #[tokio::test]
    async fn due_jobs_are_queued_once_per_site_and_failures_show_on_e02() {
        let t = two().await;
        t.admin_of(t.b).await;
        let pkg = base64::engine::general_purpose::STANDARD
            .encode(super::super::tests::fixture("hello.bext"));
        for host in ["portalder.gov", "parks.portalder.gov"] {
            let (s, body) = t
                .send(
                    "POST",
                    host,
                    "/api/v1/extensions",
                    Some(json!({"package": pkg})),
                )
                .await;
            assert!(s.is_success(), "{body}");
        }
        // A job due an hour ago on A, one not yet due on B.
        sqlx::query(
            "INSERT INTO extension_job (site_id, extension, name, title, schedule, next_at)
             VALUES ($1, 'hello', 'refresh', 'Refresh', '@hourly', now() - interval '1 hour'),
                    ($2, 'hello', 'refresh', 'Refresh', '@hourly', now() + interval '1 hour')",
        )
        .bind(t.a)
        .bind(t.b)
        .execute(&t.db)
        .await
        .unwrap();
        assert_eq!(scope(t.a, super::tick(&t.db)).await.unwrap(), 1);
        assert_eq!(scope(t.b, super::tick(&t.db)).await.unwrap(), 0);
        // The slot moved on: a second tick queues nothing.
        assert_eq!(scope(t.a, super::tick(&t.db)).await.unwrap(), 0);
        let queued: Vec<(Option<uuid::Uuid>, serde_json::Value)> =
            sqlx::query_as("SELECT site_id, payload FROM job WHERE kind = 'extensions.job'")
                .fetch_all(&t.db)
                .await
                .unwrap();
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].0, Some(t.a));
        assert_eq!(queued[0].1["job"], "refresh");
        let next: chrono::DateTime<Utc> =
            sqlx::query_scalar("SELECT next_at FROM extension_job WHERE site_id = $1")
                .bind(t.a)
                .fetch_one(&t.db)
                .await
                .unwrap();
        assert!(next > Utc::now());

        // Hello has no job called refresh: the run fails, and E02 says so (the queue's copy
        // is taken, as a worker would).
        sqlx::query("DELETE FROM job").execute(&t.db).await.unwrap();
        scope(t.a, super::run(&t.db, "hello", "refresh"))
            .await
            .unwrap();
        let (_, e02) = t.get("portalder.gov", "/admin/extend/hello").await;
        assert!(
            e02.contains("Scheduled jobs") && e02.contains("Failed "),
            "{e02}"
        );
        assert!(e02.contains("Hello has no job called refresh"), "{e02}");
        let (_, b02) = t.get("parks.portalder.gov", "/admin/extend/hello").await;
        assert!(b02.contains("Not run yet"), "B's job is B's own");

        // Turned off: nothing is queued even when due.
        sqlx::query("UPDATE extension_job SET next_at = now() - interval '1 minute'")
            .execute(&t.db)
            .await
            .unwrap();
        t.send(
            "POST",
            "portalder.gov",
            "/api/v1/extensions/hello/disable",
            Some(json!({})),
        )
        .await;
        sqlx::query("DELETE FROM job").execute(&t.db).await.unwrap();
        assert_eq!(scope(t.a, super::tick(&t.db)).await.unwrap(), 0);
    }
}
