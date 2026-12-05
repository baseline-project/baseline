//! Time budgets: the checker runs on every save in the editor.
//!
//! - a typical 30 KB page: under 5 ms
//! - a large 300 KB page: under 20 ms
//!
//! Single-threaded, best of several runs. The budgets are asserted in
//! release builds:
//!
//! ```sh
//! corgi test --release -p baseline-a11y budget
//! ```
//!
//! Debug builds are many times slower, so there the test only guards against
//! blow-ups (budget x 50) and prints the timings.

use std::time::{Duration, Instant};

use baseline_a11y::{ColorPair, Context, check};

/// One realistic content section, with a mix of everything the rules look at
/// (and a few real problems, so issue reporting is exercised too).
fn section(n: usize) -> String {
    format!(
        r##"<section data-section="s{n}" id="s{n}">
  <h2>Section {n}: permits, fees and inspections</h2>
  <p>Most work on a building needs a permit: new construction, additions, decks, roofing, and changes to plumbing, gas or wiring. Painting, flooring and small repairs do not. If you are not sure, <a href="/permits/check-{n}">check whether your project needs a permit</a> or call the Inspections office.</p>
  <p>Applications are reviewed in the order they arrive. Most decisions take about ten working days. We will email you when your permit is ready, and you can <a href="/permits/status">track your application online</a>.</p>
  <figure>
    <img src="/media/photo-{n}.jpg" alt="An inspector checking the frame of a new deck" width="800" height="533">
    <figcaption>Inspections happen at each stage of the work.</figcaption>
  </figure>
  <h3>What you need</h3>
  <ul>
    <li>Plans of the work, drawn to scale</li>
    <li>Your contractor's name and licence number</li>
    <li>Proof that you own the property, or a letter from the owner</li>
    <li><a href="/files/application-{n}.pdf">The application form (PDF, 2 pages)</a></li>
  </ul>
  <table>
    <caption>Permit fees</caption>
    <thead><tr><th scope="col">Permit</th><th scope="col">Fee</th><th scope="col">Typical wait</th></tr></thead>
    <tbody>
      <tr><td>Deck</td><td>$80</td><td>5 days</td></tr>
      <tr><td>Fence</td><td>$40</td><td>3 days</td></tr>
      <tr><td>Addition</td><td>$420</td><td>15 days</td></tr>
    </tbody>
  </table>
  <form action="/search" method="get">
    <label for="q{n}">Search permits</label>
    <input id="q{n}" name="q" type="search">
    <button type="submit">Search</button>
  </form>
  <p>Questions? <a href="/contact/inspections">Contact the Inspections office</a>, <a href="https://state.example.gov/codes" target="_blank">read the state building code</a>, or <a href="/permits/more-{n}">read more</a>.</p>
  <p style="color:#555555;background:#ffffff">Office hours are Monday to Friday, 9am to 5pm.</p>
</section>
"##
    )
}

fn page(target_bytes: usize) -> String {
    let mut body = String::new();
    let mut n = 0;
    while body.len() < target_bytes.saturating_sub(1200) {
        body.push_str(&section(n));
        n += 1;
    }
    format!(
        r#"<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>Apply for a building permit | Town of Port Alder</title></head>
<body>
<header><a href="/"><img src="/logo.svg" alt="Town of Port Alder home"></a>
<nav aria-label="Main"><ul><li><a href="/services">Services</a></li><li><a href="/departments">Departments</a></li><li><a href="/news">News</a></li><li><a href="/meetings">Meetings</a></li></ul></nav></header>
<main><h1>Apply for a building permit</h1>
{body}</main>
<footer><p>Town of Port Alder, 1 Main Street. <a href="/accessibility">Accessibility</a></p></footer>
</body>
</html>
"#
    )
}

fn ctx() -> Context {
    Context {
        language: Some("en".into()),
        theme: vec![
            ColorPair {
                name: "body".into(),
                foreground: "#1b2a41".into(),
                background: "#ffffff".into(),
                large_text: false,
            },
            ColorPair {
                name: "link".into(),
                foreground: "#1a4dbf".into(),
                background: "#ffffff".into(),
                large_text: false,
            },
        ],
        ..Context::document()
    }
}

fn best_of(html: &str, runs: usize) -> (Duration, usize) {
    let ctx = ctx();
    let mut best = Duration::MAX;
    let mut issues = 0;
    for _ in 0..runs {
        let t = Instant::now();
        let r = check(html, &ctx);
        let e = t.elapsed();
        issues = r.issues.len();
        best = best.min(e);
    }
    (best, issues)
}

#[test]
fn budget() {
    let small = page(30 * 1024);
    let large = page(300 * 1024);
    // Warm up lazy statics (rules.toml) outside the timing.
    let _ = check("<p>x</p>", &Context::fragment());

    let (t_small, i_small) = best_of(&small, 15);
    let (t_large, i_large) = best_of(&large, 7);
    let release = !cfg!(debug_assertions);
    eprintln!(
        "baseline-a11y budget ({}): {} KB in {:.2?} ({} issues), {} KB in {:.2?} ({} issues)",
        if release { "release" } else { "debug" },
        small.len() / 1024,
        t_small,
        i_small,
        large.len() / 1024,
        t_large,
        i_large,
    );
    assert!(
        i_small > 0 && i_large > i_small,
        "the generated page should raise some issues"
    );

    let slack = if release { 1 } else { 50 };
    assert!(
        t_small < Duration::from_millis(5 * slack),
        "30 KB page took {t_small:?} (budget {}ms)",
        5 * slack
    );
    assert!(
        t_large < Duration::from_millis(20 * slack),
        "300 KB page took {t_large:?} (budget {}ms)",
        20 * slack
    );
}
