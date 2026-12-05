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

pub use icons::{Icon, icon, icon_body, icon_names, icon_stroke};
pub use shell::{ADMIN, Crumb, MenuPage, MenuSection, Section, Shell, initials, slug};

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_words() {
        assert_eq!(status_label("in-review"), "In review");
        assert_eq!(mark_class("scheduled"), "mark-diamond mark-blue");
    }
}

/// String equality for templates, where macro arguments arrive behind extra references.
#[doc(hidden)]
pub fn is(a: &str, b: &str) -> bool {
    a == b
}
