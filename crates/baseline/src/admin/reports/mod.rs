//! Reports: site status and speed (R01), the activity log (R02), broken links (R03), not found
//! (R05), inaccessible PDFs (R08) and pages with accessibility issues (R09). R04 is
//! `admin::content::checks`.
//!
//! | Screen | Route |
//! |---|---|
//! | R01 Site status, slowest routes, visitors' TTFB | `GET /admin/reports` |
//! | R02 Activity log | `GET /admin/reports/activity-log` |
//! | R03 Broken links | `GET /admin/reports/broken-links`, `POST …/check`, `POST …/{id}/ignore` |
//! | R05 Not found, make a redirect | `GET /admin/reports/not-found`, `POST …/redirect` |
//! | R06 Search terms (`terms`) | `GET /admin/reports/search-terms` |
//! | R08 Inaccessible PDFs | `GET /admin/reports/inaccessible-pdfs`, `GET ….csv`, `POST …/check` |
//! | R09 Pages with accessibility issues | `GET /admin/reports/pages-with-accessibility-issues`, `GET ….csv`, `POST …/scan` |
//!
//! Reading needs `reports.view`; running a check needs `content.edit`; making a redirect needs
//! `structure.change` (the redirects service checks it).
pub mod api;
pub mod cache;
mod lists;
#[cfg(test)]
mod site_tests;
mod status;
pub mod terms;

use crate::AppState;
use crate::admin::account::form;
use crate::admin::gate;
use crate::auth::{CurrentPrincipal, permissions};
use crate::manifest::{Auth, Kind, Route, Routes};
use axum::response::Response;
use axum::routing::{get, post};
use baseline_ui::{Section, Shell};

const NO_SUCH: &[(&str, &str)] = &[("id", "01938a00-0000-7000-8000-0000000000ff")];

fn t(name: &'static str) -> &'static [&'static str] {
    match name {
        "status" => &["crates/baseline/templates/admin/reports/status.html"],
        "activity" => &["crates/baseline/templates/admin/reports/activity.html"],
        "links" => &["crates/baseline/templates/admin/reports/links.html"],
        "not_found" => &["crates/baseline/templates/admin/reports/not_found.html"],
        "pdfs" => &["crates/baseline/templates/admin/reports/pdfs.html"],
        _ => &["crates/baseline/templates/admin/reports/pages.html"],
    }
}

pub fn routes(r: Routes) -> Routes {
    const GET: Route = Route {
        auth: Auth::Editor,
        ..Route::GET
    };
    const POST: Route = Route {
        auth: Auth::Editor,
        body: form(""),
        load_test: false, // starts background work
        ..Route::POST
    };
    let r = r
        .add(
            Route {
                path: "/admin/reports",
                templates: t("status"),
                ..GET
            },
            get(status::page),
        )
        .add(
            Route {
                path: "/admin/reports/activity-log",
                templates: t("activity"),
                ..GET
            },
            get(lists::activity),
        )
        .add(
            Route {
                path: "/admin/reports/broken-links",
                templates: t("links"),
                ..GET
            },
            get(lists::links),
        )
        .add(
            Route {
                path: "/admin/reports/broken-links/check",
                ..POST
            },
            post(lists::check_links),
        )
        .add(
            Route {
                path: "/admin/reports/broken-links/{id}/ignore",
                params: NO_SUCH,
                kind: Kind::Html,
                expect_status: 404,
                ..POST
            },
            post(lists::ignore_link),
        )
        .add(
            Route {
                path: "/admin/reports/not-found",
                templates: t("not_found"),
                ..GET
            },
            get(lists::not_found),
        )
        .add(
            Route {
                path: "/admin/reports/not-found/redirect",
                body: form("from=%2Fno-such-page&to="),
                kind: Kind::Html,
                expect_status: 422,
                templates: t("not_found"),
                ..POST
            },
            post(lists::make_redirect),
        )
        .add(
            Route {
                path: "/admin/reports/inaccessible-pdfs",
                templates: t("pdfs"),
                ..GET
            },
            get(lists::pdfs),
        )
        .add(
            Route {
                path: "/admin/reports/inaccessible-pdfs.csv",
                kind: Kind::Text,
                ..GET
            },
            get(lists::pdfs_csv),
        )
        .add(
            Route {
                path: "/admin/reports/inaccessible-pdfs/check",
                ..POST
            },
            post(lists::check_pdfs),
        )
        .add(
            Route {
                path: "/admin/reports/pages-with-accessibility-issues",
                templates: t("pages"),
                ..GET
            },
            get(lists::pages),
        )
        .add(
            Route {
                path: "/admin/reports/pages-with-accessibility-issues.csv",
                kind: Kind::Text,
                ..GET
            },
            get(lists::pages_csv),
        )
        .add(
            Route {
                path: "/admin/reports/pages-with-accessibility-issues/scan",
                ..POST
            },
            post(lists::scan_pages),
        );
    let r = terms::routes(r);
    api::routes(r)
}

/// The shell for a report page, after checking `reports.view`.
async fn shell(s: &AppState, me: &CurrentPrincipal, page: &str) -> Result<Shell, Response> {
    gate::require(s, me, permissions::REPORTS_VIEW, "Reports").await?;
    Ok(gate::shell(s, me).await.at(Section::Reports, page))
}

/// "8.4 ms" (for templates).
pub fn status_ms(v: &f64) -> String {
    status::ms(*v)
}

/// A CSV cell. A value that a spreadsheet would read as a formula (a page title or file name
/// starting with `=`, `+`, `-`, `@`, a tab or a return) gets a leading `'`, so it is shown,
/// not run.
fn csv(s: &str) -> String {
    let risky = s.starts_with(['=', '+', '-', '@', '\t', '\r']);
    if risky {
        format!("\"'{}\"", s.replace('"', "\"\""))
    } else if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod csv_tests {
    use super::csv;

    /// A title or file name must not run as a formula when the export is opened.
    #[test]
    fn formulas_are_defused() {
        assert_eq!(csv("Budget 2026"), "Budget 2026");
        assert_eq!(csv("Parks, pools"), "\"Parks, pools\"");
        assert_eq!(
            csv("=HYPERLINK(\"http://evil.example\",\"x\")"),
            "\"'=HYPERLINK(\"\"http://evil.example\"\",\"\"x\"\")\""
        );
        for start in ["+1", "-1", "@SUM(A1)", "\tx", "\rx"] {
            assert!(csv(start).starts_with("\"'"), "{start:?}");
        }
    }
}
