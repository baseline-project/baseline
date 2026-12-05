//! Every rule has `tests/fixtures/<rule-id>/fail.html` and `pass.html`.
//!
//! - `fail.html` must raise that rule (exactly `expect` times when the file
//!   says `<!-- expect: N -->`).
//! - `pass.html` must not raise it. Pass fixtures are written as near misses
//!   (false-positive guards): they hold the things a sloppy rule would flag.
//!
//! A first-line `<!-- context: {json} -->` sets the [`Context`] (serde, all
//! fields optional).

use std::fs;
use std::path::PathBuf;

use baseline_a11y::{Context, check, rule_set};

fn fixtures_dir() -> PathBuf {
    // Resolved at run time (cargo sets it for test runs; the cwd is the
    // package root otherwise).
    std::env::var_os("CARGO_MANIFEST_DIR")
        .map_or_else(|| PathBuf::from("."), PathBuf::from)
        .join("tests/fixtures")
}

fn directive<'a>(src: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<!-- {name}:");
    let start = src.find(&open)? + open.len();
    let end = src[start..].find("-->")? + start;
    Some(src[start..end].trim())
}

fn context(src: &str) -> Context {
    match directive(src, "context") {
        Some(json) => serde_json::from_str(json).expect("valid context JSON"),
        None => Context::fragment(),
    }
}

#[test]
fn every_rule_has_fixtures() {
    for rule in &rule_set().rules {
        for which in ["fail", "pass"] {
            let p = fixtures_dir().join(&rule.id).join(format!("{which}.html"));
            assert!(p.exists(), "missing fixture {}", p.display());
        }
    }
}

#[test]
fn fail_fixtures_fail() {
    let mut problems = Vec::new();
    for rule in &rule_set().rules {
        let path = fixtures_dir().join(&rule.id).join("fail.html");
        let src = fs::read_to_string(&path).unwrap();
        let report = check(&src, &context(&src));
        let hits: Vec<_> = report.issues.iter().filter(|i| i.rule == rule.id).collect();
        let expect: Option<usize> = directive(&src, "expect").map(|n| n.parse().unwrap());
        let ok = match expect {
            Some(n) => hits.len() == n,
            None => !hits.is_empty(),
        };
        if !ok {
            problems.push(format!(
                "{}: expected {} hit(s), got {}\n{:#?}",
                rule.id,
                expect.map_or("some".to_string(), |n| n.to_string()),
                hits.len(),
                report
                    .issues
                    .iter()
                    .map(|i| (&i.rule, &i.message, i.location.as_ref().map(|l| &l.path)))
                    .collect::<Vec<_>>()
            ));
        }
        for h in &hits {
            assert_eq!(h.wcag, rule.wcag);
            assert_eq!(h.severity, rule.severity);
            assert!(
                !h.message.contains('{'),
                "{}: unfilled placeholder in {:?}",
                rule.id,
                h.message
            );
            assert!(
                !h.fix.contains('{'),
                "{}: unfilled placeholder in {:?}",
                rule.id,
                h.fix
            );
            assert!(
                !h.title.contains('{'),
                "{}: unfilled placeholder in {:?}",
                rule.id,
                h.title
            );
            if let Some(loc) = &h.location {
                assert!(
                    loc.start < loc.end && loc.end <= src.len(),
                    "{}: bad range",
                    rule.id
                );
                assert!(src.is_char_boundary(loc.start) && src.is_char_boundary(loc.end));
                assert!(
                    src[loc.start..].starts_with('<'),
                    "{}: range does not start at a tag",
                    rule.id
                );
            }
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n\n"));
}

#[test]
fn pass_fixtures_pass() {
    let mut problems = Vec::new();
    for rule in &rule_set().rules {
        let path = fixtures_dir().join(&rule.id).join("pass.html");
        let src = fs::read_to_string(&path).unwrap();
        let report = check(&src, &context(&src));
        let hits: Vec<_> = report.issues.iter().filter(|i| i.rule == rule.id).collect();
        if !hits.is_empty() {
            problems.push(format!("{}: false positive(s):\n{:#?}", rule.id, hits));
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n\n"));
}
