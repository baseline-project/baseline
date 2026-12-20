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
  | `/search?q=` | the site search |
  | `/sitemap.xml`, `/rss.xml` | the sitemap and the feed of the newest pages |
  | `/media/…`, `/site-theme/…` | files, and the site's stylesheet and fonts |
  | `/healthz`, `/healthz.json` | health |
  | `/api/public/v1/pages`, `…/page?path=`, `…/sections?path=`, `…/media`, `…/search?q=` | the read-only content API (JSON) |
  | `POST /mcp` | the read-only MCP endpoint |

  - All of these answer GET and HEAD only, except `POST /mcp`. Anything else answers 404 or 405.
  - The API and MCP return what a visitor sees on the published pages: no drafts, revisions,
    authors or item ids.
  - MCP is stateless Streamable HTTP. It has no `Mcp-Session-Id` and four read tools: `search`,
    `get_page`, `list_sections` and `list_media`.
- **No sessions, no cookies.** Nothing looks a session up or sets a cookie. Forms are left out of
  pages, since a read-only box can't take a submission. The security headers are the same as the
  manage build's, with no inline script allowed at all.
- **Read-only, three times over.**
  - The role in `DATABASE_URL` has SELECT grants only.
  - The role defaults to read-only transactions.
  - Every connection sets `default_transaction_read_only = on`.

  Pages missing from the page store are drawn on request and not kept. Redirects are followed
  but not counted. Searches are not logged.
- **No migrations.** At start it compares the database's schema version (its newest migration)
  with its own and refuses to start on a mismatch. Run the release that matches the management
  side.
- **Limits, with no sign-in in front.**
  - Per client address, per minute: search 30, the API 120, MCP 60. Over that it answers `429`
    with `Retry-After`.
  - Queries over 200 characters are refused.
  - Lists return at most 50 items a page.
  - An MCP request body is at most 64 KiB.

## The database role

Run `deploy/public-readonly-role.sql` as the database's owner in the public box's database:

```sh
psql "$OWNER_URL" -v password="'a long random password'" -f deploy/public-readonly-role.sql
```

It makes `baseline_public` with these rights:

- it can log in and read every table;
- it can't write anything, create anything or make a temporary table;
- it defaults to read-only transactions.

Run it again after a snapshot adds tables. Only the snapshot import writes, with its own writer
role (`BASELINE_IMPORT_DATABASE_URL`), which the server never sees.

Give the server only what the snapshot carries. A copy of the whole management database would
expose password hashes and sessions to a SELECT-everything role.

## Running it

Build it on its own: a workspace build turns `manage` on, and that binary refuses to run.

```sh
cargo build --release -p baseline-public
```

Then check it against the database and start it:

```sh
DATABASE_URL=postgres://baseline_public:…@db/baseline ./target/release/baseline-public check
DATABASE_URL=postgres://baseline_public:…@db/baseline \
BASELINE_BIND=0.0.0.0:8090 BASELINE_ORIGIN=https://www.example.gov \
  ./target/release/baseline-public
```

- `check` verifies the schema version and that writes are refused, then exits.
- `BASELINE_MEDIA_*` work as in the manage build: point it at a copy of the media files, or the
  snapshot's.

### Settings

| Variable | Default | What |
|---|---|---|
| `DATABASE_URL` | (none) | the SELECT-only role |
| `BASELINE_BIND` | `127.0.0.1:8090` | address to listen on |
| `BASELINE_ORIGIN` | `http://localhost:8090` | the public address (`https://` adds HSTS) |
| `BASELINE_PUBLIC_RATE_SEARCH`, `_API`, `_MCP` | 30, 120, 60 | requests a minute per address; 0 for none |
| `BASELINE_PUBLIC_TRUST_PROXY` | off | behind a proxy that appends the client to `X-Forwarded-For`, use its last entry as the client's address |

## How it is checked

- **In-process tests** (`cargo test -p baseline --no-default-features`, in `public::tests`):
  - the route table allows GET and HEAD only, plus the one `POST /mcp`;
  - no route sits under `/admin`, `/api` (except `/api/public/`), `/scim`, `/sign-in` and the
    rest, and none needs auth;
  - MCP lists read tools only;
  - connections refuse writes;
  - the schema check refuses a mismatch;
  - the limits hold;
  - a cache miss and a redirect are served without writing.
- **The binary** (`scripts/public-edition-binary.sh baseline-public baseline`): none of the
  admin's, sign-in's, SCIM's or MCP write tools' strings are in it. Each one is checked to be
  in the manage binary, so no check passes by being impossible.
- **Live** (`crates/baseline-public/tests/live.rs`, ignored by default): the built binary on a
  seeded database, on the role from `deploy/public-readonly-role.sql`.
  - Every write method on every route of the manage build answers 404 or 405.
  - No response sets a cookie.
  - The role cannot write.
  - A cache miss and a redirect are served and leave no trace.

CI runs all three, plus axe and Lighthouse against the public build's pages (`.woodpecker/ci.yaml`).
