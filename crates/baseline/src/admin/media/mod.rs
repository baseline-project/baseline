//! The Media screens, server-rendered with the admin kit. Everything works without script; a
//! small optional script (`media.js` in the kit) adds drag and drop, upload progress, a preview
//! of a replacement file and click-to-set for the focal point.
//!
//! | Screen | Route |
//! |---|---|
//! | M01 library: grid and list, by kind and use, phone filter sheet; X02 when empty | `GET /admin/media` |
//! | M02 upload: a queue with alt text asked up front | `GET, POST /admin/media/upload`, `POST /admin/media/upload/finish`, `POST …/remove` |
//! | M03 media item: alt text, focal point, crops, where it is used | `GET, POST /admin/media/{id}` |
//! | M04 replace file, over M03 | `GET, POST /admin/media/{id}/replace` |
//! | M05 collections: new, rename, delete in place | `GET, POST /admin/media/collections`, `POST …/{id}`, `POST …/{id}/delete` |
//! | M05-who: who can add to a collection | `GET, POST /admin/media/collections/{id}/who` |
//! | Files in and out of collections: M01's selection bar, M03's panel | `POST /admin/media/collections/items`, `POST /admin/media/{id}/collections` |
//! | X04 delete, over M03 | `GET, POST /admin/media/{id}/delete` |
//! | M06 media picker, for content fields (`?return_to&field`) | `GET, POST /admin/media/picker` |
//!
//! Every read and write goes through `media::service` and `media::collections`, the same
//! functions as the JSON API.

mod collections;
mod item;
mod library;
mod picker;
mod upload;
mod who;

#[cfg(test)]
mod tests;

use crate::AppState;
use crate::admin::gate::{self, SignedIn};
use crate::content::{Actor, Problem};
use crate::manifest::{Auth, Body, Route, Routes};
use crate::media::{self, Kind, Media};
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use baseline_ui::{Crumb, Section, Shell};
use uuid::Uuid;

pub(crate) type PageResult = Result<Response, PageError>;

/// The permission every Media screen needs.
pub const PERMISSION: &str = media::MEDIA_VIEW;

/// Every template these screens render, plus the kit's (for the gates' PR scoping).
const KIT: [&str; 2] = [
    "crates/baseline-ui/templates/kit/layout.html",
    "crates/baseline-ui/templates/kit/ui.html",
];
const T_LIBRARY: &[&str] = &[
    "crates/baseline/templates/admin/media/library.html",
    "crates/baseline/templates/admin/media/_tile.html",
    KIT[0],
    KIT[1],
];
const T_UPLOAD: &[&str] = &[
    "crates/baseline/templates/admin/media/upload.html",
    KIT[0],
    KIT[1],
];
const T_ITEM: &[&str] = &[
    "crates/baseline/templates/admin/media/item.html",
    KIT[0],
    KIT[1],
];
const T_COLLECTIONS: &[&str] = &[
    "crates/baseline/templates/admin/media/collections.html",
    KIT[0],
    KIT[1],
];
const T_WHO: &[&str] = &[
    "crates/baseline/templates/admin/media/who.html",
    KIT[0],
    KIT[1],
];
const T_PICKER: &[&str] = &[
    "crates/baseline/templates/admin/media/picker.html",
    "crates/baseline/templates/admin/media/_tile.html",
    KIT[0],
    KIT[1],
];

/// `baseline-loadtest id media 0`: `harbor-ferry-dock.jpg`, used on three pages.
const ITEM: (&str, &str) = media::api::SAMPLE;
const NO_COLLECTION: &[(&str, &str)] = &[media::api::NO_COLLECTION];

const SCREEN: Route = Route {
    auth: Auth::Editor,
    ..Route::GET
};

/// A form post: sent once by the route check, never by the load test (it would change the
/// reference site).
const fn post(path: &'static str, content_type: &'static str) -> Route {
    Route {
        path,
        auth: Auth::Editor,
        body: Some(Body {
            content_type,
            data: "",
        }),
        load_test: false,
        ..Route::POST
    }
}
const FORM: &str = "application/x-www-form-urlencoded";
const MULTIPART: &str = "multipart/form-data; boundary=x";

pub fn routes(r: Routes) -> Routes {
    let item = &[ITEM][..];
    r.add(
        Route {
            path: "/admin/media",
            templates: T_LIBRARY,
            ..SCREEN
        },
        page_get(library::page),
    )
    .add(
        Route {
            path: "/admin/media/upload",
            templates: T_UPLOAD,
            ..SCREEN
        },
        page_get(upload::page),
    )
    .add(
        post("/admin/media/upload", MULTIPART),
        axum::routing::post(upload::receive)
            .layer(axum::extract::DefaultBodyLimit::max(upload::request_limit())),
    )
    .add(
        post("/admin/media/upload/remove", FORM),
        axum::routing::post(upload::remove),
    )
    .add(
        post("/admin/media/upload/finish", FORM),
        axum::routing::post(upload::finish),
    )
    .add(
        Route {
            path: collections::BASE,
            templates: T_COLLECTIONS,
            ..SCREEN
        },
        page_get(collections::page),
    )
    .add(
        Route {
            kind: crate::manifest::Kind::Html,
            expect_status: 422,
            templates: T_COLLECTIONS,
            ..post(collections::BASE, FORM)
        },
        axum::routing::post(collections::create),
    )
    .add(
        Route {
            path: "/admin/media/collections/{id}/who",
            params: &[media::api::SAMPLE_COLLECTION],
            templates: T_WHO,
            ..SCREEN
        },
        page_get(who::page),
    )
    .add(
        Route {
            params: NO_COLLECTION,
            kind: crate::manifest::Kind::Html,
            expect_status: 404,
            ..post("/admin/media/collections/{id}/who", FORM)
        },
        axum::routing::post(who::save),
    )
    .add(
        post("/admin/media/collections/items", FORM),
        axum::routing::post(collections::items),
    )
    .add(
        Route {
            params: NO_COLLECTION,
            kind: crate::manifest::Kind::Html,
            expect_status: 404,
            ..post("/admin/media/collections/{id}", FORM)
        },
        axum::routing::post(collections::rename),
    )
    .add(
        Route {
            params: NO_COLLECTION,
            kind: crate::manifest::Kind::Html,
            expect_status: 404,
            ..post("/admin/media/collections/{id}/delete", FORM)
        },
        axum::routing::post(collections::delete),
    )
    .add(
        Route {
            params: item,
            ..post("/admin/media/{id}/collections", FORM)
        },
        axum::routing::post(collections::of_item),
    )
    .add(
        Route {
            path: "/admin/media/picker",
            query: "field=v.image&return_to=%2Fadmin%2Fcontent",
            templates: T_PICKER,
            ..SCREEN
        },
        page_get(picker::page),
    )
    .add(
        post("/admin/media/picker", FORM),
        axum::routing::post(picker::choose),
    )
    .add(
        Route {
            path: "/admin/media/{id}",
            params: item,
            templates: T_ITEM,
            ..SCREEN
        },
        page_get(item::page),
    )
    .add(
        Route {
            params: item,
            ..post("/admin/media/{id}", FORM)
        },
        axum::routing::post(item::save),
    )
    .add(
        Route {
            path: "/admin/media/{id}/replace",
            params: item,
            templates: T_ITEM,
            ..SCREEN
        },
        page_get(item::replace_page),
    )
    .add(
        Route {
            params: item,
            ..post("/admin/media/{id}/replace", MULTIPART)
        },
        axum::routing::post(item::replace).layer(axum::extract::DefaultBodyLimit::max(
            media::api::upload_limit(),
        )),
    )
    .add(
        Route {
            path: "/admin/media/{id}/delete",
            params: item,
            templates: T_ITEM,
            ..SCREEN
        },
        page_get(item::delete_page),
    )
    .add(
        Route {
            params: item,
            ..post("/admin/media/{id}/delete", FORM)
        },
        axum::routing::post(item::delete),
    )
}

// --- Who is acting --------------------------------------------------------------------------

/// The signed-in person or agent, allowed to see media.
pub struct Me {
    pub id: Uuid,
    pub name: String,
    /// What the service layer checks permissions against.
    pub actor: Actor,
}

impl Me {
    pub fn can(&self, permission: &str) -> bool {
        self.actor.can(permission)
    }
}

/// Signed out goes to sign-in (`SignedIn`), without `media.view` is the X03 page, and a form
/// post must come from our own pages (`same_origin`). In tests and with `dev-principal`,
/// content's placeholder header is accepted too.
impl FromRequestParts<AppState> for Me {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        if parts.method != Method::GET && parts.method != Method::HEAD {
            gate::same_origin(&parts.headers, state)?;
        }
        if let Some(actor) = crate::content::actor::dev_actor(&parts.headers) {
            if !actor.can(PERMISSION) {
                return Err(no_access(PERMISSION));
            }
            return Ok(Me {
                id: actor.id,
                name: "Editor".into(),
                actor,
            });
        }
        let SignedIn(me) = SignedIn::from_request_parts(parts, state).await?;
        gate::require(state, &me, PERMISSION, "Media").await?;
        Ok(Me {
            id: me.id,
            name: me.name.clone(),
            actor: Actor::from_principal(&me),
        })
    }
}

/// X03 for a permission the service refused.
fn no_access(permission: &str) -> Response {
    let what = match permission {
        media::MEDIA_UPLOAD => "upload files",
        media::MEDIA_EDIT => "change media",
        media::MEDIA_DELETE => "delete media",
        crate::auth::permissions::SETTINGS_CHANGE => "change who can add to collections",
        _ => "see media",
    };
    gate::problem(
        StatusCode::FORBIDDEN,
        gate::Problem {
            icon: "lock",
            title: "You do not have access".into(),
            body: format!(
                "Your role does not let you {what}. Ask a site administrator to add the {permission} permission to one of your roles."
            ),
            code: "Error 403".into(),
            action_label: "Go to Media".into(),
            action_href: "/admin/media".into(),
            ..gate::Problem::default()
        },
    )
}

/// A screen's error: 404 and 500 get their problem pages, 403 is X03, and any other refusal is
/// shown as its problem.
pub struct PageError(pub Problem);

impl From<Problem> for PageError {
    fn from(p: Problem) -> Self {
        PageError(p)
    }
}

impl From<sqlx::Error> for PageError {
    fn from(e: sqlx::Error) -> Self {
        PageError(Problem::from(e))
    }
}

impl From<askama::Error> for PageError {
    fn from(e: askama::Error) -> Self {
        tracing::error!(error = %e, "media: template failed");
        PageError(Problem::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "render",
            "This page could not be drawn",
        ))
    }
}

impl IntoResponse for PageError {
    fn into_response(self) -> Response {
        let p = self.0;
        match p.status.as_u16() {
            403 => {
                let permission = p
                    .detail
                    .as_deref()
                    .and_then(|d| d.strip_prefix("This needs the "))
                    .and_then(|d| d.split(' ').next())
                    .unwrap_or("");
                no_access(permission)
            }
            404 => gate::not_found(),
            500..=599 => gate::internal(&p.title),
            _ => gate::problem(
                p.status,
                gate::Problem {
                    icon: "triangle-alert",
                    title: p.title.clone(),
                    body: p
                        .detail
                        .clone()
                        .or_else(|| p.errors.first().map(|e| e.message.clone()))
                        .unwrap_or_default(),
                    code: format!("Error {}", p.status.as_u16()),
                    action_label: "Go to Media".into(),
                    action_href: "/admin/media".into(),
                    ..gate::Problem::default()
                },
            ),
        }
    }
}

// --- Helpers --------------------------------------------------------------------------------

/// The admin shell for a Media page: `Media / Library / <crumbs…>`.
pub(crate) async fn shell(s: &AppState, me: &Me, extra: Vec<Crumb>) -> Shell {
    let site = gate::site(s).await;
    let shell = Shell::new(site.name, me.name.clone())
        .site(site.host, site.origin)
        .ext_pages(crate::extensions::pages::menu_for(&|p| me.actor.can(p)))
        .at(Section::Media, "Library");
    if extra.is_empty() {
        return shell;
    }
    let mut c = vec![
        Crumb::link("Media", Section::Media.href()),
        Crumb::link("Library", Section::Media.href()),
    ];
    c.extend(extra);
    shell.crumbs(c)
}

/// An HTML page, never cached (it shows the signed-in person's view).
pub(crate) fn html(status: StatusCode, body: askama::Result<String>) -> PageResult {
    let body = body?;
    let mut res = (status, Html(body)).into_response();
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(res)
}

/// A GET for an HTML page, compressed.
pub(crate) fn page_get<H, T>(handler: H) -> axum::routing::MethodRouter<AppState>
where
    H: axum::handler::Handler<T, AppState>,
    T: 'static,
{
    axum::routing::get(handler).layer(tower_http::compression::CompressionLayer::new())
}

/// `n thing` / `n things`, with thousands separators.
pub(crate) fn count(n: i64, one: &str, many: &str) -> String {
    format!("{} {}", thousands(n), if n == 1 { one } else { many })
}

/// `1234` → `1,234`.
pub(crate) fn thousands(n: i64) -> String {
    let s = n.abs().to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 {
        out.insert(0, '-');
    }
    out
}

/// One tile in the library grid and the picker.
pub struct Tile {
    pub id: String,
    pub href: String,
    pub filename: String,
    /// "Image · 2.4 MB"
    pub meta: String,
    /// A ready thumbnail, or "".
    pub thumb: String,
    pub thumb_w: u32,
    pub thumb_h: u32,
    pub icon: &'static str,
    pub no_alt: bool,
    pub selected: bool,
    /// For the list view.
    pub kind: &'static str,
    pub size: String,
    pub used: String,
    pub uploaded: String,
    /// The phone's one line in the list view: "Image · 1.6 MB · Not used · Dec 5, 2026".
    pub line: String,
}

pub(crate) fn tile(m: &Media, href: String) -> Tile {
    let mut t = tile_parts(m, href);
    let used = if m.usage_count == 0 {
        t.used.clone()
    } else {
        format!("Used on {}", t.used)
    };
    t.line = format!("{} · {used} · {}", t.meta, t.uploaded);
    t
}

fn tile_parts(m: &Media, href: String) -> Tile {
    let thumb = media::html::thumb(m);
    Tile {
        id: m.id.to_string(),
        href,
        filename: m.filename.clone(),
        meta: format!("{} · {}", m.short_label(), media::human_size(m.size)),
        thumb: thumb.as_ref().map_or(String::new(), |d| d.url()),
        thumb_w: thumb.as_ref().map_or(0, |d| d.width),
        thumb_h: thumb.as_ref().map_or(0, |d| d.height),
        icon: m.kind().icon(),
        no_alt: m.missing_alt(),
        selected: false,
        kind: m.short_label(),
        size: media::human_size(m.size),
        used: match m.usage_count {
            0 => "Not used".into(),
            n => count(n.into(), "page", "pages"),
        },
        uploaded: m.created_at.format("%b %-d, %Y").to_string(),
        line: String::new(),
    }
}

/// "2400 × 1600", or "".
pub(crate) fn dims(m: &Media) -> String {
    match (m.width, m.height) {
        (Some(w), Some(h)) => format!("{w} × {h}"),
        _ => String::new(),
    }
}

/// The kind filter's words for a summary line.
pub(crate) fn kind_words(k: Option<Kind>) -> &'static str {
    match k {
        None => "All media",
        Some(k) => k.plural(),
    }
}

/// Percent-encode a query value.
pub(crate) fn enc(s: &str) -> String {
    gate::enc(s)
}
