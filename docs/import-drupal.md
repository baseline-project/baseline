# Import from Drupal

Baseline can bring a Drupal 10 or 11 site across: content types, Paragraphs, taxonomies,
menus, media and files, people, addresses and redirects. It reads the old site through
Drupal's core JSON:API module, only ever with `GET`, and changes nothing there.

Start it from the installer (G07, "Import from Drupal") or, on an installed site, from
**Content › Import**. You need the `settings.change` permission. Agents can do the same with
the `import.*` MCP tools (`import.source`, `import.plan`, `import.run`, `import.status`,
`import.problems`, `import.cancel`) or `/api/v1/import`.

## Before you start: turn on JSON:API in Drupal

1. In Drupal, go to **Extend**, tick **JSON:API** (core, under Web services) and install it.
   Drupal asks to turn on **Serialization** too.
2. Leave JSON:API read only (**Configuration › Web services › JSON:API**, "Accept only JSON:API
   read operations"). Baseline never writes.
3. Check `https://your-drupal-site/jsonapi` answers with a list of resource types.
4. Optional, but better: let Baseline sign in as a Drupal administrator.
   - **Username and password**: turn on core's **HTTP Basic Authentication** module, and use
     an administrator account (or a role with "Administer content types", "Administer users"
     and "View user email addresses"). Over https only.
   - **Or an OAuth token** from the Simple OAuth module.

   Without signing in, Baseline sees what a visitor sees. That still works, with three
   differences, all shown in the plan: field kinds are worked out from the content instead
   of read from Drupal's field settings (so list options and empty fields can be missed);
   people come across only if their email addresses are public (they usually are not); and
   unpublished pages are left out.

**Keeping the sign-in.** Under the sign-in fields is a tick box, **Keep this sign-in for
importing again**, off by default.

- **Off:** the password or token is used for the plan you start, then wiped when that run ends
  (finished, failed or stopped). Each later plan or import asks for it again, beside its
  button; it is used for that run and wiped again.
- **On:** it is kept, so you can plan and import again without typing it. Untick the box (and
  save the source) to wipe it at once.

Either way it is stored encrypted with `BASELINE_SECRET_KEY` (the same key single sign-on
uses), even for one run, and sent only to the Drupal site's own address, never to a CDN or
another host. Without that key set, Baseline refuses to take one. Over the API,
`POST /api/v1/import/source` takes `"keep": true`, and `POST /api/v1/import/plan` and
`/run` take `{"password": …}` or `{"token": …}` when the sign-in was not kept (without it
they answer 422 on that field).

## Plan, then import

**Make a plan.** Baseline reads every page of the site and works out what each thing
becomes here. It writes nothing but the plan: a table of what will be made ("Article →
article (new), 340 pages") and a list of everything that cannot come across, in plain words.

**Import now.** The same steps, writing. It runs in the background; the screen updates itself
every few seconds (no script needed) and you can leave it. **Stop** stops after the current
page; whatever was written stays.

**Import again** at any time. Things already imported are matched by their Drupal uuid:
an unchanged page is skipped, a changed one gets a new revision (its history stays), a new
one is added. Nothing is copied twice. Entering the same Drupal address again (to add a
password, say) keeps that memory; a different address starts a new one.

## What becomes what

| Drupal | Baseline |
|---|---|
| Node type | Content type with the same machine name. If one exists already (Baseline's `page`), Drupal's fields are added to it and its pages join it. |
| Title | Title (up to 255 characters, as in Drupal) |
| Body (`body`) | Text sections at the top of the page; inline images become Image sections in place |
| Paragraphs field | Sections, in order. Each paragraph type becomes a section type (`_drupal` is added if the name is taken by one made here). Paragraph uuids become section ids. |
| Paragraphs inside paragraphs | Sections after their parent, one after another (sections do not nest) |
| Text (plain, long) | Text |
| Formatted text | Formatted text, cleaned to Baseline's subset (below) |
| Integer, decimal, float | Number (decimal keeps its scale) |
| Boolean | Yes or no |
| Date, timestamp | Date, with or without a time |
| Date range | Date: the start only (noted) |
| Link | Link, with its address rewritten |
| Email, telephone | Email, text |
| List (text, integer, float) | List with the same options |
| Entity reference to content / terms / media | Page, term or media reference |
| Image, file | Media; the file is downloaded and its alt text kept |
| Vocabulary and terms | Taxonomy, with each term's parent and order |
| Media (image, document, audio, video) | Media library items, with alt text |
| Remote video (oEmbed) | Not imported (noted): link to the video instead |
| Menu and `menu_link_content` | Menu (Drupal's `main` joins Baseline's main menu). Links to pages follow the page; links deeper than two levels sit under their top-level link (noted); disabled links are left out. |
| URL alias | The page's address, made to fit Baseline's rules (`/About_Us` → `/about-us`); when it had to change, the old address redirects |
| Redirect module redirects | Redirects (301 or 302) |
| User accounts | People, invited, with no password and no email sent. Blocked accounts are turned off. Accounts without a readable email address are left out (noted). |
| Published | Published (published in Drupal but missing a value Baseline requires: kept as a draft, noted) |
| Created, changed, author, revision author | Kept: the revision's author is the Drupal revision author |

Everything is written by the **Migration importer** agent (People › Agents). The audit log
credits it, every imported revision credits it next to the Drupal author, and its last action
reads "Imported from Drupal".

### Formatted text

Kept: paragraphs, headings (`h1` → level 2, `h5`/`h6` → level 4), lists, quotes, bold,
italic, links and line breaks. Wrappers (`div`, `span`, `section`) are unwrapped and classes
and styles dropped. Images (`<img>`, CKEditor 5 `<drupal-media>` embeds, figures with
captions) come out of the text: the file is imported as media with its alt text and an Image
section takes its place (after the text block it sat in, for fields other than the body).
Tables become one paragraph per row; embedded frames (`iframe`, video), scripts and forms are
dropped. Each change is listed in the report with a link to the page in Drupal.

### Links

`/node/12`, `entity:node/12`, `internal:/node/12` and aliases (`/about-us`) point to the
page's new address; links to files under `/sites/…/files/` bring the file across and point
to it in the media library; links to other sites are unchanged. A link to a Drupal page that
was not imported (a term page, a view) keeps its old path and is listed, so you can add a
redirect.

## How it runs

Each step is a background job (`import.step`, see [jobs.md](jobs.md)) that reads one page of
50 from one collection, writes it, records where the next one starts and queues the next job.
A restart or crash picks up from the last finished page; a page that runs twice changes
nothing the second time. A failing page is tried three times, then the run stops with the
reason on screen.

Steps: structure (types, sections, vocabularies, menus) → people → terms → an address for
every page (so links between pages resolve in one pass) → media → pages → menu links →
redirects.

Baseline is polite to the old site: one request at a time, a pause between requests
(`BASELINE_IMPORT_DELAY_MS`, default 250), and it waits when Drupal answers 429 or 503 with
`Retry-After`.

## Limits

- Drupal 10 and 11 with core JSON:API. Drupal 7 is not supported.
- One language: translations are not imported.
- Things deleted in Drupal stay here after a re-import; things trashed or archived here are
  left alone.
- A page's address is set on its first import; later alias changes in Drupal are not followed.
- Not imported (and named in the plan): comments, Metatag values, postal address, geolocation,
  webform and video-embed fields, remote videos, Layout Builder layouts, blocks, views,
  Drupal roles and permissions, passwords.
- Field widgets, display settings and text formats are not read; formatted text always uses
  Baseline's subset.
- Only `/node/<n>` pages get new addresses; term pages and views have no counterpart.
