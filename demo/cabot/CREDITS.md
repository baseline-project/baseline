# Cabot Cove demo: credits

Cabot Cove is a fictional town. This is a demonstration of Baseline. Every address, office,
person, schedule, amount, trail and event in it is invented, and it is not the site of any
real municipality. Ada Wendlow, the local author its library corner and literary trail are
named for, is invented too; no person or author of that name was found when it was chosen.

## Words

`structure.json` and `pages.json` were mapped from the Cabot Cove sample site written for
the earlier Baseline. They are part of this repository and carry its licence
(GPL-2.0-or-later).

## Photographs

The four photographs in `media/` are **not** under the repository's licence. Each is used
under the [Unsplash License](https://unsplash.com/license), which allows copying, changing
and publishing them at no charge, without asking and without credit. They show real places
and are used to evoke a coastal town; none is a photograph of Cabot Cove. Each source page
was checked on 2026-12-14: it showed the same image and "Free to use under the Unsplash
License".

| File | Shows | Photographer | Source |
|---|---|---|---|
| `harbor.jpg` | Boats in Kennebunkport, Maine | Trent Erwin | https://unsplash.com/photos/wzHLQbwQ7Zs |
| `boat.jpg` | Boats in Portland, Maine | Jeana Bala | https://unsplash.com/photos/white-boat-on-dock-near-building-during-daytime-oJWjldYWJUs |
| `lighthouse.jpg` | Portland Head Light, Cape Elizabeth, Maine | Adam Bixby | https://unsplash.com/photos/white-lighthouse-Sah7aFQzZOM |
| `woods.jpg` | Sunlight between tall trees | Sebastian Unrau | https://unsplash.com/photos/sp-p7uuT0tw |

The credit is also kept with each file in the media library (its Credit field) and on the
demo's own page at `/accessibility`.

## The agenda

`media/select-board-agenda.pdf` is the Meeting page's agenda as a one-page PDF, for the page's
Agenda field. Its words are this repository's (GPL-2.0-or-later), as invented as the rest. It
was made for the demo on 2026-12-25: the words as an HTML page, printed to PDF by Chrome 159
(which tags it: headings, paragraphs and a numbered list), then given a metadata stream with
its title, its language and the PDF/UA mark. veraPDF 1.30 finds it compliant with PDF/UA-1
(`verapdf --flavour ua1`), and Baseline's own PDF check passes it. Its type is Schibsted
Grotesk, the admin's own font, embedded as a subset; the font is under the SIL Open Font
License (`crates/baseline-ui/assets/fonts/OFL-SchibstedGrotesk.txt`).

Two photographs from the earlier sample were left out because their origin could not be
confirmed: `books.jpg` (the source page on record shows a different photograph) and
`library.jpg` (the source page on record no longer exists).
