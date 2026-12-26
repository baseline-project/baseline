# baseline-a11y

Baseline's built-in accessibility checker. It's a pure Rust library that checks the HTML Baseline renders. It's fast enough to run on every save in the editor: about 2 ms for a 30 KB page and about 9 ms for a 300 KB page, single-threaded, in a release build.

```rust
use baseline_a11y::{check, Context, Mode};

let ctx = Context {
    language: Some("en".into()),
    reading_level: Some(8.0),
    mode: Mode::Document,
    ..Context::default()
};
let report = check(html, &ctx);

for issue in report.problems() {
    // issue.rule      "img-alt-missing"
    // issue.wcag      "1.1.1", issue.level A, issue.severity Error
    // issue.title     "No description"            (the problem strip)
    // issue.message   "This image has no description. …"
    // issue.fix       "Add a description that says what the image shows. …"
    // issue.location  path, byte range, data-section
}
let blocked = report.blocks_review(); // "Send for review" stays blocked
```

## The API

- **`check(html, &Context) -> Report`** takes either a full document or a fragment, such as one section.
- **`Context`** holds the following:
  - `language`: the site language;
  - `theme`: text and background colour pairs from the design tokens;
  - `reading_level`: the target grade (default 8; `None` turns the rule off);
  - `mode`: `Document` or `Fragment`;
  - `heading_base`: the heading level just before a fragment, so the first heading in a section can be checked;
  - `skip_rules`: rule ids to leave out.
- **`Report`** holds the following:
  - `issues`: in document order;
  - `checks`: one line per check for the editor's rail, passed or failed, with how many things it looked at;
  - `stats`: images, links, headings, words, sentences and reading grade;
  - `rules_version`: the version of the rule set that produced the report.
  - `problems()` returns the errors and warnings. `blocks_review()` says whether there are any. `for_section(id)` returns the issues inside one section.
- **`Issue`** holds:
  - `rule` and `check`;
  - `wcag`, the WCAG 2.2 success criterion;
  - `level` (A/AA/AAA) and `severity` (error/warning/notice);
  - `title`, `message` and `fix`, all in plain language;
  - `location`, which is `None` only for theme colours. It holds:
    - a CSS-like `path`;
    - the `start..end` byte range of the element in the input;
    - the `section` from the nearest `data-section` ancestor.
  - Some issues also carry a structured `detail`: the heading levels, the contrast numbers, or the reading grade with the longest sentences.
- Everything is `serde`-serializable.

Severity maps to the design. An **error** is "Blocks some visitors". A **warning** is "Harder to use". Both count as problems and block "Send for review". A **notice** is advice and never blocks.

## What it checks

| Check | Rule | WCAG 2.2 | Severity |
|---|---|---|---|
| Images | `img-alt-missing` | 1.1.1 A | error |
| | `img-alt-filler`: "image", "photo", "logo", file names, camera names (IMG_1234), repeated words, the file name without its extension | 1.1.1 A | error |
| | `img-alt-repeats-caption`: alt that repeats the figcaption or the caption next to it | 1.1.1 A | warning |
| | `img-decorative-alt`: spacers, dividers, 1px images, `role=presentation` or `aria-hidden` that still carry alt text | 1.1.1 A | warning |
| | `img-link-no-text`: an image-only link with no name | 2.4.4 A | error |
| Headings | `heading-order`: skipped levels, including `heading_base` for fragments | 1.3.1 A | error |
| | `heading-empty` | 1.3.1 A | error |
| | `heading-multiple-h1` (documents only) | 1.3.1 A | warning |
| | `heading-missing-h1` (documents only) | 2.4.6 AA | warning |
| Links | `link-empty` | 2.4.4 A | error |
| | `link-ambiguous`: "click here", "read more", "here", "more", "link"… | 2.4.4 A | warning |
| | `link-same-text-different-url` | 2.4.4 A | warning |
| | `link-url-text` | 2.4.4 A | warning |
| | `link-new-window`: `target=_blank` with no warning in the name, the hidden text, the title or aria-describedby | 3.2.5 AAA | notice |
| Documents | `link-pdf`: flags the link for the background PDF check | 1.3.1 A | notice |
| Tables | `table-no-headers` | 1.3.1 A | error |
| | `table-th-scope`: only where headers run both across and down, or there are several header rows | 1.3.1 A | warning |
| | `table-layout`: nested tables, headings or navigation in cells, one row or one column, with no headers or caption | 1.3.1 A | notice |
| Forms | `form-label-missing`: no label, aria-label, aria-labelledby or title | 4.1.2 A | error |
| | `form-placeholder-only` | 3.3.2 A | error |
| | `button-name` | 4.1.2 A | error |
| Language | `lang-missing` (documents only) | 3.1.1 A | error |
| | `lang-invalid`: the page's lang isn't valid BCP 47 (documents only) | 3.1.1 A | error |
| | `lang-part-invalid`: lang on a passage isn't valid BCP 47 | 3.1.2 AA | error |
| | `lang-mismatch`: the page language differs from `Context::language` (documents only) | 3.1.1 A | notice |
| Structure | `fake-list`: paragraphs or `<br>` lines starting with "•", "-", "1."… | 1.3.1 A | warning |
| | `br-spacing`: 3 or more `<br>` in a row, or 2 or more empty paragraphs | 1.3.1 A | notice |
| ARIA | `aria-role-invalid`: checked against ARIA 1.2, DPUB-ARIA and Graphics-ARIA | 4.1.2 A | error |
| | `aria-hidden-focusable` | 4.1.2 A | error |
| | `duplicate-id` | 1.3.1 A | warning |
| | `duplicate-id-referenced`: the duplicated id is used by a label or ARIA attribute | 1.3.1 A | error |
| Contrast | `contrast-theme`: the theme's token pairs | 1.4.3 AA | error |
| | `contrast-inline`: inline `color` and `background`, when both resolve. Large text is 24px, or 18.66px bold | 1.4.3 AA | error |
| Reading | `reading-level`: Flesch-Kincaid grade per `data-section`, or per page, above the target; email and web addresses are not counted as words | 3.1.5 AAA | warning |
| Media | `video-captions`: no captions or subtitles track. Muted video is skipped | 1.2.2 A | error |
| | `audio-transcript`: no transcript mentioned nearby (a heuristic) | 1.2.1 A | notice |
| Page | `document-title` (documents only) | 2.4.2 A | error |

The words people see, the criteria and the severities live in [`rules.toml`](rules.toml). It's versioned: bump `version` when rules change.

## What it can't do

This is a fast first line of checking. It doesn't replace axe-core in a real browser, and it doesn't replace a person testing with a screen reader and a keyboard.

- **No CSS and no layout.** Contrast only covers theme pairs and inline styles that resolve to opaque colours. It can't see stylesheets, `var()`, background images, transparency or text over images. It also can't tell when something is hidden by a stylesheet, or check focus order, focus visibility, target size, reflow or zoom.
- **No scripts.** It checks the HTML as rendered on the server. Content added by JavaScript, and the behaviour of widgets, aren't checked.
- **Heuristics can be wrong.** These rules guess:
  - filler alt;
  - decorative images;
  - layout tables;
  - fake lists;
  - transcripts;
  - URL-like text.

  Their pass fixtures guard against the false positives we know about, but they're still guesses.
- **Meaning isn't checked.** It can't tell whether an alt text is *accurate*, whether a heading describes its section, or whether captions match the audio. A person still has to judge that.
- **Reading level only works for English.** Syllables are counted from vowel groups, and the grade ignores sections with fewer than 40 words or 3 sentences. Text in navigation, forms, tables and code is not read, nor is the list of a month's items in a calendar (`section.listing-calendar ol.cal-list`): they are not prose.
- **Embeds and PDFs aren't checked.** It doesn't look inside embedded players (YouTube and similar iframes) or PDFs. PDF links are only flagged for the separate check.
- **Byte ranges are approximate.** html5ever doesn't report positions, so a light scanner pairs each parsed element with its source tag. Elements the parser invents, such as an implied `<tbody>`, take their parent's range. Badly broken markup can shift a range to a nearby tag.

## How to add a rule

1. **Write the words.** Add a `[[rule]]` to `rules.toml` with:
   - `id`;
   - `check`, one of the `[[check]]` groups;
   - `wcag`, `level` and `severity`;
   - `title`, `message` and `fix`.

   Write in plain language: say what's wrong and who it affects, then what to do. `{name}` placeholders get filled in by the rule. Bump `version`.
2. **Write the code.** Add a struct to the right module in `src/rules/` and implement `Rule`:

   ```rust
   pub(crate) struct MyRule;
   impl Rule for MyRule {
       fn id(&self) -> &'static str { "my-rule" }
       // fn document_only(&self) -> bool { true }  // page-level rules
       fn check(&self, doc: &Doc, ctx: &Context, out: &mut Sink) {
           for &i in doc.tagged("img") {
               if /* problem */ false {
                   out.at(i, &[("name", "value".into())]);
               }
           }
       }
   }
   ```

   `Doc` gives you:
   - `tagged`, `with_role` and `by_id` to look things up;
   - `ancestors`, `closest` and `descendants` to move around;
   - `accessible_name`, `text` and `visible_text` for text;
   - the `hidden` and `section` fields on each element.

   Call `out.examined(n)` so the rail can say how many things were checked.
3. **Register it.** Add it to `registry()` in `src/rules/mod.rs`.
4. **Add fixtures.** Add `tests/fixtures/<id>/fail.html`, which must raise the rule, and `pass.html`, which must not. Make the pass fixture a near miss: put the things a careless version of the rule would wrongly flag in it. Optional first lines are `<!-- context: {json} -->` and `<!-- expect: N -->`.

Tests fail if a rule is registered but has no metadata, has metadata but isn't registered, lacks fixtures, or leaves a `{placeholder}` unfilled.

## Tests

```sh
corgi test -p baseline-a11y                    # rules, fixtures, editor scenario
corgi test --release -p baseline-a11y budget   # asserts the 5 ms / 20 ms budgets
```

In debug builds the budget test only guards against blow-ups, at 50 times the budget.
