//! Data for the admin shell: the band, the main menu and the breadcrumbs.

/// Where the admin lives. Menu links are built below it.
pub const ADMIN: &str = "/admin";

/// A main-menu section.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Section {
    Content,
    Media,
    Structure,
    People,
    Reports,
    Extend,
    Settings,
}

impl Section {
    pub const ALL: [Section; 7] = [
        Section::Content,
        Section::Media,
        Section::Structure,
        Section::People,
        Section::Reports,
        Section::Extend,
        Section::Settings,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Section::Content => "Content",
            Section::Media => "Media",
            Section::Structure => "Structure",
            Section::People => "People",
            Section::Reports => "Reports",
            Section::Extend => "Extend",
            Section::Settings => "Settings",
        }
    }

    /// The Lucide icon shown beside the section in the menu and beside its page titles.
    pub fn icon(self) -> &'static str {
        match self {
            Section::Content => "file-text",
            Section::Media => "image",
            Section::Structure => "network",
            Section::People => "users",
            Section::Reports => "chart-column",
            Section::Extend => "puzzle",
            Section::Settings => "settings",
        }
    }

    /// The section's pages, in menu order (N01).
    pub fn pages(self) -> &'static [&'static str] {
        match self {
            Section::Content => &["All content", "Review queue", "Trash", "Import"],
            Section::Media => &["Library", "Collections"],
            Section::Structure => &[
                "Content types",
                "Sections",
                "Taxonomies",
                "Menus",
                "Listings",
                "Page frame",
                "Alert bar",
                "Addresses",
                "Forms",
                "Workflows",
            ],
            Section::People => &[
                "People",
                "Roles",
                "Role mapping",
                "Agents",
                "Waiting for approval",
                "Audit log",
            ],
            Section::Reports => &[
                "Site status",
                "Activity log",
                "Broken links",
                "Accessibility",
                "Inaccessible PDFs",
                "Pages with accessibility issues",
                "Not found",
                "Search terms",
                "Agent activity",
            ],
            Section::Extend => &["Extensions", "Updates"],
            Section::Settings => &[
                "Site basics",
                "Languages",
                "Stylesheet",
                "Text formats",
                "Image sizes",
                "Search",
                "Speed and cache",
                "Email",
                "Single sign-on",
                "MCP and API",
                "Configuration sync",
                "Backups and environments",
                "Privacy and retention",
            ],
        }
    }

    pub fn slug(self) -> String {
        slug(self.label())
    }

    /// The section by its slug (`content`), for the pages extensions add.
    pub fn from_slug(slug: &str) -> Option<Section> {
        Section::ALL.into_iter().find(|s| s.slug() == slug)
    }

    /// The section's first page.
    pub fn href(self) -> String {
        format!("{ADMIN}/{}", self.slug())
    }

    /// A page of this section: the first page is the section's own address.
    pub fn page_href(self, page: &str) -> String {
        if self.pages().first() == Some(&page) {
            self.href()
        } else {
            format!("{ADMIN}/{}/{}", self.slug(), slug(page))
        }
    }
}

/// `"Single sign-on"` → `"single-sign-on"`.
pub fn slug(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    for c in label.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_owned()
}

/// One step in the breadcrumbs. The last crumb is the current page and has no link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Crumb {
    pub label: String,
    pub href: Option<String>,
}

impl Crumb {
    pub fn link(label: impl Into<String>, href: impl Into<String>) -> Self {
        Crumb {
            label: label.into(),
            href: Some(href.into()),
        }
    }
    pub fn here(label: impl Into<String>) -> Self {
        Crumb {
            label: label.into(),
            href: None,
        }
    }
}

/// A row of the main menu, ready to render.
#[derive(Clone, Debug)]
pub struct MenuSection {
    pub section: Section,
    pub label: &'static str,
    pub icon: &'static str,
    pub current: bool,
    /// Drawn open on first render (used by the gallery for N01).
    pub open: bool,
    pub pages: Vec<MenuPage>,
    /// Pages extensions add here: one group per extension, A to Z, after a 1px rule (E05-menu).
    pub groups: Vec<MenuGroup>,
}

#[derive(Clone, Debug)]
pub struct MenuPage {
    pub label: String,
    pub href: String,
    pub current: bool,
}

/// One extension's pages in a section's dropdown, under its name and the puzzle mark.
#[derive(Clone, Debug)]
pub struct MenuGroup {
    /// "dd-ext-content-0": names the group's list.
    pub id: String,
    pub title: String,
    pub pages: Vec<MenuPage>,
}

/// An extension's pages for the menu, as [`Shell::ext_pages`] takes them: the ones this person
/// may see, at most five, in the manifest's order.
#[derive(Clone, Debug)]
pub struct ExtPages {
    pub title: String,
    pub section: Section,
    /// (title, href).
    pub pages: Vec<(String, String)>,
}

/// Settings › Sites (H05): listed for install administrators only (`Shell::sites_page`).
pub const SITES_PAGE: &str = "Sites";

/// One site in the band's site switcher (H05).
#[derive(Clone, Debug)]
pub struct SiteChoice {
    /// Sent to the switch form.
    pub id: String,
    pub name: String,
    /// `parks.portalder.gov`.
    pub host: String,
    pub current: bool,
}

/// Everything the shell (band, menu, crumbs) needs. Pages that extend `kit/layout.html`
/// have a field named `shell` of this type.
#[derive(Clone, Debug)]
pub struct Shell {
    pub site_name: String,
    /// The public site's address, shown in the band (`portalder.gov`). Empty hides it.
    pub site_host: String,
    pub site_href: String,
    pub user_name: String,
    pub user_initials: String,
    pub section: Option<Section>,
    pub page: Option<String>,
    pub crumbs: Vec<Crumb>,
    pub open: Option<Section>,
    pub search_action: String,
    pub account_href: String,
    pub sign_out_action: String,
    /// H05: the sites this person can reach, when the install runs more than one. Empty (as on
    /// every one-site install) draws the band exactly as before, with no switcher.
    pub sites: Vec<SiteChoice>,
    /// H05 "Add a site", for install administrators.
    pub add_site_href: Option<String>,
    pub switch_action: String,
    /// Settings › Sites in the menu, for install administrators.
    pub sites_page: bool,
    /// Pages extensions add (E05-menu), grouped by extension and section.
    pub ext: Vec<ExtPages>,
    /// The current page's address, when it is an extension's (its menu entry is marked).
    pub page_href: Option<String>,
    /// Built-in pages this person can't open: left out of the menu (see [`Shell::only`]).
    pub hidden: Vec<(Section, &'static str)>,
}

impl Shell {
    pub fn new(site_name: impl Into<String>, user_name: impl Into<String>) -> Self {
        let user_name = user_name.into();
        Shell {
            site_name: site_name.into(),
            site_host: String::new(),
            site_href: "/".into(),
            user_initials: initials(&user_name),
            user_name,
            section: None,
            page: None,
            crumbs: Vec::new(),
            open: None,
            search_action: format!("{ADMIN}/search"),
            account_href: format!("{ADMIN}/account"),
            sign_out_action: "/sign-out".into(),
            sites: Vec::new(),
            add_site_href: None,
            switch_action: format!("{ADMIN}/sites/switch"),
            sites_page: false,
            ext: Vec::new(),
            page_href: None,
            hidden: Vec::new(),
        }
    }

    /// Keep only the built-in pages `can_open` allows in the menu. A section left with no
    /// pages, its own or an extension's, leaves the menu too.
    pub fn only(mut self, can_open: impl Fn(Section, &str) -> bool) -> Self {
        self.hidden = Section::ALL
            .iter()
            .flat_map(|&s| s.pages().iter().map(move |&p| (s, p)))
            .filter(|&(s, p)| !can_open(s, p))
            .collect();
        self
    }

    /// Whether the menu lists `section`'s built-in `page`.
    pub fn shows(&self, section: Section, page: &str) -> bool {
        !self.hidden.iter().any(|&(s, p)| s == section && p == page)
    }

    /// The pages extensions add, for the menu (one entry per extension and section).
    pub fn ext_pages(mut self, mut ext: Vec<ExtPages>) -> Self {
        ext.sort_by_key(|e| e.title.to_lowercase());
        self.ext = ext;
        self
    }

    /// Mark an extension's page current: `Section / Page`, or with `parent`,
    /// `Section / Parent / Page` (the parent is the one marked in the menu).
    pub fn at_ext(
        mut self,
        section: Section,
        page: &str,
        href: &str,
        parent: Option<(&str, &str)>,
    ) -> Self {
        self.section = Some(section);
        self.page = Some(page.to_owned());
        let mut crumbs = vec![Crumb::link(section.label(), section.href())];
        match parent {
            Some((title, parent_href)) => {
                crumbs.push(Crumb::link(title, parent_href));
                self.page_href = Some(parent_href.to_owned());
            }
            None => self.page_href = Some(href.to_owned()),
        }
        crumbs.push(Crumb::here(page));
        self.crumbs = crumbs;
        self
    }

    /// The extension groups shown in `section`'s dropdown and the Settings list.
    pub fn groups(&self, section: Section) -> Vec<MenuGroup> {
        let current = self.section == Some(section);
        self.ext
            .iter()
            .filter(|e| e.section == section && !e.pages.is_empty())
            .enumerate()
            .map(|(i, e)| MenuGroup {
                id: format!("dd-ext-{}-{i}", section.slug()),
                title: e.title.clone(),
                pages: e
                    .pages
                    .iter()
                    .map(|(label, href)| MenuPage {
                        label: label.clone(),
                        current: current && self.page_href.as_deref() == Some(href.as_str()),
                        href: href.clone(),
                    })
                    .collect(),
            })
            .collect()
    }

    /// H05: the site switcher's sites (and "Add a site"). Drawn only with two or more sites.
    pub fn sites(mut self, sites: Vec<SiteChoice>, add_site_href: Option<String>) -> Self {
        self.sites = sites;
        self.add_site_href = add_site_href;
        self
    }

    /// Adds Settings › Sites (`/admin/sites`) to the menu: install administrators only.
    pub fn sites_page(mut self, show: bool) -> Self {
        self.sites_page = show;
        self
    }

    /// Whether the band draws the site switcher.
    pub fn switcher(&self) -> bool {
        self.sites.len() > 1
    }

    /// The public site's address for the band, e.g. `("portalder.gov", "https://portalder.gov")`.
    pub fn site(mut self, host: impl Into<String>, href: impl Into<String>) -> Self {
        self.site_host = host.into();
        self.site_href = href.into();
        self
    }

    /// Mark the current section and page, and set the crumbs to `Section / page`.
    pub fn at(mut self, section: Section, page: &str) -> Self {
        self.section = Some(section);
        self.page = Some(page.to_owned());
        self.crumbs = vec![
            Crumb::link(section.label(), section.href()),
            Crumb::here(page),
        ];
        self
    }

    /// Replace the crumbs (the last one is the current page).
    pub fn crumbs(mut self, crumbs: Vec<Crumb>) -> Self {
        self.crumbs = crumbs;
        self
    }

    /// Draw a section's dropdown open (gallery only).
    pub fn open(mut self, section: Section) -> Self {
        self.open = Some(section);
        self
    }

    pub fn menu(&self) -> Vec<MenuSection> {
        Section::ALL
            .iter()
            .map(|&s| {
                let current = self.section == Some(s);
                let mut pages: Vec<MenuPage> = s
                    .pages()
                    .iter()
                    .filter(|&&p| self.shows(s, p))
                    .map(|&p| MenuPage {
                        label: p.to_owned(),
                        href: s.page_href(p),
                        current: current
                            && self.page_href.is_none()
                            && self.page.as_deref() == Some(p),
                    })
                    .collect();
                if s == Section::Settings && self.sites_page {
                    pages.push(MenuPage {
                        label: SITES_PAGE.to_owned(),
                        href: format!("{ADMIN}/sites"),
                        current: current && self.page.as_deref() == Some(SITES_PAGE),
                    });
                }
                MenuSection {
                    section: s,
                    label: s.label(),
                    icon: s.icon(),
                    current,
                    open: self.open == Some(s),
                    pages,
                    groups: self.groups(s),
                }
            })
            .filter(|m| !m.pages.is_empty() || !m.groups.is_empty())
            .collect()
    }
}

/// `"Dana Okafor"` → `"DO"`.
pub fn initials(name: &str) -> String {
    name.split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_and_hrefs() {
        assert_eq!(slug("Single sign-on"), "single-sign-on");
        assert_eq!(slug("MCP and API"), "mcp-and-api");
        assert_eq!(Section::Content.page_href("All content"), "/admin/content");
        assert_eq!(
            Section::People.page_href("Role mapping"),
            "/admin/people/role-mapping"
        );
        assert_eq!(initials("Dana Okafor"), "DO");
    }

    #[test]
    fn menu_has_sso_pages() {
        assert!(Section::People.pages().contains(&"Role mapping"));
        assert!(Section::Settings.pages().contains(&"Single sign-on"));
    }

    #[test]
    fn extension_pages_come_last_in_their_section_a_to_z() {
        let page = |t: &str, h: &str| (t.to_owned(), h.to_owned());
        let s = Shell::new("Port Alder", "Dana Okafor")
            .ext_pages(vec![
                ExtPages {
                    title: "Parking permits".into(),
                    section: Section::Content,
                    pages: vec![page("Permit applications", "/admin/x/parking/apps")],
                },
                ExtPages {
                    title: "Meeting agendas".into(),
                    section: Section::Content,
                    pages: vec![
                        page("Agenda packets", "/admin/x/meetings/packets"),
                        page("Boards and committees", "/admin/x/meetings/boards"),
                    ],
                },
            ])
            .at_ext(
                Section::Content,
                "Agenda packets",
                "/admin/x/meetings/packets",
                None,
            );
        let m = s.menu();
        let content = m.iter().find(|m| m.section == Section::Content).unwrap();
        assert!(content.current);
        assert!(content.pages.iter().all(|p| !p.current));
        assert_eq!(content.groups[0].title, "Meeting agendas");
        assert_eq!(content.groups[1].title, "Parking permits");
        assert!(content.groups[0].pages[0].current);
        assert!(!content.groups[0].pages[1].current);
        assert!(
            m.iter()
                .filter(|m| m.section != Section::Content)
                .all(|m| m.groups.is_empty())
        );
        assert_eq!(s.crumbs.len(), 2);
        // A sub-page: Section / Page / Sub-page, its page marked in the menu.
        let sub = s.clone().at_ext(
            Section::Content,
            "Build a packet",
            "/admin/x/meetings/build",
            Some(("Agenda packets", "/admin/x/meetings/packets")),
        );
        assert_eq!(sub.crumbs.len(), 3);
        assert_eq!(
            sub.crumbs[1].href.as_deref(),
            Some("/admin/x/meetings/packets")
        );
        assert!(sub.menu()[0].groups[0].pages[0].current);
        assert_eq!(Section::from_slug("reports"), Some(Section::Reports));
    }

    #[test]
    fn menu_leaves_out_pages_this_person_cannot_open() {
        let s = Shell::new("Port Alder", "Edie")
            .only(|s, p| s != Section::Extend && !(s == Section::People && p == "Roles"));
        let m = s.menu();
        assert!(m.iter().all(|m| m.section != Section::Extend));
        let people = m.iter().find(|m| m.section == Section::People).unwrap();
        assert!(people.pages.iter().all(|p| p.label != "Roles"));
        assert!(people.pages.iter().any(|p| p.label == "People"));
        assert!(!s.shows(Section::Extend, "Updates") && s.shows(Section::Content, "Trash"));
        // An extension's page keeps its section in the menu.
        let s = s.ext_pages(vec![ExtPages {
            title: "Lab".into(),
            section: Section::Extend,
            pages: vec![("Pokes".into(), "/admin/x/lab/pokes".into())],
        }]);
        let extend = s
            .menu()
            .into_iter()
            .find(|m| m.section == Section::Extend)
            .unwrap();
        assert!(extend.pages.is_empty() && extend.groups.len() == 1);
    }

    #[test]
    fn menu_marks_current() {
        let s = Shell::new("Port Alder", "Dana Okafor").at(Section::Structure, "Listings");
        let m = s.menu();
        let st = m.iter().find(|m| m.current).unwrap();
        assert_eq!(st.section, Section::Structure);
        assert_eq!(st.pages.iter().filter(|p| p.current).count(), 1);
    }
}
