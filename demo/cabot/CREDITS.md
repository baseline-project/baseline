# Cabot Cove demo: credits

Cabot Cove is a fictional town. This is a demonstration of Baseline. Every address, office,
person, schedule, amount, trail and event in it is invented, and it is not the site of any
real municipality. The members of its Planning Board and Ada Wendlow, the poet its walk for
readers follows, are invented too. No author called Ada Wendlow was found when the name was
chosen.

## Words

`structure.json`, `pages.json` and `review.json` were written for this repository and carry its
licence (GPL-2.0-or-later). The pages about the library, the parks, local history and visiting
began as the Cabot Cove sample site written for the earlier Baseline.

## Generated pictures

Five pictures in `media/` were made with an image generator for this demo in December 2026.
They show no real place, boat or person.

| File | Shows | On |
|---|---|---|
| `morning-harbor.jpg` | The harbor at first light, with the town hall and the ferry | The home page, Visit Cabot Cove and the mooring permit |
| `ferry-float.jpg` | The ferry tied to timber pilings | Harbor & Waterfront |
| `east-landing.jpg` | The ramp and float at East Landing, with the ferry | "Ferry moves to East Landing" |
| `harbor-street-sidewalk.jpg` | The sidewalk on Harbor Street, looking toward Wharf Lane | The hearing's notice |
| `quarry-road-station.jpg` | The transfer station's shed and containers | Trash & recycling |

## Photographs

The three photographs in `media/` are **not** under the repository's licence. Each is used
under the [Unsplash License](https://unsplash.com/license), which allows copying, changing
and publishing them at no charge, without asking and without credit. They show real places
and are used to evoke a coastal town; none is a photograph of Cabot Cove. Each source page
was checked on 2026-12-14: it showed the same image and "Free to use under the Unsplash
License".

| File | Shows | Photographer | Source |
|---|---|---|---|
| `harbor.jpg` | Boats in Kennebunkport, Maine | Trent Erwin | https://unsplash.com/photos/wzHLQbwQ7Zs |
| `boat.jpg` | Boats in Portland, Maine | Jeana Bala | https://unsplash.com/photos/white-boat-on-dock-near-building-during-daytime-oJWjldYWJUs |
| `woods.jpg` | Sunlight between tall trees | Sebastian Unrau | https://unsplash.com/photos/sp-p7uuT0tw |

Each picture's credit is also kept with it in the media library (its Credit field) and on the
demo's own page at `/accessibility`.

## Documents

The PDFs in `media/` are as invented as the rest, and their words are this repository's
(GPL-2.0-or-later): the Select Board's agenda packet and draft minutes, the Planning Board's
agendas and minutes, the Harbor Street sidewalk plan, the Special Town Meeting warrant, the
annual meeting's draft articles, the mooring application checklist, the harbor mooring map, and
the harbor and mooring and land-use ordinances. The map is a drawing, not a chart. None has a
date in it, because a file cannot follow the day the demo is loaded; the title each has in the
media library does.

They were made on 2026-12-25 and 26: the words as an HTML page, printed to PDF by Chrome 159
(which tags it: headings, paragraphs, lists and a table), then given a metadata stream with a
title, a language and the PDF/UA mark. veraPDF 1.30 finds each compliant with PDF/UA-1
(`verapdf --flavour ua1`), and Baseline's own PDF check passes them. Their type is Schibsted
Grotesk, the admin's own font, embedded as a subset; the font is under the SIL Open Font
License (`crates/baseline-ui/assets/fonts/OFL-SchibstedGrotesk.txt`).

Two photographs from the earlier sample were left out because their origin could not be
confirmed: `books.jpg` (the source page on record shows a different photograph) and
`library.jpg` (the source page on record no longer exists).
