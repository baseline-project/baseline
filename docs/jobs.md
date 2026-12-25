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

## Scheduled work (`crate::checks`)

`checks::spawn` looks every 15 seconds for what is due and enqueues it (one server per run, by
advisory lock; times are UTC). Add a task to `checks::TASKS`.

| Task | When | Job |
|---|---|---|
| Search sync | every minute, and at once when a page is published, unpublished or put in the trash | `search.sync` |
| Notifications | every 20 seconds | `notifications.sweep` |
| Traffic roll-up (R01, R05, visits) | every 5 minutes | `traffic.rollup` |
| Link checker (R03) | 2:00 | `links.check_all` |
| Form answers past their retention | 4:15 | `forms.retention` |
| Pages whose form token is a week old | 4:30 | `forms.refresh` |
| PDF check (R08) | 2:30 | `pdf.check_all` |
| Browser accessibility scan (R04, R09) | 3:00 | `axe.scan_all`, 15 pages a job |
| Privacy and retention (T11) | 4:00 | `retention.enforce` |

### Browser accessibility scans (axe-core in headless Chrome)

`checks::axe` writes each published page's stored HTML to a temporary file with a `<base href>`
pointing at this server, inlines axe-core and a runner for WCAG 2.2 A/AA, and runs headless
Chrome with `--dump-dom`; the violations become problems (rule `axe-<id>`) beside the Rust
checker's, so R04 groups them and R09 counts them. Changed pages first, at most
`BASELINE_AXE_MAX_PAGES` (300) a night.

| Variable | Default |
|---|---|
| `BASELINE_CHROME_PATH` | Chrome in `/Applications` on a Mac, else `/usr/bin/chromium`, `chromium-browser` or `google-chrome` |
| `BASELINE_AXE_PATH` | `tools/node_modules/axe-core/axe.min.js`, or `$AXE_CORE_MODULE/axe.min.js` |
| `BASELINE_AXE_SCAN` | `on`; `off` turns it off |

Without Chrome or axe-core the job does nothing, says why on the activity log (once a week), and
Site status shows "Not set up" with the reason. The container image has neither.

### The PDF check (R08)

`checks::pdf` reads PDFs with `lopdf`: readable text (fonts that draw text; images only is a
scan), tags (`/MarkInfo /Marked` and a structure tree), `/Alt` on every `/Figure`, a title
(info or XMP), `/Lang`, and a `/TU` name on every form field. It cannot judge reading order,
what alt text says, contrast or table headers, and an invisible OCR layer counts as text;
encrypted files are reported as damaged.
