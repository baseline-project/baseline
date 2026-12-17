//! Baseline admin components: Askama macros and layouts, the stylesheet, fonts and icons.
//!
//! # Using the kit from another crate
//! Add this crate's templates to Askama's search path in that crate's `askama.toml`:
//!
//! ```toml
//! [general]
//! dirs = ["templates", "../baseline-ui/templates"]
//! ```
//!
//! A page then extends the shell and imports the macros:
//!
//! ```jinja
//! {% extends "kit/layout.html" %}
//! {% import "kit/ui.html" as ui %}
//! {% block title %}Content{% endblock %}
//! {% block main %}
//!   {% call ui::header_open("Content", "file-text") %}
//!     {% call ui::btn("New content", href = "/admin/content/new") %}
//!   {% call ui::header_close() %}
//!   ...
//! {% endblock %}
//! ```
//!
//! The page's template struct needs a `shell: baseline_ui::Shell` field. Serve [`assets::assets()`]
//! under [`assets::PREFIX`]. The gallery at `/_kit` ([`gallery`]) shows every component.

extern crate self as baseline_ui;

pub mod assets;
pub mod gallery;
mod icons;
mod shell;
pub mod theme;

pub use icons::{Icon, icon, icon_body, icon_names, icon_stroke};
pub use shell::{
    ADMIN, Crumb, ExtPages, MenuGroup, MenuPage, MenuSection, SITES_PAGE, Section, Shell,
    SiteChoice, initials, slug,
};
pub use theme::{Theme, theme_attr};

/// A filter chip (and the same choice in the phone "Show" control).
#[derive(Clone, Debug)]
pub struct Chip {
    pub label: String,
    /// Shown beside the label; empty for none.
    pub count: String,
    pub href: String,
    pub current: bool,
}

impl Chip {
    pub fn new(label: &str, count: &str, href: &str, current: bool) -> Self {
        Chip {
            label: label.into(),
            count: count.into(),
            href: href.into(),
            current,
        }
    }
}

/// One item in a row's Actions menu.
#[derive(Clone, Debug)]
pub struct ActionItem {
    pub label: String,
    /// Lucide icon name; empty for none.
    pub icon: String,
    pub href: String,
    /// Destructive: drawn red.
    pub danger: bool,
    /// Sent as a POST form to `href` instead of a link.
    pub post: bool,
}

impl ActionItem {
    pub fn link(label: &str, icon: &str, href: &str) -> Self {
        ActionItem {
            label: label.into(),
            icon: icon.into(),
            href: href.into(),
            danger: false,
            post: false,
        }
    }
    pub fn post(label: &str, icon: &str, href: &str) -> Self {
        ActionItem {
            post: true,
            ..Self::link(label, icon, href)
        }
    }
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
}

/// A choice in a radio list or select.
#[derive(Clone, Debug)]
pub struct Choice {
    pub value: String,
    pub label: String,
    /// Shown at the right of a radio row; empty for none.
    pub count: String,
    pub selected: bool,
}

impl Choice {
    pub fn new(value: &str, label: &str, count: &str, selected: bool) -> Self {
        Choice {
            value: value.into(),
            label: label.into(),
            count: count.into(),
            selected,
        }
    }
}

/// A numbered page link in the pager.
#[derive(Clone, Debug)]
pub struct PageLink {
    pub number: u32,
    pub href: String,
    pub current: bool,
    /// Hidden on phones (the frames show three pages there, five on desktop).
    pub wide_only: bool,
}

/// A form's problems, for the one error pattern (CHECK-wave2b): a summary at the top naming
/// each problem as a link to its field (`ui::error_summary`), and at the field a triangle, the
/// message and the error border (`fld_inp(error = errs.get("id"))` and friends). The entry is
/// always shown back as typed.
#[derive(Clone, Debug, Default)]
pub struct FormErrors {
    /// The first line, e.g. "Nothing was saved. Fix 2 problems:".
    pub title: String,
    /// (field id, message). An empty id is a problem with the whole form: no link.
    pub items: Vec<(String, String)>,
    /// What to do next, after the list (e.g. "Try again, or"), with an optional link.
    pub next: String,
    pub next_label: String,
    pub next_href: String,
}

impl FormErrors {
    /// Problems with no title yet: [`FormErrors::finish`] writes "Nothing was saved…".
    pub fn new() -> Self {
        Self::default()
    }

    /// One problem at the field with this id (or the whole form, with "").
    pub fn add(&mut self, field: &str, message: impl Into<String>) -> &mut Self {
        let message = message.into();
        if !self.items.iter().any(|(f, m)| f == field && *m == message) {
            self.items.push((field.to_owned(), message));
        }
        self
    }

    /// The message for the field with this id, or "".
    pub fn get(&self, field: &str) -> &str {
        self.items
            .iter()
            .find(|(f, _)| f == field)
            .map_or("", |(_, m)| m.as_str())
    }

    pub fn any(&self) -> bool {
        !self.items.is_empty()
    }

    /// Sets the title from the count, unless one was given: "Nothing was saved. Fix this:" /
    /// "Nothing was saved. Fix these 3 problems:".
    pub fn finish(mut self) -> Self {
        if self.title.is_empty() && self.any() {
            self.title = match self.items.len() {
                1 => "Nothing was saved. Fix this:".to_owned(),
                n => format!("Nothing was saved. Fix these {n} problems:"),
            };
        }
        self
    }

    /// A line under the list: `next`, then a link.
    pub fn then(mut self, next: &str, label: &str, href: &str) -> Self {
        self.next = next.to_owned();
        self.next_label = label.to_owned();
        self.next_href = href.to_owned();
        self
    }
}

/// CSS classes for a status mark. Kinds: `published`, `active`, `on`, `working`, `saved`, `passed`
/// (green circle); `draft`, `off` (hollow circle); `in-review` (yellow circle with ring);
/// `scheduled` (blue diamond); `archived`, `expired` (grey square); `failed`, `error` (red
/// triangle); `warning`, `offline` (black triangle).
pub fn mark_class(kind: &str) -> &'static str {
    match kind {
        "published" | "active" | "on" | "working" | "saved" | "passed" => "mark-circle mark-green",
        "draft" | "off" => "mark-circle mark-white mark-ring",
        "in-review" => "mark-circle mark-yellow mark-ring",
        "scheduled" => "mark-diamond mark-blue",
        "archived" | "expired" => "mark-square mark-grey",
        "failed" | "error" => "mark-triangle mark-red",
        "warning" | "offline" => "mark-triangle mark-black",
        other => {
            debug_assert!(false, "unknown status kind {other:?}");
            "mark-circle mark-white mark-ring"
        }
    }
}

/// The default words for a status kind (`in-review` → `In review`).
pub fn status_label(kind: &str) -> String {
    let words = kind.replace('-', " ");
    let mut c = words.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// An address as HTML that may wrap only after `/` and `.` (a `<wbr>` there), so a narrow
/// screen never breaks it mid-word ("callbac / k"). Escaped; use with `|safe`. Copying reads
/// the text, which `<wbr>` does not change.
pub fn url_breaks(url: &str) -> String {
    let mut out = String::with_capacity(url.len() + 32);
    for c in url.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
        if c == '/' || c == '.' {
            out.push_str("<wbr>");
        }
    }
    out
}

/// Message text as HTML where only long words (an address, a path) get [`url_breaks`] break
/// points; ordinary words are left alone. Escaped; use with `|safe`.
pub fn text_breaks(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    for (i, word) in text.split(' ').enumerate() {
        if i > 0 {
            out.push(' ');
        }
        if word.chars().count() > 24 {
            out.push_str(&url_breaks(word));
        } else {
            out.push_str(&url_breaks_escape_only(word));
        }
    }
    out
}

fn url_breaks_escape_only(s: &str) -> String {
    url_breaks(s).replace("<wbr>", "")
}

#[cfg(test)]
mod url_break_tests {
    #[test]
    fn text_breaks_only_long_words() {
        assert_eq!(
            super::text_breaks("Sent to dana@portalder.gov via https://login.example.org/v2.0 <b>"),
            "Sent to dana@portalder.gov via https:/<wbr>/<wbr>login.<wbr>example.<wbr>org/<wbr>v2.<wbr>0 &lt;b&gt;"
        );
    }

    #[test]
    fn breaks_only_after_slashes_and_dots() {
        assert_eq!(
            super::url_breaks("https://a.b/sso/callback?x=<1>"),
            "https:/<wbr>/<wbr>a.<wbr>b/<wbr>sso/<wbr>callback?x=&lt;1&gt;"
        );
    }
}

/// String equality for templates, where macro arguments arrive behind extra references.
#[doc(hidden)]
pub fn is(a: &str, b: &str) -> bool {
    a == b
}

#[cfg(test)]
mod form_errors_tests {
    use super::FormErrors;

    #[test]
    fn titles_and_lookup() {
        let mut e = FormErrors::new();
        e.add("name", "Give the provider a name.");
        e.add("name", "Give the provider a name.");
        let e = e.finish();
        assert_eq!(e.items.len(), 1);
        assert_eq!(e.title, "Nothing was saved. Fix this:");
        assert_eq!(e.get("name"), "Give the provider a name.");
        assert_eq!(e.get("other"), "");
        let mut two = FormErrors::new();
        two.add("a", "x").add("", "y");
        assert_eq!(
            two.finish().title,
            "Nothing was saved. Fix these 2 problems:"
        );
        assert!(!FormErrors::new().finish().any());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_words() {
        assert_eq!(status_label("in-review"), "In review");
        assert_eq!(mark_class("scheduled"), "mark-diamond mark-blue");
    }
}
