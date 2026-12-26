# The public edition (`baseline-public`)

`baseline-public` serves the published site from a copy of Baseline's database and cannot change
it. Run the management side (the `baseline` binary: the admin, sign-in, editing) on a network the
public cannot reach. The public box then runs only this. Published content reaches it as signed
snapshots, one way (docs/public-edition-snapshots.md).

## What it is

- **The same code, built without the `manage` feature.** The `baseline` library compiles
  without these:
  - the admin;
  - sign-in, single sign-on and sessions;
  - SCIM;
  - MCP with its write tools, and agents;
  - email and notifications;
  - background jobs;
  - the extension runtime (WebAssembly);
  - forms;
  - import;
  - backups;
  - the demo loader.

  `scripts/public-edition-binary.sh` greps the built binary to show they are not in it.
- **What it answers** (`baseline-public routes` prints the list):

  | Address | What |
  |---|---|
  | `/`, any page's address | the page; redirects; the not-found page |
  | `/search?q=&type=` | the site search |
  | `/meetings/board.ics`, `/meetings/calendar.ics` | calendar files: a page's own, and the feed of the calendar on a page |
  | `/sitemap.xml`, `/rss.xml` | the sitemap and the feed of the newest pages |
  | `/media/…`, `/site-theme/…` | files, and the site's stylesheet and fonts |
  | `/healthz`, `/healthz.json` | health |
  | `/api/public/v1/pages`, `…/page?path=`, `…/sections?path=`, `…/media`, `…/search?q=&type=` | the read-only content API (JSON) |
  | `POST /mcp` | the read-only MCP endpoint |

  - All of these answer GET and HEAD only, except `POST /mcp`. Anything else answers 404 or 405.
  - The API and MCP return what a visitor sees on the published pages: no drafts, revisions,
    authors or item ids.
  - `…/media` and `list_media` list the files shown on published pages: a file that a live
    page names by its id in its fields or sections, and a live page's sharing image. Which
    files those are is kept as pages change (the `published_media` table), on the management
    side and by every snapshot import, so the list reads it and not the pages.
  - A search result says its content type (`type`, and `type_label` as visitors read it) and the
    day in its date field (`date`, null without one). `type` keeps one content type, by its
    machine name. `type=document` finds the files shown on published pages, by their title;
    the answer without it holds pages alone.
  - MCP is stateless Streamable HTTP. It has no `Mcp-Session-Id` and four read tools: `search`,
    `get_page`, `list_sections` and `list_media`.
- **No sessions, no cookies.** Nothing looks a session up or sets a cookie. Forms are left out of
  pages, since a read-only box can't take a submission. The security headers are the same as the
  manage build's, with no inline script allowed at all.
- **Read-only, three times over.**
  - The role in `DATABASE_URL` has SELECT grants only.
  - The role defaults to read-only transactions.
  - Every connection sets `default_transaction_read_only = on`.

  Pages missing from the page store are drawn on request and not kept. So are stored pages that
  say which day it is (a calendar, a list of what is "today or later") once that day is over. Redirects are followed
  but not counted. Searches are not logged.
- **No migrations.** At start it compares the database's schema version (its newest migration)
  with its own and refuses to start on a mismatch. Run the release that matches the management
  side.
- **Limits, with no sign-in in front.**
  - Per client address (IPv4, or IPv6 /64), per minute: search 30, the API 120, MCP 60, pages
    600. Over that it answers `429` with `Retry-After`. A page counts the same however it is
    asked for: a later page of a list (`?page=`), one kind of its items (`?type=`), a month of a
    calendar (`?month=`) and a calendar file.
  - Queries over 200 characters are refused.
  - Lists return at most 50 items a page.
  - An MCP request body is at most 64 KiB and has 10 seconds to arrive (`408` past that).
  - Connections have 15 seconds to send a request's headers, counted from when the connection
    opens or, on one kept open, from the first byte of the next request. A connection kept
    open with no request on it is closed after 3 minutes.
  - The server keeps 16 connections to its database. The content API, MCP and the site search
    share 8 of them, half. A request that finds all 8 in use waits up to a second, then
    answers `503` with `Retry-After`. The pages, the files, the sitemap and the feed use the
    rest and never wait for those. MCP takes its shared connection once a request has been
    read, and only for a tool call.
  - A request that finds every one of the 16 in use, a page's included, waits up to 2 seconds,
    then answers `503` with `Retry-After`. Every `503` it gives carries `Retry-After`.

## The database role

The server reads with one role, `baseline_public`, that can only SELECT. With the snapshot
import's two databases (blue/green, docs/public-edition-snapshots.md), name it in
`BASELINE_PUBLIC_READ_ROLE`: the import grants it each database before that database goes live.

`deploy/public-readonly-role.sql` makes that role. Run it as a **superuser** (CREATEROLE is not
enough: it takes built-in functions and other databases away from the role), once in **each**
database the server reads. With snapshots that is both blue and green; a box set up by hand
without the import has one:

```sh
for db in baseline_public_blue baseline_public_green; do
  psql -v ON_ERROR_STOP=1 "$SUPERUSER_URL/$db" -v password="'a long random password'" \
    -v import_role=baseline_import -f deploy/public-readonly-role.sql
done
```

`import_role` is the import's writer role; on a box without the import, give the database
owner's name.

It makes `baseline_public` with these rights:

- it can log in and read every table;
- it can't write anything, create anything or make a temporary table;
- it defaults to read-only transactions;
- it can connect only to the databases it was given by name. The script takes CONNECT away from
  PUBLIC on every other database on the server (`postgres`, `template1`, …); give it back by
  name to any other role that needs one.

Keep the public box's Postgres for blue and green. **A database created on the same server
after the script ran lets PUBLIC, and so this role, connect to it again.** `baseline-public
check` fails, naming it, until you run the script again (in blue or green) or revoke it by hand:
`REVOKE CONNECT ON DATABASE <name> FROM PUBLIC`. The server logs a warning at start, and the
snapshot import at each import, while that is so.

Only the snapshot import writes, with its own writer role (`BASELINE_IMPORT_DATABASE_URL`),
which the server never sees.

Give the server only what the snapshot carries. A copy of the whole management database would
expose password hashes and sessions to a SELECT-everything role.

## Building it

Build the package on its own, so the `manage` feature stays off:

```sh
cargo build --release -p baseline-public
```

- **A build that selects other packages as well** (`--workspace`, or `-p baseline-public -p
  baseline`) unifies features and turns `manage` back on.
  - That binary links the management side.
  - It refuses to run.
- **With corgi**, use a root that holds `baseline-public` alone:

  ```sh
  corgi build --release -p baseline-public --root public-bin
  ```

  `corgi.toml`:

  ```toml
  [roots.public-bin]
  packages = ["baseline-public"]
  ```

  A plain `corgi build -p baseline-public` resolves the whole workspace and gets the refusing
  binary.
- **`scripts/public-edition-deps.sh`** checks that the dependency tree has no
  management-side crate (wasmtime, sign-in, mail and the admin's UI) and that `manage` is off.
- **`scripts/public-edition-binary.sh`** greps the built binary for the same.
- CI runs both on the release build it ships.

## Running it

Check it against the database, then start it:

```sh
DATABASE_URL=postgres://baseline_public:…@db/baseline ./target/release/baseline-public check
DATABASE_URL=postgres://baseline_public:…@db/baseline \
BASELINE_BIND=127.0.0.1:8090 BASELINE_ORIGIN=https://www.example.gov \
BASELINE_PUBLIC_TRUST_PROXY=1 \
  ./target/release/baseline-public
```

- `check` verifies the schema version and that writes are refused, then exits.
- **It goes behind a proxy that ends TLS.** `baseline-public` speaks plain HTTP/1.1 and has no
  certificates of its own. Put Caddy (or nginx) on ports 80 and 443 in front of it, and let
  nothing but that proxy reach its port: bind it to `127.0.0.1` as above when the proxy is on
  the same machine, or to a private container network that only the proxy shares.
  `deploy/Caddyfile`, written for the management side, fits here too once its
  `reverse_proxy` points at this server. The least it takes:

  ```
  www.example.gov {
  	encode zstd gzip
  	reverse_proxy 127.0.0.1:8090
  }
  ```

  - Caddy gets and renews the certificate, redirects http to https, and passes the visitor's
    address on in `X-Forwarded-For`.
  - **Set `BASELINE_PUBLIC_TRUST_PROXY=1` behind the proxy**, so the limits per address count
    each visitor. Without it every request seems to come from the proxy and all visitors
    share one count. Set it only when the proxy is the one way in: it takes the last address
    in the header, which is the one the proxy wrote, and a server that can be reached past
    the proxy would take a caller's word for it.
  - With a second proxy in front of that one (a CDN), the last address is the CDN's: let the
    inner proxy write the visitor's address there, or set the limits to 0 here and keep them
    at the CDN.
- **`BASELINE_ORIGIN` is required**, for `serve` and for `snapshot`.
  - It is the address visitors reach this box at.
  - Every absolute address on its pages, sitemap, feed and language links starts with it, never
    with the management side's address in the copied site.
  - The import draws pages with it too. After changing it, import a full snapshot again so the
    stored pages follow.
- `BASELINE_MEDIA_*` must point at the media store the snapshot import writes. Never point them
  at a copy of the management side's files, which hold unpublished files too.

### Settings

| Variable | Default | What |
|---|---|---|
| `DATABASE_URL` | (none) | the SELECT-only role |
| `BASELINE_ORIGIN` | (none: required) | the public address (`https://` adds HSTS); also the only `Host` `/mcp` answers |
| `BASELINE_BIND` | `127.0.0.1:8090` | address to listen on |
| `BASELINE_PUBLIC_RATE_SEARCH`, `_API`, `_MCP`, `_PAGES` | 30, 120, 60, 600 | requests a minute per IPv4 address or IPv6 /64; 0 for none |
| `BASELINE_PUBLIC_TRUST_PROXY` | off | behind one proxy that appends the client to `X-Forwarded-For`: use that header's last entry, when it is exactly an address |

- **MCP**: `POST /mcp` takes `Content-Type: application/json` only. Its `Host` must be
  `BASELINE_ORIGIN`'s, and an `Origin` header, if sent, must be `BASELINE_ORIGIN`.
- **No Server-Timing**: responses don't carry the manage build's timing header.

## How it is checked

- **In-process tests** (`corgi test -p baseline --no-default-features --root public`, in
  `public::tests`):
  - the route table allows GET and HEAD only, plus the one `POST /mcp`;
  - no route sits under `/admin`, `/api` (except `/api/public/`), `/scim`, `/sign-in` and the
    rest, and none needs auth;
  - MCP lists read tools only, and takes JSON to this site only;
  - connections refuse writes;
  - the schema check refuses a mismatch;
  - the limits hold: per address and per /64, with least-recently-used forgetting, and a strict
    `X-Forwarded-For`;
  - the API, MCP and the site search share their connections, and the pages do not wait for
    them; MCP takes its own once a request has been read;
  - a page that finds the database busy answers 503;
  - the media list is the files on published pages, however it is paged;
  - a cache miss and a redirect are served without writing;
  - addresses are the box's own.
- **The dependencies and the binary** (`scripts/public-edition-deps.sh`, and
  `scripts/public-edition-binary.sh baseline-public baseline`):
  - no management-side crate is linked;
  - none of the admin's, sign-in's, SCIM's or MCP write tools' strings are in the binary.

  Each string is checked to be in the manage binary, so no check passes by being impossible.
- **Live** (`crates/baseline-public/tests/live.rs`, ignored by default): the built binary on a
  seeded database, on the role from `deploy/public-readonly-role.sql`.
  - Every write method on every route of the manage build answers 404 or 405.
  - No response sets a cookie.
  - The role cannot write.
  - A cache miss and a redirect are served and leave no trace.
  - Every route of its own and every MCP tool answers, each within a second.

CI runs all of these, plus axe and Lighthouse against the public build's pages (`.woodpecker/ci.yaml`).
