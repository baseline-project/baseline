//! The stylesheet and script for the sign-in, install, account and SSO screens,
//! served with content-hashed names under [`PREFIX`] and cached for a year.
//!
//! - `auth.css` builds on the kit's `admin.css` (its tokens and components) with
//!   the few layouts these screens need: choice cards, the install stepper,
//!   two-column account and settings pages.
//! - `auth.js` is the only script: WebAuthn (passkeys need it), the live
//!   single sign-on hint on the email field, and the Copy button. Every screen
//!   works without it except adding or using a passkey.
use crate::manifest::{Kind, Route, Routes};
use axum::{
    extract::Path,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use std::sync::LazyLock;

pub const PREFIX: &str = "/static/admin/";

struct Asset {
    name: &'static str,
    path: String,
    body: &'static str,
    content_type: &'static str,
}

fn hashed(name: &str, body: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in body.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    format!("{stem}.{:012x}.{ext}", h >> 16)
}

static ASSETS: LazyLock<Vec<Asset>> = LazyLock::new(|| {
    [
        (
            "auth.css",
            include_str!("assets/auth.css"),
            "text/css; charset=utf-8",
        ),
        (
            "auth.js",
            include_str!("assets/auth.js"),
            "text/javascript; charset=utf-8",
        ),
    ]
    .into_iter()
    .map(|(name, body, content_type)| Asset {
        name,
        path: hashed(name, body),
        body,
        content_type,
    })
    .collect()
});

fn url(name: &str) -> String {
    let a = ASSETS.iter().find(|a| a.name == name).expect("known asset");
    format!("{PREFIX}{}", a.path)
}

/// `/static/admin/auth.<hash>.css`.
pub fn css() -> String {
    url("auth.css")
}

/// `/static/admin/auth.<hash>.js`.
pub fn js() -> String {
    url("auth.js")
}

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/static/admin/{file}",
            params: &[("file", "auth.css")],
            kind: Kind::Asset,
            ..Route::GET
        },
        get(serve).layer(tower_http::compression::CompressionLayer::new()),
    )
}

/// Hashed names are cached for a year; the plain name answers too, uncached.
async fn serve(Path(file): Path<String>) -> Response {
    let Some((a, cache)) = ASSETS
        .iter()
        .find(|a| a.path == file)
        .map(|a| (a, "public, max-age=31536000, immutable"))
        .or_else(|| {
            ASSETS
                .iter()
                .find(|a| a.name == file)
                .map(|a| (a, "no-cache"))
        })
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    (
        [
            (header::CONTENT_TYPE, a.content_type),
            (header::CACHE_CONTROL, cache),
        ],
        a.body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    #[test]
    fn hashed_names() {
        assert!(super::css().starts_with("/static/admin/auth."));
        assert!(super::js().ends_with(".js"));
    }
}
