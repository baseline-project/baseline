//! First-party modules on the Extensions list: Forms, Search, Redirects, the link checker and
//! the Drupal importer are native Rust, part of Baseline, but they show on E01 and E02 like any
//! extension, with the same fields, and can be turned off per site. They cannot be removed.
//!
//! What "off" means for each:
//!
//! | Module | Off |
//! |---|---|
//! | `forms` | Form sections draw nothing and form posts answer 404 (the forms and answers stay) |
//! | `search` | The public `/search` page answers 404, and search boxes draw nothing |
//! | `redirects` | Old addresses are no longer sent on (the redirects stay, to turn on again) |
//! | `link_checker` | The nightly link check does not run |
//! | `import` | Content › Import and its API answer 404 |
//!
//! Which are off is a site setting (`extensions` in `site_setting`), read on hot paths from
//! memory (`admin::settings::runtime`).
use crate::settings::store::Setting;
use axum::{extract::Request, middleware::Next, response::Response};
use serde::{Deserialize, Serialize};

pub struct Builtin {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub icon: &'static str,
    /// E02 "What it adds": (words, the bold part, where it is: linked while the module is on).
    pub adds: &'static [(&'static str, &'static str, &'static str)],
    /// E02 "What it can access": (Lucide icon, words).
    pub access: &'static [(&'static str, &'static str)],
    /// Page keys to drop when it is turned on or off (its section type, its search boxes).
    pub keys: &'static [&'static str],
}

pub const FORMS: &str = "forms";
pub const SEARCH: &str = "search";
pub const REDIRECTS: &str = "redirects";
pub const LINK_CHECKER: &str = "link_checker";
pub const IMPORT: &str = "import";

/// The modules in [`BUILTINS`]' order: a module's bit is its place here.
pub const NAMES: &[&str] = &[FORMS, SEARCH, REDIRECTS, LINK_CHECKER, IMPORT];

/// What E01 and E02 show of each. Not in the public edition, which has no admin.
#[cfg(feature = "manage")]
pub const BUILTINS: &[Builtin] = &[
    Builtin {
        name: FORMS,
        title: "Forms",
        description: "Build forms with fields, rules and email alerts.",
        icon: "clipboard-list",
        adds: &[
            ("One section: ", "Form", ""),
            ("A page: ", "Structure › Forms", "/admin/structure/forms"),
        ],
        access: &[
            ("eye", "Reads Pages"),
            ("pencil", "Keeps what visitors send in forms"),
            (
                "mail",
                "Sends email alerts to the addresses each form names",
            ),
        ],
        keys: &["section_type:form"],
    },
    Builtin {
        name: SEARCH,
        title: "Search",
        description: "Site search with suggestions and result ranking.",
        icon: "search",
        adds: &[
            ("A page for visitors: ", "/search", "/search"),
            ("One section: ", "Search box", ""),
            (
                "A block for the header: ",
                "Structure › Page frame",
                "/admin/structure/page-frame?region=header",
            ),
        ],
        access: &[
            ("eye", "Reads every published page"),
            ("shield-check", "Sends no data off the site"),
        ],
        keys: &[crate::theme::search_box::KEY],
    },
    Builtin {
        name: REDIRECTS,
        title: "Redirects",
        description: "Send old addresses to the right page.",
        icon: "signpost",
        adds: &[(
            "Old addresses sent on, from ",
            "Structure › Addresses",
            "/admin/structure/addresses",
        )],
        access: &[
            ("eye", "Reads old and new addresses"),
            ("shield-check", "Sends no data off the site"),
        ],
        keys: &[],
    },
    Builtin {
        name: LINK_CHECKER,
        title: "Link checker",
        description: "Finds broken links and lists them for fixing.",
        icon: "link",
        adds: &[(
            "A report: ",
            "Reports › Broken links",
            "/admin/reports/broken-links",
        )],
        access: &[
            ("eye", "Reads every published page"),
            ("globe", "Visits the addresses your pages link to"),
        ],
        keys: &[],
    },
    Builtin {
        name: IMPORT,
        title: "Drupal importer",
        description: "Moves pages and files from an old Drupal site.",
        icon: "database",
        adds: &[("A page: ", "Content › Import", "/admin/content/import")],
        access: &[
            (
                "pencil",
                "Makes pages, files and menus from what it imports",
            ),
            ("globe", "Connects to the Drupal site you name"),
        ],
        keys: &[],
    },
];

#[cfg(feature = "manage")]
pub fn find(name: &str) -> Option<&'static Builtin> {
    BUILTINS.iter().find(|b| b.name == name)
}

/// The bit for a module in the runtime's `builtins_off`.
pub fn bit(name: &str) -> u32 {
    NAMES.iter().position(|n| *n == name).map_or(0, |i| 1 << i)
}

/// Which first-party modules are off on this site.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Off {
    pub off: Vec<String>,
}

impl Setting for Off {
    const KEY: &'static str = "extensions";
}

impl Off {
    pub fn bits(&self) -> u32 {
        self.off.iter().fold(0, |b, n| b | bit(n))
    }
}

/// Whether a first-party module is on for this request's site.
pub fn on(name: &str) -> bool {
    crate::settings::runtime::builtins_off() & bit(name) == 0
}

/// What a turned-off module's address answers: the admin's 404 page, or in the public edition
/// the plain one.
fn off_page() -> Response {
    #[cfg(feature = "manage")]
    {
        crate::admin::gate::not_found()
    }
    #[cfg(not(feature = "manage"))]
    {
        crate::public::not_found()
    }
}

/// A layer for a module's routes: 404 while it is off.
pub async fn gate_import(req: Request, next: Next) -> Response {
    if on(IMPORT) {
        next.run(req).await
    } else {
        off_page()
    }
}

pub async fn gate_search(req: Request, next: Next) -> Response {
    if on(SEARCH) {
        next.run(req).await
    } else {
        off_page()
    }
}

pub async fn gate_forms(req: Request, next: Next) -> Response {
    if on(FORMS) {
        next.run(req).await
    } else {
        off_page()
    }
}

/// The Drupal importer's routes, 404 while it is off.
pub fn import_gate(
    m: axum::routing::MethodRouter<crate::AppState>,
) -> axum::routing::MethodRouter<crate::AppState> {
    m.layer(axum::middleware::from_fn(gate_import))
}

#[cfg(all(test, feature = "manage"))]
mod tests {
    #[test]
    fn names_are_the_builtins_in_order() {
        let names: Vec<&str> = super::BUILTINS.iter().map(|b| b.name).collect();
        assert_eq!(names, super::NAMES);
    }
}
