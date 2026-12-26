# Performance

Every page answers in **under 50ms, measured in the browser**, for visitors in
the site's own region: p95 time to first byte (Navigation Timing
`responseStart - startTime`).

| Where the page comes from | Budget | Gate |
|---|---|---|
| Public pages: pre-rendered, served from a CDN edge | 50ms p95 browser TTFB | `tools/ttfb`, every deploy |
| Admin screens: the origin, in the editors' region | **15ms p99 server time per route** | `baseline-loadtest run`, every PR and every release |

The origin's 15ms is what's left of the 50ms once the network round trip,
TLS and the CDN hop are paid for. It's measured per route, at p99, under
load, with the reference site seeded.

## The gates

All in `.woodpecker/`. CI uses plain `cargo`.

**A release is a pipeline started by hand on `main`** (Woodpecker › the
repository › Run pipeline, branch `main`). It runs every gate below on every
page, and deploys only after they all pass. A push to `main` runs `check` only
and deploys nothing: the gates hold the shared runner for over an hour, so they
run once, for the release.

**`ci.yaml`: every PR, every push to main, and every release**

1. `check`: `cargo fmt --check`, `clippy -D warnings`, tests (against a
   `postgres:17` service). The only step a push to main runs.
2. `build-release`: release build; writes the route manifest to `target/routes.json`.
3. `seed`: the reference site (fails if it takes over 60s).
4. `serve`: the release binary against the postgres service (detached).
5. `loadtest`: **fails if any route's p99 server time is over 15ms**, or any
   request errors. 2s per route on PRs, 5s on a release, 8 connections.
6. `axe`: **zero WCAG 2.2 A/AA violations** on every registered HTML route,
   checked three times per page: at rest, with `:hover` forced on every
   interactive element, and with `:focus`/`:focus-visible` forced.
7. `lighthouse`: **100 in performance, accessibility, best practices and
   SEO**, mobile profile, every registered HTML route. The log names the
   audits each failing page lost. Admin scripts load `async`, not `defer`:
   a deferred script runs in the same task as Chrome's first style and
   layout, so Lighthouse's simulation counted that whole task as the
   script's and, on the runner's slower CPU, as blocking time (0.97–0.99 on
   pages that scored 1 elsewhere). Each script waits for the page to be
   parsed itself.

To keep the shared runner free, on PRs `axe` and `lighthouse` run only when
templates, the UI kit, routes or the tools change, and then only on the
routes whose `templates` changed. A change in `crates/baseline-ui/` scans
`/_kit` (which renders every component); a change to a base layout or to the
tools scans everything. A release always scans everything.

**`deploy.yaml`: a release, after `ci`**

1. `build`: the release binary, as the `Dockerfile`'s build stage builds it.
2. `image`: the container image from that binary, without Docker or
   privileges (`deploy/image-from-binary.sh`, with crane): the
   `Dockerfile`'s runtime stage, distroless and non-root, in `image.tar`.
   There is no registry.
3. `deploy`: sends the image and `deploy/` to the server over SSH, where
   `deploy/release-steps` applies database updates, health-checks the new
   build, switches, and goes back if the switch fails. See
   [upgrade.md](upgrade.md).
4. `smoke`: the live site answers, its database answers, it is this commit,
   the home page loads and `/admin` sends you to sign in.
5. `ttfb`: **fails if any URL's p95 browser TTFB is over 50ms**, cold or
   warm, through the CDN and origin at the URL in the `ttfb_base_url`
   secret. The runner must be in the site's region. URLs come from
   `tools/ttfb/routes.txt`. While the secret is `off` (no CDN yet), the step
   passes without measuring.

## Registering routes (everyone)

Every route goes in the route manifest, so the gates find it without being
told. Mount routes with `manifest::Routes::add`, never `Router::route`:

```rust
// crates/baseline/src/routes/content.rs
use crate::manifest::{Auth, Body, Route, Routes};
use axum::routing::{get, post};

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/admin/content/{id}",
            params: &[("id", "…uuid from `baseline-loadtest id content 0`…")],
            auth: Auth::Editor,
            templates: &["crates/baseline/templates/admin/content/edit.html"],
            ..Route::GET
        },
        get(edit),
    )
    .add(
        Route {
            path: "/admin/content/{id}",
            params: &[("id", "…")],
            auth: Auth::Editor,
            body: Some(Body { content_type: "application/x-www-form-urlencoded", data: "title=Hello" }),
            ..Route::POST // expects 303
        },
        post(save),
    )
}
```

Then add `let r = content::routes(r);` in `routes::register`.

An address that does other work when it is asked another way gets another sample, with
`manifest::Routes::sample`: `/meetings?month=2027-06` draws a page that is not stored, where
`/meetings` reads the stored one. The gates drive every sample, and the load test names those
routes by their samples.

| Field | Default (`Route::GET`) | Meaning |
|---|---|---|
| `method` | `Get` | `Route::POST` sets `Post`, `kind: Redirect`, `expect_status: 303` |
| `path` | — | axum template, `{param}` / `{*rest}` |
| `params` | `&[]` | a sample value for every `{param}`; use seeded ids |
| `query` | `""` | query string for the sample request, without `?` |
| `body` | `None` | sent by the load test on non-GET routes |
| `auth` | `Public` | `Editor`/`Admin` routes need `BASELINE_SESSION_COOKIE` in the gates; `Agent` routes (`/mcp`) need `BASELINE_AGENT_TOKEN`; `Scim` routes (`/scim/v2`) need `BASELINE_SCIM_TOKEN` |
| `kind` | `Html` | `Html` routes are scanned by axe and Lighthouse |
| `templates` | `&[]` | repo-relative template files; drives PR scoping |
| `load_test` | `true` | `false` only with a comment saying why (e.g. sends email) |
| `expect_status` | `200` | the load test counts any other status as an error |

Tests in `routes::tests` enforce it:

- `every_route_is_registered` fails if `.route(`, `.nest(`, `.merge(`,
  `.route_service(`, `.nest_service(` or `.fallback_service(` appears in
  `crates/baseline/src` outside `manifest.rs` and test modules. For a real
  exception, put `manifest: exempt` and the reason on that line.
- `every_registered_route_answers` sends every sample request through the
  router; a 404 or 405 means the manifest and the handler disagree.
- `Routes::add` panics on a duplicate method and path, or a `{param}`
  without a sample.

`baseline routes` prints the manifest as JSON (with `sample_path` filled in);
the tools read that.

**Sample ids** come from the seed, which is deterministic:
`baseline-loadtest id <kind> <n>` prints the uuid the seed gives the `n`th
`<kind>` (e.g. `id site 0` is the reference site).

**Auth routes**: the gates send `BASELINE_SESSION_COOKIE` (`name=value`) on
non-public routes, and fail them if it isn't set. `baseline session-cookie`
prints one (`name=value`) for a fixed load-test administrator, creating it if
needed (`crate::auth::dev`); CI exports it before the load test.

**Agent routes** (`auth: agent`, i.e. `POST /mcp`): the load test sends
`Authorization: Bearer $BASELINE_AGENT_TOKEN`. `baseline agent-token` prints a
one-day token for a fixed, read-only load-test agent, creating it if needed
(`crate::agents::dev`); CI exports it next to the cookie. Without it, `baseline-loadtest run`
mints one itself when it has the database URL. The seed makes the agent too, since the agent
screens and APIs use it as their sample id. The `/mcp` sample is a
`tools/call` of `content.list`, so it measures the whole agent path: token,
gate, dispatch, the query and the call log.

**SCIM routes** (`auth: scim`, `/scim/v2/Users` and `/Groups`): the load test sends
`Authorization: Bearer $BASELINE_SCIM_TOKEN`. `baseline scim-token` prints a fresh token for the
load-test provider on the only site, with the sample user and group the manifest's ids point at
(`crate::scim::dev`); CI exports it next to the agent token, and `baseline-loadtest run` mints one
itself when it has the database URL. The POST samples send the sample user and group again, so
they measure the conflict answer (409) and add nobody; the DELETE samples are not load tested.

**The public form post** (`POST /forms/{id}`): its sample body carries
`$BASELINE_FORM_TOKEN`, which the load test fills in from the environment.
`baseline form-token` prints a fresh token for the seeded feedback form; CI exports
it next to the cookie, and runs the server with `BASELINE_FORM_LIMIT=0` so one
address can post thousands of times. Without the token the post is refused (303)
and only the refusal is measured.

**Operations** (`crate::mcp::registry`): every signed-in JSON route under
`/api/` also needs an operation, so agents get a matching MCP tool;
`every_api_route_has_a_tool` fails otherwise.

## Server-Timing

Every response, including 404s, carries:

```text
Server-Timing: app;dur=1.347, db;dur=1.334;desc="1 query", tpl;dur=0.000
```

- `app`: total time inside the server, from the middleware seeing the request
  to the response head being ready. **This is the number the 15ms budget
  applies to.**
- `db`: total time awaiting SQL wrapped in `timing::db`, with the query count.
- `tpl`: total time rendering templates wrapped in `timing::render` / `timing::tpl`.

`app - db - tpl` is your handler's own code. In the browser, DevTools ▸
Network ▸ a request ▸ Timing shows these under "Server Timing"; in a script,
`performance.getEntriesByType('navigation')[0].serverTiming`.

Wrap every query and every render, or the split is wrong:

```rust
let item = timing::db(sqlx::query_as!(Item, "…", id).fetch_one(&state.db)).await?;
let html = timing::render(&EditPage { item })?;
```

The counters are a task-local the middleware sets per request: two
`Instant::now()` calls per wrapped call, no allocation. Work moved to another
task (`tokio::spawn`) isn't counted; concurrent queries are summed, so `db`
can exceed `app`.

### Live traffic (Reports › Site status)

The gates measure a seeded site; R01 shows live traffic (`crates/baseline/src/checks/traffic.rs`):

- **Server time per route.** A middleware adds each request's time to an in-memory histogram
  for its route template (a read lock, a map lookup, three atomic adds; no database write per
  request). Once a minute each server writes its counts to `traffic_hour` (44 log-spaced
  buckets, 50µs to a minute) and starts again; every five minutes `traffic_24h` is rolled up.
- **Visitors' TTFB.** Public pages get a 300-byte inline script that, after `load`, posts
  Navigation Timing's `responseStart - startTime` and the path to `POST /beacon` with
  `credentials: "omit"`. The endpoint sets and reads no cookies, keeps no address, always
  answers 204, and counts the beacon in the same kind of histogram per path, so R01 shows
  p50 and p95 against the 50ms rule, and the slowest pages.

`GET /healthz` answers `ok` (liveness). `GET /healthz.json` answers version,
git sha and a database round trip (readiness):
`{"status":"ok","version":"0.1.0","git_sha":"…","db":"ok"}`. The sha is baked
in at build time from `BASELINE_GIT_SHA`, `CI_COMMIT_SHA` or `git`; if the
build couldn't see one, `BASELINE_GIT_SHA` at run time is used.

## Running the gates locally

Plain `cargo` works; maintainers using `corgi` swap it in (CI uses `cargo`):

```sh
export DATABASE_URL=postgres://baseline:baseline@127.0.0.1:5432/baseline
cargo build --release -p baseline -p baseline-loadtest   # or corgi

# Seed the reference site (10,000 content items, 5,000 media, 50 editors)
./target/release/baseline-loadtest seed --reset

# Origin load test: starts target/release/baseline on a free port itself
./target/release/baseline-loadtest run
#   --route /admin        only matching routes
#   --duration 5 --warmup 1 --concurrency 8 --budget-ms 15
#   --base-url http://127.0.0.1:8090   test a server you started
#   --json target/loadtest.json --format json

# Browser gates need a running server
./target/release/baseline serve &
node tools/ttfb/ttfb.mjs --base-url http://127.0.0.1:8090          # all public GET routes
node tools/ttfb/ttfb.mjs --base-url https://staging.example --routes /,/about
node tools/axe/axe.mjs --base-url http://127.0.0.1:8090            # --only-changed for PR scope
node tools/lhci/lhci.mjs --base-url http://127.0.0.1:8090
```

The Node tools load `playwright`, `axe-core` and `@lhci/cli` from
`tools/node_modules` (`npm ci --prefix tools`), or `$PLAYWRIGHT_MODULE` /
`$AXE_CORE_MODULE`, or a maintainer's shared local install. They use Chrome from
`/Applications` with `--use-mock-keychain --password-store=basic` when it's
there, else `$CHROME_PATH`, else Playwright's Chromium.

### Reading the load test

```text
ROUTE                  REQS     RPS    CLIENT p50/p95/p99 ms    SERVER p50/p95/p99 ms   DB p99 TPL p99  RESULT
GET /healthz.json     52403   17468        0.442/0.627/0.764        0.384/0.567/0.707    0.705   0.000  PASS
```

`SERVER` is `Server-Timing: app` and is what's gated. `CLIENT` is the round
trip the load generator saw, including the body; a big gap between the two
means time outside the handler (connection handling, a slow body stream, or
the machine being saturated). Each route runs alone: warmup first
(unmeasured), then the measured window, on 8 keep-alive connections. A route
that gives fewer than 300 answers in that window (a big download) is measured
for up to 20 seconds longer, until it has: a p99 over a few dozen requests is
only the slowest one.

## The seed

`baseline-loadtest seed` builds the reference site with pluggable seeders
(`crates/baseline-loadtest/src/seed/`): a deterministic RNG (xoshiro256**,
one stream per seeder, so adding a seeder never changes another's output),
deterministic uuids, and batched `COPY … FROM STDIN`. It applies migrations
first, refuses to write into non-empty tables unless `--reset`, and fails if
it takes over 60s.

Implemented: `site`, `editors` (50), `content` (10,000), `media` (5,000
rows plus where each is used; rows only, no files, so the screens show
placeholders), `sitebuild` (4 taxonomies and 39 terms, topics on the
content, six real pages for the menus, 3 menus, 7 listings and the default
page frame) and `review` (six items for the review queue: four waiting, asked
for by people and by agents, and two decided this week; the content seeder's
own items in review, about 960, stand behind them). To add one, see the module
docs in `seed/mod.rs` and copy `seed/site.rs`.
