# Background jobs

Anything slow (image derivatives today; link checks and scans next) runs on a
Postgres-backed queue, never in a request. The code is `crates/baseline/src/jobs.rs`;
the table is `job` (migration 0400).

## Queue a job

```rust
use crate::jobs::{self, Job};

// In the same transaction as the change that needs it, or on the pool.
jobs::enqueue(&mut *tx, Job::new("links.check", json!({"item": id}))
    .dedupe(format!("links.check:{id}"))   // optional: one waiting job per key
    .delay(Duration::from_secs(30))        // optional
    .attempts(3))                          // optional, default 5
    .await?;
```

## Handle it

Register a handler per kind where the server starts (`lib.rs`, next to
`media::handlers`):

```rust
let handlers = media::handlers(jobs::Handlers::new())
    .on("links.check", |db, payload| Box::pin(async move { links::check(&db, &payload).await }));
jobs::spawn_worker(db.clone(), handlers, jobs::WorkerConfig::default());
```

CPU-heavy work belongs in `tokio::task::spawn_blocking` inside the handler.

## Rules

| | |
|---|---|
| Claiming | `UPDATE … WHERE id = (SELECT … FOR UPDATE SKIP LOCKED LIMIT 1)`: one due job at a time, any number of server processes. A worker only claims kinds it has a handler for. |
| Delivery | At least once. A worker that dies leaves its lock; after `WorkerConfig::stale` (10 minutes) another takes the job. Make handlers idempotent. |
| Success | The job row is deleted. |
| Failure | The error goes in `last_error`; the job runs again after `2^attempt` seconds (capped at an hour). After `max_attempts` it gets `failed_at` and stays for people to see. A panic counts as a failure. |
| Dedupe | Jobs with the same `dedupe_key` collapse while waiting. If the same work is queued again while one runs, the new job replaces any retry. |
| Waking | `enqueue` wakes this process's worker at once; jobs queued by other processes are found by polling (`WorkerConfig::poll`, 1s). |
| Tests | `jobs::drain(&db, &handlers)` runs every due job now. |

Failed jobs: `SELECT kind, payload, last_error, failed_at FROM job WHERE failed_at IS NOT NULL`.
