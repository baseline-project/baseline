# The public theme and a site's stylesheet

Baseline's public pages are plain HTML: headings, lists, links and forms, with class names on
the parts and no stylesheet. A browser shows them in its own look, and they work everywhere.

A site that wants its own look gives Baseline **one stylesheet and up to six fonts**. Every
public page of that site then links them (the search page and the page for an address with
nothing at it included), and so do the inline editor and the preview, which draw the same
page. Nothing else changes: the markup is the same with or without a stylesheet, and public
pages still load no script file.

## Give a site a stylesheet

You need the **Change site settings** permission (`settings.change`). Each site of an install
has its own.

### In the admin

**Settings › Stylesheet** (`/admin/settings/stylesheet`):

1. Choose the stylesheet, a `.css` file.
2. Choose its fonts, if it has any: `.woff2` files, several at once.
3. **Upload stylesheet**. Every page of the site uses it at once.

To change it later, send only what changed. Leave the stylesheet empty to keep the one the
site has; untick a font under **Fonts to keep** to drop it; a font file with the name of one
the site has takes its place. **Remove stylesheet** takes it all off after asking once, and
pages are plain HTML again.

If something is refused, the screen lists every problem with its line number and nothing is
saved.

### Through the API

| Method and path | Tool | What |
|---|---|---|
| `GET /api/v1/site-stylesheet` | `stylesheet.get` | The stylesheet's text, its fonts and the address pages link, or `{"stylesheet": null}` |
| `PUT /api/v1/site-stylesheet` | `stylesheet.set` | Set or change it |
| `DELETE /api/v1/site-stylesheet` | `stylesheet.remove` | Remove it |

A call needs a token. In **People › Agents › Connect an agent**, give the agent a role that
may change site settings (Site administrator) and **Act alone within its role**, then
**Create agent**: the token is shown once, on the next page. It works on that site only.

`PUT` takes JSON. Fonts are sent in base64, like files to the media API. The stylesheet is
sent as text (`css`) or, to send the file as it is, in base64 (`css_base64`). From the folder
that holds `site.css` and `fonts/`, the body is written to curl's input, since files this size
are too long to pass as one argument:

```sh
{ printf '{"css_base64": "'; base64 < site.css | tr -d '\n'
  printf '", "fonts": [{"name": "Archivo-Variable.woff2", "data": "'
  base64 < fonts/Archivo-Variable.woff2 | tr -d '\n'
  printf '"}]}'; } |
curl -X PUT https://example.org/api/v1/site-stylesheet \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' --data-binary @-
```

What you leave out stays as it is:

- no `css` and no `css_base64`: the site keeps its stylesheet;
- no `fonts`: it keeps its fonts. With `fonts`, the list is every font the site is to have: a
  font with `data` is uploaded, a font with only its `name` keeps the file already there, and
  a font not in the list goes. `"fonts": []` removes them all.

So an agent that changes a colour reads the text with `stylesheet.get` and sends it back
changed in `css`, and the fonts stay. A refusal answers 422 with every problem under
`errors`. A request can be about 4 MB, enough for the largest stylesheet and six fonts; a
tool call over MCP carries about 2 MB, so send large fonts a few at a time.

Each change is in the audit log (People › Audit log), with who made it and the files' names
and sizes.

### From the command line

On the server, with its `DATABASE_URL`, a folder that holds `site.css` and `fonts/` becomes
the site's stylesheet as the install's first administrator, and nothing else changes: no page
is loaded, put back or touched.

```sh
baseline demo theme /path/to/theme            # the install's one site
baseline demo theme --site parks.example.org /path/to/theme
```

It replaces the stylesheet the site has; when the site has this one already, it says so and
changes nothing. It is named for the demo ([demo.md](demo.md#its-stylesheet)) but works on any
site.

## Limits

| | |
|---|---|
| Stylesheet | One, at most 512 KB, UTF-8 text |
| Fonts | At most six, woff2 only, at most 400 KB each |
| Font names | Letters, digits, hyphens, underscores and dots, ending in `.woff2`, like `Archivo-Variable.woff2`. Upper and lower case count |
| Fonts loaded early | At most two |

## How the stylesheet names its files

The files are served beside each other, so the stylesheet names a font by a path from
itself:

```css
@font-face {
  font-family: "Archivo";
  src: url("fonts/Archivo-Variable.woff2") format("woff2");
  font-weight: 100 900;
  font-display: swap;
}
```

To have a font start loading with the page, before the stylesheet is read, mark it in a
comment. Mark only fonts every page shows at once, two at most:

```css
/* preload: fonts/Archivo-Variable.woff2 */
```

## What is refused, and why

A public Baseline page asks nothing of any other site, and a stylesheet must not start. So
before a stylesheet is kept it is read, and refused if it could make a browser fetch
anything but its own bundle:

| Refused | Why |
|---|---|
| `@import` | It loads another stylesheet. Put every rule in the one file |
| `url(…)` that is not a font uploaded with it (`url("fonts/Name.woff2")`) or a `data:` URI | It would load a file from somewhere else: another site, or a part of this one that can change. For a small picture, use a `data:` URI |
| `image-set()`, `image()`, `src()` | They take an address as plain words in quotes, or from a custom property, where the check cannot see it |
| A font that does not start with the woff2 signature (`wOF2`), whatever it is called | Only woff2 is served as a font |
| A quote or comment left open, a `url(` that is not closed or has spaces or quotes in a bare address | A browser guesses its way past these, so what was checked might not be what it reads. Close it, or put the address in quotes |

The check reads the stylesheet the way a browser does, so an escape such as `@\69mport` is
seen for what it is. It does not judge the CSS otherwise: a misspelt property is the
browser's to ignore.

## How pages get it

- The files are served from the site's own address, at `/site-theme/<hash>/site.css` and
  `/site-theme/<hash>/fonts/<name>`. The hash is made from the stylesheet and every font, so
  browsers and caches keep each file for a year (`Cache-Control: immutable`), and any change
  makes new addresses. The old ones stop answering at once.
- Every page's `<head>` gets `<link rel="stylesheet">`, and `<link rel="preload" as="font">`
  for the fonts marked. When the stylesheet is set, replaced or removed, every stored page of
  the site (and its not-found page) is dropped and drawn again on its next visit, and the
  cache in front of the site is told. Published pages are scanned again for accessibility, now with the rule for the
  size of links and buttons (plain pages are exempt: the browser sizes those).
- A site's backup holds its stylesheet and fonts, and a restore puts them back. Configuration
  sync does not carry them: set them on each environment.
- The demo site can carry one: see [demo.md](demo.md#its-stylesheet).

## What to style

The markup the default theme draws, from `crates/baseline/templates/theme/default/page.html`
and the section renderer. Names in angle brackets vary. Headings inside sections are `<h2>`;
the page's title is the only `<h1>`.

### On every page

| Selector | What |
|---|---|
| `body.home` | The home page |
| `body.type-<type>` | Every page: its content type in lower case, anything but letters and digits as a hyphen, as `type-page`, `type-news`, `type-event`, `type-job-posting`. The search page is `type-search`, the not-found page `type-not-found`, and a form on a page of its own `type-page` |
| `a.skip` | The skip link, first on the page. Show it at least when it has focus |
| `section.site-alert`, `.site-alert-urgent` | The alert bar: one `<p>`, its label in `<strong>`, an optional link, and `span.alert-time`: "Posted 9:40 a.m.", or "Posted January 3, 9:40 a.m." on a later day. A bar set on an earlier day without a start time has none |
| `header.site-head` › `div.wrap.head-row` | The header |
| `a.site-name` | The site's name, linking home |
| `nav.head-nav` | A menu in the header: `ul` › `li` › `a` |
| `div.head-block`, `p.block-title` | A text block in the header, and its heading |
| `button.menu-button`, `div.head-menus`, `button.menu-close` | A menu button on phones, when the stylesheet asks for one. See [A menu button on phones](#a-menu-button-on-phones) |
| `div.head-search` › `form.search-box` | A search box in the header. See [Search](#search) |
| `nav.lang-switch` | The languages this page is in |
| `nav.section-nav` › `div.wrap` | The links under the current top-level link |
| `div.wrap.page`, `.has-side` | Holds `main` and, when the frame has side blocks, `aside.side` |
| `main#main` | The page's own content, in an `<article>` |
| `p.lang-notice` | "This page is not available in Spanish yet" |
| `nav.crumbs` | Breadcrumbs: `ol` › `li` › `a`, the page itself a `<span>` |
| `aside.side` › `.block` | Side blocks: `nav.block` (a menu, with `<h2>` and nested `ul`), `div.block` (text in `div.text`, or a listing) |
| `footer.site-foot` › `div.wrap.foot-grid` › `.block` | Footer blocks, as in the side |
| `p.site-copy` | The site's name at the foot |
| `.wrap` | Any full-width band's inner box: give it the page's width |

The link for the page being read has `aria-current="page"`; in the header menu, the link
above it has `aria-current="true"`. Style those, there is no class.

A page that is not in the menu belongs to the nearest page above it, by address, that is:
`/meetings/select-board` to the link to `/meetings`. That link has `aria-current="true"`, and the
breadcrumbs go through it: Home, Meetings, Select Board. The links under the current top-level
link (`nav.section-nav`) show only on pages the menu holds.

### A menu button on phones

**To get a menu button on phones, style `.head-menus`.** The header then holds a button, and a
box with every menu and search box of the header in it, which the button opens and closes:

```html
<button type="button" class="menu-button" popovertarget="site-menu">Menu</button>
<div class="head-menus" id="site-menu" popover>
<nav class="head-nav" aria-label="Main menu">…</nav>
<div class="head-search">…</div>
<button type="button" class="menu-close" popovertarget="site-menu" popovertargetaction="hide">Close</button></div>
```

A browser keeps that box closed until the button opens it or the stylesheet shows it, so a
stylesheet needs these rules to have the menu in place on wide screens:

```css
@media (width >= 48rem) {
  .menu-button, .menu-close { display: none }
  .head-menus {
    display: flex; position: static; width: auto; height: auto; margin: 0; padding: 0;
    border: 0; overflow: visible; background: none; color: inherit;
  }
}
/* A browser that knows no popovers shows the links as they are: the buttons do nothing. */
@supports not selector(:popover-open) { .menu-button, .menu-close { display: none } }
```

On a phone, `.head-menus` is drawn over the page: give it a place (`inset`, `width`), a
background and a color.

- **A stylesheet with no rule for `.head-menus` keeps the header without a button**, and so does
  a site with no stylesheet. Uploading a stylesheet that has one, or no longer has one, changes
  the header of every page. What counts is the class in a rule's selector, not a comment.
- There is no script in it. The browser opens the box, closes it on Escape, on Close and on a
  tap outside, puts the focus back on the button, and tells a screen reader whether it is open.
- Text blocks and the languages stay outside the box, where they were. A header with no menu has
  no button.

### A page's content

| Selector | What |
|---|---|
| `header.page-head` | The `<h1>` and `div.summary` |
| `div.text` | Formatted text: `p`, `h2` to `h4`, `ul`, `ol`, `blockquote`, `strong`, `em`, `a`, `br` |
| `p.link-alone` | In formatted text anywhere but in the header, a paragraph that is one link and nothing else: a place for a button. The link may be bold (`<strong>`) |
| `<wbr>@` | An email address that is a link's words (a contact, a field, a table's cell, formatted text) may break before its `@`, but not in the header: `town.clerk<wbr>@town.example`. The link's address, copied text and what is stored have no break |
| `section.steps` | Numbered steps: `<h2>`, `ol` › `li`. A step with a title starts with it: `strong.step-title`, a space, then its text |
| `figure.image` | A picture: `<picture>` or `<img>` with its width and height, and `<figcaption>`. The page's first one loads at once (`fetchpriority="high"`), the rest lazily. On the home page that first one is the hero: its `sizes` is `100vw`, so give it the window's width. If the file chosen for the section is not a picture, the figure holds an `a.file` link to it in the picture's place |
| `aside.callout`, `.callout-notice`, `.callout-warning`, `.callout-good_news` | A callout. `p.tone` holds "Warning" or "Good news" |
| `section.contact` | A person or office: its `<h2>` ("Contact" unless it has a heading of its own), the name in `<strong>`, then a `ul` of address (`li.contact-address`, a `<br>` between its lines), email, phone and hours. Each starts with its label in `span.contact-label` ("Email:"): to show a label to screen readers alone, take it out of view, not out of the page (`display: none` does that) |
| `nav.related-links` | A short list of links |
| `section.table-section` | A table: an optional `<h2>` and `p.table-intro`, then `div.table-wrap` › `<table>`, then an optional `div.table-note`. See [Tables](#tables) |
| `details.disclosure` | A fold-out: its line in `<summary>`, its text in `div.text`. It has `open` when the page loads with it open. Leave the text to the browser to hide, so find in page can open it |
| `section.search-section` › `form.search-box` | A search box, with an optional `<h2>`. See [Search](#search) |
| `section.details` | The item's other fields, as a `<dl>`: at the end of the page, or where a Details section puts them, there with that section's `<h2>` if it has a heading. A text field that is a phone number and nothing else is a `tel:` link, and one that is an email address a `mailto:` link, here and in a listing's fields. For a type that keeps a time (a meeting, not a notice), a `<p>` with `a.cal-add` follows the list |
| `section.section-<type>` › `div.field-<name>` | A section type made on the site: each field's value. In the type's name `_` is `-`; a field's name is as it is |
| `a.file` | A file that is not a picture (a PDF, a spreadsheet, a recording) in an "Image or file" field: a link to the file. See [Files](#files) |
| `ul.files` › `li` | Several files in one field: one `a.file` in each `li` |
| `div.section-<extension>-<type>` | A section drawn by an extension |

### Tables

A Table section draws one table, with the column names in `<thead>` and a name for each row in
its first cell:

```html
<section class="table-section" aria-labelledby="s-0193a…">
<h2 id="s-0193a…">Fees</h2>
<p class="table-intro">Due when a mooring is assigned.</p>
<div class="table-wrap"><table role="table">
<thead role="rowgroup"><tr role="row"><th scope="col" role="columnheader">Item</th><th scope="col" role="columnheader" class="num">Amount</th></tr></thead>
<tbody role="rowgroup"><tr role="row"><th scope="row" role="rowheader" data-label="Item">Annual permit</th><td role="cell" class="num" data-label="Amount">$75</td></tr></tbody>
</table></div>
<div class="table-note"><p class="link-alone"><a href="/harbor/fees">Every harbor fee</a></p></div>
</section>
```

- **`data-label`** is the cell's column name. On a narrow screen a stylesheet can stack each row
  and show the name beside its value:

  ```css
  @media (width < 48rem) {
    .table-section thead { position: absolute; clip-path: inset(50%); width: 1px; height: 1px; overflow: hidden }
    .table-section tr, .table-section th, .table-section td { display: block }
    .table-section td::before { content: attr(data-label) ": " / "" }
  }
  ```

- **The roles are written out** because a browser may stop reading an element as part of its
  table once `display` changes. Keep the column names in the page (clip them, as above, never
  `display: none`), so a screen reader still says them.
- **`.num`** is on the heading and the cells of a column in which every filled cell is a number or
  an amount, like `$75`, `1,250` or `12.5%`: `.table-section .num { text-align: right }` lines
  them up. One cell with a word in it, or a range, and the column has no class.
- With **The first column names each row** off, the first cell of a row is a `<td>`.
- A column or row left without a name has an empty `<td>` where its heading would be.
- A cell that is a phone number and nothing else is a `tel:` link, and one that is an email
  address and nothing else a `mailto:` link. Everything else in a cell is text.
- A no-break space inside a cell stays, so `7:15 a.m.` can be kept on one line.
- `div.table-wrap` is the table's box: for a border with round corners, or to let a wide table
  scroll sideways. Stack the rows rather than scroll where you can: not every browser lets a
  keyboard into a box that scrolls.

### Files

An "Image or file" field (and a reference to media) shows a picture as a picture, and any
other file as a link to it. The link is where the field's value goes: in the `<dd>` of
`section.details` for an item's own field, in `div.field-<name>` for a field of a section type
made on the site, and in `figure.image`, before its `<figcaption>`, for an Image section given
a file that is not a picture.

```html
<dt>Agenda</dt><dd><a class="file" href="/media/o/3f/3f9c….pdf" data-media-id="0193a…">Select Board agenda, March 4 (PDF, 240 KB)</a></dd>
```

Several files in one field are a list. One file is the link alone, with no list around it.

```html
<dt>Documents</dt><dd><ul class="files">
<li><a class="file" href="/media/o/3f/3f9c….pdf" data-media-id="0193a…">Select Board agenda, March 4 (PDF, 240 KB)</a></li>
<li><a class="file" href="/media/o/a1/a1b2….xlsx" data-media-id="0193b…">FY27 budget (Excel, 1.3 MB)</a></li>
</ul></dd>
```

- **The link's words** are the file's title, then its type and size in brackets, all inside
  the link, so it says what it opens wherever it is read out. The title is the file's **Title**
  in Media, which an editor changes on the file's screen (an agent with `media.update`). It
  starts as the file's name without its ending, with `-` and `_` read as spaces and a capital
  first letter: `fee-schedule.pdf` is "Fee schedule". A file whose title has been emptied is
  called that again. The type is PDF, Word, Excel, PowerPoint, MP4, QuickTime, WebM, MP3, M4A,
  Ogg, WAV or FLAC.
- **The size does not break.** Between its number and its unit is a no-break space (U+00A0),
  so a narrow column never ends a line on "1.3" and starts the next with "MB". The examples
  above have it too.
- **It opens where the visitor is**: no new tab, and the browser shows a PDF or saves the file
  as it sees fit. Word, Excel and PowerPoint files are always saved.
- **`data-media-id`** is the file's id in Media, as on `figure.image`.
- **To style one type**, match the end of the address: `a.file[href$=".pdf"]`. If you add an
  icon, add it as decoration (a background, or `content` with empty alternative text:
  `content: url("data:…") / ""`), and leave the words: they are the link's name.
- A picture among several files is an `<li>` of the list too. Pictures alone are drawn one
  after another, with no list.
- A file that has been deleted from Media draws nothing, and a field left with no files is left
  out. A new title, a new file in its place, or deleting it draws its pages again.

### Listings

| Selector | What |
|---|---|
| `section.listing` | A listing, with its `<h2>`. A listing of one content type also has `listing-<type>`, the type named as on `<body>` (`listing-news`, `listing-event`); one of every type has none |
| `nav.listing-filter` | Links that narrow the list to one value of a field, [below](#narrowing-a-list) |
| `ul.listing-items` › `li` | One page in it |
| `p.listing-title` | Its title, a link. When another row of the listing has the same title and the listing shows a date, the link ends with its date in `.sr-only` ("Select Board, January 11, 2027"), and with its time when the date is the same too |
| `p.listing-meta` | Date, type or author, with ` · ` between |
| `div.listing-summary` | Its summary |
| `dl.listing-fields` | Other fields the listing shows. A date is in parts, [below](#dates) |
| `nav.pager` | "Page 2 of 5" in a `<p>`, then `ul` › `li` › Previous and Next (`a[rel="prev"]`, `a[rel="next"]`). The search page's pager is the same. A Listing section set to **Show only the first items** has none, and shows the listing's first page whatever `?page=` says |

#### Narrowing a list

**Let visitors narrow it by**, in a Listing section's settings (`"filter": "notice_type"` in the
API), names one field of the listing's content type whose values come from a set: options, or
terms. Between the heading and the list there is then a link for each value that a published
item has.

```html
<nav class="listing-filter" aria-labelledby="s-1-filter"><p id="s-1-filter">Notice type</p><ul><li><a href="/notices" aria-current="true">All</a></li><li><a href="/notices?type=public-hearing">Public hearing</a></li></ul></nav>
```

The one chosen has `aria-current="true"`, and the pager keeps the choice. With fewer than two
values there is nothing to choose and no `nav`. A value nobody has shows the whole list. It is
for a whole list: not for a calendar, nor for one that shows only its first items.

#### Dates

A date field in a listing is a `dd.listing-date`, its month, day and year each in a `<span>`, so
a stylesheet can make a tile of it. It reads as one date with no stylesheet, and the parts are
in the order of the page's language ("7 ene 2027", "7. Jan. 2027").

```html
<dt>Meeting date</dt><dd class="listing-date"><time datetime="2027-01-07"><span class="mon">Jan</span> <span class="day">7</span><span class="yr">, 2027</span></time></dd>
```

### Calendars

A Listing section can show its listing as a calendar, one month at a time: **Show as ›
Calendar** in the section's settings (`"display": "calendar"` in the API). The choice is there
for a listing of one content type that has a date field. Set the same way, any other listing is
drawn as a list.

```html
<section class="listing listing-meeting listing-calendar" aria-labelledby="s-1">
<h2 id="s-1">January 2027</h2>
<nav class="cal-nav" aria-label="Month"><ul><li><a rel="prev" href="?month=2026-12">Previous<span class="sr-only"> month, December 2026</span></a></li><li><a rel="next" href="?month=2027-02">Next<span class="sr-only"> month, February 2027</span></a></li></ul></nav>
<table class="cal"><caption class="sr-only">January 2027</caption>
<thead><tr><th scope="col"><abbr title="Sunday">Sun</abbr></th>…</tr></thead>
<tbody>
<tr><td class="cal-empty"></td>…<td><time datetime="2027-01-01">1</time></td>…</tr>
<tr>…<td class="cal-today" aria-current="date"><time datetime="2027-01-04">4</time></td>…</tr>
<tr>…<td><time datetime="2027-01-11">11</time><ul><li><a href="/meetings/select-board-9">Select Board<span class="sr-only">, January 11</span></a> <span class="cal-time">6 p.m.</span></li></ul></td>…</tr>
…
</tbody></table>
<ol class="cal-list">
<li><div class="cal-when"><time datetime="2027-01-11">Monday, January 11</time> <span class="cal-time">6 p.m.</span></div><div class="cal-what"><a href="/meetings/select-board-9">Select Board<span class="sr-only">, January 11</span></a><p class="cal-where">Town Hall, 12 Harbor Street</p><a class="cal-add" href="/meetings/select-board-9.ics">Add to calendar<span class="sr-only">: Select Board, January 11</span></a></div></li>
</ol>
<p class="cal-feed"><a class="cal-subscribe" href="webcal://…/meetings/calendar.ics">Subscribe to this calendar</a> <a class="cal-feed-url" href="https://…/meetings/calendar.ics">Calendar file (.ics)</a></p>
</section>
```

| Selector | What |
|---|---|
| `section.listing-calendar` | The calendar, beside the classes every listing has |
| `h2` | The month. When the section has a heading: "Harbor events: January 2027" |
| `nav.cal-nav` | Previous and Next |
| `table.cal` | The month as a grid, weeks from Sunday to Saturday |
| `td.cal-empty` | A place in the first or last week that is not in the month |
| `td.cal-today` | Today, by the site's clock (`aria-current="date"`) |
| `.cal-time` | An item's time, in the grid and in the list |
| `ol.cal-list` | The same month as a list. `div.cal-when` holds the day and time, `div.cal-what` the title, the place and the link to its calendar file |
| `p.cal-where` | The item's place |
| `a.cal-add` | The item's calendar file |
| `p.cal-none` | In the list's place when the month has nothing in it |
| `p.cal-feed` | `a.cal-subscribe` subscribes to the calendar in an app, `a.cal-feed-url` is the same feed's plain address |

- **The grid and the list say the same**, so a stylesheet can show one of them on phones and
  the other on wide screens, or both. Hide the one you leave out with `display: none`.
- **The date** is the content type's first date field (one that holds a single date). **The
  time** is that field's when it has one, else the type's text field named `time` (or
  `start_time`), shown as an editor wrote it. **The place** is its text field named `place` or
  `location`.
- **Items of a day are in order of time.** A time is read when it says one thing: "6 p.m.",
  "6:30–8:00 pm Eastern", "18:30", "10 a.m. to noon". Anything else ("After the regular
  meeting", "6:30" with no a.m. or p.m.) is shown as it is, and the item comes first on its day,
  as one with no time does.
- **The listing's rules hold**: a listing of what is "today or later" is empty before today. Its
  sort, its fields and its number per page are for lists.
- **Every item with a date has a calendar file** at its address with `.ics` after it
  (`/meetings/select-board-9.ics`), and the calendar a feed under its page's address
  (`/meetings/calendar.ics`; a second calendar on the page has its listing's name in it,
  `calendar-library-events.ics`). They hold what visitors see: published items, from two years
  back to two years ahead in a feed. An item whose time cannot be read is on its whole day, with
  the words in its description. When a page moves, the old address of its file leads to the new
  one.
- **Previous and Next** lead two years back and two years ahead. An address further out still
  answers, and tells search engines not to index it.
- **It turns over by itself** at the site's midnight, and is drawn again when an item of its
  type is published, changed or taken off the site.

### Forms

| Selector | What |
|---|---|
| `section.form` | A form, with its `<h2>` |
| `div.form-errors` | The list of problems after a post: `<h3>`, then links to the questions |
| `div.q`, `.q-err` | One question, and one with a problem |
| `label`, `fieldset` › `legend` | The question's words. `span.opt` is "(optional)" |
| `p.hint`, `p.err` | Help, and the problem with an answer |
| `div.choice` | One radio button or tick box with its `<label>` |
| `button[type="submit"]` | The send button, in the form's own words |
| `div.form-done` | The confirmation, in the form's place |
| `div.hp` | A trap for robots. It has the `hidden` attribute and must stay hidden |

### Search

The search box, wherever it is: a section of a page, in the header, on the not-found page.

```html
<form class="search-box" role="search" action="/search" method="get">
<label for="q-0193a…">Search services and information</label>
<p class="hint" id="q-0193a…-hint">For example: mooring permit</p>
<div class="search-row"><input id="q-0193a…" name="q" type="search" aria-describedby="q-0193a…-hint" maxlength="200"><button type="submit">Search</button></div>
</form>
```

A section wraps it in `section.search-section`, the header in `div.head-search`. In the header
the label's words are the box's `placeholder` as well, so a stylesheet that has no room there can
put the label out of sight: clip it like `.sr-only`, never `display: none`, since it is what names
the box. The hint is left out when there is none. Each input has an id of its own, so style the classes. While Search is
turned off (Extend › Extensions) none is drawn.

The search page:

| Selector | What |
|---|---|
| `form.site-search` | The search page's own form: a `<label>`, `input#site-search-q`, a `<button>` |
| `p.site-search-count` | "4 results for …" |
| `nav.search-types` | The types found, each a link that keeps only its results: a `<p>` ("Show"), then `ul` › `li` › `a`, its number in `span.n`. "All" is first, and the one chosen has `aria-current="true"`. It is there when there is more than one type |
| `nav.search-sort` | The order of the results: a `<p>` ("Sort by"), then `ul` › `li` › `a`, "Best match" and "Newest first", with `aria-current="true"` on the one they are in. It is there when a result has a date; results without one come last |
| `ol.site-search-results` › `li` | A result: `p.result-type` (for a file its kind and size too: "Document · PDF, 180 KB"), a link, `p.result-date` when its type has a date, then a `<p>` of summary |
| `div.search-help` | When nothing is found: an `<h2>`, tips in a `ul`, a `<p>`, and the site's `popular` menu |
| `nav.related-links.popular` | The menu with the machine name `popular`, if the site has one: its name as `<h2>`, then `ul` › `li` › `a` |
| `nav.pager` | The pages of results, drawn as a listing's: "Page 2 of 5" in a `<p>`, then `ul` › `li` › `a[rel="prev"]`, `a[rel="next"]` |

```html
<nav class="search-types" aria-labelledby="search-types">
<p id="search-types">Show</p>
<ul>
<li><a href="?q=mooring" aria-current="true">All <span class="n">4</span></a></li>
<li><a href="?q=mooring&amp;type=document">Documents <span class="n">1</span></a></li>
<li><a href="?q=mooring&amp;type=notice">Notices <span class="n">3</span></a></li>
</ul>
</nav>
<ol class="site-search-results">
<li><p class="result-type">Notice</p>
<a href="/notices/mooring-applications">Mooring applications due March 15</a>
<p class="result-date"><time datetime="2027-01-02">January 2, 2027</time></p>
<p>The Harbor Office is accepting applications for the coming season.</p></li>
<li><p class="result-type">Document · PDF, 180 KB</p>
<a class="file" href="/media/o/3f/3f9c….pdf" data-media-id="0193a…">Mooring application checklist<span class="sr-only"> (PDF, 180 KB)</span></a></li>
</ol>
```

- **The type** is the content type's name, and the links to one type say it in the plural on a
  site in English. **The date** is the type's first date field, as in a
  [calendar](#calendars).
- **Files are found by their title**, the words pages show as their link ([Files](#files)), as
  long as a published page shows them. They are of the type "Document".
- Two results with the same title end their links with their dates, in `.sr-only`.
- The words around the results are in the site's default language, as the search is.

### The not-found page

An address with nothing at it answers 404 with a page in the site's frame: its header, menus,
footer and stylesheet, in the language of the address (`/es/…` in Spanish). It is
`body.type-not-found`, and `main` holds:

| Selector | What |
|---|---|
| `header.page-head` | Its `<h1>`, and `div.summary` with a link home |
| `form.search-box` | A search box. See [Search](#search) |
| `nav.related-links.popular` | The links of the menu with the machine name `popular`, under the menu's name in an `<h2>`, when the site has one |

It has no breadcrumbs, nothing in its menus is marked as the current page, and it tells search
engines not to index it. It is drawn once per site and language and kept, and drawn again when
its frame, menus, stylesheet or languages change.

### Good to know

- **`.sr-only`** marks words for screen readers ("page of News" after Next, "Error:" before a
  problem). Hide them from the eye by clipping, never with `display: none`.
- **`[hidden]`** is how a form hides a question that does not apply, and its trap for robots.
  Do not let a `display` rule of yours show them again: `[hidden] { display: none !important }`
  is a good first rule.
- **Keep focus visible**, and give links and buttons a target of at least 24 by 24 CSS pixels
  (WCAG 2.2). With a stylesheet, their size is the site's own, and the accessibility scan
  checks it.
- **In the editor and the preview, each section sits in a plain `<div>`** inside `<article>`.
  Do not rely on a section being a direct child of `<article>` (`article > .text`), or it
  will look right for visitors and wrong for editors.
- Parts in another language than the page carry `lang`. A translated page may wrap its
  untranslated parts in a `<div lang>`.
- Pictures say their width and height, so `img { max-width: 100%; height: auto }` keeps the
  page from jumping.
