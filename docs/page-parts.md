# Parts of a page: for editors

What an editor needs to know to use these parts. How each is marked up, for a site's own
stylesheet, is in [theme.md](theme.md#what-to-style).

## Tables

Add a **Table** section for fees, opening hours, tide times: anything with two or more columns.

1. Copy the cells in your spreadsheet (Excel, Google Sheets, Numbers, LibreOffice), the row of
   column names first.
2. Click the section on the page and paste. Or paste into **Rows**, in the section's settings.

The table shows as you paste. Under **Rows** a line says what it came to, like "12 rows, 3
columns".

- **To type or change a row**, use the Rows box: one line for each row, with `|` between the
  cells.

  ```text
  Item | Amount
  Annual permit | $75
  ```

- **The first line is the column names.** They are read out with each cell by a screen reader,
  and shown beside each value where a phone stacks the rows, so keep them short.
- **The first column names each row**, unless you turn that off in the section's settings. Turn
  it off when the first column is a value like the others, as in a list of ferry times.
- **Blank lines and empty columns are left out**, and a row that is too short is filled with empty
  cells.
- **Cells are plain text.** A cell with only a phone number in it becomes a link to call it. For
  any other link, use **Note**, the text under the table.
- A table has at least two columns and one row under the column names, and at most 200 rows, 12
  columns and 300 characters in a cell. One that is unfinished can be saved as a draft but not
  published. For a single column, use a list.

An agent sends the rows as a list of lines (or one text), with a tab or `|` between the cells:

```json
{"type": "table", "values": {"heading": "Fees", "rows": ["Item | Amount", "Annual permit | $75"]}}
```

## Fold-outs

A **Fold-out** section is one line people click to read what is under it, for text most visitors
can skip: exceptions, questions, long lists.

- The **Heading** is the line they click. Say what is inside: "Batteries, paint and electronics",
  not "More".
- It is closed when the page loads, unless you turn on **Open when the page loads**. A browser's
  own find in page opens it when the words are inside.
- Keep what everyone needs out of it.

## Steps with titles

A step can have a title in front of its text. The title is the step's first line:

- **On the page**, put the caret where the title ends and press **Shift and Enter**, or use
  **Line break** in the section's bar.
- **In the form**, put the text on the line under the title, starting with a space:

  ```text
  Prepare your application
    Use the checklist to gather your vessel details.
  File by March 15
    Bring it to the Harbor Office during office hours.
  ```

An agent sends the line break in the step: `"Prepare your application\nUse the checklist…"`. A
step without one looks as it always did.

## Contacts, links and phone numbers

- A **Contact** section can have a heading of its own ("Harbor Office") in place of "Contact",
  and an address, on as many lines as it takes.
- **A link on a line of its own** can be drawn as a button by the site's stylesheet. In a text
  section, make a paragraph of the link and nothing else; make it bold for the main thing to do
  on the page, if the site's designer has set it up that way.
- **A phone number alone in a field**, like "207-555-0146" in a department's Phone field, or in a
  table's cell, is a link that calls it. A number with words around it is text.

## Details in their place

A meeting's date, time and place, or an office's phone number, are fields of the page itself. They
show as a list at the end of the page. To show them somewhere else, add a **Details** section
there, with a heading like "Attend the meeting" if it needs one: the list moves to it, and is not
repeated at the end.

- Only the first Details section on a page shows the list.
- It is offered for types of page that have fields of their own.
- Fill the fields in with the page's other settings. Empty ones are left out, and with none filled
  in the section shows nothing.

## Search boxes

A search box sends visitors to the site search. It can sit in two places, and in both:

- **On a page**: add a **Search box** section. Its heading, label and hint are all optional.
- **In the header of every page**: Structure › Page frame, choose the Header, **Add section**,
  **Search box**. You need the permission to change structure.

The **label** is the words above the box. Without one it says "Search this site", in the page's
language. The **hint** is an example under it, like "For example: mooring permit": it stays in
view while someone types, which words inside the box would not.

If Search is turned off in Extend › Extensions, search boxes are not shown.

## The page for an address that is not there

Someone who follows an old link gets a page that says so, with a link home, a search box and,
if you make one, a short list of the pages people want most:

1. In Structure › Menus, add a menu called **Popular** (its machine name has to be `popular`;
   you can change the name visitors read afterwards, to "Most asked for", say).
2. Add five or six links to it: pay a bill, trash and recycling, permits, contact the town.

It needs no place in the page frame.

## The menu on phones

On a site whose stylesheet has the rules for it, the header's menus and search box sit behind a
**Menu** button on phones. There is nothing to set: it is what the site's designer asks for in
the stylesheet ([theme.md](theme.md#a-menu-button-on-phones)). Change what is in it as before, in
Structure › Menus and Structure › Page frame.

## Pages that are not in the menu

Most pages need no menu link of their own. A page belongs to the nearest page above it, by
address, that is in the menu: with **Meetings** (`/meetings`) in the menu, the page
`/meetings/select-board` shows Home, Meetings, Select Board above its title, and Meetings is
marked in the header. So give a page the address of the part of the site it belongs to.

## The time on the alert bar

The alert bar (Structure › Alert bar) says when it was posted, on the site's clock (Settings ›
Site basics): "Posted 9:40 a.m.". The time is when the bar starts, or, if you give it no start
time, when you last saved it. From the next day a bar with a start time says the day as well, and
one without says nothing more, so give an alert that will last a start time.
