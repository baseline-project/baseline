//! The admin UI kit: its gallery at `/_kit` and its assets at `/assets/`.
//! Everything is rendered and held by the `baseline-ui` crate; this only mounts it.
use crate::manifest::{Kind, Route, Routes};
use axum::{
    extract::Path,
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use baseline_ui::{assets, gallery};
use tower_http::compression::CompressionLayer;

const TEMPLATES: &[&str] = &[
    "crates/baseline-ui/templates/kit/ui.html",
    "crates/baseline-ui/templates/kit/layout.html",
    "crates/baseline-ui/templates/kit/bare.html",
    "crates/baseline-ui/templates/kit/head.html",
    "crates/baseline-ui/templates/kit/gallery/index.html",
    "crates/baseline-ui/templates/kit/gallery/n01.html",
    "crates/baseline-ui/templates/kit/gallery/c02.html",
    "crates/baseline-ui/templates/kit/gallery/x01.html",
    "crates/baseline-ui/templates/kit/gallery/x02.html",
    "crates/baseline-ui/templates/kit/gallery/x03.html",
    "crates/baseline-ui/templates/kit/gallery/x04.html",
    "crates/baseline-ui/templates/kit/gallery/x05.html",
    "crates/baseline-ui/templates/kit/gallery/x06.html",
    "crates/baseline-ui/templates/kit/gallery/g08.html",
];

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/_kit",
            templates: TEMPLATES,
            ..Route::GET
        },
        get(|| page(String::new())).layer(CompressionLayer::new()),
    )
    .add(
        Route {
            path: "/_kit/{page}",
            params: &[("page", "x04")],
            templates: TEMPLATES,
            ..Route::GET
        },
        get(|Path(slug): Path<String>| page(slug)).layer(CompressionLayer::new()),
    )
    .add(
        Route {
            path: "/assets/{*path}",
            params: &[("path", "admin.css")],
            kind: Kind::Asset,
            ..Route::GET
        },
        get(asset).layer(CompressionLayer::new()),
    )
}

async fn page(slug: String) -> Response {
    match crate::timing::tpl(|| gallery::render(&slug)) {
        Some(html) => Html(html).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Hashed names are cached for a year; a plain name (`admin.css`) answers too, uncached.
async fn asset(Path(path): Path<String>) -> Response {
    let (a, cache) = match assets::get(&path) {
        Some(a) => (a, assets::CACHE_CONTROL),
        None => match assets::by_name(&path) {
            Some(a) => (a, "no-cache"),
            None => return StatusCode::NOT_FOUND.into_response(),
        },
    };
    (
        [
            (header::CONTENT_TYPE, a.content_type),
            (header::CACHE_CONTROL, cache),
        ],
        a.bytes.as_slice(),
    )
        .into_response()
}
