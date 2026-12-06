//! Home (H01), search and commands (H02) and notifications (H03).
//!
//! | Screen | Route |
//! |---|---|
//! | H01 Home: waiting on you, your drafts, recently changed, site checks | `GET /admin` |
//! | H02 Search and commands (results page; `fragment=1` for the ⌘K overlay) | `GET /admin/search` |
//! | H03 Notifications | `GET /admin/notifications`, `POST /admin/notifications/read`, `POST /admin/notifications/{id}/open` |
//!
//! Plus the JSON API (`api`): `GET /api/v1/search`, `GET /api/v1/notifications`,
//! `POST /api/v1/notifications/read`, each an operation in the registry.
//!
//! Everything works without script. With it, `search.js` turns the band's search box into the
//! ⌘K overlay, which loads `/admin/search?fragment=1` as you type.
pub mod api;
mod dashboard;
mod notices;
mod search;
#[cfg(test)]
mod site_tests;

use crate::admin::account::form;
use crate::manifest::{Auth, Kind, Route, Routes};
use axum::routing::{get, post};

const NO_SUCH: &[(&str, &str)] = &[("id", "01938a00-0000-7000-8000-0000000000ff")];

pub fn routes(r: Routes) -> Routes {
    let r = r
        .add(
            Route {
                path: "/admin",
                auth: Auth::Editor,
                templates: &["crates/baseline/templates/admin/home/home.html"],
                ..Route::GET
            },
            get(dashboard::page),
        )
        .add(
            Route {
                path: "/admin/search",
                auth: Auth::Editor,
                query: "q=permit",
                templates: &[
                    "crates/baseline/templates/admin/home/search.html",
                    "crates/baseline/templates/admin/home/results.html",
                ],
                ..Route::GET
            },
            get(search::page),
        )
        .add(
            Route {
                path: "/admin/notifications",
                auth: Auth::Editor,
                templates: &["crates/baseline/templates/admin/home/notifications.html"],
                ..Route::GET
            },
            get(notices::page),
        )
        .add(
            Route {
                path: "/admin/notifications/read",
                auth: Auth::Editor,
                body: form(""),
                ..Route::POST
            },
            post(notices::read_all),
        )
        .add(
            Route {
                path: "/admin/notifications/{id}/open",
                params: NO_SUCH,
                auth: Auth::Editor,
                body: form(""),
                kind: Kind::Html,
                expect_status: 404,
                ..Route::POST
            },
            post(notices::open),
        );
    api::routes(r)
}

/// Lucide icon for a notification kind.
pub fn kind_icon(kind: &str) -> &'static str {
    match kind {
        "review" => "clipboard-check",
        "mention" => "at-sign",
        "agent" => "bot",
        "check" => "triangle-alert",
        _ => "bell",
    }
}
