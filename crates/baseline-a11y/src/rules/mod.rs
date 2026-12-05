//! Rules: one struct per rule id, registered in [`registry`].
//!
//! A rule reads the indexed [`Doc`] and reports through [`Sink`]. Everything
//! people see (criterion, level, severity, words) comes from rules.toml by
//! the rule's id, so a rule only decides *where* the problem is and fills in
//! the message's `{placeholders}`.

use std::collections::HashMap;
use std::sync::LazyLock;

use crate::doc::Doc;
use crate::meta::{RuleMeta, fill, rule_set};
use crate::{CheckResult, Context, Detail, Issue, Mode, Report, Severity, Stats};

mod aria;
mod contrast;
mod forms;
mod headings;
mod images;
mod language;
mod links;
mod media;
mod page;
mod reading;
mod structure;
mod tables;

/// A single accessibility rule.
pub(crate) trait Rule: Send + Sync {
    /// The rule's id in rules.toml.
    fn id(&self) -> &'static str;

    /// Rules about the page as a whole (language, title, one h1) return true
    /// and are skipped for fragments.
    fn document_only(&self) -> bool {
        false
    }

    fn check(&self, doc: &Doc, ctx: &Context, out: &mut Sink);
}

/// Every rule, in the order they run. Add new rules here.
pub(crate) fn registry() -> &'static [Box<dyn Rule>] {
    static RULES: LazyLock<Vec<Box<dyn Rule>>> = LazyLock::new(|| {
        vec![
            // images
            Box::new(images::AltMissing),
            Box::new(images::AltFiller),
            Box::new(images::AltRepeatsCaption),
            Box::new(images::DecorativeAlt),
            Box::new(images::LinkNoText),
            // headings
            Box::new(headings::Order),
            Box::new(headings::Empty),
            Box::new(headings::MultipleH1),
            Box::new(headings::MissingH1),
            // links
            Box::new(links::Empty),
            Box::new(links::Ambiguous),
            Box::new(links::SameTextDifferentUrl),
            Box::new(links::UrlText),
            Box::new(links::NewWindow),
            Box::new(links::Pdf),
            // tables
            Box::new(tables::NoHeaders),
            Box::new(tables::ThScope),
            Box::new(tables::Layout),
            // forms
            Box::new(forms::LabelMissing),
            Box::new(forms::PlaceholderOnly),
            Box::new(forms::ButtonName),
            // language
            Box::new(language::Missing),
            Box::new(language::Invalid),
            Box::new(language::PartInvalid),
            Box::new(language::Mismatch),
            // structure
            Box::new(structure::FakeList),
            Box::new(structure::BrSpacing),
            // aria
            Box::new(aria::RoleInvalid),
            Box::new(aria::HiddenFocusable),
            Box::new(aria::DuplicateId),
            Box::new(aria::DuplicateIdReferenced),
            // contrast
            Box::new(contrast::Theme),
            Box::new(contrast::Inline),
            // reading
            Box::new(reading::Level),
            // media
            Box::new(media::VideoCaptions),
            Box::new(media::AudioTranscript),
            // page
            Box::new(page::Title),
        ]
    });
    &RULES
}

/// Where rules report issues and counts.
pub(crate) struct Sink<'d, 'a> {
    doc: &'d Doc<'a>,
    meta: &'static RuleMeta,
    issues: Vec<Issue>,
    examined: HashMap<&'static str, usize>,
    pub stats: Stats,
}

impl Sink<'_, '_> {
    /// Report the current rule at element `el`.
    pub fn at(&mut self, el: usize, vars: &[(&str, String)]) {
        self.push(Some(el), vars, None);
    }

    /// Report with structured detail; `el` is `None` for problems outside the HTML.
    pub fn push(&mut self, el: Option<usize>, vars: &[(&str, String)], detail: Option<Detail>) {
        let m = self.meta;
        self.issues.push(Issue {
            rule: m.id.clone(),
            check: m.check.clone(),
            wcag: m.wcag.clone(),
            level: m.level,
            severity: m.severity,
            title: fill(&m.title, vars),
            message: fill(&m.message, vars),
            fix: fill(&m.fix, vars),
            location: el.map(|i| self.doc.location(i)),
            detail,
        });
    }

    /// Say how many things this rule looked at. The check's count is the
    /// largest any of its rules reports (several rules look at the same links).
    pub fn examined(&mut self, n: usize) {
        let check = rule_set()
            .checks
            .iter()
            .find(|c| c.id == self.meta.check)
            .map(|c| c.id.as_str());
        if let Some(check) = check {
            let e = self.examined.entry(check).or_default();
            *e = (*e).max(n);
        }
    }
}

pub(crate) fn run(doc: &Doc, ctx: &Context) -> Report {
    let set = rule_set();
    let mut sink = Sink {
        doc,
        meta: &set.rules[0],
        issues: Vec::new(),
        examined: HashMap::new(),
        stats: Stats::default(),
    };
    let mut ran_checks: Vec<&str> = Vec::new();
    for rule in registry() {
        if rule.document_only() && ctx.mode == Mode::Fragment {
            continue;
        }
        if ctx.skip_rules.iter().any(|s| s == rule.id()) {
            continue;
        }
        let meta = set
            .get(rule.id())
            .unwrap_or_else(|| panic!("rule {} missing from rules.toml", rule.id()));
        sink.meta = meta;
        if !ran_checks.contains(&meta.check.as_str()) {
            ran_checks.push(meta.check.as_str());
        }
        rule.check(doc, ctx, &mut sink);
    }

    let mut issues = sink.issues;
    issues.sort_by_key(|i| i.location.as_ref().map(|l| (l.start, l.end)));

    let checks = set
        .checks
        .iter()
        .filter(|c| ran_checks.contains(&c.id.as_str()))
        .map(|c| {
            let mine = issues.iter().filter(|i| i.check == c.id);
            let (mut problems, mut notices) = (0, 0);
            for i in mine {
                if i.severity == Severity::Notice {
                    notices += 1;
                } else {
                    problems += 1;
                }
            }
            CheckResult {
                id: c.id.clone(),
                title: c.title.clone(),
                passed: problems == 0,
                problems,
                notices,
                examined: sink.examined.get(c.id.as_str()).copied().unwrap_or(0),
            }
        })
        .collect();

    let mut stats = sink.stats;
    stats.elements = doc.els.len();
    stats.images = doc.tagged("img").len();
    stats.links = doc
        .tagged("a")
        .iter()
        .filter(|&&a| doc.els[a].has("href"))
        .count();
    stats.headings = doc.tagged_any(&["h1", "h2", "h3", "h4", "h5", "h6"]).len();

    Report {
        rules_version: set.version,
        wcag: set.wcag.clone(),
        mode: ctx.mode,
        issues,
        checks,
        stats,
    }
}

// ------------------------------------------------------------ shared helpers

/// Lower-case, trim, and drop surrounding punctuation and arrows.
pub(crate) fn normalize(s: &str) -> String {
    let lower = s.to_lowercase();
    let t = lower.trim_matches(|c: char| !c.is_alphanumeric());
    crate::doc::collapse(t)
}

/// Words made of letters and digits only, lower-cased.
pub(crate) fn words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

pub(crate) fn has_role(doc: &Doc, i: usize, roles: &[&str]) -> bool {
    doc.els[i]
        .attr("role")
        .and_then(|r| r.split_ascii_whitespace().next())
        .is_some_and(|r| roles.iter().any(|x| r.eq_ignore_ascii_case(x)))
}

/// Visible links: `a[href]`, `area[href]` and `role="link"`.
pub(crate) fn links(doc: &Doc) -> Vec<usize> {
    let mut v: Vec<usize> = doc
        .tagged_any(&["a", "area"])
        .into_iter()
        .filter(|&i| doc.els[i].has("href"))
        .collect();
    v.extend(
        doc.with_role(&["link"])
            .into_iter()
            .filter(|&i| !matches!(doc.els[i].name, "a" | "area")),
    );
    v.sort_unstable();
    v.retain(|&i| !doc.els[i].hidden);
    v
}

/// Does `i` contain an image-like element (img, svg, role=img)?
pub(crate) fn contains_image(doc: &Doc, i: usize) -> bool {
    doc.descendants(i).any(|d| {
        matches!(doc.els[d].name, "img" | "svg" | "picture")
            || (doc.els[d].name == "input"
                && doc.els[d]
                    .attr("type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("image")))
            || has_role(doc, d, &["img"])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_rule_has_metadata_and_back() {
        let set = rule_set();
        let ids: Vec<&str> = registry().iter().map(|r| r.id()).collect();
        for id in &ids {
            assert!(
                set.get(id).is_some(),
                "{id} is registered but not in rules.toml"
            );
        }
        for r in &set.rules {
            assert!(
                ids.contains(&r.id.as_str()),
                "{} is in rules.toml but not registered",
                r.id
            );
            assert!(
                set.checks.iter().any(|c| c.id == r.check),
                "{} uses unknown check {}",
                r.id,
                r.check
            );
            assert!(
                r.wcag.split('.').count() == 3
                    && r.wcag.split('.').all(|p| p.parse::<u8>().is_ok()),
                "{} has a malformed criterion {}",
                r.id,
                r.wcag
            );
        }
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len(), "duplicate rule id in registry");
    }
}
