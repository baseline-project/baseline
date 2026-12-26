//! A site's own stylesheet and fonts.
//!
//! The default theme is raw HTML (`super`). A site that wants its own look gives Baseline one
//! stylesheet and up to six fonts, and its public pages link them. So do the editor's canvas
//! and the preview, which draw the same page.
//!
//! - **Kept** in `site_stylesheet` and `site_stylesheet_font` (migration 1000), one bundle per
//!   site, in the database: wherever the server runs it has them, and a site's backup holds
//!   them with its other rows (`crate::backups`).
//! - **Served** at `/site-theme/<hash>/site.css` and `/site-theme/<hash>/fonts/<name>`, so
//!   `url("fonts/Name.woff2")` in the stylesheet finds its font. The hash is made from the
//!   stylesheet and every font: an address never changes what it holds, so it is cached for a
//!   year (`immutable`), and any change to the bundle makes new addresses. A file is found by
//!   its hash alone, on any host of the install, and the old addresses stop answering as soon
//!   as the bundle changes or is removed.
//! - **Checked** before it is kept ([`set`], [`css`]): sizes, woff2 by its first bytes, and a
//!   stylesheet that cannot make a browser fetch anything but the bundle itself.
//! - **Asks for a menu button** when a rule in it names the class `head-menus`
//!   ([`css::HEAD_MENUS`]): the header's menus then sit in a popover on phones
//!   (`super::frame`). Read when the bundle is set and kept with it (`phone_menu`), and once for
//!   one kept by an earlier build ([`read_kept`]).
//! - **Drawn** by the theme: [`super::frame::view`] reads the bundle's hash with the page
//!   frame (one query, as before) and the template links it. Every stored page carries
//!   [`KEY`]; setting, replacing or removing the bundle drops them all, and each is drawn
//!   again on its next request. Published pages are also due for a new accessibility scan
//!   (`crate::checks::axe`): what a browser found on them was found with the old look.
//!
//! | Method and path | Operation |
//! |---|---|
//! | `GET /api/v1/site-stylesheet` | `stylesheet.get`: the bundle, with the stylesheet's text |
//! | `PUT /api/v1/site-stylesheet` | `stylesheet.set`: set or change it |
//! | `DELETE /api/v1/site-stylesheet` | `stylesheet.remove` |
//!
//! All three need `settings.change`. The screen is Settings › Stylesheet
//! (`admin::settings::stylesheet`). See docs/theme.md.

pub mod css;
#[cfg(all(test, feature = "manage"))]
pub(crate) mod tests;

use crate::AppState;
use crate::content::error::{FieldError, Problem, Result};
use crate::content::render::{self, Purge};
use crate::content::{Actor, audit};
use crate::manifest::{Auth, Kind, Method, Route, Routes};
#[cfg(feature = "manage")]
use crate::mcp::registry::{Effect, Op, array, obj, string};
#[cfg(feature = "manage")]
use crate::taxonomy::api::write;
use crate::timing;
use axum::Json;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRequest, Path, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, put};
use base64::Engine;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use tower_http::compression::CompressionLayer;
use tower_http::compression::predicate::{DefaultPredicate, NotForContentType, Predicate};
use uuid::Uuid;

pub use crate::permissions::SETTINGS_CHANGE as PERMISSION;

/// The dependency key every stored page carries: the bundle may change any of them.
pub const KEY: &str = "stylesheet";

/// Where the files are served: `/site-theme/<hash>/site.css`.
pub const PREFIX: &str = "/site-theme/";
/// The stylesheet's file name in its bundle.
pub const CSS_FILE: &str = "site.css";
/// The JSON API's address.
pub const API_PATH: &str = "/api/v1/site-stylesheet";

/// The largest stylesheet, in bytes (512 KB).
pub const CSS_MAX: usize = 512_000;
/// The largest font, in bytes (400 KB).
pub const FONT_MAX: usize = 400_000;
/// The most fonts a bundle holds.
pub const FONTS_MAX: usize = 6;
/// A JSON body: the largest bundle in base64, and room for the rest.
pub const BODY_MAX: usize = (CSS_MAX + FONTS_MAX * FONT_MAX) / 3 * 4 + 256 * 1024;

const IMMUTABLE: &str = "public, max-age=31536000, immutable";

/// What a page's `<head>` links: the stylesheet, and the fonts to load early.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub href: String,
    pub preload: Vec<String>,
}

impl Link {
    pub fn new(hash: &str, preload: &[String]) -> Link {
        Link {
            href: css_url(hash),
            preload: preload.iter().map(|n| font_url(hash, n)).collect(),
        }
    }
}

/// `/site-theme/<hash>/site.css`
pub fn css_url(hash: &str) -> String {
    format!("{PREFIX}{hash}/{CSS_FILE}")
}

/// `/site-theme/<hash>/fonts/<name>`
pub fn font_url(hash: &str, name: &str) -> String {
    format!("{PREFIX}{hash}/fonts/{name}")
}

/// One font of a bundle, as the screens and the API show it.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Font {
    pub name: String,
    /// Bytes.
    pub size: i64,
    pub url: String,
    /// Marked in the stylesheet to load early.
    pub preload: bool,
}

/// A site's bundle, without its files' contents.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Bundle {
    pub hash: String,
    /// What pages link.
    pub url: String,
    /// The stylesheet's size in bytes.
    pub size: i64,
    pub fonts: Vec<Font>,
    pub updated_at: DateTime<Utc>,
    pub updated_by: Option<Uuid>,
}

impl Bundle {
    /// For the audit log: what it was, never what was in it.
    fn summary(&self) -> serde_json::Value {
        json!({
            "hash": self.hash,
            "size": self.size,
            "fonts": self.fonts.iter().map(|f| json!({"name": f.name, "size": f.size})).collect::<Vec<_>>(),
        })
    }
}

/// One font a caller sends.
#[derive(Clone, Debug)]
pub struct FontInput {
    pub name: String,
    /// The file. `None` keeps the font of this name the site has now.
    pub bytes: Option<Bytes>,
}

/// What a caller sends to set the bundle. What is left out stays as it is.
#[derive(Clone, Debug, Default)]
pub struct Input {
    /// The stylesheet, as UTF-8 text. `None` keeps the one the site has now.
    pub css: Option<Bytes>,
    /// Every font the site is to have. `None` keeps the ones it has now.
    pub fonts: Option<Vec<FontInput>>,
}

type MetaRow = (
    String,
    i64,
    Vec<String>,
    DateTime<Utc>,
    Option<Uuid>,
    sqlx::types::Json<Vec<(String, i64)>>,
);

fn bundle_of(row: MetaRow) -> Bundle {
    let (hash, size, preload, updated_at, updated_by, fonts) = row;
    Bundle {
        url: css_url(&hash),
        size,
        fonts: fonts
            .0
            .into_iter()
            .map(|(name, size)| Font {
                url: font_url(&hash, &name),
                preload: preload.contains(&name),
                name,
                size,
            })
            .collect(),
        hash,
        updated_at,
        updated_by,
    }
}

/// The site's bundle, if it has one.
pub async fn get(conn: &mut PgConnection, site: Uuid) -> Result<Option<Bundle>> {
    let row: Option<MetaRow> = timing::db(
        sqlx::query_as(
            "SELECT s.hash, octet_length(s.css)::bigint, s.preload, s.updated_at, s.updated_by,
                    COALESCE((SELECT json_agg(json_build_array(f.name, octet_length(f.bytes)) ORDER BY f.name)
                                FROM site_stylesheet_font f WHERE f.site_id = s.site_id), '[]'::json)
               FROM site_stylesheet s WHERE s.site_id = $1",
        )
        .bind(site)
        .fetch_optional(conn),
    )
    .await?;
    Ok(row.map(bundle_of))
}

/// The stylesheet's text, if the site has one.
pub async fn css_text(conn: &mut PgConnection, site: Uuid) -> Result<Option<String>> {
    Ok(timing::db(
        sqlx::query_scalar("SELECT css FROM site_stylesheet WHERE site_id = $1")
            .bind(site)
            .fetch_optional(conn),
    )
    .await?)
}

/// The bundle's name: the first half of a SHA-256 over the stylesheet and each font's name and
/// bytes (fonts in name order), each part with its length so no two bundles run together.
pub fn hash_of(css: &str, fonts: &[(String, Bytes)]) -> String {
    let mut h = Sha256::new();
    h.update(b"baseline site stylesheet 1\n");
    h.update((css.len() as u64).to_be_bytes());
    h.update(css.as_bytes());
    for (name, bytes) in fonts {
        h.update((name.len() as u64).to_be_bytes());
        h.update(name.as_bytes());
        h.update((bytes.len() as u64).to_be_bytes());
        h.update(bytes);
    }
    crate::media::store::hex(&h.finalize()[..16])
}

/// Reads the stylesheets kept before Baseline looked for a menu button in them (migration
/// 1202). Run with the migrations: a stylesheet without the rule keeps the header it was
/// written for.
pub async fn read_kept(db: &sqlx::PgPool) -> anyhow::Result<()> {
    let kept: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT site_id, css FROM site_stylesheet WHERE phone_menu IS NULL")
            .fetch_all(db)
            .await?;
    for (site, css) in kept {
        sqlx::query(
            "UPDATE site_stylesheet SET phone_menu = $2 WHERE site_id = $1 AND phone_menu IS NULL",
        )
        .bind(site)
        .bind(css::has_head_menus(&css))
        .execute(db)
        .await?;
    }
    Ok(())
}

fn hash_ok(hash: &str) -> bool {
    hash.len() == 32
        && hash
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn err(path: impl Into<String>, code: &'static str, message: impl Into<String>) -> FieldError {
    FieldError::new(path, code, message)
}

/// A size over its limit, as a message gives it: "600 KB", or "just over 512 KB" where the two
/// would read the same.
fn size_over(size: usize, max: usize) -> String {
    let (size, max) = (
        crate::media::human_size(size as i64),
        crate::media::human_size(max as i64),
    );
    if size == max {
        format!("just over {max}")
    } else {
        size
    }
}

/// The stylesheet's bytes as text: UTF-8, without a byte-order mark.
fn text_of(bytes: &[u8]) -> std::result::Result<String, FieldError> {
    let text = std::str::from_utf8(bytes).map_err(|_| {
        err(
            "css",
            "encoding",
            "The stylesheet is not UTF-8 text. Save it as UTF-8 and send it again.",
        )
    })?;
    if text.contains('\0') {
        return Err(err(
            "css",
            "encoding",
            "The stylesheet is not plain text: it has a byte that is zero in it.",
        ));
    }
    Ok(text.strip_prefix('\u{feff}').unwrap_or(text).to_owned())
}

/// What is kept now, with its files: what a change starts from. Locks the row, so two changes
/// at once cannot each keep half of the other's fonts.
async fn kept(
    conn: &mut PgConnection,
    site: Uuid,
) -> Result<Option<(String, Vec<(String, Bytes)>)>> {
    let css: Option<String> = timing::db(
        sqlx::query_scalar("SELECT css FROM site_stylesheet WHERE site_id = $1 FOR UPDATE")
            .bind(site)
            .fetch_optional(&mut *conn),
    )
    .await?;
    let Some(css) = css else { return Ok(None) };
    let fonts: Vec<(String, Vec<u8>)> = timing::db(
        sqlx::query_as(
            "SELECT name, bytes FROM site_stylesheet_font WHERE site_id = $1 ORDER BY name",
        )
        .bind(site)
        .fetch_all(&mut *conn),
    )
    .await?;
    Ok(Some((
        css,
        fonts
            .into_iter()
            .map(|(n, b)| (n, Bytes::from(b)))
            .collect(),
    )))
}

#[cfg(feature = "manage")]
/// Sets the site's bundle, or changes it: what `input` leaves out stays as it is. Refuses, and
/// says why, anything over the limits, a font that is not woff2, and a stylesheet that would
/// fetch something outside the bundle ([`css`]). Every stored page is dropped; each is drawn
/// again with the new bundle. Call it in a transaction, and send the purge once it commits.
pub async fn set(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    input: Input,
) -> Result<(Bundle, Purge)> {
    actor.require(PERMISSION)?;
    // Locked first: what "before" says is what this change replaces.
    let now = kept(conn, site).await?;
    let before = get(conn, site).await?;
    let mut errors = Vec::new();

    let css = match (&input.css, &now) {
        (Some(bytes), _) => match text_of(bytes) {
            Ok(text) => text,
            Err(e) => {
                errors.push(e);
                String::new()
            }
        },
        (None, Some((css, _))) => css.clone(),
        (None, None) => {
            errors.push(err(
                "css",
                "required",
                "Choose the stylesheet: a .css file.",
            ));
            String::new()
        }
    };
    if errors.is_empty() && css.trim().is_empty() {
        errors.push(err("css", "empty", "The stylesheet is empty."));
    } else if css.len() > CSS_MAX {
        errors.push(err(
            "css",
            "too_large",
            format!(
                "The stylesheet is {}. It can be {} at most.",
                size_over(css.len(), CSS_MAX),
                crate::media::human_size(CSS_MAX as i64)
            ),
        ));
    }

    // (name, bytes, whether the bytes are new).
    let mut fonts: Vec<(String, Bytes, bool)> = Vec::new();
    // Every font named, whether or not its file was accepted: what the stylesheet may name.
    let mut named: Vec<String> = Vec::new();
    match input.fonts {
        None => {
            for (name, bytes) in now.iter().flat_map(|(_, f)| f.iter()) {
                named.push(name.clone());
                fonts.push((name.clone(), bytes.clone(), false));
            }
        }
        Some(list) => {
            if list.len() > FONTS_MAX {
                errors.push(err(
                    "fonts",
                    "too_many",
                    format!(
                        "That is {} fonts. A site can have {FONTS_MAX} at most.",
                        list.len()
                    ),
                ));
            }
            for (i, f) in list.into_iter().enumerate() {
                let path = format!("fonts[{i}]");
                let name = f.name.trim().to_owned();
                if !css::font_name_ok(&name) {
                    errors.push(err(
                        path,
                        "name",
                        format!(
                            "\u{201c}{}\u{201d} cannot be a font's name. Use letters, numbers, hyphens, underscores and dots, ending in .woff2, like Name-Bold.woff2.",
                            name.chars().take(80).collect::<String>()
                        ),
                    ));
                    continue;
                }
                if named.contains(&name) {
                    errors.push(err(
                        path,
                        "duplicate",
                        format!("Two fonts are called {name}. Give each its own name."),
                    ));
                    continue;
                }
                named.push(name.clone());
                match f.bytes {
                    Some(bytes) if bytes.len() > FONT_MAX => errors.push(err(
                        path,
                        "too_large",
                        format!(
                            "{name} is {}. A font can be {} at most.",
                            size_over(bytes.len(), FONT_MAX),
                            crate::media::human_size(FONT_MAX as i64)
                        ),
                    )),
                    // woff2 files start with these four bytes.
                    Some(bytes) if !bytes.starts_with(b"wOF2") => errors.push(err(
                        path,
                        "not_woff2",
                        format!(
                            "{name} is not a woff2 font: it does not start the way woff2 files do. Save the font as woff2 and send it again."
                        ),
                    )),
                    Some(bytes) => fonts.push((name, bytes, true)),
                    None => match now
                        .iter()
                        .flat_map(|(_, f)| f.iter())
                        .find(|(n, _)| *n == name)
                    {
                        Some((_, bytes)) => fonts.push((name, bytes.clone(), false)),
                        None => errors.push(err(
                            path,
                            "missing",
                            format!(
                                "The site has no font called {name} to keep. Send the file."
                            ),
                        )),
                    },
                }
            }
        }
    }
    fonts.sort_by(|a, b| a.0.cmp(&b.0));

    // The stylesheet against the fonts named with it (a font whose file was refused above is
    // still one it may name: its own problem is listed once).
    let mut preload = Vec::new();
    let mut phone_menu = false;
    if !errors.iter().any(|e| e.path == "css") {
        match css::check(&css, &named) {
            Ok(found) => {
                preload = found.preload;
                phone_menu = found.head_menus;
            }
            Err(refused) => errors.extend(refused.into_iter().map(|r| {
                let message = r.to_string();
                err("css", r.code, message)
            })),
        }
    }
    Problem::from_errors(errors)?;

    let files: Vec<(String, Bytes)> = fonts
        .iter()
        .map(|(n, b, _)| (n.clone(), b.clone()))
        .collect();
    let hash = hash_of(&css, &files);
    if let Some(b) = &before
        && b.hash == hash
    {
        // The same files: nothing to change, nothing to draw again.
        return Ok((b.clone(), Purge::default()));
    }

    timing::db(
        sqlx::query(
            "INSERT INTO site_stylesheet (site_id, hash, css, preload, updated_by, phone_menu)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (site_id) DO UPDATE SET
                hash = excluded.hash, css = excluded.css, preload = excluded.preload,
                updated_by = excluded.updated_by, updated_at = now(),
                phone_menu = excluded.phone_menu",
        )
        .bind(site)
        .bind(&hash)
        .bind(&css)
        .bind(&preload)
        .bind(actor.id)
        .bind(phone_menu)
        .execute(&mut *conn),
    )
    .await?;
    let names: Vec<String> = fonts.iter().map(|(n, ..)| n.clone()).collect();
    timing::db(
        sqlx::query(
            "DELETE FROM site_stylesheet_font WHERE site_id = $1 AND NOT (name = ANY ($2))",
        )
        .bind(site)
        .bind(&names)
        .execute(&mut *conn),
    )
    .await?;
    for (name, bytes, new) in &fonts {
        if !new {
            continue;
        }
        timing::db(
            sqlx::query(
                "INSERT INTO site_stylesheet_font (site_id, name, bytes) VALUES ($1, $2, $3)
                 ON CONFLICT (site_id, name) DO UPDATE SET bytes = excluded.bytes",
            )
            .bind(site)
            .bind(name)
            .bind(bytes.as_ref())
            .execute(&mut *conn),
        )
        .await?;
    }
    let after = get(conn, site)
        .await?
        .ok_or_else(|| Problem::not_found("Stylesheet"))?;
    audit::record(
        conn,
        actor.id,
        if before.is_some() {
            "stylesheet.update"
        } else {
            "stylesheet.create"
        },
        "site_stylesheet",
        site,
        before.as_ref().map(Bundle::summary),
        Some(after.summary()),
    )
    .await?;
    let purge = changed(conn, site).await?;
    Ok((after, purge))
}

#[cfg(feature = "manage")]
/// Removes the site's bundle: pages go back to plain HTML, and its addresses stop answering.
pub async fn remove(conn: &mut PgConnection, site: Uuid, actor: &Actor) -> Result<Purge> {
    actor.require(PERMISSION)?;
    let Some(before) = get(conn, site).await? else {
        return Ok(Purge::default());
    };
    timing::db(
        sqlx::query("DELETE FROM site_stylesheet WHERE site_id = $1")
            .bind(site)
            .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "stylesheet.delete",
        "site_stylesheet",
        site,
        Some(before.summary()),
        None,
    )
    .await?;
    changed(conn, site).await
}

#[cfg(feature = "manage")]
/// Every page of the site looks different now: drop the stored ones, and have the published
/// ones scanned again.
async fn changed(conn: &mut PgConnection, site: Uuid) -> Result<Purge> {
    crate::checks::axe::look_changed(conn, site).await?;
    render::invalidate(conn, Some(site), &[KEY.to_owned()]).await
}

// ---------------------------------------------------------------------------------------------
// The files

/// No bundle has this name: the route check's sample.
const NO_BUNDLE: &str = "00000000000000000000000000000000";

#[cfg(feature = "manage")]
pub fn routes(r: Routes) -> Routes {
    const API: Route = Route {
        path: API_PATH,
        auth: Auth::Admin,
        kind: Kind::Json,
        ..Route::GET
    };
    file_routes(r)
        .add(API, axum::routing::get(api_get))
        .add(
            Route {
                auth: Auth::Admin,
                expect_status: 422,
                ..write(Method::Put, API_PATH, "{}")
            },
            put(api_set).layer(DefaultBodyLimit::max(BODY_MAX)),
        )
        .add(
            Route {
                auth: Auth::Admin,
                expect_status: 204,
                ..write(Method::Delete, API_PATH, "")
            },
            delete(api_remove),
        )
}

/// The bundle's files, which every public page links (the public edition mounts only these).
pub fn file_routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/site-theme/{hash}/{*file}",
            params: &[("hash", NO_BUNDLE), ("file", CSS_FILE)],
            kind: Kind::Asset,
            // The reference site has no stylesheet: the sample measures the lookup.
            expect_status: 404,
            ..Route::GET
        },
        // The stylesheet is text; woff2 is compressed already.
        axum::routing::get(file).layer(
            CompressionLayer::new()
                .compress_when(DefaultPredicate::new().and(NotForContentType::new("font/"))),
        ),
    )
}

/// `GET /site-theme/{hash}/site.css` and `…/fonts/{name}`: a bundle's files, by its hash.
async fn file(State(s): State<AppState>, Path((hash, file)): Path<(String, String)>) -> Response {
    if !hash_ok(&hash) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let found: sqlx::Result<Option<(Bytes, &'static str)>> = if file == CSS_FILE {
        timing::db(
            sqlx::query_scalar::<_, String>(
                "SELECT css FROM site_stylesheet WHERE hash = $1 LIMIT 1",
            )
            .bind(&hash)
            .fetch_optional(&s.db),
        )
        .await
        .map(|css| css.map(|c| (Bytes::from(c), "text/css; charset=utf-8")))
    } else if let Some(name) = file.strip_prefix("fonts/").filter(|n| css::font_name_ok(n)) {
        timing::db(
            sqlx::query_scalar::<_, Vec<u8>>(
                "SELECT f.bytes FROM site_stylesheet_font f
                   JOIN site_stylesheet s ON s.site_id = f.site_id
                  WHERE s.hash = $1 AND f.name = $2 LIMIT 1",
            )
            .bind(&hash)
            .bind(name)
            .fetch_optional(&s.db),
        )
        .await
        .map(|bytes| bytes.map(|b| (Bytes::from(b), "font/woff2")))
    } else {
        Ok(None)
    };
    match found {
        Ok(Some((bytes, content_type))) => (
            [
                (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
                (header::CACHE_CONTROL, HeaderValue::from_static(IMMUTABLE)),
                (
                    header::X_CONTENT_TYPE_OPTIONS,
                    HeaderValue::from_static("nosniff"),
                ),
                // A stylesheet or a font, never a page: nothing in it may run or load.
                (
                    header::CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static("default-src 'none'"),
                ),
            ],
            bytes,
        )
            .into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => {
            tracing::error!(error = %e, hash, file, "site stylesheet read failed");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

// ---------------------------------------------------------------------------------------------
// JSON API

fn bundle_json(b: &Option<Bundle>, css: Option<String>) -> serde_json::Value {
    let mut v = serde_json::to_value(b).unwrap_or_default();
    if let (Some(o), Some(css)) = (v.as_object_mut(), css) {
        o.insert("css".into(), json!(css));
    }
    json!({ "stylesheet": v })
}

#[cfg(feature = "manage")]
async fn api_get(State(s): State<AppState>, a: Actor) -> std::result::Result<Response, Problem> {
    a.require(PERMISSION)?;
    let mut c = s.db.acquire().await?;
    let site = super::site_id(&mut c).await?;
    let bundle = get(&mut c, site).await?;
    let css = match &bundle {
        Some(_) => css_text(&mut c, site).await?,
        None => None,
    };
    Ok(Json(bundle_json(&bundle, css)).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FontJson {
    name: String,
    /// The file, base64. Left out: keep the font of this name the site has now.
    #[serde(default)]
    data: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct SetJson {
    /// The stylesheet's text …
    css: Option<String>,
    /// … or the file, base64.
    css_base64: Option<String>,
    fonts: Option<Vec<FontJson>>,
}

fn decode_b64(path: String, s: &str) -> std::result::Result<Bytes, FieldError> {
    let s: String = s.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let s = s.split_once("base64,").map_or(s.as_str(), |(_, b)| b);
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .map(Bytes::from)
        .map_err(|_| err(path, "base64", "This must be the file in base64."))
}

/// A `PUT` body as [`Input`].
fn input_of(body: &[u8]) -> Result<Input> {
    let b = if body.iter().all(u8::is_ascii_whitespace) {
        &b"{}"[..]
    } else {
        body
    };
    let j: SetJson = serde_json::from_slice(b).map_err(|e| {
        Problem::bad_request(format!("The body is not valid JSON for this call: {e}"))
    })?;
    let mut errors = Vec::new();
    let css = match (j.css, j.css_base64) {
        (Some(_), Some(_)) => {
            errors.push(err(
                "css",
                "both",
                "Send the stylesheet once: css (its text) or css_base64, not both.",
            ));
            None
        }
        (Some(text), None) => Some(Bytes::from(text)),
        (None, Some(b64)) => match decode_b64("css_base64".into(), &b64) {
            Ok(bytes) => Some(bytes),
            Err(e) => {
                errors.push(e);
                None
            }
        },
        (None, None) => None,
    };
    let fonts = j.fonts.map(|list| {
        list.into_iter()
            .enumerate()
            .map(|(i, f)| FontInput {
                bytes: f
                    .data
                    .and_then(|d| match decode_b64(format!("fonts[{i}].data"), &d) {
                        Ok(bytes) => Some(bytes),
                        Err(e) => {
                            errors.push(e);
                            None
                        }
                    }),
                name: f.name,
            })
            .collect()
    });
    Problem::from_errors(errors)?;
    Ok(Input { css, fonts })
}

#[cfg(feature = "manage")]
async fn api_set(
    State(s): State<AppState>,
    a: Actor,
    req: Request,
) -> std::result::Result<Response, Problem> {
    a.require(PERMISSION)?;
    let body = Bytes::from_request(req, &s).await.map_err(|e| {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            Problem::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "too_large",
                format!(
                    "That is more than a stylesheet and its fonts can be: {} for the stylesheet, and {FONTS_MAX} fonts of {} each.",
                    crate::media::human_size(CSS_MAX as i64),
                    crate::media::human_size(FONT_MAX as i64)
                ),
            )
        } else {
            Problem::new(e.status(), "bad_body", e.body_text())
        }
    })?;
    let input = input_of(&body)?;
    let mut tx = s.db.begin().await?;
    let site = super::site_id(&mut tx).await?;
    let (bundle, purge) = set(&mut tx, site, &a, input).await?;
    tx.commit().await?;
    purge.send();
    Ok(Json(bundle_json(&Some(bundle), None)).into_response())
}

#[cfg(feature = "manage")]
async fn api_remove(State(s): State<AppState>, a: Actor) -> std::result::Result<Response, Problem> {
    let mut tx = s.db.begin().await?;
    let site = super::site_id(&mut tx).await?;
    let purge = remove(&mut tx, site, &a).await?;
    tx.commit().await?;
    purge.send();
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[cfg(feature = "manage")]
pub const OPS: &[Op] = &[
    Op {
        name: "stylesheet.get",
        title: "Read the site's stylesheet",
        description: "The site's own stylesheet, if it has one: its text (css), its fonts (name, size, address, whether it loads early) and the address pages link. Without one, pages are plain HTML.",
        path: API_PATH,
        permission: Some(PERMISSION),
        ..Op::GET
    },
    Op {
        name: "stylesheet.set",
        title: "Set the site's stylesheet",
        description: "Sets or changes the stylesheet every public page links, and its fonts. What you leave out stays as it is: send css alone to change the rules and keep the fonts. The stylesheet can be 512 KB and cannot use @import, image-set() or any url() but a data: URI or one of its own fonts, written url(\"fonts/Name.woff2\"). Up to six woff2 fonts of 400 KB each. A comment /* preload: fonts/Name.woff2 */ marks up to two fonts to load early. Every page changes at once.",
        method: Method::Put,
        path: API_PATH,
        permission: Some(PERMISSION),
        input: || {
            obj(
                json!({
                    "css": string("The stylesheet's text"),
                    "css_base64": string("Instead of css: the .css file in base64"),
                    "fonts": array(
                        "Every font the site is to have; leave fonts out to keep the ones it has. A font without data keeps the file of that name already there.",
                        obj(
                            json!({
                                "name": string("The file's name, as the stylesheet names it: Name.woff2"),
                                "data": string("The woff2 file in base64"),
                            }),
                            &["name"],
                        ),
                    ),
                }),
                &[],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "stylesheet.remove",
        title: "Remove the site's stylesheet",
        description: "Removes the site's stylesheet and fonts. Every public page goes back to plain HTML at once.",
        method: Method::Delete,
        path: API_PATH,
        permission: Some(PERMISSION),
        ..Op::write(Effect::Delete, "delete")
    },
];
