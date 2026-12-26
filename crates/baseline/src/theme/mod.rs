//! Public themes: how a page looks to visitors.
//!
//! The default theme is raw HTML: semantic markup with no stylesheet of its own and no script.
//! The class names are hooks for a site's own stylesheet ([`stylesheet`]): a site that has one
//! gets it linked in the `<head>` of every page; a site without one gets plain pages, in the
//! browser's own look. docs/theme.md lists the class names.
//!
//! | Part | Default theme |
//! |---|---|
//! | Page template (the frame around every page) | `templates/theme/default/page.html` |
//! | Section markup (`.text`, `.steps`, `.image`, …) | `content::render::render_section` |
//! | The site's own stylesheet and fonts | [`stylesheet`]: kept, checked, served and linked |
//!
//! To make another theme, copy `templates/theme/default/`, add an entry to [`THEMES`] and a
//! template struct like [`DefaultPage`]. The template gets
//! [`PageParts`] (the page's own content, already rendered) and a [`FrameView`] (menus, text and
//! listings from the page frame, S13).
//!
//! **Rendered pages.** Every stored page records `theme:<fingerprint>`, a hash of the theme's
//! template and the build's git sha. At start-up [`forget_stale_pages`] drops
//! the pages built with another; they are rebuilt on their next request. Every stored page
//! also records [`stylesheet::KEY`]: setting, replacing or removing a site's stylesheet drops
//! that site's pages the same way. The page for an address with nothing at it is drawn by the
//! same template ([`PageParts::not_found`]) and kept once per site and language
//! (`content::render`), under the same rules.
//!
//! **No script.** Public pages load no JavaScript: navigation is plain links, the section menu
//! (a top-level link's children) is shown on the pages under it.

pub mod alert;
#[cfg(feature = "manage")]
pub mod api;
pub mod frame;
#[cfg(feature = "manage")]
pub mod ops;
#[cfg(test)]
pub(crate) mod phone_menu_tests;
pub mod popular;
pub mod posted;
pub mod search_box;
pub mod stylesheet;
pub mod words;

use crate::content::error::{Problem, Result};
use crate::content::html::escape;
use crate::content::render::Purge;
use crate::manifest::Routes;
use crate::menus::{Nav, NavLink};
use crate::timing;
use axum::http::StatusCode;
use sqlx::PgConnection;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::LazyLock;
use uuid::Uuid;

pub use frame::{BlockView, FrameView};

tokio::task_local! {
    /// Which page of its listings a page is drawn at (`?page=N`); 1 when not set.
    pub static LISTING_PAGE: u32;
}

tokio::task_local! {
    /// The content item whose page is being drawn (related-content listings use its terms).
    pub static CURRENT_ITEM: Uuid;
}

tokio::task_local! {
    /// While a page is drawn: `Some(home)` from when its sections are reached until its first
    /// image section has drawn a picture. That picture loads at once rather than lazily (it is
    /// likely in view as the page opens), and on the home page it is the hero, drawn the full
    /// width of the window (`sizes="100vw"`). Every later picture stays lazy, and so does every
    /// picture drawn outside a page (a section checked or previewed on its own).
    pub static FIRST_PICTURE: Cell<Option<bool>>;
}

/// The next image section drawn is the page's first ([`FIRST_PICTURE`]).
pub fn first_picture_next(home: bool) {
    let _ = FIRST_PICTURE.try_with(|c| c.set(Some(home)));
}

/// The page's first picture is drawn, or its sections are: no other picture takes its place.
pub fn first_picture_done() {
    let _ = FIRST_PICTURE.try_with(|c| c.set(None));
}

/// The language a public page is drawn in (T02): its menus' titles, its addresses and the
/// theme's own words follow it.
#[derive(Clone, Debug)]
pub struct PageLangCtx {
    /// The page's language (`<html lang>`).
    pub lang: String,
    /// Languages to take menu titles from, in order (the page's, then its fallbacks; never the
    /// default, whose titles are the links' own labels).
    pub chain: Vec<String>,
    /// The site's default language.
    pub default: String,
    /// The address prefix of the page (`es` for `/es/about`); `None` for a default address.
    pub prefix: Option<crate::content::languages::Language>,
}

impl PageLangCtx {
    /// For what a site draws at an address of its own, not a page's (its search page), and in
    /// parts (its API): all in its default language, `code`.
    pub fn site(code: &str) -> std::sync::Arc<PageLangCtx> {
        std::sync::Arc::new(PageLangCtx {
            lang: code.to_owned(),
            chain: Vec::new(),
            default: code.to_owned(),
            prefix: None,
        })
    }

    /// A site address as this page links to it: `/services` → `/es/services`.
    pub fn localize(&self, path: &str) -> String {
        match &self.prefix {
            Some(l) => crate::content::languages::localized_path(l, path),
            None => path.to_owned(),
        }
    }
}

tokio::task_local! {
    /// The page's language while a public page is drawn.
    pub static PAGE_LANG: std::sync::Arc<PageLangCtx>;
}

/// The language of the public page being drawn, if one is.
pub fn page_lang() -> Option<std::sync::Arc<PageLangCtx>> {
    PAGE_LANG.try_with(|p| p.clone()).ok()
}

/// The content item whose page is being drawn, if any.
pub fn current_item() -> Option<Uuid> {
    CURRENT_ITEM.try_with(|p| *p).ok()
}

/// The page of listings being drawn.
pub fn listing_page() -> u32 {
    LISTING_PAGE.try_with(|p| *p).unwrap_or(1)
}

/// A compiled-in theme.
pub struct Theme {
    pub name: &'static str,
    template_source: &'static str,
    /// Draws plain HTML with no stylesheet of its own: links and buttons keep the browser's
    /// sizes (see [`browser_sized_targets`]).
    pub raw_html: bool,
}

pub const THEMES: &[Theme] = &[Theme {
    name: "default",
    template_source: include_str!("../../templates/theme/default/page.html"),
    raw_html: true,
}];

/// Whether a visitor page's links and buttons have the size the browser gives them: it is
/// drawn by a raw-HTML theme and carries no CSS at all (no stylesheet link, no `<style>`, no
/// `style` attribute). WCAG 2.2 SC 2.5.8 (Target Size, Minimum) exempts such targets ("User
/// agent control"), so the accessibility scan leaves axe's target-size rule out for them
/// ([`scan_exemptions`]). This is the one place that decides it: a site with its own
/// stylesheet ([`stylesheet`]) has it linked on every page, so the rule applies to its pages
/// again.
pub fn browser_sized_targets(html: &str) -> bool {
    THEMES[0].raw_html && !carries_css(html)
}

fn carries_css(html: &str) -> bool {
    let h = html.to_ascii_lowercase();
    h.contains("<style")
        || h.contains(" style=")
        || h.contains("rel=\"stylesheet\"")
        || h.contains("rel='stylesheet'")
        || h.contains("rel=stylesheet")
}

/// The axe-core rules the accessibility scan leaves out for this visitor page.
pub fn scan_exemptions(html: &str) -> &'static [&'static str] {
    if browser_sized_targets(html) {
        &["target-size"]
    } else {
        &[]
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}

static FINGERPRINT: LazyLock<String> = LazyLock::new(|| {
    // The build too: section markup lives in Rust (`content::render`), so a new build may
    // draw pages differently even with the same template.
    let mut both = THEMES[0].template_source.as_bytes().to_vec();
    both.extend_from_slice(env!("BASELINE_GIT_SHA").as_bytes());
    format!("{:016x}", fnv1a(&both))
});

/// The dependency key every page built with the current theme carries.
pub fn fingerprint_key() -> String {
    format!("theme:{}", *FINGERPRINT)
}

/// Drops stored pages built with another version of the theme, not-found pages
/// (`content::render`) drawn with one, and every kept calendar file (`content::ics`): a release
/// that has none may have published in between. Run once at start-up.
pub async fn forget_stale_pages(db: &sqlx::PgPool) -> anyhow::Result<()> {
    let n = sqlx::query("DELETE FROM rendered_page WHERE NOT (dependencies @> ARRAY[$1]::text[])")
        .bind(fingerprint_key())
        .execute(db)
        .await?
        .rows_affected();
    sqlx::query("DELETE FROM not_found_page WHERE NOT (dependencies @> ARRAY[$1]::text[])")
        .bind(fingerprint_key())
        .execute(db)
        .await?;
    sqlx::query("DELETE FROM calendar_file").execute(db).await?;
    if n > 0 {
        tracing::info!(pages = n, "theme: dropped pages built with an older theme");
    }
    Ok(())
}

#[cfg(feature = "manage")]
/// The site-building JSON APIs (taxonomies, menus, listings, page frames).
pub fn site_building_routes(r: Routes) -> Routes {
    let r = crate::taxonomy::api::routes(r);
    let r = crate::menus::api::routes(r);
    let r = crate::listings::api::routes(r);
    let r = alert::routes(r);
    let r = stylesheet::routes(r);
    let r = crate::auth::templates::routes(r);
    api::routes(r)
}

// ---------------------------------------------------------------------------------------------
// Pages

/// [`PageParts::type_name`] of the page for an address with nothing at it (`content::render`).
/// Not a content type's name (those have no hyphen), so it is drawn in the default frame.
pub const NOT_FOUND_TYPE: &str = "not-found";
/// [`PageParts::type_name`] of the search page (`search::terms`): the default frame, unless a
/// site makes a content type of that name.
pub const SEARCH_TYPE: &str = "search";

/// A type's name as a class name: lower case, anything but letters and digits a hyphen
/// (`job_posting` → `job-posting`). `<body>` carries `type-<it>`, and a listing of one type
/// `listing-<it>` (`listings::section_class`).
pub fn class_of(type_name: &str) -> String {
    type_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

/// The `<body>` classes, hooks for a site's own stylesheet: `home` on the home page, and
/// `type-<type>` on every page ([`class_of`]: `type-news`, `type-job-posting`, `type-search`,
/// `type-not-found`).
fn body_class(home: bool, type_name: &str) -> String {
    let t = class_of(type_name);
    if home {
        format!("home type-{t}")
    } else {
        format!("type-{t}")
    }
}

/// What the content layer hands the theme for one page.
pub struct PageParts<'a> {
    pub site_id: Uuid,
    pub site_name: &'a str,
    /// `https://example.org`, for the canonical link.
    pub origin: &'a str,
    pub lang: &'a str,
    /// The content type's machine name: it picks the page frame (the one that names the type,
    /// else the default) and gives `<body>` its `type-…` class. [`SEARCH_TYPE`] for the search
    /// page, [`NOT_FOUND_TYPE`] for the not-found page; a form on a page of its own is a page.
    pub type_name: &'a str,
    pub title: &'a str,
    /// Plain text, for `<meta name="description">`.
    pub description: &'a str,
    pub path: &'a str,
    /// The page's sections, already rendered.
    pub body: &'a str,
    /// C10 "Title for search": the whole `<title>` when set.
    pub search_title: &'a str,
    /// C10 sharing image (a media id); the site's default (T01) when `None`.
    pub share_image: Option<Uuid>,
    /// Languages (T02, C13): `None` for a site in one language.
    pub i18n: Option<PageLang<'a>>,
    /// The page for an address with nothing at it: no canonical address and no breadcrumbs,
    /// `noindex` for search engines, and (drawn at no address, `path` empty) nothing in its
    /// menus marked as the current page.
    pub not_found: bool,
}

/// One language a page is in: an `hreflang` link and a line in the language switcher.
#[derive(Clone, Debug)]
pub struct Alternate {
    pub code: String,
    /// In the language itself: "Español".
    pub name: String,
    /// Absolute, for `<link rel="alternate">`.
    pub href: String,
    /// The address on this site, for the switcher.
    pub path: String,
    /// The language of the page being drawn.
    pub current: bool,
}

/// How a page sits among the site's languages.
pub struct PageLang<'a> {
    /// The languages this page is in, the default first (empty or one: no switcher).
    pub alternates: &'a [Alternate],
    /// The frame's language (menus, breadcrumbs, footer) when it is not the page's.
    pub frame_lang: Option<&'a str>,
    /// "Not available in Spanish yet": (words, their language).
    pub notice: Option<(&'a str, &'a str)>,
    /// The page's own address (`/es/about`); `PageParts::path` stays the original's, so menus
    /// still find the current page.
    pub public_path: &'a str,
}

/// The picture shown when a page is shared (`og:image`), with an absolute address.
pub struct ShareImage {
    pub url: String,
    pub width: u32,
    pub height: u32,
    pub alt: String,
}

pub struct Crumb {
    pub label: String,
    pub href: String,
    /// The label's language when it is not the page's.
    pub lang: String,
}

/// The section menu: a top-level link and the links under it, on the pages it covers.
pub struct SectionNav {
    pub label: String,
    pub lang: String,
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
    /// The `<title>`: the title for search, else "Title | Site", the site's name on home.
    pub head_title: String,
    pub description: &'a str,
    /// Empty for the not-found page: no canonical link, no `og:url`.
    pub canonical: String,
    /// `<meta name="robots" content="noindex">`: the not-found page, and a month of a calendar
    /// out of the reach of its links.
    pub noindex: bool,
    pub share: Option<ShareImage>,
    pub alert: Option<alert::AlertView>,
    pub body: &'a str,
    pub home: bool,
    /// `<body class>`: see [`body_class`].
    pub body_class: String,
    pub frame: &'a FrameView,
    pub crumbs: Vec<Crumb>,
    pub section: Option<SectionNav>,
    /// The theme's own words in the page's language, and ` lang="en"` when they are not.
    pub w: &'static words::Words,
    pub w_lang: String,
    /// `hreflang` links and the language switcher (two or more, else empty).
    pub alternates: &'a [Alternate],
    /// The frame's language when it is not the page's: `lang` on the header, menus and footer.
    pub frame_lang: &'a str,
    /// "Not available in Spanish yet", and the words' language.
    pub notice: Option<(&'a str, &'a str)>,
}

/// Breadcrumbs from the main menu: Home, the link above this page, this page. For a page that is
/// not in the menu the links above it are the nearest one by address and, when that sits under
/// another link, that one first (`menus::NavLink::above`).
fn crumbs(nav: Option<&Nav>, path: &str, title: &str) -> Vec<Crumb> {
    if path == "/" {
        return Vec::new();
    }
    let (w, _) = words::current();
    let home = page_lang().map_or("/".to_owned(), |p| p.localize("/"));
    let mut out = vec![Crumb {
        label: w.home.into(),
        href: home,
        lang: String::new(),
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
                    lang: top.lang.clone(),
                });
                break;
            }
            if top.above {
                let link = |l: &NavLink| Crumb {
                    label: l.label.clone(),
                    href: l.href.clone(),
                    lang: l.lang.clone(),
                };
                out.push(link(top));
                out.extend(top.children.iter().find(|c| c.above).map(link));
                break;
            }
        }
    }
    out.push(Crumb {
        label: title.to_owned(),
        href: String::new(),
        lang: String::new(),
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
        lang: top.lang.clone(),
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
    let alert = alert::for_page(conn, parts.site_id, deps).await?;
    let share = share_image(conn, parts, deps).await?;
    deps.insert(fingerprint_key());
    draw(parts, &frame, alert, share)
}

/// The dependency key of pages that show the site's default sharing image (T01).
pub const SITE_SHARE_KEY: &str = "share:site";

/// The page's own sharing image, else the site's default; recording what it came from.
async fn share_image(
    conn: &mut PgConnection,
    parts: &PageParts<'_>,
    deps: &mut BTreeSet<String>,
) -> Result<Option<ShareImage>> {
    let id = match parts.share_image {
        Some(id) => Some(id),
        None => {
            deps.insert(SITE_SHARE_KEY.to_owned());
            crate::settings::store::get::<crate::settings::store::Basics>(&mut *conn)
                .await
                .share_image
        }
    };
    let Some(id) = id else { return Ok(None) };
    deps.insert(format!("media:{id}"));
    let sql = format!(
        "SELECT {} FROM media WHERE id = $1 AND site_id = $2",
        crate::media::COLUMNS
    );
    let m: Option<crate::media::Media> = timing::db(
        sqlx::query_as(&sql)
            .bind(id)
            .bind(parts.site_id)
            .fetch_optional(&mut *conn),
    )
    .await?;
    Ok(m.filter(|m| m.is_image()).and_then(|m| {
        let (path, width, height) = crate::media::html::share(&m)?;
        Some(ShareImage {
            url: if path.starts_with('/') {
                format!("{}{path}", parts.origin.trim_end_matches('/'))
            } else {
                path
            },
            width,
            height,
            alt: crate::media::html::alt(&m).to_owned(),
        })
    }))
}

/// Draws a page with a frame already loaded (or an empty one).
pub fn draw(
    parts: &PageParts<'_>,
    frame: &FrameView,
    alert: Option<alert::AlertView>,
    share: Option<ShareImage>,
) -> Result<String> {
    let nav = frame.main_nav();
    let home = parts.path == "/";
    let public_path = parts.i18n.as_ref().map_or(parts.path, |l| l.public_path);
    let alternates: &[Alternate] = match parts.i18n.as_ref() {
        Some(l) if l.alternates.len() > 1 => l.alternates,
        _ => &[],
    };
    let (w, _) = words::current();
    let month = crate::listings::other_month();
    let page = DefaultPage {
        w,
        w_lang: w.attr(parts.lang),
        alternates,
        frame_lang: parts.i18n.as_ref().and_then(|l| l.frame_lang).unwrap_or(""),
        notice: parts.i18n.as_ref().and_then(|l| l.notice),
        lang: parts.lang,
        site_name: parts.site_name,
        title: parts.title,
        head_title: if !parts.search_title.trim().is_empty() {
            parts.search_title.trim().to_owned()
        } else if home {
            parts.site_name.to_owned()
        } else {
            format!("{} | {}", parts.title, parts.site_name)
        },
        share,
        alert,
        description: parts.description,
        canonical: if parts.not_found {
            String::new()
        } else {
            // A later page of its lists, one kind of what they hold and another month of its
            // calendars are pages of their own.
            let mut query = Vec::new();
            if let Some(kind) = crate::listings::narrowed_to() {
                query.push(format!("type={kind}"));
            }
            if listing_page() > 1 {
                query.push(format!("page={}", listing_page()));
            }
            if let Some((m, _)) = month {
                query.push(format!("month={m}"));
            }
            format!(
                "{}{}{}{}",
                parts.origin.trim_end_matches('/'),
                public_path,
                if query.is_empty() { "" } else { "?" },
                query.join("&")
            )
        },
        // A calendar's months go on for ever: the ones no link leads to are not for search
        // engines.
        noindex: parts.not_found || month.is_some_and(|(_, far)| far),
        body: parts.body,
        home,
        body_class: body_class(home, parts.type_name),
        frame,
        crumbs: if parts.not_found {
            Vec::new()
        } else {
            crumbs(nav, parts.path, parts.title)
        },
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

/// The Image section: the picture with its description, and the caption. The section is for
/// pictures and its picker offers them first, but any file of the library can be chosen: one
/// that is not a picture is a link to it in the picture's place (`media::html::file_link`), so
/// visitors still get the file.
pub async fn image_html(
    conn: &mut PgConnection,
    media: &str,
    caption: &str,
    deps: &mut BTreeSet<String>,
) -> Result<String> {
    // The page's first picture, if this is it ([`FIRST_PICTURE`]): `Some(home)`.
    let first = FIRST_PICTURE.try_with(Cell::get).ok().flatten();
    let file = match Uuid::parse_str(media.trim()) {
        Ok(id) => library_file(conn, id, deps).await?,
        Err(_) => None,
    };
    let pic = match &file {
        Some(m) if m.is_image() => {
            let pic = crate::media::html::Pic::new(if first == Some(true) {
                // The home page's hero: the stylesheet draws it the full width of the window.
                "100vw"
            } else {
                "(min-width: 48rem) 44rem, calc(100vw - 2rem)"
            });
            // It loads at once (`fetchpriority="high"`) when it is the page's first.
            let html =
                crate::media::html::picture(m, &if first.is_some() { pic.eager() } else { pic });
            if first.is_some() {
                first_picture_done();
            }
            html
        }
        Some(m) => crate::media::html::file_link(m),
        None => String::new(),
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

/// One file of the site's library, recording `media:<uuid>` whether or not it is there: a page
/// that shows a file is drawn again when the file is renamed, replaced or deleted
/// (`media_changed`).
async fn library_file(
    conn: &mut PgConnection,
    id: Uuid,
    deps: &mut BTreeSet<String>,
) -> Result<Option<crate::media::Media>> {
    deps.insert(format!("media:{id}"));
    let sql = format!(
        "SELECT {} FROM media WHERE id = $1 AND site_id = COALESCE($2::uuid, site_only())",
        crate::media::COLUMNS
    );
    Ok(timing::db(
        sqlx::query_as(&sql)
            .bind(id)
            .bind(crate::sites::current())
            .fetch_optional(conn),
    )
    .await?)
}

/// What a file field shows for one file of the library ([`field_file`]).
pub enum FieldFile {
    /// An image: its `<picture>`, loading lazily.
    Picture(String),
    /// Any other file (a PDF, a spreadsheet, a recording): a link to it, `a.file`
    /// (`media::html::file_link`).
    Link(String),
}

/// One file as a file field shows it ("Image or file", or a reference to media), recording
/// `media:<uuid>`: a picture is drawn, any other file is a link to it by its name, with its
/// type and size. `None` when the file is not in the library (deleted, or another site's):
/// the page draws nothing for it.
pub async fn field_file(
    conn: &mut PgConnection,
    id: Uuid,
    sizes: &str,
    deps: &mut BTreeSet<String>,
) -> Result<Option<FieldFile>> {
    Ok(library_file(conn, id, deps).await?.map(|m| {
        if m.is_image() {
            FieldFile::Picture(crate::media::html::picture(
                &m,
                &crate::media::html::Pic::new(sizes),
            ))
        } else {
            FieldFile::Link(crate::media::html::file_link(&m))
        }
    }))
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

#[cfg(feature = "manage")]
/// After a file changes (new alt text, a new file, its derivatives made, deleted): rebuild the
/// pages that show it and tell the edge.
pub async fn media_changed(db: &sqlx::PgPool, id: Uuid) -> Result<()> {
    crate::admin::reports::cache::forget();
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
    fn the_body_names_the_home_page_and_the_type() {
        assert_eq!(body_class(true, "page"), "home type-page");
        assert_eq!(body_class(false, "news"), "type-news");
        assert_eq!(body_class(false, "job_posting"), "type-job-posting");
        assert_eq!(body_class(false, "hello.event"), "type-hello-event");
        assert_eq!(body_class(false, NOT_FOUND_TYPE), "type-not-found");
        assert_eq!(body_class(false, SEARCH_TYPE), "type-search");
    }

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
}
