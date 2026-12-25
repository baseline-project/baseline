# The demo site: Cabot Cove

Cabot Cove is a fictional town. `baseline demo load` fills a new, empty site with its pages
so there is something real to look at, edit and break: content types with fields, taxonomies,
menus, listings, a form, pictures, a file to download and 36 published pages.

Everything in it is invented: every address, office, schedule and event, and every person,
Ada Wendlow included (the local author its library corner and literary trail are named for).
It is not the site of any real town. Every public page says so in its footer: "Cabot Cove is a
fictional town. This is a demonstration of Baseline."

## Load it on a fresh install

1. Start Baseline with a new database and open `/install`.
2. Step 1: name the site **Cabot Cove**, give its address, and enter your own name and email.
   This makes the site and its first administrator. The loader never makes a person, a
   password, a token or a secret: it writes as this administrator, and refuses when there is
   none.
3. Step 3 ("Starting point"): choose **Blank site**. (With "Starter site" the site has pages
   of its own, and the loader refuses; see `--force` below.)
4. Load the demo, with the server's own settings:

   ```sh
   export DATABASE_URL=postgres://…          # the server's database
   export BASELINE_MEDIA_DIR=…               # and its media settings (or BASELINE_MEDIA_S3_*)
   baseline demo load
   ```

   ```text
   made: 1 agents, 3 content types, 2 content types given fields, 1 documents, 1 footer notices, 1 forms, 7 listings, 28 menu links, 36 pages, 4 pictures, 4 review samples, 3 taxonomies, 10 terms
   published pages: 36
   accessibility: no problems
   ```

The pictures and the agenda go into the media store, so the command must see the same store as
the server: the same `BASELINE_MEDIA_DIR` directory (and volume), or the same
`BASELINE_MEDIA_S3_*` variables.

**In the container image** there is no shell and nothing to copy: the demo's data is compiled
into the `baseline` binary. Run the command in the server's container, where the database and
media settings are already right:

```sh
docker exec <container> /usr/local/bin/baseline demo load
```

On an install with more than one site, say which: `baseline demo load --site cabotcove.example`.

The command makes each picture's sizes itself before it draws the pages (14 files a picture:
AVIF, WebP and JPEG). That is the slow part, and much slower in an unoptimised build;
`--no-derivatives` skips it and leaves the sizes to the server's job worker, as for any upload.
Pages show the original picture until its sizes are there.

## What it does, and will not do

Everything is made through the functions the admin screens, the JSON API and the MCP tools
call (`crates/baseline/src/demo.rs`). Pages are created as drafts and then published, so each
has a revision, a publication and audit entries by the administrator. Pictures and the agenda
are uploaded like any file. After loading, the command draws every page into the page store,
which records the accessibility check for each (Reports › Accessibility), and brings the search
index up to date.

- **Running it again changes nothing.** Each thing is found by its name and left alone when it
  is there: a content type, taxonomy, listing or form by its machine name, a term or menu link
  by its words, a picture or document by its file's hash, a page by its address.
- **Its dates follow the day it is loaded**, so the calendar is not in the past. See
  [Dates](#dates).
- **It refuses a site that has other pages** (pages in the trash count). A page is the demo's
  when its first revision's message is "Loaded from the Cabot Cove demo".
  `--force` loads the demo beside what is there; a demo page whose address is taken is left
  out, with its menu links, and the command says which.
- **It reports accessibility problems and exits 1 if there are any.** It runs the product's own
  checker two ways: on each published page as visitors get it, and section by section as the
  editor checks on every save. The demo as shipped has none.
- **It sends a few things for review, once**, so Content › Review queue has something in it.
  See [The review queue](#the-review-queue).
- It does not set the alert bar, add languages or rename the site.

## What is in it

| | |
|---|---|
| Content types | **Event** (date, time, place, category), **Meeting** (meeting date, time, place, and the agenda as a file) and **Department** (location, hours, a reference to its services page, topics) are new. **Page** gets a Topics field; **News** gets a Date and a Category. |
| Pages | 36, all published: 19 pages, 3 news stories, 5 events, 1 meeting (the coming Select Board meeting, with its agenda), 8 departments. |
| Taxonomies | Topics (4 terms), News categories (3), Event categories (3). |
| Listings | `latest_news` and `news` (by the story's date), `events` (by event date), `library_events` (events with the term "Library & arts"), `meetings`, `departments` (with location and hours), `all_pages`. They are shown by Listing sections on the home page, `/news`, `/events`, `/library`, `/government`, `/departments` and `/accessibility`. |
| Form | `contact_town` on `/contact`: name, email, one choice of seven, a message. Answers are kept for 7 days and emailed to no one. The page says so and asks for made-up details. |
| Menus | Main menu: 5 top links, 14 under them (the public theme shows a section's links on the pages under it). Footer menu: 9 links. |
| Page frame | One text block in the footer of the default frame: the notice that the town is fictional. |
| Pictures | 4 photographs, each with a description (alt text) and a credit, on the home page and two news stories. |
| Files | 1 PDF, the Select Board's agenda, in the Meeting's Agenda field. Its page links to it by its title in Media: "Select Board meeting agenda (PDF, 57 KB)" ([theme.md](theme.md#files)). The PDF is tagged, with a title and a language, and passes Reports › PDFs. |
| Sections used | Page head, Text, Image, Steps, Callout, Contact, Listing, Form, Related links. |

Not in it: the alert bar (off until someone sets one in Structure › Alert bar), a second
language and redirects (the sample this came from had neither), and people other than the
administrator.

## The review queue

So that Content › Review queue is not empty, the loader sends four things for review
(`demo/cabot/review.json`), through the same save and move functions as everything else:

| | Sent by | |
|---|---|---|
| A change to **Permits & applications** | Permit desk agent | Waiting. Two sections changed. |
| A change to **Trash & recycling** | the administrator | Waiting. It is the administrator's own request, so it is under "Waiting on others" for them. |
| A new page, **Snow & ice: who clears what** | Permit desk agent | Waiting. Never published, so visitors do not see it. |
| A change to **Bills & payments** | Permit desk agent | Sent back by the administrator ("Request changes"), so there is a decision under "Recently decided". |

- **Visitors see none of it.** The three pages stay live as shipped; the changes are newer
  revisions waiting on top. The new page is not published.
- **Permit desk agent is made for this**, so that an agent is the one asking, as agents do.
  It has no token and no role: nothing can connect as it, and it can do nothing. It is not a
  person, and the loader still makes no person, password, token or secret. Remove it in
  People › Agents if you do not want it.
- **Each is sent once.** A page that has had its sample is left alone on later runs, whatever
  was decided about it. `--reset` leaves a page alone while its sample waits and the page is
  otherwise as shipped. It puts a page back, as it does any edited page, once the sample has
  been approved or the page edited again.
- A page left out by `--force` (its address was taken) gets no sample.

## Dates

The events, the meeting and the news stories are dated from the day the demo is loaded (the
day on the site's clock: its time zone in Settings › Site basics).

- **Events and the meeting** move together, by whole weeks. Each keeps its weekday, its time
  of day and the number of days between it and the others. The first event, the Saturday
  market, falls 3 to 9 days after the day of loading; the last is three weeks after it. The
  Select Board meeting, with its agenda, is the Tuesday after the market, so it is still to
  come.
- **News stories** move by whole weeks too, on their own: the newest is dated the day of
  loading or up to 6 days before, and the other two three and six days before it. None is
  dated in the future.
- A date in a sentence ("repairs begin December 28", "Saturday, January 2") moves with the
  event it names.

Loaded on Monday 14 December 2026, for example: the market is Saturday 19 December, the Select
Board meets Tuesday 22 December, and the newest story is dated 14 December.

**Running `baseline demo load` again never moves the dates.** Pages that are there are left
alone, so three weeks after loading the calendar is in the past.

**`baseline demo load --reset` brings them up to date.** It works the dates out again for the
day it runs, and writes a new revision for each demo page whose dates (or words) differ. On
the same day it changes nothing the second time. On most later days it changes nothing either:
the calendar moves a week on when the first event is less than 3 days off, and the news on
Mondays. To keep a long-lived demo current, run it once a week, or every night. Remember that
it also puts back every demo page someone has edited.

The words name no season of their own (the market is the Harbor Market, the cleanup a harbor
cleanup), so they read right whichever month the dates land in.

## Its stylesheet

The demo's pages are drawn by the default theme: plain HTML. The demo gets a look of its own
from a stylesheet and fonts ([theme.md](theme.md)), which the loader gives the site the way
Settings › Stylesheet does, when it has one to give:

- **Built in.** A build made with a `demo/cabot/theme/` folder carries it: `site.css` and,
  beside it, `fonts/` with the woff2 files the stylesheet names. The folder is not in the
  repository. Without it the build is the same and the demo stays plain.
- **From a folder, when loading:** `baseline demo load --theme /path/to/theme`, with the same
  two things in it. It is used instead of the built-in one.

```text
theme/
  site.css
  fonts/
    Archivo-Variable.woff2
```

The stylesheet is checked like any other, so one that names a font the folder does not hold,
or reaches for another site, stops the load and says why. A site that already has another
stylesheet keeps it, and the command says so; `--reset` puts the demo's back.

**On a site that is already loaded**, to give it a stylesheet, or a newer one, and change
nothing else (no page is loaded, put back or touched, so what people added or edited stays):

```sh
export DATABASE_URL=postgres://…          # the server's database
baseline demo theme /path/to/theme        # or no folder: the one built in
```

It replaces the stylesheet the site has. Settings › Stylesheet and
`PUT /api/v1/site-stylesheet` do the same from a browser or a script ([theme.md](theme.md)).

## Put it back, or start again

- **Put the demo's pages back to their first words:** `baseline demo load --reset`. Each demo
  page that differs from the words in `demo/cabot/` (or whose dates have moved, see above)
  gets a new revision and is published again; a page that is as shipped is not written. The
  footer notice is put back the same way, and so is the demo's stylesheet when the build or
  `--theme` gives one. Nothing is deleted, and the edits stay in each
  page's history. Pages in the trash or archived are left alone. It does not undo changes to
  menus, listings, forms, content types or pictures, and it does not remove pages people added.
- **Bring a site up to date after the demo itself has changed** (a new build with other words
  in `demo/cabot/`): the same command. Besides the pages and the footer notice, a page whose
  address the demo has changed is moved to the new one, and the old address redirects. The
  earlier words stay in each page's history, where only editors see them; start again from
  nothing if they must be gone.
- **Start again from nothing:** make a new, empty database (and an empty media directory or
  bucket), start the server, go through `/install` and load the demo. On a development machine:

  ```sh
  dropdb baseline_demo && createdb baseline_demo && rm -rf media
  ```

  Before doing this anywhere that matters, take a backup (Settings › Backups and environments).

## Check it

```sh
# The loader's own tests: a scratch database each, installed through the installer.
cargo test -p baseline --lib demo::

# The browser gates and the origin load test, pointed at a server with the demo loaded.
baseline demo routes > target/demo-routes.json
node tools/axe/axe.mjs --base-url http://localhost:8090 --manifest target/demo-routes.json
node tools/lhci/lhci.mjs --base-url http://localhost:8090 --manifest target/demo-routes.json
baseline-loadtest run --base-url http://localhost:8090 --manifest target/demo-routes.json
```

`baseline demo routes` prints the demo's 36 addresses and one search as a route manifest (the
shape `baseline routes` prints; see [performance.md](performance.md)), so the gates treat them
like any registered page of the public theme.

The tests assert the counts above, that a second load changes no table (the audit log and the
job queue included), that the checker finds nothing, that every page answers 200 and so does
every address on the site that any page links to, the two refusals, `--reset` (only what
differs, nothing the second time; a site left by an earlier version of the demo is brought up
to date, moved addresses and footer notice included), and the dates: the arithmetic over 800
days, weekdays and spacing kept, moved only by `--reset`.

## Change it

The data is three kinds of file in `demo/cabot/`, read at build time:

- `structure.json`: taxonomies and terms, content types (the same shape as the content type
  API), pictures (file, alt text, credit) and documents (file, and its `title` in Media, which
  is what the link to it reads), forms and listings (the same shapes as their APIs),
  menus, and the footer notice.
- `pages.json`: each page's type, address, field values and sections, in the order they are
  made. The shape is the content API's (`POST /api/v1/content`).
- `media/`: the pictures and the agenda PDF, with where each came from in `CREDITS.md`. A new
  file also needs a line in `FILES` in `crates/baseline/src/demo.rs`.

A value can point at something by name instead of by id: `media:harbor` (a file's key),
`term:event_categories/Library & arts` (taxonomy and term), `item:/library` (a page made
earlier in the file).

A date is written as the sample had it, marked so the loader can move it (see [Dates](#dates)):
`{{date:2026-09-26}}` in an event's or meeting's date field, `{{news:2026-09-21}}` in a
story's, and in a sentence `{{day:2026-10-05}}` ("October 5") or `{{weekday:2026-10-10}}`
("Saturday, October 10"). The earliest `date` is the one that lands a few days after loading;
the latest `news` is the one that lands on or just before it. Do not put a date in a page's
address: the loader finds a page by its address, so the address must not change from day to
day. If a page's address has to change, list the old and new ones under `moved` in
`structure.json`; the loader moves the page, and the old address redirects.

The footer notice is `footer_notice` in `structure.json`. Keep its first paragraph as it is:
that line is how the loader knows the demo's notice on a site loaded earlier, so that
`--reset` can put the rest back.

When you change the words, keep them passing the checker: `baseline demo load` (and the
tests) fail on any problem, a section that reads above grade 8 included. Use real alt text
from the picture's source, or leave the picture out. A PDF has to pass the PDF check (real
text, tags, a title and a language): the tests run it.

## Where it came from

The words were mapped from the Cabot Cove sample site written for the earlier Baseline. Some
things changed on the way:

- That sample's pages were built from design templates. Here each is ordinary sections, in the
  raw public theme. Tables (opening hours, the permit guide, walks, collection routes) became
  lists, because formatted text has no tables.
- News stories, events and departments were parts of one page each. Here each is its own page
  of its own content type, and the old pages show them with listings.
- The sample's scripted demonstrations are gone, because public pages load no script: the
  account lookup, the permit checklist builder, the service and event filters, the reading
  preferences, calendar downloads and "print this trail". Sentences that described them were
  left out.
- The contact form was a preview in the browser that sent nothing. Here it is a real form whose
  answers are stored for 7 days, so the words around it changed to say that.
- The sample agenda was a text file. The media library does not accept text files, so its
  words are the Meeting page, which also links to them as a PDF to print.
- Sentences were split and a few long words swapped where a section read above grade 8.
- Two of six photographs were left out because their origin could not be confirmed
  (`demo/cabot/CREDITS.md`).
- The sample's dates were fixed (September and October 2026). Here they follow the day of
  loading. The meeting's address lost its date for the same reason.
- The sample's named people are gone. The town keeps its name; its sheriff, its board chair
  and its storyteller, Ada Wendlow, are invented here, and the section and outside link about
  the sample's background were dropped.
- The sample was written for autumn. Words that only fit one season were changed (the Harbor
  Harvest Market is the Harbor Market), and two addresses with them: `/news/autumn` is
  `/news/outside` and `/events/harvest` is `/events/market`. Both old addresses are under
  `moved`.
