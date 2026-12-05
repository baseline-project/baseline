//! The component gallery served at `/_kit`: every component and state, plus the shared states
//! (X01 to X06), the problem pages (G08), the open main menu (N01) and the phone filter sheet (C02).
//!
//! Framework-free: [`render`] returns HTML for a gallery page, the server only mounts it.

use crate::{ActionItem, Chip, Choice, Crumb, PageLink, Section, Shell};
use askama::Template;

/// Where the server mounts the gallery.
pub const BASE: &str = "/_kit";

/// Gallery pages: (slug, title). The empty slug is the component index at [`BASE`].
pub const PAGES: &[(&str, &str)] = &[
    ("", "Components"),
    ("n01", "N01 Main menu open"),
    ("c02", "C02 Filter sheet"),
    ("x01", "X01 Loading"),
    ("x02", "X02 Empty"),
    ("x03", "X03 No permission"),
    ("x04", "X04 Confirm a destructive action"),
    ("x05", "X05 Someone else is editing"),
    ("x06", "X06 Saved, failed, offline"),
    ("g08", "G08 Problem pages"),
];

/// Render a gallery page by slug (`""` for the index). `None` for an unknown slug.
pub fn render(slug: &str) -> Option<String> {
    let html = match slug {
        "" => Index::new().render(),
        "n01" => N01::new().render(),
        "c02" => C02::new().render(),
        "x01" => X01::new().render(),
        "x02" => X02::new().render(),
        "x03" => X03::new().render(),
        "x04" => X04::new().render(),
        "x05" => X05::new().render(),
        "x06" => X06::new().render(),
        "g08" => G08.render(),
        _ => return None,
    };
    Some(html.expect("gallery templates render"))
}

fn shell() -> Shell {
    Shell::new("Port Alder", "Dana Okafor").site("portalder.gov", "https://portalder.gov")
}

/// A content row as the C01 frames draw it.
pub struct Row {
    pub id: &'static str,
    pub title: &'static str,
    pub kind: &'static str,
    pub status: &'static str,
    pub author: &'static str,
    pub updated: &'static str,
    pub checked: bool,
}

fn rows(n: usize, checked: usize) -> Vec<Row> {
    const R: &[(&str, &str, &str, &str, &str)] = &[
        (
            "Winter parking ban begins December 15",
            "News",
            "published",
            "Dana Okafor",
            "12 min ago",
        ),
        (
            "Apply for a building permit",
            "Service",
            "draft",
            "Luis Ferreira",
            "1 hr ago",
        ),
        (
            "Board of Health meeting, January 8",
            "Event",
            "in-review",
            "Priya Raman",
            "3 hr ago",
        ),
        (
            "Harbormaster",
            "Department",
            "published",
            "Dana Okafor",
            "Yesterday",
        ),
        (
            "2027 budget hearing schedule",
            "News",
            "scheduled",
            "Tom Whitlock",
            "Yesterday",
        ),
        (
            "Transfer station hours",
            "Page",
            "published",
            "Luis Ferreira",
            "Dec 1",
        ),
        (
            "Dog licenses",
            "Service",
            "published",
            "Priya Raman",
            "Nov 28",
        ),
        (
            "Snow emergency routes",
            "Page",
            "draft",
            "Tom Whitlock",
            "Nov 26",
        ),
        (
            "Library holiday closures",
            "News",
            "in-review",
            "Dana Okafor",
            "Nov 25",
        ),
        (
            "Shellfish permits, 2026 season",
            "Service",
            "archived",
            "Luis Ferreira",
            "Nov 12",
        ),
    ];
    const IDS: [&str; 10] = ["r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9", "r10"];
    R.iter()
        .take(n)
        .enumerate()
        .map(|(i, &(title, kind, status, author, updated))| Row {
            id: IDS[i],
            title,
            kind,
            status,
            author,
            updated,
            checked: i < checked,
        })
        .collect()
}

fn content_chips(counts: bool) -> Vec<Chip> {
    let c = |s: &'static str| if counts { s } else { "" };
    vec![
        Chip::new("All", c("1,284"), "?status=all", true),
        Chip::new("Drafts", c("9"), "?status=draft", false),
        Chip::new("In review", c("3"), "?status=in-review", false),
        Chip::new("Scheduled", c("1"), "?status=scheduled", false),
        Chip::new("Archived", c("212"), "?status=archived", false),
    ]
}

fn pages() -> Vec<PageLink> {
    (1..=5)
        .map(|n| PageLink {
            number: n,
            href: format!("?page={n}"),
            current: n == 1,
            wide_only: n > 3,
        })
        .collect()
}

fn review_actions() -> Vec<ActionItem> {
    vec![
        ActionItem::link("See changes", "eye", "#see-changes"),
        ActionItem::link("Request changes", "message-square-text", "#request-changes"),
        ActionItem::post("Approve", "check", "#approve"),
    ]
}

fn row_actions() -> Vec<ActionItem> {
    vec![
        ActionItem::link("Edit", "pencil", "#edit"),
        ActionItem::post("Test connection", "plug-zap", "#test"),
        ActionItem::post("Turn off", "power", "#off"),
        ActionItem::post("Remove", "trash-2", "#remove").danger(),
    ]
}

/// The component index.
#[derive(Template)]
#[template(path = "kit/gallery/index.html")]
pub struct Index {
    pub shell: Shell,
    pub pages_nav: &'static [(&'static str, &'static str)],
    pub chips: Vec<Chip>,
    pub few_chips: Vec<Chip>,
    pub rows: Vec<Row>,
    pub review_actions: Vec<ActionItem>,
    pub row_actions: Vec<ActionItem>,
    pub statuses: Vec<&'static str>,
    pub status_choices: Vec<Choice>,
    pub type_options: Vec<Choice>,
    pub pages: Vec<PageLink>,
    pub states: Vec<&'static str>,
}

impl Index {
    pub fn new() -> Self {
        Index {
            shell: shell().crumbs(vec![
                Crumb::link("Baseline", "/admin"),
                Crumb::here("Component kit"),
            ]),
            pages_nav: PAGES,
            chips: content_chips(true),
            few_chips: vec![
                Chip::new("Waiting on you", "3", "?q=you", true),
                Chip::new("Waiting on others", "5", "?q=others", false),
                Chip::new("Recently decided", "", "?q=decided", false),
            ],
            rows: rows(4, 1),
            review_actions: review_actions(),
            row_actions: row_actions(),
            statuses: vec![
                "published",
                "draft",
                "in-review",
                "scheduled",
                "archived",
                "active",
                "expired",
                "failed",
                "warning",
                "on",
                "off",
            ],
            status_choices: vec![
                Choice::new("all", "All", "1,284", false),
                Choice::new("draft", "Draft", "9", true),
                Choice::new("in-review", "In review", "3", false),
                Choice::new("scheduled", "Scheduled", "1", false),
                Choice::new("archived", "Archived", "212", false),
            ],
            type_options: vec![
                Choice::new("", "Any type", "", false),
                Choice::new("service", "Service", "", true),
                Choice::new("news", "News", "", false),
                Choice::new("event", "Event", "", false),
            ],
            pages: pages(),
            states: vec!["", "hover", "focus", "active"],
        }
    }
}

impl Default for Index {
    fn default() -> Self {
        Self::new()
    }
}

/// N01: the main menu with Structure open, over the Listings page.
#[derive(Template)]
#[template(path = "kit/gallery/n01.html")]
pub struct N01 {
    pub shell: Shell,
}
impl N01 {
    pub fn new() -> Self {
        N01 {
            shell: shell()
                .at(Section::Structure, "Listings")
                .open(Section::Structure),
        }
    }
}
impl Default for N01 {
    fn default() -> Self {
        Self::new()
    }
}

/// C02 at 375: the full-screen filter sheet, drawn in place.
#[derive(Template)]
#[template(path = "kit/gallery/c02.html")]
pub struct C02 {
    pub shell: Shell,
    pub rows: Vec<Row>,
    pub status_choices: Vec<Choice>,
    pub views: Vec<Choice>,
    pub types: Vec<Choice>,
    pub authors: Vec<Choice>,
    pub updated: Vec<Choice>,
    pub roles: Vec<Choice>,
}
impl C02 {
    pub fn new() -> Self {
        C02 {
            shell: shell().at(Section::Content, "All content"),
            rows: rows(5, 0),
            status_choices: Index::new().status_choices,
            views: vec![
                Choice::new("", "None", "", false),
                Choice::new("my-drafts", "My drafts", "", true),
            ],
            types: vec![
                Choice::new("", "Any type", "", false),
                Choice::new("service", "Service", "", true),
            ],
            authors: vec![
                Choice::new("", "Anyone", "", false),
                Choice::new("me", "Me", "", true),
            ],
            updated: vec![
                Choice::new("", "Any time", "", false),
                Choice::new("30d", "Last 30 days", "", true),
            ],
            roles: vec![
                Choice::new("", "Nobody", "", false),
                Choice::new("editors", "Editors", "", true),
            ],
        }
    }
}
impl Default for C02 {
    fn default() -> Self {
        Self::new()
    }
}

/// X01 Loading: skeleton rows.
#[derive(Template)]
#[template(path = "kit/gallery/x01.html")]
pub struct X01 {
    pub shell: Shell,
    pub chips: Vec<Chip>,
    pub widths: Vec<u32>,
}
impl X01 {
    pub fn new() -> Self {
        X01 {
            shell: shell().at(Section::Content, "All content"),
            chips: content_chips(false),
            widths: vec![62, 48, 70, 36, 58, 44, 52, 40],
        }
    }
}
impl Default for X01 {
    fn default() -> Self {
        Self::new()
    }
}

/// X02 Empty: first use of a list.
#[derive(Template)]
#[template(path = "kit/gallery/x02.html")]
pub struct X02 {
    pub shell: Shell,
    pub chips: Vec<Chip>,
}
impl X02 {
    pub fn new() -> Self {
        X02 {
            shell: shell().at(Section::Media, "Library"),
            chips: vec![
                Chip::new("All", "0", "?kind=all", true),
                Chip::new("Images", "0", "?kind=images", false),
                Chip::new("Documents", "0", "?kind=documents", false),
            ],
        }
    }
}
impl Default for X02 {
    fn default() -> Self {
        Self::new()
    }
}

/// X03 No permission.
#[derive(Template)]
#[template(path = "kit/gallery/x03.html")]
pub struct X03 {
    pub shell: Shell,
    pub chips: Vec<Chip>,
}
impl X03 {
    pub fn new() -> Self {
        let mut shell = shell().at(Section::Settings, "Site basics");
        shell.crumbs = vec![
            Crumb::link("Settings", Section::Settings.href()),
            Crumb::link("Site basics", Section::Settings.page_href("Site basics")),
            Crumb::here("Domains"),
        ];
        X03 {
            shell,
            chips: vec![
                Chip::new("General", "", "#general", false),
                Chip::new("Domains", "", "#domains", true),
                Chip::new("Email", "", "#email", false),
                Chip::new("Security", "", "#security", false),
            ],
        }
    }
}
impl Default for X03 {
    fn default() -> Self {
        Self::new()
    }
}

/// X04 Confirm a destructive action: a dialog over the content list.
#[derive(Template)]
#[template(path = "kit/gallery/x04.html")]
pub struct X04 {
    pub shell: Shell,
    pub chips: Vec<Chip>,
    pub rows: Vec<Row>,
}
impl X04 {
    pub fn new() -> Self {
        X04 {
            shell: shell().at(Section::Content, "All content"),
            chips: content_chips(true),
            rows: rows(8, 3),
        }
    }
}
impl Default for X04 {
    fn default() -> Self {
        Self::new()
    }
}

/// X05 Someone else is editing: the editor band and the notice.
#[derive(Template)]
#[template(path = "kit/gallery/x05.html")]
pub struct X05 {
    pub steps: Vec<&'static str>,
}
impl X05 {
    pub fn new() -> Self {
        X05 {
            steps: vec![
                "Check whether your project needs a permit.",
                "Gather your plans and a site survey.",
                "Apply and pay the fee online or at Town Hall.",
                "Schedule your inspections.",
            ],
        }
    }
}
impl Default for X05 {
    fn default() -> Self {
        Self::new()
    }
}

/// X06 Saved, failed, offline.
#[derive(Template)]
#[template(path = "kit/gallery/x06.html")]
pub struct X06 {
    pub shell: Shell,
}
impl X06 {
    pub fn new() -> Self {
        let mut shell = shell().at(Section::Content, "All content");
        shell.crumbs = vec![
            Crumb::link("Content", Section::Content.href()),
            Crumb::link("All content", Section::Content.href()),
            Crumb::here("Apply for a building permit"),
        ];
        X06 { shell }
    }
}
impl Default for X06 {
    fn default() -> Self {
        Self::new()
    }
}

/// G08 Problem pages: no access, not found, something broke, offline.
#[derive(Template)]
#[template(path = "kit/gallery/g08.html")]
pub struct G08;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_renders() {
        for (slug, title) in PAGES {
            let html = render(slug).unwrap_or_else(|| panic!("{slug} missing"));
            assert!(html.starts_with("<!doctype html>"), "{title}");
            assert!(html.contains("<title>"), "{title}");
            assert!(!html.contains("{{") && !html.contains("{%"), "{title}");
        }
        assert!(render("nope").is_none());
    }

    #[test]
    fn index_shows_every_component() {
        let html = render("").unwrap();
        for class in [
            "band",
            "menu",
            "crumbs",
            "header",
            "btn",
            "btn-s",
            "iconbtn",
            "actions",
            "link",
            "tbl",
            "chips",
            "show-m",
            "filters-m",
            "sheet",
            "radio-rows",
            "pager",
            "status",
            "mark",
            "lbl",
            "fld",
            "inp",
            "sel",
            "area",
            "checkbox",
            "radio",
            "check",
            "switch",
            "panel",
            "box",
            "alert",
            "dialog",
            "overlay",
            "bare-band",
        ] {
            assert!(
                html.contains(&format!("class=\"{class}"))
                    || html.contains(&format!(" {class}\""))
                    || html.contains(&format!(" {class} ")),
                "{class} missing"
            );
        }
    }

    #[test]
    fn ids_are_unique() {
        for (slug, _) in PAGES {
            let html = render(slug).unwrap();
            let mut ids: Vec<&str> = html
                .split(" id=\"")
                .skip(1)
                .map(|s| &s[..s.find('"').unwrap()])
                .collect();
            let n = ids.len();
            ids.sort_unstable();
            ids.dedup();
            assert_eq!(ids.len(), n, "duplicate id on {slug:?}");
        }
    }
}
