//! Public themes: how a page looks to visitors.
//!
//! A theme is a page template plus one stylesheet, both compiled in:
//!
//! | Part | Default theme |
//! |---|---|
//! | Page template (the frame around every page) | `templates/theme/default/page.html` |
//! | Stylesheet, served at `/_theme/<name>.<hash>.css` | `src/theme/default/theme.css` |
//! | Section markup (`.text`, `.steps`, `.image`, …) | `content::render::render_section` |
//!
//! To make another theme, copy `templates/theme/default/` and `src/theme/default/`, add an
//! entry to [`THEMES`] and a template struct like [`DefaultPage`]. The template gets
//! [`PageParts`] (the page's own content, already rendered) and a [`FrameView`] (menus, text and
//! listings from the page frame, S13).
//!
//! **Rendered pages.** Every stored page records `theme:<fingerprint>`, a hash of the theme's
//! template, its stylesheet and the build's git sha. At start-up [`forget_stale_pages`] drops
//! the pages built with another; they are rebuilt on their next request.
//!
//! **No script.** Public pages load no JavaScript: navigation is plain links, the section menu
//! (a top-level link's children) is shown on the pages under it.

pub mod api;
pub mod frame;
pub mod ops;

use crate::content::error::{Problem, Result};
use crate::content::html::escape;
use crate::content::render::Purge;
use crate::manifest::{Kind, Route, Routes};
use crate::menus::{Nav, NavLink};
use crate::timing;
use axum::extract::Path;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use sqlx::PgConnection;
use std::collections::BTreeSet;
use std::sync::LazyLock;
use uuid::Uuid;

pub use frame::{BlockView, FrameView};

tokio::task_local! {
    /// Which page of its listings a page is drawn at (`?page=N`); 1 when not set.
    pub static LISTING_PAGE: u32;
}

/// The page of listings being drawn.
pub fn listing_page() -> u32 {
    LISTING_PAGE.try_with(|p| *p).unwrap_or(1)
}

/// A compiled-in theme.
pub struct Theme {
    pub name: &'static str,
    pub css: &'static str,
    template_source: &'static str,
}

pub const THEMES: &[Theme] = &[Theme {
    name: "default",
    css: include_str!("default/theme.css"),
    template_source: include_str!("../../templates/theme/default/page.html"),
}];

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}

struct Built {
    css_path: String,
    fingerprint: String,
}

static DEFAULT: LazyLock<Built> = LazyLock::new(|| {
    let t = &THEMES[0];
    let css_hash = format!("{:012x}", fnv1a(t.css.as_bytes()) & 0xffff_ffff_ffff);
    // The build too: section markup lives in Rust (`content::render`), so a new build may
    // draw pages differently even with the same template.
    let mut both = t.css.as_bytes().to_vec();
    both.extend_from_slice(t.template_source.as_bytes());
    both.extend_from_slice(env!("BASELINE_GIT_SHA").as_bytes());
    Built {
        css_path: format!("/_theme/{}.{css_hash}.css", t.name),
        fingerprint: format!("{:016x}", fnv1a(&both)),
    }
});

/// The stylesheet's address (content-hashed, cached for a year).
pub fn css_href() -> &'static str {
    &DEFAULT.css_path
}

/// The dependency key every page built with the current theme carries.
pub fn fingerprint_key() -> String {
    format!("theme:{}", DEFAULT.fingerprint)
}

/// Drops stored pages built with another version of the theme. Run once at start-up.
pub async fn forget_stale_pages(db: &sqlx::PgPool) -> anyhow::Result<()> {
    let n = sqlx::query("DELETE FROM rendered_page WHERE NOT (dependencies @> ARRAY[$1]::text[])")
        .bind(fingerprint_key())
        .execute(db)
        .await?
        .rows_affected();
    if n > 0 {
        tracing::info!(pages = n, "theme: dropped pages built with an older theme");
    }
    Ok(())
}

/// The stylesheet and the site-building JSON APIs (taxonomies, menus, listings, page frames).
pub fn site_building_routes(r: Routes) -> Routes {
    let r = crate::taxonomy::api::routes(r);
    let r = crate::menus::api::routes(r);
    let r = crate::listings::api::routes(r);
    let r = api::routes(r);
    routes(r)
}

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/_theme/{file}",
            params: &[("file", "default.css")],
            kind: Kind::Asset,
            ..Route::GET
        },
        get(stylesheet),
    )
}

/// `/_theme/default.<hash>.css` is cached for a year; `/_theme/default.css` answers too,
/// uncached.
async fn stylesheet(Path(file): Path<String>) -> Response {
    let hashed = css_href().trim_start_matches("/_theme/");
    let cache = if file == hashed {
        "public, max-age=31536000, immutable"
    } else if file == "default.css" {
        "no-cache"
    } else {
        return StatusCode::NOT_FOUND.into_response();
    };
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, cache),
        ],
        THEMES[0].css,
    )
        .into_response()
}

// ---------------------------------------------------------------------------------------------
// Pages

/// What the content layer hands the theme for one page.
pub struct PageParts<'a> {
    pub site_id: Uuid,
    pub site_name: &'a str,
    /// `https://example.org`, for the canonical link.
    pub origin: &'a str,
    pub lang: &'a str,
    pub type_name: &'a str,
    pub title: &'a str,
    /// Plain text, for `<meta name="description">`.
    pub description: &'a str,
    pub path: &'a str,
    /// The page's sections, already rendered.
    pub body: &'a str,
}

pub struct Crumb {
    pub label: String,
    pub href: String,
}

/// The section menu: a top-level link and the links under it, on the pages it covers.
pub struct SectionNav {
    pub label: String,
    pub href: String,
    pub current: bool,
    pub links: Vec<NavLink>,
}

#[derive(askama::Template)]
#[template(path = "theme/default/page.html")]
pub struct DefaultPage<'a> {
    pub lang: &'a str,
    pub site_name: &'a str,
    pub title: &'a str,
    pub description: &'a str,
    pub canonical: String,
    pub css: &'a str,
    pub body: &'a str,
    pub home: bool,
    pub frame: &'a FrameView,
    pub crumbs: Vec<Crumb>,
    pub section: Option<SectionNav>,
}

/// Breadcrumbs from the main menu: Home, the link above this page, this page.
fn crumbs(nav: Option<&Nav>, path: &str, title: &str) -> Vec<Crumb> {
    if path == "/" {
        return Vec::new();
    }
    let mut out = vec![Crumb {
        label: "Home".into(),
        href: "/".into(),
    }];
    if let Some(nav) = nav {
        for top in &nav.links {
            if top.current {
                break;
            }
            if top.children.iter().any(|c| c.current) {
                out.push(Crumb {
                    label: top.label.clone(),
                    href: top.href.clone(),
                });
                break;
            }
        }
    }
    out.push(Crumb {
        label: title.to_owned(),
        href: String::new(),
    });
    out
}

fn section_nav(nav: Option<&Nav>) -> Option<SectionNav> {
    let top = nav?
        .links
        .iter()
        .find(|l| l.active && !l.children.is_empty())?;
    Some(SectionNav {
        label: top.label.clone(),
        href: top.href.clone(),
        current: top.current,
        links: top.children.clone(),
    })
}

/// Draws a page: the frame around it from S13, breadcrumbs, the section menu. Records what the
/// frame was built from in `deps`.
pub async fn render_page(
    conn: &mut PgConnection,
    parts: &PageParts<'_>,
    deps: &mut BTreeSet<String>,
) -> Result<String> {
    let frame = frame::view(conn, parts.site_id, parts.type_name, parts.path, deps).await?;
    deps.insert(fingerprint_key());
    draw(parts, &frame)
}

/// Draws a page with a frame already loaded (or an empty one).
pub fn draw(parts: &PageParts<'_>, frame: &FrameView) -> Result<String> {
    let nav = frame.main_nav();
    let page = DefaultPage {
        lang: parts.lang,
        site_name: parts.site_name,
        title: parts.title,
        description: parts.description,
        canonical: match listing_page() {
            1 => format!("{}{}", parts.origin.trim_end_matches('/'), parts.path),
            n => format!(
                "{}{}?page={n}",
                parts.origin.trim_end_matches('/'),
                parts.path
            ),
        },
        css: css_href(),
        body: parts.body,
        home: parts.path == "/",
        frame,
        crumbs: crumbs(nav, parts.path, parts.title),
        section: section_nav(nav),
    };
    timing::render(&page).map_err(|e| {
        tracing::error!(error = %e, "theme: page template failed");
        Problem::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "render",
            "The page could not be rendered",
        )
    })
}

/// A short plain-text description: the summary, else the start of the page's text.
pub fn description(summary_text: &str, body_html: &str, title: &str) -> String {
    let squash = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let s = squash(summary_text);
    if !s.is_empty() {
        return s;
    }
    // The first paragraph of the body.
    if let Some(start) = body_html.find("<p>") {
        let rest = &body_html[start + 3..];
        if let Some(end) = rest.find("</p>") {
            let text = strip_tags(&rest[..end]);
            let text = squash(&text);
            if text.chars().count() > 20 {
                let cut: String = text.chars().take(155).collect();
                return if text.chars().count() > 155 {
                    format!("{}…", cut.trim_end())
                } else {
                    cut
                };
            }
        }
    }
    title.to_owned()
}

fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

// ---------------------------------------------------------------------------------------------
// Section and field pieces the theme owns

/// The Image section: the picture with its description, and the caption.
pub async fn image_html(
    conn: &mut PgConnection,
    media: &str,
    caption: &str,
    deps: &mut BTreeSet<String>,
) -> Result<String> {
    let pic = match Uuid::parse_str(media.trim()) {
        Ok(id) => {
            picture(
                conn,
                id,
                "(min-width: 48rem) 44rem, calc(100vw - 2rem)",
                deps,
            )
            .await?
        }
        Err(_) => String::new(),
    };
    if pic.is_empty() && caption.is_empty() {
        return Ok(String::new());
    }
    let cap = if caption.is_empty() {
        String::new()
    } else {
        format!("<figcaption>{}</figcaption>", escape(caption))
    };
    Ok(format!(
        "<figure class=\"image\" data-media-id=\"{}\">{pic}{cap}</figure>\n",
        escape(media.trim())
    ))
}

/// `<picture>` for one image from the library, recording `media:<uuid>`. Empty when it is not
/// there or not an image.
pub async fn picture(
    conn: &mut PgConnection,
    id: Uuid,
    sizes: &str,
    deps: &mut BTreeSet<String>,
) -> Result<String> {
    deps.insert(format!("media:{id}"));
    let sql = format!("SELECT {} FROM media WHERE id = $1", crate::media::COLUMNS);
    let m: Option<crate::media::Media> =
        timing::db(sqlx::query_as(&sql).bind(id).fetch_optional(conn)).await?;
    Ok(match m {
        Some(m) if m.is_image() => {
            crate::media::html::picture(&m, &crate::media::html::Pic::new(sizes))
        }
        _ => String::new(),
    })
}

/// A term reference's value: the term's name, recording `term:<uuid>`.
pub async fn term_html(
    conn: &mut PgConnection,
    id: &str,
    deps: &mut BTreeSet<String>,
) -> Result<String> {
    let Ok(id) = Uuid::parse_str(id.trim()) else {
        return Ok(String::new());
    };
    deps.insert(format!("term:{id}"));
    let names = crate::taxonomy::names(conn, &[id]).await?;
    Ok(names.get(&id).map(|n| escape(n)).unwrap_or_default())
}

// ---------------------------------------------------------------------------------------------
// Invalidation hooks

/// After an item changes in a way visitors can see: menus linking to it, if its address or
/// visibility changed.
pub async fn item_changed(conn: &mut PgConnection, site: Uuid, item: Uuid) -> Result<Purge> {
    crate::menus::item_changed(conn, site, item).await
}

/// After a file changes (new alt text, a new file, its derivatives made, deleted): rebuild the
/// pages that show it and tell the edge.
pub async fn media_changed(db: &sqlx::PgPool, id: Uuid) -> Result<()> {
    let mut c = db.acquire().await?;
    crate::content::render::invalidate(&mut c, None, &[format!("media:{id}")])
        .await?
        .send();
    Ok(())
}

/// The site the admin and API work on (one per install for now).
pub async fn site_id(conn: &mut PgConnection) -> Result<Uuid> {
    crate::content::items::current_site(conn).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptions_fall_back() {
        assert_eq!(description("  A  summary ", "", "T"), "A summary");
        assert_eq!(
            description(
                "",
                "<h2>x</h2><p>The first paragraph is long enough &amp; real.</p>",
                "T"
            ),
            "The first paragraph is long enough & real."
        );
        assert_eq!(description("", "<p>Short</p>", "Title"), "Title");
    }

    #[test]
    fn css_is_hashed_and_small() {
        assert!(css_href().starts_with("/_theme/default."));
        assert!(css_href().ends_with(".css"));
        assert!(
            THEMES[0].css.len() < 8 * 1024,
            "the default theme's CSS should stay tiny"
        );
    }
}
