//! Site-building screens under Structure: taxonomies, menus, listings and the page frame
//! (S07–S13). Server-rendered; every screen works without script.
//!
//! | Screen | Path |
//! |---|---|
//! | S07 Taxonomies | `GET /admin/structure/taxonomies`, `…/new`, `POST /admin/structure/taxonomies` |
//! | S08 Terms | `GET /admin/structure/taxonomies/{name}?edit&add`, `POST …/terms`, `POST …/terms/{id}` |
//! | S09 Menus | `GET /admin/structure/menus`, `…/new`, `POST /admin/structure/menus` |
//! | S10 Menu editor | `GET, POST /admin/structure/menus/{name}?edit&q`, `POST …/links`, `POST …/links/{id}` |
//! | S11 Listings | `GET /admin/structure/listings` |
//! | S12 Listing builder | `GET, POST /admin/structure/listings/{name}` (`new` to make one) |
//! | S13 Page frame | `GET, POST /admin/structure/page-frame?frame&region&edit&add` |
//! | S19 Alert bar | `GET, POST /admin/structure/alert-bar`, `POST …/clear` |
//!
//! **Moving rows without script.** Each tree row's Edit opens it in place with its name, a
//! parent select and a position select (the accepted wave-2 pattern). Drag is not built yet.
//!
//! **The listing builder** is one form. Adding or removing a rule or a field, and "Update
//! preview", submit it with `formmethod="get"`, so the whole definition travels in the query
//! string and comes back with the preview: a plain result table (rule 11), no script.
//!
//! Every change goes through the service modules (`crate::taxonomy`, `crate::menus`,
//! `crate::listings`, `crate::theme::frame`), the same code the JSON API uses, and sends the edge
//! purge after its transaction commits.

mod alert;
mod frame;
mod listings;
mod menus;
mod taxonomies;

use crate::admin::structure::{Errors, PageError, PageResult};
use crate::content::Problem;
use crate::manifest::{Auth, Body, Route, Routes};
use axum::http::StatusCode;
use baseline_ui::{Choice, Crumb, Shell};
use sqlx::PgConnection;
use uuid::Uuid;

pub use crate::admin::structure::Editor;

pub const BASE: &str = "/admin/structure";

const LAYOUT: &[&str] = &[
    "crates/baseline/templates/admin/sitebuild/_style.html",
    "crates/baseline-ui/templates/kit/layout.html",
    "crates/baseline-ui/templates/kit/ui.html",
];

const PAGE: Route = Route {
    auth: Auth::Editor,
    ..Route::GET
};

/// A form post: sent once by the route check, never by the load test (it would change the
/// reference site).
const fn post(path: &'static str, data: &'static str) -> Route {
    Route {
        path,
        auth: Auth::Editor,
        body: Some(Body {
            content_type: "application/x-www-form-urlencoded",
            data,
        }),
        load_test: false,
        ..Route::POST
    }
}

pub fn routes(r: Routes) -> Routes {
    let r = taxonomies::routes(r);
    let r = menus::routes(r);
    let r = listings::routes(r);
    let r = alert::routes(r);
    frame::routes(r)
}

/// The admin shell for a site-building page under Structure, plus the site's id.
async fn shell(
    c: &mut PgConnection,
    ed: &Editor,
    page: &str,
    crumbs: Vec<Crumb>,
) -> Result<(Shell, Uuid), Problem> {
    crate::admin::structure::shell(c, &ed.name, &ed.actor, page, crumbs).await
}

fn html(status: StatusCode, body: askama::Result<String>) -> PageResult {
    crate::admin::structure::html(status, body)
}

fn see_other(to: &str) -> axum::response::Response {
    crate::admin::structure::see_other(to)
}

/// `n thing` / `n things`.
fn count(n: i64, one: &str, many: &str) -> String {
    crate::admin::structure::count(n, one, many)
}

/// Problems a person can fix in the form become [`Errors`]; anything else is passed on.
fn fixable(p: Problem) -> Result<Errors, PageError> {
    if crate::admin::structure::fixable(&p) {
        Ok(Errors::from_problem(&p))
    } else {
        Err(PageError(p))
    }
}

/// The line under a list after a move (the same words sort.js shows after a drag):
/// "News moved to 3 of 6 under Services". `rows` are (id, parent, label) in tree order.
fn moved_words(rows: &[(Uuid, Option<Uuid>, &str)], id: Uuid) -> String {
    let Some(&(_, parent, label)) = rows.iter().find(|r| r.0 == id) else {
        return String::new();
    };
    let siblings: Vec<Uuid> = rows.iter().filter(|r| r.1 == parent).map(|r| r.0).collect();
    let pos = siblings.iter().position(|x| *x == id).map_or(1, |p| p + 1);
    let under = parent
        .and_then(|p| rows.iter().find(|r| r.0 == p))
        .map_or(String::new(), |r| format!(" under {}", r.2));
    format!("{label} moved to {pos} of {}{under}.", siblings.len())
}

/// `1 of n`…`n of n` as choices, `current` selected (position selects).
fn positions(n: usize, current: usize) -> Vec<Choice> {
    let n = n.max(1);
    (1..=n)
        .map(|p| Choice::new(&p.to_string(), &format!("{p} of {n}"), "", p == current))
        .collect()
}

fn link(href: &str, label: &str) -> Crumb {
    Crumb::link(label, href)
}

/// `/admin/structure/taxonomies` etc.
fn page_href(page: &str) -> String {
    baseline_ui::Section::Structure.page_href(page)
}

#[cfg(test)]
mod site_tests;
#[cfg(test)]
mod tests;
