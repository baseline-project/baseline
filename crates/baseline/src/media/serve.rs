//! `GET /media/{*key}`: the files. Keys are content-addressed, so every answer is cached for a
//! year (`immutable`). Video and audio answer byte ranges, so players can seek.
//!
//! `/media/placeholder/{w}x{h}.svg` is a grey box of that shape: admin thumbnails use it until
//! an image's derivatives are made.

use super::derive::mime_of;
use super::{keys, sniff};
use crate::manifest::{Kind, Route, Routes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

pub const PREFIX: &str = "/media/";
const IMMUTABLE: &str = "public, max-age=31536000, immutable";

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/media/{*key}",
            params: &[("key", "placeholder/3x2.svg")],
            kind: Kind::Asset,
            ..Route::GET
        },
        get(file),
    )
}

fn placeholder(spec: &str) -> Option<Response> {
    let (w, h) = spec.strip_suffix(".svg")?.split_once('x')?;
    let (w, h): (u32, u32) = (w.parse().ok()?, h.parse().ok()?);
    if !(1..=4000).contains(&w) || !(1..=4000).contains(&h) {
        return None;
    }
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\"><rect width=\"{w}\" height=\"{h}\" fill=\"#d9d9d9\"/></svg>"
    );
    Some(
        (
            [
                (header::CONTENT_TYPE, "image/svg+xml"),
                (header::CACHE_CONTROL, IMMUTABLE),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            svg,
        )
            .into_response(),
    )
}

/// `bytes=a-b`, `bytes=a-`, `bytes=-n` within `len`: the inclusive range.
pub fn parse_range(h: &str, len: usize) -> Option<(usize, usize)> {
    let spec = h.trim().strip_prefix("bytes=")?;
    if spec.contains(',') || len == 0 {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let (start, end) = match (a.trim(), b.trim()) {
        ("", n) => {
            let n: usize = n.parse().ok()?;
            (len.saturating_sub(n), len - 1)
        }
        (a, "") => (a.parse().ok()?, len - 1),
        (a, b) => (a.parse().ok()?, b.parse::<usize>().ok()?.min(len - 1)),
    };
    (start <= end && start < len).then_some((start, end))
}

/// The public edition serves a file only while the live database refers to it: a file of
/// content taken off the site, or one a refused snapshot left in the store, answers 404
/// (RT-PUB-2). It is kept an hour, not a year, so a takedown reaches caches soon.
#[cfg(not(feature = "manage"))]
const CACHE: &str = "public, max-age=3600";
#[cfg(feature = "manage")]
const CACHE: &str = IMMUTABLE;

/// Whether a media row refers to `key`: its original, or one of its ready derivatives.
pub async fn referenced(db: &sqlx::PgPool, key: &str) -> sqlx::Result<bool> {
    let file = key.rsplit('/').next().unwrap_or("");
    let (hash, ext) = file.split_once('.').unwrap_or((file, ""));
    if key.starts_with("o/") {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM media WHERE sha256 = $1 AND ext = $2)")
            .bind(hash)
            .bind(ext)
            .fetch_one(db)
            .await
    } else {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM media
                             WHERE derivatives @> jsonb_build_array(jsonb_build_object('key', $1::text)))",
        )
        .bind(key)
        .fetch_one(db)
        .await
    }
}

async fn file(
    State(state): State<crate::AppState>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Some(spec) = key.strip_prefix("placeholder/") {
        return placeholder(spec).unwrap_or_else(|| StatusCode::NOT_FOUND.into_response());
    }
    if !keys::valid(&key) {
        return StatusCode::NOT_FOUND.into_response();
    }
    #[cfg(not(feature = "manage"))]
    match referenced(&state.db, &key).await {
        Ok(true) => {}
        Ok(false) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => {
            tracing::error!(error = %e, key, "media: lookup failed");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    }
    #[cfg(feature = "manage")]
    let _ = &state;
    let ext = key.rsplit_once('.').map_or("", |(_, e)| e);
    let (mime, attachment) = match sniff::for_ext(ext) {
        Some(t) => (t.mime, matches!(t.ext, "docx" | "xlsx" | "pptx")),
        None if matches!(ext, "avif" | "webp" | "jpg" | "png") => (mime_of(ext), false),
        None => return StatusCode::NOT_FOUND.into_response(),
    };
    let bytes = match super::store().get(&key).await {
        Ok(Some(b)) => b,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => {
            tracing::error!(error = %e, key, "media store read failed");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    };
    let mut h = HeaderMap::new();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(CACHE));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    // Nothing served from here may run script, even if a browser is talked into rendering it.
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; img-src 'self' data:; media-src 'self'; style-src 'unsafe-inline'",
        ),
    );
    if attachment {
        h.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment"),
        );
    }
    if let Some(r) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        let len = bytes.len();
        return match parse_range(r, len) {
            Some((a, b)) => {
                if let Ok(v) = HeaderValue::from_str(&format!("bytes {a}-{b}/{len}")) {
                    h.insert(header::CONTENT_RANGE, v);
                }
                (StatusCode::PARTIAL_CONTENT, h, bytes.slice(a..=b)).into_response()
            }
            None => {
                if let Ok(v) = HeaderValue::from_str(&format!("bytes */{len}")) {
                    h.insert(header::CONTENT_RANGE, v);
                }
                (StatusCode::RANGE_NOT_SATISFIABLE, h).into_response()
            }
        };
    }
    (h, bytes).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-9", 100), Some((0, 9)));
        assert_eq!(parse_range("bytes=90-", 100), Some((90, 99)));
        assert_eq!(parse_range("bytes=-10", 100), Some((90, 99)));
        assert_eq!(parse_range("bytes=50-500", 100), Some((50, 99)));
        assert_eq!(parse_range("bytes=100-", 100), None);
        assert_eq!(parse_range("bytes=0-1,4-5", 100), None);
        assert_eq!(parse_range("items=0-1", 100), None);
    }

    #[test]
    fn placeholders_have_the_shape() {
        assert!(placeholder("3x2.svg").is_some());
        assert!(placeholder("0x2.svg").is_none());
        assert!(placeholder("3x2.png").is_none());
    }
}
