//! Lucide icons (ISC, see `icons/LICENSE`), inlined as SVG.
//!
//! Only the icons the admin screens use are included; `scripts/import-icons.mjs` regenerates the list.

use std::fmt;

#[path = "icons_data.rs"]
mod data;

/// An inline SVG icon. Renders as HTML in Askama templates without `|safe`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Icon(String);

impl fmt::Display for Icon {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl askama::filters::HtmlSafe for Icon {}

impl Icon {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The SVG body of a Lucide icon, or `None` if it is not in the kit.
pub fn icon_body(name: &str) -> Option<&'static str> {
    data::ICONS
        .binary_search_by(|(n, _)| n.cmp(&name))
        .ok()
        .map(|i| data::ICONS[i].1)
}

/// Every icon name in the kit, sorted.
pub fn icon_names() -> impl Iterator<Item = &'static str> {
    data::ICONS.iter().map(|(n, _)| *n)
}

/// A decorative icon at `size` px with Lucide's default 2px stroke.
pub fn icon(name: &str, size: u32) -> Icon {
    icon_stroke(name, size, "2")
}

/// A decorative icon with a chosen stroke width (the frames use 2 to 2.6).
///
/// Icons are `aria-hidden`: the text next to them, or the control's label, carries the meaning.
/// An unknown name renders nothing (and panics in debug builds, so typos are caught in tests).
pub fn icon_stroke(name: &str, size: u32, stroke: &str) -> Icon {
    let Some(body) = icon_body(name) else {
        debug_assert!(
            false,
            "unknown icon {name:?}: add it to scripts/import-icons.mjs"
        );
        return Icon(String::new());
    };
    Icon(format!(
        r#"<svg class="icon" width="{size}" height="{size}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="{stroke}" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">{body}</svg>"#
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_sorted_and_unique() {
        let names: Vec<_> = icon_names().collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(names, sorted);
    }

    #[test]
    fn renders_known_icon() {
        let svg = icon("search", 18);
        assert!(svg.as_str().starts_with("<svg class=\"icon\" width=\"18\""));
        assert!(svg.as_str().contains("aria-hidden=\"true\""));
        assert!(svg.as_str().contains("<circle"));
    }
}
