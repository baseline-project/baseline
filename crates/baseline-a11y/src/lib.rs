//! Baseline's native accessibility checker.
//!
//! [`check`] parses HTML that Baseline renders (a whole page or one section)
//! and returns a [`Report`] of problems, each tied to a WCAG 2.2 success
//! criterion, an element path, a byte range in the input, and the
//! `data-section` the element sits in. It is fast enough to run on every save
//! (see `tests/budget.rs`).
//!
//! ```
//! use baseline_a11y::{check, Context};
//!
//! let report = check(r#"<img src="counter.jpg">"#, &Context::fragment());
//! assert_eq!(report.issues[0].rule, "img-alt-missing");
//! assert_eq!(report.issues[0].wcag, "1.1.1");
//! assert!(report.blocks_review());
//! ```
//!
//! Rule metadata (criterion, level, severity, words) lives in `rules.toml`;
//! rule logic lives in `src/rules/`. See the README for how to add a rule.

mod color;
mod doc;
mod lang;
mod meta;
mod readability;
mod rules;
mod source_map;

use serde::{Deserialize, Serialize};

pub use color::{Rgb, contrast_ratio, parse_color};
pub use meta::{CheckMeta, RuleMeta, RuleSet, rule_set};
pub use readability::flesch_kincaid_grade;

/// Whether the HTML is a whole page or a piece of one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// A full document: `<html>`, `<head>`, `<body>`. Page-level rules run
    /// (language, title, one h1).
    Document,
    /// A fragment, such as one section. Page-level rules are skipped.
    #[default]
    Fragment,
}

/// A text colour and the background it sits on, from the theme's design tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColorPair {
    /// The token pair's name, e.g. "body" or "link on banner".
    pub name: String,
    /// Text colour: any CSS colour this crate can resolve (hex, rgb(), hsl(), named).
    pub foreground: String,
    /// Background colour.
    pub background: String,
    /// True when the pair is only used for large text (24px, or 18.66px bold).
    #[serde(default)]
    pub large_text: bool,
}

/// What the checker needs to know beyond the HTML.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Context {
    /// The site or page language (BCP 47), e.g. "en". Used to suggest a fix
    /// for a missing `lang` and to spot a page in an unexpected language.
    pub language: Option<String>,
    /// Theme colour pairs to check for contrast.
    pub theme: Vec<ColorPair>,
    /// Flesch-Kincaid grade the text should not exceed. `None` turns the
    /// reading-level rule off.
    pub reading_level: Option<f32>,
    /// Full document or fragment.
    pub mode: Mode,
    /// In fragment mode, the heading level in force just before this fragment
    /// (e.g. 2 if the section sits under the page's h2). Lets the first
    /// heading in a section be checked for a skipped level.
    pub heading_base: Option<u8>,
    /// Rule ids to skip.
    pub skip_rules: Vec<String>,
}

impl Default for Context {
    fn default() -> Self {
        Self {
            language: None,
            theme: Vec::new(),
            reading_level: Some(8.0),
            mode: Mode::Fragment,
            heading_base: None,
            skip_rules: Vec::new(),
        }
    }
}

impl Context {
    /// Defaults for a full page.
    pub fn document() -> Self {
        Self {
            mode: Mode::Document,
            ..Self::default()
        }
    }

    /// Defaults for one section.
    pub fn fragment() -> Self {
        Self::default()
    }
}

/// WCAG conformance level of a success criterion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Level {
    A,
    AA,
    AAA,
}

/// How much a problem matters.
///
/// The editor maps `Error` to "Blocks some visitors" and `Warning` to
/// "Harder to use"; both count as problems that block "Send for review".
/// `Notice` is advice and never blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
    Notice,
}

/// Where a problem is in the input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Location {
    /// CSS-like path, e.g. `body > main > section[data-section="steps"] > h4`.
    pub path: String,
    /// Byte offset of the element's start tag in the input.
    pub start: usize,
    /// Byte offset just past the element's end tag (or start tag, for void
    /// elements). `start..end` slices the element out of the input.
    pub end: usize,
    /// The `data-section` value of the element or its nearest ancestor that has one.
    pub section: Option<String>,
}

/// Structured facts behind some issues, for the editor to show.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Detail {
    HeadingSkip {
        from: u8,
        to: u8,
    },
    Contrast {
        foreground: String,
        background: String,
        ratio: f32,
        required: f32,
        large_text: bool,
    },
    ReadingLevel {
        grade: f32,
        target: f32,
        sentences: usize,
        words: usize,
        /// The longest sentences, longest first (up to three).
        longest: Vec<String>,
    },
}

/// One problem.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Issue {
    /// Rule id, e.g. "img-alt-missing".
    pub rule: String,
    /// Check group in the editor's rail, e.g. "images".
    pub check: String,
    /// WCAG 2.2 success criterion, e.g. "1.1.1".
    pub wcag: String,
    pub level: Level,
    pub severity: Severity,
    /// Short label for the problem strip, e.g. "No description".
    pub title: String,
    /// What is wrong, in plain words.
    pub message: String,
    /// How to fix it, in plain words.
    pub fix: String,
    /// Where it is. `None` for problems that are not in the HTML (theme colours).
    pub location: Option<Location>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<Detail>,
}

/// One line in the editor's checks rail: passed or failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckResult {
    pub id: String,
    pub title: String,
    /// No errors or warnings in this check (notices do not fail it).
    pub passed: bool,
    /// Errors and warnings.
    pub problems: usize,
    pub notices: usize,
    /// How many things the check looked at (images, links, headings…).
    pub examined: usize,
}

/// Page-level numbers.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    pub elements: usize,
    pub images: usize,
    pub links: usize,
    pub headings: usize,
    pub words: usize,
    pub sentences: usize,
    /// Flesch-Kincaid grade of the visible text, when there is enough to score.
    pub reading_grade: Option<f32>,
}

/// Everything [`check`] found.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    /// `version` from rules.toml.
    pub rules_version: u32,
    /// WCAG version the rules map to ("2.2").
    pub wcag: String,
    pub mode: Mode,
    /// In document order (theme issues first).
    pub issues: Vec<Issue>,
    /// Every check, passed or failed, in rail order.
    pub checks: Vec<CheckResult>,
    pub stats: Stats,
}

impl Report {
    pub fn count(&self, severity: Severity) -> usize {
        self.issues
            .iter()
            .filter(|i| i.severity == severity)
            .count()
    }

    /// Errors and warnings: what the problem strip counts.
    pub fn problems(&self) -> impl Iterator<Item = &Issue> {
        self.issues
            .iter()
            .filter(|i| i.severity != Severity::Notice)
    }

    /// True when "Send for review" should be blocked.
    pub fn blocks_review(&self) -> bool {
        self.problems().next().is_some()
    }

    /// Issues inside the section with this `data-section` id.
    pub fn for_section<'a>(&'a self, section: &'a str) -> impl Iterator<Item = &'a Issue> {
        self.issues.iter().filter(move |i| {
            i.location
                .as_ref()
                .and_then(|l| l.section.as_deref())
                .is_some_and(|s| s == section)
        })
    }
}

/// Check `html` and report what is wrong.
pub fn check(html: &str, ctx: &Context) -> Report {
    let parsed = match ctx.mode {
        Mode::Document => scraper::Html::parse_document(html),
        Mode::Fragment => scraper::Html::parse_fragment(html),
    };
    let doc = doc::Doc::new(&parsed, html, ctx.mode);
    rules::run(&doc, ctx)
}
