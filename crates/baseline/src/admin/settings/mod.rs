//! Settings: site basics (T01), text formats (T03), image sizes (T04), search (T05), speed and
//! cache (T06), email (T07), MCP and API (T08), privacy and retention (T11), languages (T02,
//! `languages`, over `content::languages`), the site's own stylesheet (`stylesheet`, over
//! `theme::stylesheet`). Single sign-on (T12) is `admin::sso`.
//!
//! Every page needs `settings.change`. Each is a form that posts back and redirects with
//! `?done=…`; a problem renders the page again with the message beside the field (422).
//! Values live in `site_setting` (`store`); the ones other modules read on every request are
//! mirrored in memory (`runtime`).
//!
//! What each page changes, and where it takes effect:
//!
//! | Page | Takes effect in |
//! |---|---|
//! | T01 name, address, time zone | the `site` row |
//! | T01 "Only signed-in people" | `checks::traffic::record` sends signed-out visitors to sign in |
//! | T03 text formats | `content::html::check` refuses turned-off elements on save |
//! | T04 image sizes | `media_image_size` and `media_crop_style`, which `media::derive` makes |
//! | T05 indexed types, synonyms, pins | `search` |
//! | T06 cache rules | `Cache-Control` on public pages (`content::render`); clear cache empties `rendered_page` and calls the `EdgePurger` |
//! | T07 test email | the auth `Mailer` |
//! | T08 agents on, default policy, rate limit | the agent gate and agent creation |
//! | T11 retention | `checks::retention`, nightly |
//! | T09 configuration sync (`sync`) | `crate::configsync`: the config folder, one transaction per import |
//! | T10 backups and environments (`backups`) | `crate::backups`: jobs for backup, restore and copy to staging |
//! | Stylesheet (`stylesheet`) | `crate::theme::stylesheet`: every public page links the site's own stylesheet and fonts |
pub mod api;
mod backups;
mod languages;
pub(crate) mod pages;
/// In `crate::settings`, so the public edition reads them without the admin.
pub use crate::settings::{runtime, store};
#[cfg(test)]
mod site_tests;
mod stylesheet;
#[cfg(test)]
mod stylesheet_tests;
mod sync;

use crate::admin::account::form;
use crate::manifest::{Auth, Kind, Route, Routes};
use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post};

fn t(name: &'static str) -> &'static [&'static str] {
    match name {
        "basics" => &[
            "crates/baseline/templates/admin/settings/basics.html",
            "crates/baseline/templates/admin/settings/frame.html",
        ],
        "formats" => &["crates/baseline/templates/admin/settings/formats.html"],
        "sizes" => &["crates/baseline/templates/admin/settings/sizes.html"],
        "search" => &["crates/baseline/templates/admin/settings/search.html"],
        "cache" => &["crates/baseline/templates/admin/settings/cache.html"],
        "email" => &["crates/baseline/templates/admin/settings/email.html"],
        "email_template" => &["crates/baseline/templates/admin/settings/email_template.html"],
        "mcp" => &["crates/baseline/templates/admin/settings/mcp.html"],
        "languages" => &[
            "crates/baseline/templates/admin/settings/languages.html",
            "crates/baseline/templates/admin/settings/frame.html",
        ],
        "language" => &["crates/baseline/templates/admin/settings/language.html"],
        "language_fields" => &["crates/baseline/templates/admin/settings/language_fields.html"],
        _ => &["crates/baseline/templates/admin/settings/privacy.html"],
    }
}

const NO_SUCH: &[(&str, &str)] = &[("id", "01938a00-0000-7000-8000-0000000000ff")];

/// T02 Settings › Languages.
fn language_routes(r: Routes) -> Routes {
    const GET: Route = Route {
        auth: Auth::Admin,
        ..Route::GET
    };
    const POST: Route = Route {
        auth: Auth::Admin,
        load_test: false, // changes settings
        ..Route::POST
    };
    // The reference seed adds Spanish.
    const ES: &[(&str, &str)] = &[("code", "es")];
    r.add(
        Route {
            path: "/admin/settings/languages",
            templates: t("languages"),
            ..GET
        },
        get(languages::list),
    )
    .add(
        Route {
            path: "/admin/settings/languages",
            body: form("missing=bogus"),
            kind: Kind::Html,
            expect_status: 422,
            templates: t("languages"),
            ..POST
        },
        post(languages::save),
    )
    .add(
        Route {
            path: "/admin/settings/languages/new",
            templates: t("language"),
            ..GET
        },
        get(languages::new_language),
    )
    .add(
        Route {
            path: "/admin/settings/languages/new",
            body: form("code="),
            kind: Kind::Html,
            expect_status: 422,
            templates: t("language"),
            ..POST
        },
        post(languages::add),
    )
    .add(
        Route {
            path: "/admin/settings/languages/{code}",
            params: ES,
            templates: t("language"),
            ..GET
        },
        get(languages::language),
    )
    .add(
        Route {
            path: "/admin/settings/languages/{code}",
            params: ES,
            body: form("name=&native_name="),
            kind: Kind::Html,
            expect_status: 422,
            templates: t("language"),
            ..POST
        },
        post(languages::update),
    )
    .add(
        Route {
            path: "/admin/settings/languages/{code}/remove",
            params: &[("code", "zz")],
            body: form(""),
            kind: Kind::Html,
            expect_status: 404,
            ..POST
        },
        post(languages::remove),
    )
    .add(
        Route {
            path: "/admin/settings/languages/types/{name}",
            params: &[("name", "page")],
            templates: t("language_fields"),
            ..GET
        },
        get(languages::type_fields),
    )
    .add(
        Route {
            path: "/admin/settings/languages/types/{name}",
            params: &[("name", "no_such_type")],
            body: form(""),
            kind: Kind::Html,
            expect_status: 404,
            templates: t("language_fields"),
            ..POST
        },
        post(languages::save_type_fields),
    )
}

/// T09 Configuration sync and T10 Backups and environments.
fn ops_routes(r: Routes) -> Routes {
    const GET: Route = Route {
        auth: Auth::Admin,
        ..Route::GET
    };
    const POST: Route = Route {
        auth: Auth::Admin,
        load_test: false, // writes files, starts jobs
        ..Route::POST
    };
    const SYNC: &[&str] = &["crates/baseline/templates/admin/settings/sync.html"];
    const BACKUPS: &[&str] = &["crates/baseline/templates/admin/settings/backups.html"];
    r.add(
        Route {
            path: sync::PATH,
            templates: SYNC,
            ..GET
        },
        get(sync::page),
    )
    .add(
        Route {
            path: "/admin/settings/configuration-sync/export",
            body: form(""),
            ..POST
        },
        post(sync::export),
    )
    .add(
        Route {
            path: "/admin/settings/configuration-sync/import",
            body: form(""),
            ..POST
        },
        post(sync::import),
    )
    .add(
        Route {
            path: "/admin/settings/configuration-sync/config.tar.gz",
            kind: Kind::Asset,
            load_test: false, // a download, made fresh each time
            ..GET
        },
        get(sync::download),
    )
    .add(
        Route {
            path: backups::PATH,
            templates: BACKUPS,
            ..GET
        },
        get(backups::page),
    )
    .add(
        Route {
            path: backups::PATH,
            body: form("schedule=hourly&keep_days=30"),
            kind: Kind::Html,
            expect_status: 422,
            templates: BACKUPS,
            ..POST
        },
        post(backups::save),
    )
    .add(
        Route {
            path: "/admin/settings/backups-and-environments/{id}/restore",
            params: NO_SUCH,
            body: form("confirm="),
            kind: Kind::Html,
            expect_status: 404,
            ..POST
        },
        post(backups::restore),
    )
    .add(
        Route {
            path: "/admin/settings/backups-and-environments/{id}/download",
            params: NO_SUCH,
            kind: Kind::Asset,
            expect_status: 404,
            ..GET
        },
        get(backups::download),
    )
    .add(
        Route {
            path: "/admin/settings/backups-and-environments/copy",
            body: form(""),
            kind: Kind::Html,
            expect_status: 422,
            templates: BACKUPS,
            ..POST
        },
        post(backups::copy),
    )
}

/// Settings › Stylesheet: the site's own stylesheet and fonts.
fn stylesheet_routes(r: Routes) -> Routes {
    const T: &[&str] = &[
        "crates/baseline/templates/admin/settings/stylesheet.html",
        "crates/baseline/templates/admin/settings/frame.html",
    ];
    const POST: Route = Route {
        auth: Auth::Admin,
        body: form(""),
        load_test: false, // changes every public page
        ..Route::POST
    };
    r.add(
        Route {
            path: stylesheet::PATH,
            auth: Auth::Admin,
            templates: T,
            ..Route::GET
        },
        get(stylesheet::page),
    )
    .add(
        Route {
            path: stylesheet::PATH,
            // Nothing chosen: the page again, saying so.
            kind: Kind::Html,
            expect_status: 422,
            templates: T,
            ..POST
        },
        post(stylesheet::save).layer(DefaultBodyLimit::max(stylesheet::UPLOAD_MAX)),
    )
    .add(
        Route {
            path: "/admin/settings/stylesheet/remove",
            ..POST
        },
        post(stylesheet::remove),
    )
}

pub fn routes(r: Routes) -> Routes {
    const GET: Route = Route {
        auth: Auth::Admin,
        ..Route::GET
    };
    const POST: Route = Route {
        auth: Auth::Admin,
        load_test: false, // changes settings
        ..Route::POST
    };
    let pages: [(&'static str, &'static str); 8] = [
        ("/admin/settings", "basics"),
        ("/admin/settings/text-formats", "formats"),
        ("/admin/settings/image-sizes", "sizes"),
        ("/admin/settings/search", "search"),
        ("/admin/settings/speed-and-cache", "cache"),
        ("/admin/settings/email", "email"),
        ("/admin/settings/mcp-and-api", "mcp"),
        ("/admin/settings/privacy-and-retention", "privacy"),
    ];
    let mut r = r;
    for (path, name) in pages {
        let handler = match name {
            "basics" => get(pages::basics),
            "formats" => get(pages::formats),
            "sizes" => get(pages::sizes),
            "search" => get(pages::search),
            "cache" => get(pages::cache),
            "email" => get(pages::email),
            "mcp" => get(pages::mcp),
            _ => get(pages::privacy),
        };
        r = r.add(
            Route {
                path,
                templates: t(name),
                ..GET
            },
            handler,
        );
    }
    // Form posts. Each sample is invalid on purpose, so the manifest check sees the 422 page
    // without changing anything.
    let invalid = |path: &'static str, data: &'static str, name: &'static str| Route {
        path,
        body: form(data),
        kind: Kind::Html,
        expect_status: 422,
        templates: t(name),
        ..POST
    };
    let r = r
        .add(
            invalid("/admin/settings", "name=&origin=", "basics"),
            post(pages::save_basics),
        )
        .add(
            invalid("/admin/settings/text-formats", "bogus=1", "formats"),
            post(pages::save_formats),
        )
        .add(
            invalid("/admin/settings/image-sizes", "label=&width=0", "sizes"),
            post(pages::save_size),
        )
        .add(
            Route {
                path: "/admin/settings/image-sizes/{name}/delete",
                params: &[("name", "no_such_size")],
                body: form(""),
                kind: Kind::Html,
                expect_status: 404,
                ..POST
            },
            post(pages::delete_size),
        )
        .add(
            Route {
                path: "/admin/settings/image-sizes/remake",
                body: form(""),
                ..POST
            },
            post(pages::remake_copies),
        )
        .add(
            invalid("/admin/settings/search", "types=no_such_type", "search"),
            post(pages::save_search),
        )
        .add(
            invalid("/admin/settings/search/synonyms", "term=&also=", "search"),
            post(pages::add_synonym),
        )
        .add(
            Route {
                path: "/admin/settings/search/synonyms/{id}/remove",
                params: NO_SUCH,
                body: form(""),
                kind: Kind::Html,
                expect_status: 404,
                ..POST
            },
            post(pages::remove_synonym),
        )
        .add(
            invalid("/admin/settings/search/pins", "term=&page=", "search"),
            post(pages::add_pin),
        )
        .add(
            Route {
                path: "/admin/settings/search/pins/{id}/remove",
                params: NO_SUCH,
                body: form(""),
                kind: Kind::Html,
                expect_status: 404,
                ..POST
            },
            post(pages::remove_pin),
        )
        .add(
            Route {
                path: "/admin/settings/search/rebuild",
                body: form(""),
                ..POST
            },
            post(pages::rebuild_index),
        )
        .add(
            invalid("/admin/settings/speed-and-cache", "ttl=7", "cache"),
            post(pages::save_cache),
        )
        .add(
            Route {
                path: "/admin/settings/speed-and-cache/clear",
                body: form(""),
                ..POST
            },
            post(pages::clear_cache),
        )
        .add(
            invalid("/admin/settings/email/test", "to=not-an-address", "email"),
            post(pages::test_email),
        )
        .add(
            Route {
                path: "/admin/settings/email/templates/{name}",
                params: &[("name", "invitation")],
                templates: t("email_template"),
                ..GET
            },
            get(pages::email_template),
        )
        .add(
            Route {
                path: "/admin/settings/email/templates/{name}",
                params: &[("name", "invitation")],
                body: form("subject=&body=&do=save"),
                kind: Kind::Html,
                expect_status: 422,
                templates: t("email_template"),
                ..POST
            },
            post(pages::save_email_template),
        )
        .add(
            invalid("/admin/settings/mcp-and-api", "policy=bogus", "mcp"),
            post(pages::save_mcp),
        )
        .add(
            Route {
                path: "/admin/settings/mcp-and-api/tokens/{id}/revoke",
                params: NO_SUCH,
                body: form(""),
                kind: Kind::Html,
                expect_status: 404,
                ..POST
            },
            post(pages::revoke_token),
        )
        .add(
            invalid(
                "/admin/settings/privacy-and-retention",
                "audit_days=30",
                "privacy",
            ),
            post(pages::save_privacy),
        )
        .add(
            invalid(
                "/admin/settings/privacy-and-retention/person",
                "email=nobody%40nowhere.invalid&do=export",
                "privacy",
            ),
            post(pages::person_data),
        );
    let r = language_routes(r);
    let r = stylesheet_routes(r);
    let r = ops_routes(r);
    api::routes(r)
}
