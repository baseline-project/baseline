# The demo site: Cabot Cove

Cabot Cove is a fictional town. `baseline demo load` fills a new, empty site with its pages
so there is something real to look at, edit and break: a page for each of a town's 32 services,
its harbor and ferry, a calendar of meetings with agendas for the next ones, public notices, a
department directory, forms, pictures, documents to download, and 115 published pages.

Everything in it is invented: every address, office, schedule and event, and every person. It
is not the site of any real town. Every public page says so twice, quietly: at the top
("Fictional town · Baseline demo") and at the foot ("Cabot Cove is a fictional town running on
Baseline by Rudder"). Its two forms say that they submit and approve nothing.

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
   made: 1 agents, 6 content types, 2 content types given fields, 13 documents, 2 forms, 14 listings, 14 menu links, 1 menus, 1 page frames, 115 pages, 8 pictures, 4 review samples, 5 section types, 6 taxonomies, 28 terms
   published pages: 115
   accessibility: no problems
   ```

The pictures and documents go into the media store, so the command must see the same store as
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
has a revision, a publication and audit entries by the administrator. Pictures and documents
are uploaded like any file. After loading, the command draws every page into the page store,
which records the accessibility check for each (Reports › Accessibility), and brings the search
index up to date.

- **Running it again changes nothing.** Each thing is found by its name and left alone when it
  is there: a content type, section type, taxonomy, listing, form or menu by its machine name, a
  term by its words, a picture or document by its file's hash, a page by its address.
- **Its dates follow the day it is loaded**, so the calendar is not in the past. See
  [Dates](#dates).
- **It refuses a site that has other pages** (pages in the trash count). A page is the demo's
  when its first revision's message is "Loaded from the Cabot Cove demo".
  `--force` loads the demo beside what is there; a demo page whose address is taken is left
  out, with its menu links, and the command says which. The site's own header and footer are
  left as they are, but for the line that says the town is fictional.
- **It reports accessibility problems and exits 1 if there are any.** It runs the product's own
  checker two ways: on each published page as visitors get it, and section by section as the
  editor checks on every save. The demo as shipped has none.
- **It sends a few things for review, once**, so Content › Review queue has something in it.
  See [The review queue](#the-review-queue).
- It does not set the alert bar, add languages or rename the site. To see the alert bar, set one
  in Structure › Alert bar: "Harbor Street closed at the bridge until 3 p.m. Use Elm Street",
  as an urgent notice.

## What is in it

| | |
|---|---|
| Content types | **Service** (topic), **Meeting** (date, time, place, board), **Notice** (the day it was posted, type), **Department** (head, phone, email, address, hours, a reference to its services page), **Person** (role, term, board) and **Event** (date, time, place, category) are new. **Page** gets a Topics field; **News** gets a Date and a Category. |
| Section types | Five made on the site: **Action** (a link drawn as a button, with a line about it), **Card** (a few words beside the page, with a picture and a link), **Agenda item** (item, note, files), **Documents** and **Meeting files**. |
| Pages | 115, all published: 32 services, 26 meetings, 21 pages, 12 notices, 12 departments, 5 events, 4 members of the Planning Board, 3 news stories. |
| Taxonomies | Topics, Service topics, News categories, Event categories, Notice types and Boards. |
| Listings | `next_meetings` (the next three, on the home page), `meetings` (the calendar on `/meetings`), `notices` (ten to a page, with a filter by type), `departments`, `planning_board_members`, `events`, `library_events`, `news`, and one for each group of services on `/services` (`services_bills`, `services_harbor`, `services_around`, `services_government`, `services_building`, `services_roads`). |
| Forms | `contact_town` on `/contact` and `mooring_application` on `/services/mooring-permit/application`. Answers are kept for 7 days and emailed to no one. The pages say so before the first question, and ask for made-up details. |
| Menus | Main menu: 4 links. Footer menu: 4. `popular`: 6, for the not-found page and a search that finds nothing. |
| Page frame | The header (two lines of text, the main menu, search) and the footer (three offices, the footer menu, the line that says the town is fictional). |
| Pictures | 8, each with a description (alt text) and a credit. Five are generated, three are photographs of real places ([CREDITS.md](../demo/cabot/CREDITS.md)). |
| Documents | 13 PDFs: the Select Board's agenda packet and draft minutes, the Planning Board's agendas and minutes, the sidewalk plan, the town meeting's warrant, the annual meeting's draft articles, the mooring checklist and map, and two ordinances. Pages link to each by its title in Media, with its type and size ([theme.md](theme.md#files)). Each is tagged, with a title and a language, and passes Reports › PDFs. |
| Sections used | Page head, Text, Image, Steps, Callout, Contact, Table, Fold-out, Details, Search box, Listing (as a list, narrowed by a field, and as a calendar), Form, Related links, and the five above. |

Not in it: the alert bar (off until someone sets one), a second language, redirects on a new
site, and people who can sign in other than the administrator.

**One story runs through it.** The float at Fisherman's Wharf is being repaired, so the Spruce
Island ferry boards at East Landing: the home page, Harbor & Waterfront, a notice and a news
story say so, with the same dates. The Select Board hears comments on the Harbor Street sidewalk
plan at its next regular meeting: the notice, the agenda and the plan itself go with it, and the
work would be paid for from the capital improvement budget. A week later a Special Town Meeting
votes on three articles: a moderator, the money to repair the float, and the turning circle at
East Landing.

**A fact is the same wherever it is given.** An office's head, telephone number, address and
hours are the same in the directory, on its page and on every page that says to call it; a
board's day, time and place are the same in its rule, on the calendar and on each meeting; a price
is the same on every page that gives it. The tests compare the pages.

**A page's Contact section, or its Card**, is meant to stand beside the page: the office to call,
or what to do next. It comes after the page's first words, so it reads in its place without a
stylesheet, and there is one on a page at most.

## The review queue

So that Content › Review queue is not empty, the loader sends four things for review
(`demo/cabot/review.json`), through the same save and move functions as everything else:

| | Sent by | |
|---|---|---|
| A change to **Apply for a building permit** | Permit desk agent | Waiting. Two sections changed. |
| A change to **Trash & recycling** | the administrator | Waiting. It is the administrator's own request, so it is under "Waiting on others" for them. |
| A new page, **Snow & ice: who clears what** | Permit desk agent | Waiting. Never published, so visitors do not see it. |
| A change to **Pay a bill** | Permit desk agent | Sent back by the administrator ("Request changes"), so there is a decision under "Recently decided". |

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

The town has no "today" of its own, and a page is stored as it was drawn. So every date is
worked out for the day the demo is loaded (the day on the site's clock: its time zone in
Settings › Site basics), and nothing on a page says "today". The rules are in
`crates/baseline/src/demo/dates.rs`:

- **Boards meet by rule.** The Select Board on the second and fourth Monday, the Planning Board
  on the second Thursday, the Harbor Committee on the first Thursday, the School Committee on the
  second Wednesday. The calendar holds every meeting of last month, this month and the next two.
- **The Select Board's hearing** is at its first regular meeting a week off or more, so it is
  still to come until the next weekly reload. Its notice is dated the day of loading, or the last
  day before it that Town Hall was open. The **Special Town Meeting** is the Tuesday of the week
  after the hearing.
- **The ferry's move** began on the last Monday and runs for twelve weeks. Its notice is dated 13
  days before.
- **Other notices** are dated in the weeks before, none in the future. The lane restriction on
  Harbor Street is on the next Tuesday. Work on the sidewalks would start on the first May 1 that
  is two months or more after the hearing.
- **Events:** story hour is the next Thursday, the Harbor Market the first Saturday 3 to 9 days
  off, and the others follow it.
- **Once a year:** mooring applications are due on the next March 15, terms on the Planning Board
  end in June, and the transfer station's table lists the holidays that fall on a day it is
  open, this year's or, once they are past, next year's.

Loaded on Monday, January 4, 2027, for example: the ferry's move runs from January 4 to March 28,
the hearing is on January 11, the Planning Board meets on January 14 and the town on January 19.

**Running `baseline demo load` again never moves the dates.** Pages that are there are left
alone, so a few weeks after loading they are out of date.

**`baseline demo load --reset` brings them up to date.** It works the dates out again for the
day it runs, and writes a new revision for each demo page whose dates (or words) differ. On the
same day it changes nothing the second time. To keep a long-lived demo current, run it once a
week, or every night. Remember that it also puts back every demo page someone has edited.

No page names a season, so each reads right whichever month the dates land in.

**A time stays on one line.** The data is typed plainly ("8 a.m.–3 p.m."). As it is stored, a
no-break space goes before "a.m." and "p.m." and an invisible word joiner after the dash of a
range, so neither is split at the end of a line.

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

- **Put the demo back to its first words:** `baseline demo load --reset`. Each demo page that
  differs from the words in `demo/cabot/` (or whose dates have moved, see above) gets a new
  revision and is published again; a page that is as shipped is not written. Its menus, listings,
  forms, content types' fields, header and footer, and the words with its files are put back the
  same way, and so is the demo's stylesheet when the build or `--theme` gives one. No page is
  deleted, and the edits stay in each page's history. Pages in the trash or archived are left
  alone. It does not remove pages people added; on a site that has some, only the demo's pages
  are put back.
- **Bring a site up to date after the demo itself has changed** (a new build with other words
  in `demo/cabot/`): the same command. A page whose address the demo has changed is moved to the
  new one, and the old address redirects. A page the demo no longer has goes to the trash, and
  its address redirects to the page that answers for it. The earlier words stay in each page's
  history, where only editors see them; start again from nothing if they must be gone.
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

`baseline demo routes` prints the demo's 115 addresses and one search as a route manifest (the
shape `baseline routes` prints; see [performance.md](performance.md)), so the gates treat them
like any registered page of the public theme.

The tests assert the counts above, that a second load changes no table (the audit log and the
job queue included), that the checker finds nothing, that every page answers 200 and so does
every address on the site that any page links to, the two refusals, `--reset` (only what
differs, nothing the second time; a site left by an earlier version of the demo is brought up to
date), that every PDF passes the PDF check, and the dates: each rule over 800 days of loading,
the design's own dates on January 4, 2027, and that every page that gives the ferry's period
gives the same one. They read the calendar files of the meetings too.

## Change it

The data is in `demo/cabot/`, read at build time:

- `structure.json`: taxonomies and terms, content types and section types (the same shapes as
  their APIs), pictures (file, alt text, credit) and documents (file, and its `title` in Media,
  which is what the link to it reads), forms and listings (the same shapes as their APIs), menus,
  and the page frame.
- `pages.json`: each page's type, address, field values and sections, in the order they are
  made. The shape is the content API's (`POST /api/v1/content`), with the additions below.
- `review.json`: what is sent for review.
- `media/`: the pictures and documents, with where each came from in `CREDITS.md`. A new file
  also needs a line in `FILES` in `crates/baseline/src/demo.rs`. **To change a picture**, change
  its one line in `structure.json`: the file, its description and its credit.

A value can point at something by name instead of by id: `media:ferry` (a file's key),
`term:event_categories/Library & arts` (taxonomy and term), `item:/library` (a page made
earlier in the file).

**A date** is a name and a way to write it, in a field or in a sentence:

| In the data | Loaded on January 4, 2027 |
|---|---|
| `{{date:select_board#0}}` | `2027-01-11`, for a date field |
| `{{weekday:select_board#1}}` | Monday, January 25 |
| `{{day:ferry}}–{{day:ferry_end}}` | January 4–March 28 |
| `{{full:ferry-13}}` | December 22, 2026 |
| `{{long:planning_board#0}}` | Thursday, January 14, 2027 |
| `{{short:select_board#0}}` | Mon, Jan 11, 2027 |
| `{{medium:select_board#0}}` | Jan 11, 2027, as a page writes a date field |
| `{{year:moorings}}` | 2027 |

`#n` counts a board's meetings from the next one (`#-1` is the last), and `+n` or `-n` adds days.
The names, and the rule for each, are in `dates.rs`. The document titles in `structure.json` can
hold one too. Do not put a date in a page's address: the loader finds a page by its address, so
the address must not change from day to day. If a page's address has to change, list the old and
new ones under `moved` in `structure.json`; if a page goes, list it under `retired` with the page
that answers for it.

**A page for each of a board's meetings** is one entry with `slots`, the numbers it is made for:
`{n}` in it is the number, and `{place}` is `earlier-2` or `later-1`, for the address. A section
of a meeting's page can have `"when": "to_come"` or `"when": "held"`, so a page does not promise
an agenda for a meeting that is over. **`search_title`** is a page's title for search engines and
browser tabs: every one of the board's is called "Select Board meeting", so each has its date
there.

The last block of the footer is the line that says the town is fictional. Keep it last.

When you change the words, keep them passing the checker: `baseline demo load` (and the
tests) fail on any problem, a section that reads above grade 8 included. Use real alt text
from the picture's source, or leave the picture out. A PDF has to pass the PDF check (real
text, tags, a title and a language): the tests run it.

## Where it came from

The town was drawn as a set of pages first: the home page, services, a permit, the ferry, the
meetings calendar, notices, a board, the directory. The demo is those pages with the words of a
working town in them. The pages the design does not draw (the library, parks, news, events, local
history, visiting) began as the Cabot Cove sample site of the earlier Baseline, and agree with
the rest: the same addresses, hours and telephone numbers.

- The sample's scripted demonstrations are gone, because public pages load no script.
- Its fictional people were replaced by others, and it names no real person.
- Two of its photographs were left out because their origin could not be confirmed
  (`demo/cabot/CREDITS.md`).
- Addresses that changed on the way are under `moved`, and pages that went are under `retired`,
  each with the page that answers for it: bills, permits, and trash and recycling are services
  now.
