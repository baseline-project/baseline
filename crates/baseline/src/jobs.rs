//! A small Postgres-backed job queue, with a worker task in the server process.
//!
//! Anything slow (image derivatives, link checks, scans) is queued here instead of being done
//! in a request. Jobs live in the `job` table (migration 0400); a worker claims one due job at a
//! time with `SELECT … FOR UPDATE SKIP LOCKED`, so several server processes can share a queue.
//!
//! ```ignore
//! // Queue it, in the same transaction as the change that needs it (or on the pool).
//! jobs::enqueue(&mut *tx, jobs::Job::new("media.derive", json!({"id": id}))
//!     .dedupe(format!("media.derive:{id}"))).await?;
//!
//! // At start-up, once: a handler per kind, then the worker.
//! let handlers = jobs::Handlers::new().on("media.derive", |db, payload| {
//!     Box::pin(async move { media::derive::run(&db, payload).await })
//! });
//! jobs::spawn_worker(db, handlers, jobs::WorkerConfig::default());
//! ```
//!
//! - **At least once.** A handler can run twice for one job (a worker dies mid-job and its lock
//!   goes stale), so make handlers idempotent.
//! - **Retries.** A handler's `Err` is kept in `last_error` and the job runs again after a
//!   backoff (`2^attempts` seconds, capped at an hour) until `max_attempts` (default 5); then
//!   `failed_at` is set and the job stays for people to see. Success deletes the job.
//! - **Dedupe.** Jobs with the same `dedupe_key` collapse while waiting: enqueueing one that is
//!   already queued (and not yet running) does nothing.
//! - **Kinds.** A worker only claims kinds it has a handler for, so a new kind can be rolled out
//!   one process at a time.
//! - **Waking.** `enqueue` on this process wakes its worker at once; jobs queued elsewhere are
//!   found by polling (`WorkerConfig::poll`, default 1s).
//! - **Stale locks.** A job locked for longer than `WorkerConfig::stale` (default 10 minutes) is
//!   treated as abandoned and claimed again.

use serde_json::Value;
use sqlx::{PgExecutor, PgPool};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use tokio::sync::Notify;
use uuid::Uuid;

/// A job to queue.
#[derive(Clone, Debug)]
pub struct Job {
    pub kind: String,
    pub payload: Value,
    /// Delay before the first run.
    pub delay: Duration,
    pub max_attempts: i32,
    pub dedupe_key: Option<String>,
    /// The site the job is for: by default the site of the request (or scope) that queues it.
    /// The handler runs in that site's scope (`crate::sites`).
    pub site: Option<Uuid>,
}

impl Job {
    pub fn new(kind: impl Into<String>, payload: Value) -> Self {
        Job {
            kind: kind.into(),
            payload,
            delay: Duration::ZERO,
            max_attempts: 5,
            dedupe_key: None,
            site: crate::sites::current(),
        }
    }
    /// For `site` (scheduled work queued once per site), or the install (`None`).
    pub fn site(mut self, site: Option<Uuid>) -> Self {
        self.site = site;
        self
    }
    pub fn dedupe(mut self, key: impl Into<String>) -> Self {
        self.dedupe_key = Some(key.into());
        self
    }
    pub fn delay(mut self, d: Duration) -> Self {
        self.delay = d;
        self
    }
    pub fn attempts(mut self, n: i32) -> Self {
        self.max_attempts = n.max(1);
        self
    }
}

static WAKE: LazyLock<Arc<Notify>> = LazyLock::new(|| Arc::new(Notify::new()));

/// Queue a job. Returns its id, or `None` when a job with the same dedupe key is already waiting.
pub async fn enqueue<'e>(db: impl PgExecutor<'e>, job: Job) -> sqlx::Result<Option<i64>> {
    // The same work on two sites is two jobs.
    let dedupe = match (&job.dedupe_key, job.site) {
        (Some(k), Some(site)) => Some(format!("{k}@{site}")),
        (k, _) => k.clone(),
    };
    let id: Option<i64> = sqlx::query_scalar(
        "INSERT INTO job (kind, payload, run_at, max_attempts, dedupe_key, site_id)
         VALUES ($1, $2, now() + make_interval(secs => $3), $4, $5, $6)
         ON CONFLICT (dedupe_key) WHERE dedupe_key IS NOT NULL AND locked_at IS NULL AND failed_at IS NULL
         DO NOTHING
         RETURNING id",
    )
    .bind(&job.kind)
    .bind(&job.payload)
    .bind(job.delay.as_secs_f64())
    .bind(job.max_attempts)
    .bind(&dedupe)
    .bind(job.site)
    .fetch_optional(db)
    .await?;
    WAKE.notify_one();
    Ok(id)
}

/// A claimed job, as a handler sees it.
#[derive(Clone, Debug)]
pub struct Claimed {
    pub id: i64,
    pub kind: String,
    pub payload: Value,
    /// 1 on the first run.
    pub attempt: i32,
    pub max_attempts: i32,
    /// The site it runs for; `None`: the install.
    pub site: Option<Uuid>,
}

pub type HandlerFuture = Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send>>;
type HandlerFn = Arc<dyn Fn(PgPool, Value) -> HandlerFuture + Send + Sync>;

/// The handlers a worker runs, by job kind.
#[derive(Clone, Default)]
pub struct Handlers(HashMap<String, HandlerFn>);

impl Handlers {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn on<F>(mut self, kind: &str, f: F) -> Self
    where
        F: Fn(PgPool, Value) -> HandlerFuture + Send + Sync + 'static,
    {
        self.0.insert(kind.to_string(), Arc::new(f));
        self
    }
    pub fn kinds(&self) -> Vec<String> {
        let mut k: Vec<String> = self.0.keys().cloned().collect();
        k.sort();
        k
    }
}

#[derive(Clone, Debug)]
pub struct WorkerConfig {
    /// How often to look for jobs queued by other processes.
    pub poll: Duration,
    /// A lock this old is abandoned.
    pub stale: Duration,
    /// Shown in `locked_by`.
    pub name: String,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        WorkerConfig {
            poll: Duration::from_secs(1),
            stale: Duration::from_secs(600),
            name: format!("pid-{}", std::process::id()),
        }
    }
}

/// Claim the oldest due job of one of `kinds`, if any.
pub async fn claim(
    db: &PgPool,
    kinds: &[String],
    cfg: &WorkerConfig,
) -> sqlx::Result<Option<Claimed>> {
    // A job whose worker died mid-run (killed, out of memory) never reached `finish`, so
    // its attempts were never checked: left alone it would be taken over and kill the next
    // worker too, for ever. Once it has used its attempts, it has failed.
    sqlx::query(
        "UPDATE job SET failed_at = now(), locked_at = NULL, locked_by = NULL,
                last_error = 'The server stopped while running this, each time it was tried.'
          WHERE kind = ANY ($1) AND failed_at IS NULL AND attempts >= max_attempts
            AND locked_at < now() - make_interval(secs => $2)",
    )
    .bind(kinds)
    .bind(cfg.stale.as_secs_f64())
    .execute(db)
    .await?;
    let row: Option<(i64, String, Value, i32, i32, Option<Uuid>)> = sqlx::query_as(
        "UPDATE job SET locked_at = now(), locked_by = $3, attempts = attempts + 1
          WHERE id = (
                SELECT id FROM job
                 WHERE kind = ANY ($1) AND failed_at IS NULL AND run_at <= now()
                   AND attempts < max_attempts
                   AND (locked_at IS NULL OR locked_at < now() - make_interval(secs => $2))
                 ORDER BY run_at, id
                 FOR UPDATE SKIP LOCKED
                 LIMIT 1)
         RETURNING id, kind, payload, attempts, max_attempts, site_id",
    )
    .bind(kinds)
    .bind(cfg.stale.as_secs_f64())
    .bind(&cfg.name)
    .fetch_optional(db)
    .await?;
    Ok(
        row.map(|(id, kind, payload, attempt, max_attempts, site)| Claimed {
            id,
            kind,
            payload,
            attempt,
            max_attempts,
            site,
        }),
    )
}

/// Seconds before retry `attempt` (1-based): 2, 4, 8 … up to an hour.
pub fn backoff(attempt: i32) -> f64 {
    2f64.powi(attempt.clamp(1, 12)).min(3600.0)
}

/// Record how a claimed job went: delete it, schedule a retry, or mark it failed.
pub async fn finish(db: &PgPool, job: &Claimed, result: &anyhow::Result<()>) -> sqlx::Result<()> {
    match result {
        Ok(()) => {
            sqlx::query("DELETE FROM job WHERE id = $1")
                .bind(job.id)
                .execute(db)
                .await?;
        }
        Err(e) if job.attempt < job.max_attempts => {
            // If the same work was queued again while this ran, that job replaces the retry.
            let n = sqlx::query(
                "UPDATE job SET locked_at = NULL, locked_by = NULL, last_error = $2,
                        run_at = now() + make_interval(secs => $3)
                  WHERE id = $1
                    AND NOT EXISTS (SELECT 1 FROM job o
                                     WHERE o.dedupe_key = job.dedupe_key AND o.id <> job.id
                                       AND o.locked_at IS NULL AND o.failed_at IS NULL)",
            )
            .bind(job.id)
            .bind(format!("{e:#}"))
            .bind(backoff(job.attempt))
            .execute(db)
            .await?
            .rows_affected();
            if n == 0 {
                sqlx::query("DELETE FROM job WHERE id = $1")
                    .bind(job.id)
                    .execute(db)
                    .await?;
            }
        }
        Err(e) => {
            sqlx::query(
                "UPDATE job SET locked_at = NULL, locked_by = NULL, last_error = $2, failed_at = now()
                  WHERE id = $1",
            )
            .bind(job.id)
            .bind(format!("{e:#}"))
            .execute(db)
            .await?;
        }
    }
    Ok(())
}

/// Claim and run one job. `Ok(false)` when nothing was due.
pub async fn run_one(db: &PgPool, handlers: &Handlers, cfg: &WorkerConfig) -> sqlx::Result<bool> {
    let kinds = handlers.kinds();
    let Some(job) = claim(db, &kinds, cfg).await? else {
        return Ok(false);
    };
    let result = match handlers.0.get(&job.kind) {
        Some(h) => {
            // A panicking handler is a failed attempt, not a dead worker.
            // In the scope of the job's site; install-wide jobs run unscoped.
            let run = h(db.clone(), job.payload.clone());
            let run: HandlerFuture = match job.site {
                Some(site) => Box::pin(crate::sites::scope(site, run)),
                None => run,
            };
            match tokio::spawn(run).await {
                Ok(r) => r,
                Err(e) => Err(anyhow::anyhow!("job panicked: {e}")),
            }
        }
        None => Err(anyhow::anyhow!("no handler for {}", job.kind)),
    };
    if let Err(e) = &result {
        tracing::warn!(job = job.id, kind = %job.kind, attempt = job.attempt, error = %e, "job failed");
    }
    finish(db, &job, &result).await?;
    Ok(true)
}

/// Run every due job now, until none is left (tests, and the CLI).
pub async fn drain(db: &PgPool, handlers: &Handlers) -> sqlx::Result<usize> {
    let cfg = WorkerConfig::default();
    let mut n = 0;
    while run_one(db, handlers, &cfg).await? {
        n += 1;
    }
    Ok(n)
}

/// Start the worker task: one job at a time, woken by `enqueue` or the poll.
pub fn spawn_worker(db: PgPool, handlers: Handlers, cfg: WorkerConfig) {
    tokio::spawn(async move {
        let wake = WAKE.clone();
        loop {
            match run_one(&db, &handlers, &cfg).await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => tracing::warn!(error = %e, "job queue unavailable"),
            }
            tokio::select! {
                _ = wake.notified() => {}
                _ = tokio::time::sleep(cfg.poll) => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn backoff_grows_and_caps() {
        assert_eq!(backoff(1), 2.0);
        assert_eq!(backoff(3), 8.0);
        assert_eq!(backoff(40), 3600.0);
    }

    async fn db() -> Option<PgPool> {
        let url = std::env::var("DATABASE_URL").ok()?;
        let db = PgPool::connect(&url).await.ok()?;
        crate::db::migrate(&db).await.ok()?;
        Some(db)
    }

    #[tokio::test]
    async fn retries_then_fails_and_dedupes() {
        let Some(db) = db().await else { return };
        let kind = format!("test.{}", uuid::Uuid::now_v7());
        let key = format!("{kind}:1");
        let a = enqueue(
            &db,
            Job::new(&kind, serde_json::json!({"n": 1}))
                .dedupe(&key)
                .attempts(2),
        )
        .await
        .unwrap();
        assert!(a.is_some());
        let b = enqueue(&db, Job::new(&kind, serde_json::json!({})).dedupe(&key))
            .await
            .unwrap();
        assert!(
            b.is_none(),
            "a waiting job with the same key is not queued twice"
        );

        static RUNS: AtomicUsize = AtomicUsize::new(0);
        let h = Handlers::new().on(&kind, |_db, payload| {
            Box::pin(async move {
                RUNS.fetch_add(1, Ordering::SeqCst);
                anyhow::ensure!(payload["n"] == 2, "not yet");
                Ok(())
            })
        });
        let cfg = WorkerConfig::default();
        assert!(run_one(&db, &h, &cfg).await.unwrap());
        // Backing off: not due yet.
        assert!(!run_one(&db, &h, &cfg).await.unwrap());
        sqlx::query("UPDATE job SET run_at = now() WHERE kind = $1")
            .bind(&kind)
            .execute(&db)
            .await
            .unwrap();
        assert!(run_one(&db, &h, &cfg).await.unwrap());
        let (failed, err): (bool, Option<String>) =
            sqlx::query_as("SELECT failed_at IS NOT NULL, last_error FROM job WHERE kind = $1")
                .bind(&kind)
                .fetch_one(&db)
                .await
                .unwrap();
        assert!(failed);
        assert_eq!(err.as_deref(), Some("not yet"));
        assert_eq!(RUNS.load(Ordering::SeqCst), 2);
        sqlx::query("DELETE FROM job WHERE kind = $1")
            .bind(&kind)
            .execute(&db)
            .await
            .unwrap();
    }

    /// A job that takes the server down with it (out of memory, say) never reaches `finish`.
    /// It used to be taken over again after every restart; now its attempts run out.
    #[tokio::test]
    async fn a_job_whose_worker_dies_runs_out_of_attempts() {
        let Some(db) = db().await else { return };
        let kind = format!("test.{}", uuid::Uuid::now_v7());
        enqueue(&db, Job::new(&kind, serde_json::json!({})).attempts(2))
            .await
            .unwrap();
        let kinds = vec![kind.clone()];
        // Stale at once, as if each worker that claimed it had died.
        let cfg = WorkerConfig {
            stale: Duration::ZERO,
            ..WorkerConfig::default()
        };
        assert!(claim(&db, &kinds, &cfg).await.unwrap().is_some());
        assert!(claim(&db, &kinds, &cfg).await.unwrap().is_some());
        assert!(claim(&db, &kinds, &cfg).await.unwrap().is_none());
        // The next look marks it failed, for people to see.
        assert!(claim(&db, &kinds, &cfg).await.unwrap().is_none());
        let (failed, attempts): (bool, i32) =
            sqlx::query_as("SELECT failed_at IS NOT NULL, attempts FROM job WHERE kind = $1")
                .bind(&kind)
                .fetch_one(&db)
                .await
                .unwrap();
        assert!(failed);
        assert_eq!(attempts, 2);
        sqlx::query("DELETE FROM job WHERE kind = $1")
            .bind(&kind)
            .execute(&db)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn success_deletes_and_skip_locked_shares_work() {
        let Some(db) = db().await else { return };
        let kind = format!("test.{}", uuid::Uuid::now_v7());
        for n in 0..6 {
            enqueue(&db, Job::new(&kind, serde_json::json!({ "n": n })))
                .await
                .unwrap();
        }
        static DONE: AtomicUsize = AtomicUsize::new(0);
        let h = Handlers::new().on(&kind, |_db, _p| {
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                DONE.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        });
        // Two workers at once: each job runs exactly once.
        let (a, b) = tokio::join!(drain(&db, &h), drain(&db, &h));
        assert_eq!(a.unwrap() + b.unwrap(), 6);
        assert_eq!(DONE.load(Ordering::SeqCst), 6);
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM job WHERE kind = $1")
            .bind(&kind)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(left, 0);
    }
}
