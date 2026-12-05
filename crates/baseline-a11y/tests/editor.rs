//! The editor scenario from design frame C16: a page with an undescribed
//! image and a heading that skips a level, each pinned to its section.

use baseline_a11y::{Context, Detail, Mode, Report, Severity, check};

const PAGE: &str = r#"<!doctype html>
<html lang="en">
<head><title>Apply for a building permit | Town of Port Alder</title></head>
<body>
<header><a href="/">Town of Port Alder</a>
  <nav><a href="/services">Services</a> <a href="/departments">Departments</a> <a href="/news">News</a> <a href="/meetings">Meetings</a></nav>
</header>
<main>
  <section data-section="head">
    <p><a href="/services">Services</a> › <a href="/services/building">Building and inspections</a></p>
    <h1>Apply for a building permit</h1>
    <p>What you need before you start, what it costs, and how long a decision takes.</p>
  </section>
  <section data-section="text">
    <h2>Do you need a permit?</h2>
    <p>Most work on a building needs a permit: new construction, additions, decks, roofing, and changes to plumbing, gas or wiring. Painting, flooring and small repairs do not.</p>
  </section>
  <section data-section="image">
    <figure>
      <img src="/media/inspections-counter.jpg">
      <figcaption>The Inspections counter, first floor of Town Hall.</figcaption>
    </figure>
  </section>
  <section data-section="steps">
    <h4>How to apply</h4>
    <ol>
      <li>Check whether your project needs a permit</li>
      <li>Gather your plans and contractor details</li>
      <li>Apply and pay the fee</li>
      <li>Schedule inspections as the work proceeds</li>
    </ol>
  </section>
</main>
</body>
</html>
"#;

fn report() -> Report {
    let ctx = Context {
        language: Some("en".into()),
        ..Context::document()
    };
    check(PAGE, &ctx)
}

#[test]
fn two_problems_pinned_to_sections() {
    let r = report();
    let problems: Vec<_> = r.problems().collect();
    assert_eq!(problems.len(), 2, "{:#?}", r.issues);
    assert!(r.blocks_review());

    let img = problems
        .iter()
        .find(|i| i.rule == "img-alt-missing")
        .unwrap();
    let loc = img.location.as_ref().unwrap();
    assert_eq!(loc.section.as_deref(), Some("image"));
    assert_eq!(
        &PAGE[loc.start..loc.end],
        r#"<img src="/media/inspections-counter.jpg">"#
    );
    assert_eq!(
        loc.path,
        r#"body > main > section[data-section="image"] > figure > img"#
    );
    assert_eq!(img.wcag, "1.1.1");
    assert_eq!(img.severity, Severity::Error);

    let h = problems.iter().find(|i| i.rule == "heading-order").unwrap();
    assert_eq!(
        h.location.as_ref().unwrap().section.as_deref(),
        Some("steps")
    );
    assert_eq!(h.detail, Some(Detail::HeadingSkip { from: 2, to: 4 }));
    assert!(
        h.message.contains("from level 2 to level 4"),
        "{}",
        h.message
    );

    assert_eq!(r.for_section("steps").count(), 1);
    assert_eq!(r.for_section("text").count(), 0);
}

#[test]
fn rail_lists_every_check() {
    let r = report();
    let by_id = |id: &str| r.checks.iter().find(|c| c.id == id).unwrap();
    assert!(!by_id("images").passed);
    assert_eq!(by_id("images").examined, 1);
    assert!(!by_id("headings").passed);
    assert!(by_id("links").passed);
    assert_eq!(by_id("links").examined, 7);
    assert!(by_id("contrast").passed);
    assert!(by_id("reading").passed);
    assert_eq!(r.checks[0].id, "images", "rail order follows rules.toml");
    assert_eq!(r.stats.images, 1);
}

#[test]
fn fragment_uses_heading_base() {
    // The "steps" section on its own, sitting under the page's h2.
    let section = r#"<section data-section="steps"><h4>How to apply</h4></section>"#;
    let alone = check(section, &Context::fragment());
    assert!(alone.issues.iter().all(|i| i.rule != "heading-order"));

    let ctx = Context {
        heading_base: Some(2),
        ..Context::fragment()
    };
    let r = check(section, &ctx);
    let h = r.issues.iter().find(|i| i.rule == "heading-order").unwrap();
    let loc = h.location.as_ref().unwrap();
    assert_eq!(&section[loc.start..loc.end], "<h4>How to apply</h4>");
    assert_eq!(r.mode, Mode::Fragment);
    // Page-level rules do not run on fragments.
    assert!(r.checks.iter().all(|c| c.id != "page"));
    assert!(
        r.issues
            .iter()
            .all(|i| i.rule != "lang-missing" && i.rule != "heading-missing-h1")
    );
}

#[test]
fn report_round_trips_through_json() {
    let r = report();
    let json = serde_json::to_string(&r).unwrap();
    assert!(json.contains(r#""severity":"error""#));
    assert!(json.contains(r#""kind":"heading_skip""#));
    let back: Report = serde_json::from_str(&json).unwrap();
    assert_eq!(back, r);
}

#[test]
fn skip_rules() {
    let ctx = Context {
        skip_rules: vec!["img-alt-missing".into()],
        ..Context::document()
    };
    let r = check(PAGE, &ctx);
    assert!(r.issues.iter().all(|i| i.rule != "img-alt-missing"));
}

#[test]
fn messy_html_does_not_panic_and_ranges_stay_in_bounds() {
    let inputs = [
        "",
        "<",
        "<<<>>>",
        "<p>unclosed <b>bold <i>both</p> after",
        "<table><tr><td>a<td>b<tr><td>c</table>",
        "<img alt='x' src=\"a.png\"/><br/><br/><br/>",
        "<div id=a></div><div id=a></div><label for=a>x</label>",
        "<!-- <img> --><script>var s = '<img>';</script><img src=x>",
        "<svg><title>t</title><path d='M0 0'/></svg><a href=#>é😀</a>",
        "</div></span><p>stray closers</p>",
        "<html><body><body><h1>twice</h1>",
    ];
    for src in inputs {
        for mode in [Mode::Fragment, Mode::Document] {
            let ctx = Context {
                mode,
                ..Context::default()
            };
            let r = check(src, &ctx);
            for i in &r.issues {
                if let Some(l) = &i.location {
                    assert!(l.start <= l.end && l.end <= src.len(), "{src:?}: {l:?}");
                    assert!(src.is_char_boundary(l.start) && src.is_char_boundary(l.end));
                }
            }
        }
    }
}

#[test]
fn script_contents_are_not_html() {
    let src = r#"<script>document.write('<img src=x>')</script><img src="a.png" alt="A map of the harbour">"#;
    let r = check(src, &Context::fragment());
    assert!(r.issues.is_empty(), "{:#?}", r.issues);
}
