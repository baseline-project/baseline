# Public edition: signed snapshots

The public edition (`baseline-public`) is a read-only copy of a site on a box the management
side never connects to. Content reaches it one way only: the management side writes a
**snapshot**, one signed file, and an operator carries it across (a USB stick, a data diode, a
push into an inbox folder: moving the file is not Baseline's job). The public box checks the
file and applies it. It never connects back.

A snapshot is **full** (everything the public site shows) or a **delta** (what changed since a
sequence number). Send deltas as often as you publish, and a full snapshot once a week.

## What a snapshot holds, and what it never holds

It holds what visitors can see, and nothing else:

- each live page's **published** revision (never a draft, never an older revision), its
  translations' published revisions, the fields public pages read, and the search index built
  from those revisions;
- menus (only links visitors see), taxonomy, listings, the page frame, redirects, the alert bar,
  the site's stylesheet and fonts, languages, content and section types, search synonyms and
  pins;
- the site settings public pages read (`basics`, `text_formats`, `search`, `cache`,
  `extensions`, `translation`);
- media rows and files that published content refers to (a file field's file included: the
  public side draws the same link to it and serves it). Of a file's words it holds the alt
  text, caption and credit, and for some files the title: see [Media](#media).

Of people it holds only a byline: for each person or agent credited on live content, their id
and display name (`public_person`), so listings that show an author name them. It never holds
email addresses, roles, password hashes, TOTP secrets, passkeys, recovery codes, sessions, agent,
SCIM or form tokens, drafts or unpublished revisions, revision messages, the audit log,
notifications, forms and their submissions, jobs, backups, or extensions and their settings and
secrets. Who wrote or last changed something is blanked (only a page's creator id stays, for
listings filtered by author); hit counters and usage counts are zeroed. A test builds a snapshot
from a site that has all of the above and checks the table list and the decompressed bytes for
every one of those values (`snapshot::tests::a_snapshot_holds_published_content_and_no_secrets`).

## The file

```text
BASELINE-SNAPSHOT 1
<manifest length>
<manifest: JSON>
<signature: Ed25519 over the manifest, base64>
<parts, each the size the manifest gives>
```

The manifest carries the format version, the schema version (the last migration), the site id,
the kind (`full` or `delta`), the sequence and, for a delta, its base sequence, the content
checksum, and every part's size and SHA-256. The signature covers the manifest, so it covers
every byte. Parts: `site.tsv.gz` (the site's own tables, always whole), `items.tsv.gz` (pages,
whole: all of them in a full snapshot, the changed ones in a delta), `removals.txt.gz` (pages a
delta takes off the site) and `files/<key>` (media files).

The **content checksum** is a SHA-256 over every public row of the site (table, key and the
row's hash, sorted) as it is once the snapshot is applied: the published item ids and their
revisions' hashes, and everything else the public pages read.

## Keys

Make one key pair, on the management side:

```sh
baseline snapshot keygen /etc/baseline/snapshot
# wrote /etc/baseline/snapshot/snapshot.key (secret …) and /etc/baseline/snapshot/snapshot.pub
```

- `snapshot.key` is the secret. It stays on the management side (mode 0600); point
  `BASELINE_SNAPSHOT_KEY` at it.
- `snapshot.pub` is pinned on the public box: `BASELINE_SNAPSHOT_PUBLIC_KEY` is its text (44
  characters) or its path. The public box refuses anything signed by another key, and says
  which key signed it and which it trusts.

To change keys, make a new pair, pin the new public key, and send a full snapshot signed with
the new secret.

## Management side

Every publish, unpublish (by hand, archive, the trash, "Unpublish on"), delete, scheduled
publish, workflow move, translation publish or unpublish, and every change to what public pages
read (menus, taxonomy, redirects, settings, the alert bar, the stylesheet, the page frame,
listings, types, languages, media) bumps the site's **publish sequence** and is logged in
`publish_log`. Triggers keep it (migration 1020), so no way of changing content is missed. A
draft save is not logged; nor are a redirect's hit counter or a file's usage count.

```sh
# A full snapshot (the default output name has the time and kind in it)
DATABASE_URL=… BASELINE_SNAPSHOT_KEY=/etc/baseline/snapshot/snapshot.key \
  baseline snapshot export --out /media/usb/full.bls

# A delta from the sequence the public box is at (`snapshot verify` prints it there)
baseline snapshot export --since 1482 --out /media/usb/delta-1482.bls
```

`--site HOST` picks the site when the install has several. Each export takes a sequence number
of its own, so every snapshot is newer than the last one made, even if nothing changed. A change
to which content types Settings › Search indexes makes the next delta carry every page.

## Public side

The public box has one Postgres server with two databases for the site, the serving process,
and the import command. Roles:

- **The serving process** connects as `baseline_public`, a role that can only read: SELECT on
  the tables, no temporary tables, no large objects or advisory locks, read-only transactions
  by default, a statement timeout, a temporary-file limit only a superuser can raise, and a
  connection limit. It never gets the import role's credentials.
- **The import** runs as an operator command with its own writer role, in
  `BASELINE_IMPORT_DATABASE_URL`. That role owns both databases (it empties and migrates the
  standby one), grants the serving role (`BASELINE_PUBLIC_READ_ROLE`) SELECT on every table,
  and then checks the serving role against the catalogs: if it can do anything more than read,
  the database does not go live.

One-time setup, as a Postgres **superuser** (owning a database is not enough to make roles or
to take built-in functions away):

```sh
psql "$SUPERUSER_URL/postgres" -c "CREATE ROLE baseline_import LOGIN PASSWORD '…'" \
  -c "CREATE DATABASE baseline_public_blue OWNER baseline_import" \
  -c "CREATE DATABASE baseline_public_green OWNER baseline_import"
for db in baseline_public_blue baseline_public_green; do
  psql -v ON_ERROR_STOP=1 "$SUPERUSER_URL/$db" -v password="'…'" \
    -v import_role=baseline_import -f deploy/public-readonly-role.sql
done
```

`deploy/public-readonly-role.sql` makes `baseline_public` and its limits, takes the
large-object, advisory-lock, notify and sleep functions away from everyone in that database but
the import role, and takes CONNECT away from PUBLIC on every other database on the server, so
the role reaches only blue and green. Run it in both blue and green; full imports keep its
grants, so it need not be run again when a snapshot adds tables. A database created on that
server later gives PUBLIC CONNECT again: run the script again then, or `baseline-public check`
fails and names the database.

Settings for the import command:

| Variable | Meaning |
|---|---|
| `BASELINE_IMPORT_DATABASE_URL` | The writer role's connection. Its database name is replaced with the live or standby one. |
| `BASELINE_SNAPSHOT_PUBLIC_KEY` | The pinned public key, or the path of `snapshot.pub`. |
| `BASELINE_PUBLIC_DATABASES` | The two database names (default `baseline_public_blue,baseline_public_green`). |
| `BASELINE_PUBLIC_STATE_DIR` | Where `live.json` is kept (default `/var/lib/baseline-public`). |
| `BASELINE_PUBLIC_READ_ROLE` | The serving role (`baseline_public`), granted SELECT on each database and checked before it goes live. |
| `BASELINE_MEDIA_DIR` or the S3 settings | The public box's media store, as for the server. |

### Importing

```sh
baseline-public snapshot import /media/usb/delta-1482.bls
```

(The management binary has the same commands: `baseline snapshot import|verify|rollback`.)

In order, the import:

1. checks the signature against the pinned key, then the format and the schema version (both
   sides must run the same release);
2. checks every part's size and SHA-256 before anything is written;
3. refuses any sequence at or below the one the live database holds (an old or replayed
   snapshot), and a delta whose base is not exactly that sequence: "needs a full snapshot";
4. writes the media files into the store (by content hash, so nothing is overwritten); if the
   import is then refused, the files it added are taken out again;
5. **a delta** is applied to the live database in **one transaction**: the changed pages and
   their revisions, translations and search entries, the removals, the site's own tables
   (menus, redirects, settings, …), the stored pages and the 404 page (dropped and drawn again),
   the sitemap and RSS sources (the live pages themselves), and the new sequence and checksum.
   Before it commits, it recomputes the content checksum from the database; on a mismatch
   everything is rolled back and nothing changes;
6. **a full snapshot** goes into the standby database (blue/green): it is emptied, brought to
   this release's schema, loaded in one transaction (checked the same way), then smoke-checked:
   the home page draws, the sitemap lists every page, and a search finds a page. Only then does
   `live.json` change, in one rename, to name it. The database it replaced is kept. Before it
   empties the standby, a full import takes the serving role's CONNECT on it away (given back
   when the database is loaded), then refuses if any session other than its own is still
   connected to it (a server not yet moved off it: send it SIGHUP and import again). Files only
   the snapshot it replaced used are removed from the store.

Only one import or rollback runs at a time (an advisory lock in the first of the two
databases); a second is refused while one runs.

A refused import changes nothing: not the live database, not `live.json`.

### Which database is live

`$BASELINE_PUBLIC_STATE_DIR/live.json` names the live database and the previous one:

```json
{ "live": "baseline_public_green", "previous": "baseline_public_blue",
  "site": "…", "sequence": 1490, "checksum": "…", "changed_at": "…" }
```

The server reads it (from its own `BASELINE_PUBLIC_STATE_DIR`, the same folder) when it starts
and again on **SIGHUP**. Give the server a `DATABASE_URL`
with **no database name** in it (`postgres://baseline_public:…@db:5432`): it connects to the
database `live.json` names. A `DATABASE_URL` that names another database than the live one is
refused at start. On SIGHUP it connects to the database `live.json` names now, checks its schema,
and answers new requests from it; requests already running finish on the old one, whose
connections are then closed. If the new database cannot be used, it keeps serving the old one
and logs why.

After a full import or a rollback, send the server SIGHUP (`kill -HUP <pid>`, or
`docker kill --signal HUP <container>`). A delta needs nothing: it changes the live database in
place.

`baseline-public check` uses the same `DATABASE_URL` and state folder, and checks the role
against the catalogs: not a superuser, owns nothing, may not write a table or sequence, make
temporary tables, or run the large-object and advisory-lock functions, may connect to no
database but blue and green (`BASELINE_PUBLIC_DATABASES`, and those `live.json` names), and
carries the limits above. It fails on any of them. The import and the server's start log a
warning (and go on) when the role can connect to a database besides blue and green.

### Media

The server serves a file under `/media/` only while the live database refers to it. A file of a
page taken off the site answers 404 at once, even while the store keeps it for the previous
database (a rollback). Files are cached for an hour, not a year, so a takedown reaches caches
soon. With `BASELINE_MEDIA_PUBLIC_URL` (a CDN or bucket in front) the server is not asked, and
the store's own access rules apply.

Point `BASELINE_MEDIA_*` at the store the import writes, never at a copy of the management
side's files.

Snapshots carry no upload file names: every file is named by its id (`<id>.<ending>`), with no
exception.

A file's **title** is sent for a file that is not a picture when any row the snapshot sends
names that file by its id, and for no other file. The title is the words a page shows as the
link to the file ([theme.md](theme.md#files)): the file's Title in Media, or, when that has
been emptied, the name worked out from its file name, which is what the link reads then.

- "Any row" is wider than "a page that draws the link". A file field of a live page names its
  file by id, so its title is sent whether or not the site's pages show that field; so does
  any other row that is sent and holds the id.
- A picture's title is never sent (it has none), and nor is the title of a file that pages
  only link to in their text: such a link holds the file's address, not its id.

### Rollback

```sh
baseline-public snapshot rollback   # the previous database is live again; send SIGHUP
```

Running it again swaps back. After a rollback the live database is at an older sequence, so the
next delta from the management side will not fit: send a full snapshot.

A rollback goes only to a database that can serve: it must hold a whole snapshot of this site,
be at this release's schema, and let the serving role connect and only read. Otherwise it is
refused and nothing changes.

### An interrupted full import

A full import empties the standby before it loads it, and first takes it out of `live.json` as
the previous database. If the import stops partway (a crash, a lost connection, a refused smoke
check), the live database and the site are untouched, but there is no previous database any
more and `snapshot rollback` says so. To recover, import a full snapshot again: the same file
is fine if it is newer than the live sequence, or a fresh one from the management side. Never
try to roll back onto a database an import was loading.

### Drift

```sh
baseline-public snapshot verify
```

recomputes the content checksum of the live database and compares every row with what the last
import recorded. It prints the sequence (the number to give `--since` on the management side),
and on drift lists every row that is missing, changed, or not in the snapshot, and exits 1. A
delta applied onto a drifted database is refused too, because its checksum is the whole site's.
A full snapshot repairs drift.

## The air-gapped routine

Weekly (the default; more often is fine):

1. Management: `baseline snapshot export --out full-$(date +%F).bls` (the folder must exist).
2. Carry the file across.
3. Public: `baseline-public snapshot import full-….bls`, then SIGHUP the server.
4. Public: `baseline-public snapshot verify`, and note the sequence it prints.

Between full snapshots, as often as you publish:

1. Management: `baseline snapshot export --since <the public side's sequence>`.
2. Carry it across; `baseline-public snapshot import delta-….bls`.

If an import says **needs a full snapshot** (a delta was lost or skipped, a rollback was made,
the public database drifted, or a media file is missing), send a full snapshot. A restore of a
management backup also needs one: the restored content is not in the publish log, and the next
delta's checksum will not match.

## Limits

- One public database pair serves one site.
- The public box shows only what the last snapshot held: scheduled publishing, "Unpublish on"
  and previews happen on the management side, and reach the public box with the next snapshot.
- Extensions, and what their sections drew, are not sent.
