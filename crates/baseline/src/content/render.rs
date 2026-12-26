//! The rendered-page store and the public page handler.
//!
//! - **Publish renders.** When a revision goes live, its page is rendered with the default
//!   public template and stored in `rendered_page` with the keys it was built from.
//! - **Dependencies.** `item:<uuid>` (the item itself and any item it links to by reference),
//!   `listing:<type>` (a listing of that type), `type:<name>`, `section_type:<name>`, and
//!   `menu:<id>` once menus exist.
//! - **Invalidation.** A change deletes exactly the pages whose keys overlap the change's keys
//!   (one GIN-indexed `&&`), then tells the [`EdgePurger`]. The changed item itself is
//!   re-rendered at once; other pages are rebuilt on their next request.
//! - **The day.** A page that says which day it is (a calendar, a list of what is "today or
//!   later": `listings::DAY_KEY`) is right until the site's next midnight. It keeps that moment
//!   (`rendered_page.fresh_until`), and after it counts as a miss.
//! - **Serving.** A public GET is one primary-key lookup on `(site_id, path)` returning the
//!   stored HTML. Misses fall through to on-demand rendering, then redirects, then 404.
//!   On-demand rendering never runs extension code: their sections come from stored fragments,
//!   and a page missing one is not stored but queued (`crate::extensions`).
//! - **Not found.** The 404 page is drawn in the site's frame by the default theme, in the
//!   language of the address, once per site and language: it is kept in `not_found_page` with
//!   its keys like a stored page, so addresses that lead nowhere add nothing however many there
//!   are. Without a site, or when it cannot be drawn, a plain page says the same.

use super::details::{self, Details};
use super::error::{Problem, Result};
use super::html::escape;
use super::path;
use super::schema::{FieldDef, FieldKind, RefTarget};
use super::steps;
use super::table;
use super::types;
use super::validate::Section;
use crate::AppState;
use crate::listings::calendar::{self, Month};
use crate::theme::search_box;
use crate::timing;
use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};
use uuid::Uuid;

// ---------------------------------------------------------------------------------------------
// Edge purge hook

/// One public address to drop from an edge cache.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PurgeTarget {
    pub site_id: Uuid,
    pub path: String,
}

/// Where a CDN purge plugs in. Called after the change that invalidated the pages has
/// committed. Implementations should hand off and return quickly (e.g. queue the purge).
pub trait EdgePurger: Send + Sync {
    fn purge(&self, targets: &[PurgeTarget]);
}

/// The default: no CDN in front, nothing to purge.
pub struct NoopPurger;

impl EdgePurger for NoopPurger {
    fn purge(&self, _targets: &[PurgeTarget]) {}
}

static PURGER: OnceLock<Arc<dyn EdgePurger>> = OnceLock::new();

/// Installs the edge purger once, at start-up. Returns false if one was already set.
pub fn set_edge_purger(p: Arc<dyn EdgePurger>) -> bool {
    PURGER.set(p).is_ok()
}

fn purger() -> &'static dyn EdgePurger {
    PURGER.get().map_or(&NoopPurger, |p| p.as_ref())
}

/// Pages invalidated inside a transaction. Call [`Purge::send`] after the commit.
#[derive(Debug, Default)]
#[must_use = "send the purge after the transaction commits"]
pub struct Purge(pub Vec<PurgeTarget>);

impl Purge {
    pub fn extend(&mut self, other: Purge) {
        self.0.extend(other.0);
    }
    pub fn send(self) {
        if !self.0.is_empty() {
            tracing::debug!(pages = self.0.len(), "content: purging edge cache");
            purger().purge(&self.0);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Invalidation

/// Deletes every stored page (in `site`, or in every site) built from any of `keys`.
pub async fn invalidate(
    conn: &mut PgConnection,
    site: Option<Uuid>,
    keys: &[String],
) -> Result<Purge> {
    let rows: Vec<(Uuid, String)> = timing::db(
        sqlx::query_as(
            "DELETE FROM rendered_page
              WHERE ($1::uuid IS NULL OR site_id = $1) AND dependencies && $2::text[]
              RETURNING site_id, path",
        )
        .bind(site)
        .bind(keys)
        .fetch_all(&mut *conn),
    )
    .await?;
    // What extension sections drew from the same things (`crate::extensions`).
    timing::db(
        sqlx::query(
            "DELETE FROM extension_fragment
              WHERE ($1::uuid IS NULL OR site_id = $1) AND dependencies && $2::text[]",
        )
        .bind(site)
        .bind(keys)
        .execute(&mut *conn),
    )
    .await?;
    // The not-found page shows the frame too ([`not_found_page`]).
    timing::db(
        sqlx::query(
            "DELETE FROM not_found_page
              WHERE ($1::uuid IS NULL OR site_id = $1) AND dependencies && $2::text[]",
        )
        .bind(site)
        .bind(keys)
        .execute(&mut *conn),
    )
    .await?;
    // Calendar files are addresses of their own at the edge ([`super::ics`]).
    let files: Vec<(Uuid, String)> = timing::db(
        sqlx::query_as(
            "DELETE FROM calendar_file
              WHERE ($1::uuid IS NULL OR site_id = $1) AND dependencies && $2::text[]
              RETURNING site_id, path",
        )
        .bind(site)
        .bind(keys)
        .fetch_all(&mut *conn),
    )
    .await?;
    Ok(Purge(
        rows.into_iter()
            .chain(files)
            .map(|(site_id, path)| PurgeTarget { site_id, path })
            .collect(),
    ))
}

/// Every stored page, not-found page and calendar file of `site`, or of every site: gone, to be
/// drawn again. The number is of the pages alone.
pub async fn forget_all(db: &sqlx::PgPool, site: Option<Uuid>) -> sqlx::Result<(Purge, usize)> {
    let mut gone: Vec<(Uuid, String)> = timing::db(
        sqlx::query_as(
            "DELETE FROM rendered_page WHERE $1::uuid IS NULL OR site_id = $1
             RETURNING site_id, path",
        )
        .bind(site)
        .fetch_all(db),
    )
    .await?;
    let pages = gone.len();
    timing::db(
        sqlx::query("DELETE FROM not_found_page WHERE $1::uuid IS NULL OR site_id = $1")
            .bind(site)
            .execute(db),
    )
    .await?;
    let files: Vec<(Uuid, String)> = timing::db(
        sqlx::query_as(
            "DELETE FROM calendar_file WHERE $1::uuid IS NULL OR site_id = $1
             RETURNING site_id, path",
        )
        .bind(site)
        .fetch_all(db),
    )
    .await?;
    gone.extend(files);
    let targets = gone
        .into_iter()
        .map(|(site_id, path)| PurgeTarget { site_id, path })
        .collect();
    Ok((Purge(targets), pages))
}

/// After an item changes in a way visitors can see (publish, unpublish, archive, trash, new
/// address): drop its page and every page that shows it, render it again if it is live, and
/// queue the search index job.
#[cfg(feature = "manage")]
pub async fn item_changed(
    conn: &mut PgConnection,
    site_id: Uuid,
    item_id: Uuid,
    type_name: &str,
) -> Result<Purge> {
    // R08 and R09 list pages and where files are used.
    crate::admin::reports::cache::forget();
    let mut purge = invalidate(
        conn,
        Some(site_id),
        &[
            format!("item:{item_id}"),
            format!("listing:{type_name}"),
            "listing:*".to_owned(),
        ],
    )
    .await?;
    purge.extend(crate::theme::item_changed(conn, site_id, item_id).await?);
    render_item(conn, item_id).await?;
    // The index visitors search, now rather than at the next minute's run: until it has this
    // item's published revision, their search matches none of its words (`search::content`).
    // Queued with the change, as the scheduler queues it, so a waiting run is the same job.
    crate::jobs::enqueue(
        &mut *conn,
        crate::jobs::Job::new(crate::search::SYNC_JOB, serde_json::json!({}))
            .site(Some(site_id))
            .dedupe(crate::search::SYNC_JOB),
    )
    .await?;
    Ok(purge)
}

// ---------------------------------------------------------------------------------------------
// Rendering

/// A stored page.
#[derive(Debug)]
pub struct Rendered {
    pub path: String,
    pub html: String,
    pub etag: String,
    pub dependencies: Vec<String>,
    /// Until when the page is right, when it says which day it is.
    pub fresh_until: Option<DateTime<Utc>>,
}

#[derive(sqlx::FromRow)]
struct LiveRow {
    site_id: Uuid,
    type_name: String,
    path: String,
    revision_id: Uuid,
    title: String,
    field_values: Value,
    sections: Value,
    site_name: String,
    origin: String,
    search_title: String,
    share_image: Option<Uuid>,
    time_zone: String,
    now: DateTime<Utc>,
}

/// What drawing a page in a language came to.
#[derive(Debug)]
pub enum Outcome {
    Page(Rendered),
    /// Nothing visitors can see (the original is not live, or no such language).
    Gone,
    /// Send the visitor here instead (the language's home page, or the only address of a page
    /// whose type is not translated).
    Redirect(String),
}

impl Outcome {
    pub(crate) fn page(self) -> Option<Rendered> {
        match self {
            Outcome::Page(p) => Some(p),
            _ => None,
        }
    }
}

/// Renders the published revision of an item and stores it. Returns `None` (and stores
/// nothing) when the item has nothing visitors can see.
pub async fn render_item(conn: &mut PgConnection, item_id: Uuid) -> Result<Option<Rendered>> {
    Ok(
        render_item_inner(conn, item_id, true, View::default(), None)
            .await?
            .page(),
    )
}

/// The item's page in another language (`/es/about`), stored at that address. Parts with no
/// translation show the original's words; with no translation at all, the language's
/// fallback chain, then Settings › Languages decides (`languages::Missing`).
pub async fn render_translated(
    conn: &mut PgConnection,
    item_id: Uuid,
    lang: &str,
) -> Result<Outcome> {
    render_item_inner(conn, item_id, true, View::default(), Some(lang)).await
}

/// The page a visitor's request missed in the store: drawn and kept, as [`render_item`] and
/// [`render_translated`] do; in the public edition drawn only, since its connections are
/// read-only (`snapshot` import fills the store there).
pub(crate) async fn draw_for_visitor(
    conn: &mut PgConnection,
    item_id: Uuid,
    lang: Option<&str>,
) -> Result<Outcome> {
    render_item_inner(
        conn,
        item_id,
        cfg!(feature = "manage"),
        View::default(),
        lang,
    )
    .await
}

/// What part of a page's listings an address asks for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    /// `?page=2`: a later page of its lists.
    pub page: Option<u32>,
    /// `?month=2027-01`: that month of its calendars.
    pub month: Option<Month>,
    /// `?type=public-hearing`: the items of its lists with that value
    /// (`listings::filter`). Whether there is such a value is known when the list is drawn.
    pub narrow: Option<String>,
}

impl View {
    fn asked(query: Option<&str>) -> View {
        View {
            page: query
                .unwrap_or("")
                .split('&')
                .find_map(|kv| kv.strip_prefix("page="))
                .and_then(|n| n.parse().ok())
                .filter(|n| (2..=10_000).contains(n)),
            month: Month::asked(query),
            narrow: query
                .unwrap_or("")
                .split('&')
                .find_map(|kv| kv.strip_prefix("type="))
                .filter(|v| crate::listings::filter::is_slug(v))
                .map(str::to_owned),
        }
    }
}

/// A later page of a page's listings, one kind of what they hold, or another month of its
/// calendars ([`View`]): drawn on
/// request, never stored, so the store keeps one copy per address.
pub async fn render_item_page(
    conn: &mut PgConnection,
    item_id: Uuid,
    view: View,
    lang: Option<&str>,
) -> Result<Option<Rendered>> {
    Ok(crate::theme::LISTING_PAGE
        .scope(
            view.page.unwrap_or(1),
            render_item_inner(conn, item_id, false, view, lang),
        )
        .await?
        .page())
}

async fn render_item_inner(
    conn: &mut PgConnection,
    item_id: Uuid,
    store: bool,
    view: View,
    lang: Option<&str>,
) -> Result<Outcome> {
    // Related-content listings on the page run against this item; its first picture is set
    // apart once its sections are reached.
    crate::theme::CURRENT_ITEM
        .scope(
            item_id,
            crate::theme::FIRST_PICTURE.scope(
                std::cell::Cell::new(None),
                crate::listings::DRAWING.scope(
                    crate::listings::Drawing::new(view.month, view.narrow),
                    render_item_body(conn, item_id, store, lang),
                ),
            ),
        )
        .await
}

async fn render_item_body(
    conn: &mut PgConnection,
    item_id: Uuid,
    store: bool,
    lang: Option<&str>,
) -> Result<Outcome> {
    let row: Option<LiveRow> = timing::db(
        sqlx::query_as(
            "SELECT i.site_id, i.type AS type_name, i.path, r.id AS revision_id, r.title,
                    r.field_values, r.sections, s.name AS site_name,
                    s.origin, i.search_title, i.share_image, s.time_zone, now() AS now
               FROM content_item i
               JOIN content_revision r ON r.id = i.published_revision_id
               JOIN site s ON s.id = i.site_id
              WHERE i.id = $1 AND i.trashed_at IS NULL",
        )
        .bind(item_id)
        .fetch_optional(&mut *conn),
    )
    .await?;
    let row = row.map(|r| LiveRow {
        origin: crate::sites::shown_origin(r.origin),
        ..r
    });
    let Some(row) = row else {
        // The public edition stores nothing (its database is read-only).
        #[cfg(feature = "manage")]
        {
            timing::db(
                sqlx::query("DELETE FROM rendered_page WHERE item_id = $1")
                    .bind(item_id)
                    .execute(&mut *conn),
            )
            .await?;
            crate::admin::content::forget_checks(conn, item_id).await?;
        }
        return Ok(Outcome::Gone);
    };
    let ct = types::content_type(conn, &row.type_name)
        .await?
        .ok_or_else(|| Problem::not_found("Content type"))?;
    let section_types = types::section_types(conn).await?;
    let mut values: Map<String, Value> = serde_json::from_value(row.field_values)?;
    let mut sections: Vec<Section> = serde_json::from_value(row.sections)?;
    let mut title = row.title.clone();

    let mut deps = BTreeSet::new();
    deps.insert(format!("item:{item_id}"));
    deps.insert(format!("type:{}", row.type_name));
    // Languages and what gets translated: a change there drops every page.
    deps.insert(super::languages::KEY.to_owned());

    // Which language the page is drawn in, and the words it shows.
    let langs = super::languages::load(conn, row.site_id).await?;
    let settings = super::languages::settings(conn).await;
    let default = langs.default_language().clone();
    let translated_type = settings.type_translated(&row.type_name);
    // On a translated page, which parts are in the shown language (the rest are marked with
    // the original's `lang`, WCAG 3.1.2).
    let mut in_shown = Shown::default();
    let (asked, shown) = match lang {
        None => (default.clone(), default.clone()),
        Some(code) => {
            let Some(asked) = langs.get(code).filter(|l| l.live && !l.is_default).cloned() else {
                return Ok(Outcome::Gone);
            };
            if !translated_type {
                // Pages of this type are only in the default language.
                return Ok(Outcome::Redirect(row.path.clone()));
            }
            let mut shown = default.clone();
            for l in langs.chain(code) {
                if l.is_default {
                    break;
                }
                if let Some((_, tv, ts)) =
                    super::translations::live_words(conn, item_id, &l.code).await?
                {
                    in_shown.title = tv.get("title").is_some_and(|v| !v.is_null());
                    in_shown.summary = tv.get("summary").is_some_and(|v| !v.is_null());
                    in_shown.sections = ts
                        .iter()
                        .filter(|(_, v)| v.as_object().is_some_and(|m| !m.is_empty()))
                        .filter_map(|(k, _)| Uuid::parse_str(k).ok())
                        .collect();
                    super::translations::merge(
                        &ct,
                        &section_types,
                        &settings,
                        &mut values,
                        &mut sections,
                        &tv,
                        &ts,
                    );
                    if let Some(t) = values.get("title").and_then(Value::as_str)
                        && !t.trim().is_empty()
                    {
                        title = t.to_owned();
                    }
                    shown = l.clone();
                    break;
                }
            }
            if shown.is_default {
                match settings.missing {
                    super::languages::Missing::NotFound => return Ok(Outcome::Gone),
                    super::languages::Missing::Home if row.path != "/" => {
                        return Ok(Outcome::Redirect(super::languages::localized_path(
                            &asked, "/",
                        )));
                    }
                    _ => {}
                }
            }
            (asked, shown)
        }
    };
    // Menus, addresses and the theme's own words follow the page's language.
    let ctx = std::sync::Arc::new(crate::theme::PageLangCtx {
        lang: shown.code.clone(),
        chain: langs
            .chain(&shown.code)
            .into_iter()
            .filter(|l| !l.is_default)
            .map(|l| l.code.clone())
            .collect(),
        default: default.code.clone(),
        prefix: (!asked.is_default).then(|| asked.clone()),
    });
    crate::theme::PAGE_LANG
        .scope(ctx, async {
        let public_path = super::languages::localized_path(&asked, &row.path);
        let notice =
            (asked.code != shown.code).then(|| super::languages::missing_notice(&asked, &shown));
        let origin = row.origin.trim_end_matches('/').to_owned();
        let mut alternates: Vec<crate::theme::Alternate> = Vec::new();
        if langs.multilingual() && translated_type {
            let live = super::translations::live_languages(conn, item_id).await?;
            for l in langs
                .list
                .iter()
                .filter(|l| l.is_default || (l.live && live.contains(&l.code)))
            {
                let p = super::languages::localized_path(l, &row.path);
                alternates.push(crate::theme::Alternate {
                    code: l.code.clone(),
                    name: l.native_name.clone(),
                    href: format!("{origin}{p}"),
                    path: p,
                    current: l.code == asked.code,
                });
            }
        }

        let summary = values.get("summary").and_then(Value::as_str).unwrap_or("");
        let mut body = String::new();
        let head = {
            let mut h = format!(
                "<header class=\"page-head\">\n<h1>{}</h1>\n",
                escape(&title)
            );
            if !summary.is_empty() {
                // Formatted text, validated on save. In the original's language when only the
                // title is translated.
                let lang = if !shown.is_default && in_shown.title && !in_shown.summary {
                    format!(" lang=\"{}\"", default.code)
                } else {
                    String::new()
                };
                h.push_str(&format!(
                    "<div class=\"summary\"{lang}>{}</div>\n",
                    super::html::drawn(summary)
                ));
            }
            h.push_str("</header>\n");
            h
        };
        // Words left in the original's language on a translated page say so.
        let other_lang = |html: String, translated: bool| {
            if shown.is_default || translated || html.trim().is_empty() {
                html
            } else {
                format!("<div lang=\"{}\">\n{html}</div>\n", default.code)
            }
        };
        let head = other_lang(head, in_shown.title);
        if !sections.iter().any(|s| s.section_type == "page_head") {
            body.push_str(&head);
        }
        // The first image section's picture loads at once; on the home page it is the hero.
        crate::theme::first_picture_next(row.path == "/");
        let mut details = Details::new(item_id, ct, values.clone());
        if !shown.is_default {
            details = details.translated(&default.code, in_shown.sections.clone());
        }
        for s in &sections {
            deps.insert(format!("section_type:{}", s.section_type));
            if s.section_type == "page_head" {
                body.push_str(&head);
                continue;
            }
            let Some(st) = section_types.get(&s.section_type) else {
                continue;
            };
            // The item's fields, in the page's own language whether or not the section has
            // words in it.
            if details::is_details(&s.section_type, &st.fields) {
                body.push_str(&details.section(conn, row.site_id, s, &mut deps).await?);
                continue;
            }
            let untranslated = !shown.is_default && !in_shown.sections.contains(&s.id);
            let html = if untranslated {
                // Its words are the original's: so are the theme's words around them.
                let original = std::sync::Arc::new(crate::theme::PageLangCtx {
                    lang: default.code.clone(),
                    chain: Vec::new(),
                    default: default.code.clone(),
                    prefix: (!asked.is_default).then(|| asked.clone()),
                });
                crate::theme::PAGE_LANG
                    .scope(
                        original,
                        render_section(conn, row.site_id, s, &st.fields, &mut deps),
                    )
                    .await?
            } else {
                render_section(conn, row.site_id, s, &st.fields, &mut deps).await?
            };
            body.push_str(&other_lang(html, in_shown.sections.contains(&s.id)));
        }
        crate::theme::first_picture_done();
        // Item fields with no place in a section, unless a Details section has shown them.
        body.push_str(&details.at_the_end(conn, row.site_id, &mut deps).await?);

        #[cfg(feature = "manage")]
        let body = crate::forms::public::fill_page(&body, &public_path);
        let summary_text = super::html::check(summary)
            .map(|c| c.text)
            .unwrap_or_default();
        let description = crate::theme::description(&summary_text, &body, &title);
        // The title for search is the original's; a translation shows its own title instead.
        let search_title = if shown.is_default {
            row.search_title.as_str()
        } else {
            ""
        };
        let html = crate::theme::render_page(
            conn,
            &crate::theme::PageParts {
                site_id: row.site_id,
                site_name: &row.site_name,
                origin: &row.origin,
                lang: &shown.code,
                type_name: &row.type_name,
                title: &title,
                description: &description,
                path: &row.path,
                body: &body,
                search_title,
                share_image: row.share_image,
                i18n: Some(crate::theme::PageLang {
                    alternates: &alternates,
                    frame_lang: (!shown.is_default).then_some(default.code.as_str()),
                    notice: notice.as_ref().map(|(w, l)| (w.as_str(), *l)),
                    public_path: &public_path,
                }),
                not_found: false,
            },
            &mut deps,
        )
        .await?;
        let etag = etag_of(&html);
        let fresh_until = deps.contains(crate::listings::DAY_KEY).then(|| {
            calendar::next_midnight(calendar::now_or(row.now), &crate::fmt::tz(&row.time_zone))
        });
        let deps: Vec<String> = deps.into_iter().collect();
        #[cfg(feature = "manage")]
        if store && crate::extensions::missed() {
            // A visitor's request found an extension section not yet drawn: show the page
            // without it, keep nothing, and have the job draw it properly.
            crate::extensions::queue_page(conn, row.site_id, item_id, lang.unwrap_or("")).await?;
        }
        if !store || crate::extensions::missed() {
            return Ok(Outcome::Page(Rendered {
                path: public_path,
                html,
                etag,
                dependencies: deps,
                fresh_until,
            }));
        }
        // The stored page's language: '' for the default address.
        let page_lang = if asked.is_default {
            String::new()
        } else {
            asked.code.clone()
        };
        timing::db(
            sqlx::query("DELETE FROM rendered_page WHERE item_id = $1 AND lang = $3 AND path <> $2")
                .bind(item_id)
                .bind(&public_path)
                .bind(&page_lang)
                .execute(&mut *conn),
        )
        .await?;
        timing::db(
            sqlx::query(
                "INSERT INTO rendered_page (site_id, path, item_id, revision_id, html, etag, dependencies, lang, fresh_until)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
                 ON CONFLICT (site_id, path) DO UPDATE SET
                    item_id = excluded.item_id, revision_id = excluded.revision_id, html = excluded.html,
                    etag = excluded.etag, dependencies = excluded.dependencies, lang = excluded.lang,
                    fresh_until = excluded.fresh_until, rendered_at = now()",
            )
            .bind(row.site_id)
            .bind(&public_path)
            .bind(item_id)
            .bind(row.revision_id)
            .bind(&html)
            .bind(&etag)
            .bind(&deps)
            .bind(&page_lang)
            .bind(fresh_until)
            .execute(&mut *conn),
        )
        .await?;
        #[cfg(feature = "manage")]
        if asked.is_default {
            // The accessibility report (R04) keeps one result per page: its original.
            crate::admin::content::record_checks(
                conn,
                row.site_id,
                item_id,
                row.revision_id,
                &html,
                &default.code,
            )
            .await?;
        }
        Ok(Outcome::Page(Rendered {
            path: public_path,
            html,
            etag,
            dependencies: deps,
            fresh_until,
        }))
        })
        .await
}

/// Which parts of a translated page are in its language.
#[derive(Default)]
struct Shown {
    title: bool,
    summary: bool,
    sections: std::collections::HashSet<Uuid>,
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// An `ETag` for what a page or a file says.
pub(crate) fn etag_of(body: &str) -> String {
    format!("\"{:016x}\"", fnv1a(body.as_bytes()))
}

fn str_of<'a>(values: &'a Map<String, Value>, k: &str) -> &'a str {
    values.get(k).and_then(Value::as_str).unwrap_or("")
}

fn link_html(v: &Value) -> String {
    let url = v.get("url").and_then(Value::as_str).unwrap_or("");
    let title = v
        .get("title")
        .and_then(Value::as_str)
        .filter(|t| !t.trim().is_empty())
        .unwrap_or(url);
    // Checked on save; anything that got in another way goes nowhere.
    let href = if super::html::safe_href(url) {
        url
    } else {
        "#"
    };
    let address = url.strip_prefix("mailto:").map(|a| a.split('?').next());
    let words = if address == Some(Some(title)) {
        super::html::email_words(title)
    } else {
        escape(title)
    };
    format!("<a href=\"{}\">{words}</a>", escape(href))
}

/// Whether a link's address is the page at `path` (on this site, written either way).
fn same_page(url: &str, path: &str, origin: &str) -> bool {
    let url = url.trim();
    let local = url
        .strip_prefix(origin.trim_end_matches('/'))
        .filter(|r| r.is_empty() || r.starts_with('/'))
        .unwrap_or(url);
    let local = local.split(['?', '#']).next().unwrap_or("");
    let local = if local.is_empty() { "/" } else { local };
    let trim = |p: &str| {
        let t = p.trim_end_matches('/');
        if t.is_empty() {
            "/".to_owned()
        } else {
            t.to_lowercase()
        }
    };
    local.starts_with('/') && trim(local) == trim(path)
}

/// A heading in the theme's own words: marked with their language when it is not the page's.
pub(super) fn heading_lang(id: Uuid, text: &str, lang_attr: &str) -> (String, String) {
    let hid = format!("s-{}", &id.simple().to_string()[20..]);
    (
        format!(" aria-labelledby=\"{hid}\""),
        format!("<h2 id=\"{hid}\"{lang_attr}>{}</h2>\n", escape(text)),
    )
}

fn heading(id: Uuid, text: &str) -> (String, String) {
    let hid = format!("s-{}", &id.simple().to_string()[20..]);
    (
        format!(" aria-labelledby=\"{hid}\""),
        format!("<h2 id=\"{hid}\">{}</h2>\n", escape(text)),
    )
}

/// One section as visitors see it (also used by the editor's accessibility check, C16).
pub async fn render_section(
    conn: &mut PgConnection,
    site_id: Uuid,
    s: &Section,
    fields: &[FieldDef],
    deps: &mut BTreeSet<String>,
) -> Result<String> {
    let v = &s.values;
    let class = s.section_type.replace('_', "-");
    let head = str_of(v, "heading");
    let (labelled, h2) = if head.is_empty() {
        (String::new(), String::new())
    } else {
        heading(s.id, head)
    };
    let (w, page_lang) = crate::theme::words::current();
    let display = if calendar::wanted(v) {
        crate::listings::Display::Calendar
    } else if v.get("first_only").and_then(Value::as_bool) == Some(true) {
        crate::listings::Display::First
    } else {
        crate::listings::Display::List
    };
    Ok(match s.section_type.as_str() {
        "text" => format!(
            "<div class=\"text\">{}</div>\n",
            super::html::drawn(str_of(v, "body"))
        ),
        "steps" => {
            let items: String = v
                .get("steps")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|t| format!("<li>{}</li>\n", steps::html(t)))
                .collect();
            format!("<section class=\"steps\"{labelled}>\n{h2}<ol>\n{items}</ol>\n</section>\n")
        }
        "image" => {
            crate::theme::image_html(conn, str_of(v, "image"), str_of(v, "caption"), deps).await?
        }
        "callout" => {
            let tone = str_of(v, "tone");
            let tone_words = match tone {
                "warning" => format!(
                    "<p class=\"tone\"><strong>{}</strong></p>\n",
                    w.html(w.warning, &page_lang)
                ),
                "good_news" => format!(
                    "<p class=\"tone\"><strong>{}</strong></p>\n",
                    w.html(w.good_news, &page_lang)
                ),
                _ => String::new(),
            };
            let link = v
                .get("link")
                .filter(|l| !l.is_null())
                .map(|l| format!("<p>{}</p>\n", link_html(l)))
                .unwrap_or_default();
            format!(
                "<aside class=\"callout callout-{}\"{labelled}>\n{tone_words}{h2}{}\n{link}</aside>\n",
                escape(tone),
                super::html::drawn(str_of(v, "message"))
            )
        }
        t if table::is_table(t, fields) => {
            let intro = str_of(v, "intro");
            let intro = if intro.trim().is_empty() {
                String::new()
            } else {
                format!("<p class=\"table-intro\">{}</p>\n", escape(intro))
            };
            let note = str_of(v, "note");
            let note = if note.is_empty() {
                String::new()
            } else {
                format!(
                    "<div class=\"table-note\">{}</div>\n",
                    super::html::drawn(note)
                )
            };
            // On unless it was turned off.
            let row_headers = v.get("row_headers").and_then(Value::as_bool) != Some(false);
            let table = table::html(&table::read(v.get(table::ROWS)), row_headers);
            format!(
                "<section class=\"table-section\"{labelled}>\n{h2}{intro}{table}{note}</section>\n"
            )
        }
        t if details::is_details(t, fields) => {
            details::section_alone(conn, site_id, s, deps).await?
        }
        "disclosure" if fields.iter().any(|f| f.name == "body") => {
            let open = if v.get("open").and_then(Value::as_bool) == Some(true) {
                " open"
            } else {
                ""
            };
            // The words alone in the summary, and no heading: browsers make a summary a button,
            // and a screen reader may drop a heading inside one.
            format!(
                "<details class=\"disclosure\"{open}><summary>{}</summary><div class=\"text\">{}</div></details>\n",
                escape(head),
                super::html::drawn(str_of(v, "body"))
            )
        }
        t if search_box::is_search_box(t, fields) => {
            let id = format!("q-{}", &s.id.simple().to_string()[20..]);
            let form = search_box::html(&id, str_of(v, "label"), str_of(v, "hint"), "", deps);
            if form.is_empty() {
                return Ok(String::new());
            }
            format!("<section class=\"search-section\"{labelled}>\n{h2}{form}</section>\n")
        }
        "contact" => {
            let (labelled, h2) = if head.trim().is_empty() {
                heading_lang(s.id, w.contact, &w.attr(&page_lang))
            } else {
                heading(s.id, head)
            };
            // In an element of its own, for a stylesheet to leave to screen readers alone.
            let label = |word: &str| {
                format!(
                    "<span class=\"contact-label\">{}:</span>",
                    w.html(word, &page_lang)
                )
            };
            let mut lines = format!(
                "<p><strong>{}</strong></p>\n<ul>\n",
                escape(str_of(v, "name"))
            );
            let address: Vec<String> = str_of(v, "address")
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(escape)
                .collect();
            if !address.is_empty() {
                lines.push_str(&format!(
                    "<li class=\"contact-address\">{} {}</li>\n",
                    label(w.address),
                    address.join("<br>")
                ));
            }
            let email = str_of(v, "email");
            if !email.is_empty() {
                lines.push_str(&format!(
                    "<li>{} {}</li>\n",
                    label(w.email),
                    super::html::email_link(email)
                ));
            }
            let phone = str_of(v, "phone");
            if !phone.is_empty() {
                lines.push_str(&format!(
                    "<li>{} <a href=\"tel:{}\">{}</a></li>\n",
                    label(w.phone),
                    escape(&table::tel(phone)),
                    escape(phone)
                ));
            }
            let hours = str_of(v, "hours");
            if !hours.is_empty() {
                lines.push_str(&format!("<li>{} {}</li>\n", label(w.hours), escape(hours)));
            }
            lines.push_str("</ul>\n");
            format!("<section class=\"contact\"{labelled}>\n{h2}{lines}</section>\n")
        }
        "listing" if !str_of(v, "listing").is_empty() => {
            let hid = format!("s-{}", &s.id.simple().to_string()[20..]);
            // The listing's own "how many" applies; the section's is for type-only listings.
            crate::listings::public_html(
                conn,
                site_id,
                str_of(v, "listing"),
                display,
                str_of(v, "filter").trim(),
                head,
                &hid,
                None,
                deps,
            )
            .await?
        }
        "listing" => {
            let type_name = str_of(v, "content_type");
            let limit = v
                .get("limit")
                .and_then(Value::as_i64)
                .unwrap_or(5)
                .clamp(1, 50);
            deps.insert(format!("listing:{type_name}"));
            if display == crate::listings::Display::Calendar {
                let hid = format!("s-{}", &s.id.simple().to_string()[20..]);
                let of_type = crate::listings::Listing {
                    content_type: Some(type_name.to_owned()),
                    ..Default::default()
                };
                if let Some(html) =
                    calendar::html(conn, site_id, &of_type, head, &hid, deps).await?
                {
                    return Ok(html);
                }
            }
            let rows: Vec<(String, String)> = timing::db(
                sqlx::query_as(
                    "SELECT i.path, r.title FROM content_item i
                       JOIN content_revision r ON r.id = i.published_revision_id
                      WHERE i.site_id = $1 AND i.type = $2
                        AND i.published_revision_id IS NOT NULL AND i.trashed_at IS NULL
                      ORDER BY i.published_at DESC LIMIT $3",
                )
                .bind(site_id)
                .bind(type_name)
                .bind(limit)
                .fetch_all(&mut *conn),
            )
            .await?;
            let list = if rows.is_empty() {
                "<p>Nothing here yet.</p>\n".to_string()
            } else {
                let li: String = rows
                    .iter()
                    .map(|(path, title)| {
                        format!(
                            "<li><p class=\"listing-title\"><a href=\"{}\">{}</a></p></li>\n",
                            escape(path),
                            escape(title)
                        )
                    })
                    .collect();
                format!("<ul class=\"listing-items\">\n{li}</ul>\n")
            };
            format!(
                "<section class=\"{}\"{labelled}>\n{h2}{list}</section>\n",
                crate::listings::section_class(Some(type_name))
            )
        }
        // Forms is turned off in Extend › Extensions: its sections draw nothing. The public
        // edition takes no submissions, so there they never draw.
        "form"
            if cfg!(not(feature = "manage"))
                || !crate::extensions::builtin::on(crate::extensions::builtin::FORMS) =>
        {
            String::new()
        }
        #[cfg(feature = "manage")]
        "form" => {
            let hid = format!("s-{}", &s.id.simple().to_string()[20..]);
            crate::forms::public::section(conn, site_id, str_of(v, "form"), head, &hid, deps)
                .await?
        }
        "related_links" => {
            // A page never lists itself as related (a shared section, or one copied across).
            let here: Option<(String, String)> = match crate::theme::current_item() {
                Some(id) => timing::db(
                    sqlx::query_as(
                        "SELECT i.path, s.origin FROM content_item i JOIN site s ON s.id = i.site_id
                          WHERE i.id = $1",
                    )
                    .bind(id)
                    .fetch_optional(&mut *conn),
                )
                .await?
                .map(|(path, origin)| (path, crate::sites::shown_origin(origin))),
                None => None,
            };
            let li: String = v
                .get("links")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|l| {
                    let url = l.get("url").and_then(Value::as_str).unwrap_or("");
                    !here
                        .as_ref()
                        .is_some_and(|(path, origin)| same_page(url, path, origin))
                })
                .map(|l| format!("<li>{}</li>\n", link_html(l)))
                .collect();
            if li.is_empty() {
                return Ok(String::new());
            }
            let (labelled, h2) = if head.is_empty() {
                heading_lang(s.id, w.related, &w.attr(&page_lang))
            } else {
                heading(s.id, head)
            };
            format!("<nav class=\"related-links\"{labelled}>\n{h2}<ul>\n{li}</ul>\n</nav>\n")
        }
        // An extension's section type (`hello.greeting`): drawn in its sandbox, or from the
        // fragment it drew before.
        t if t.contains('.') => crate::extensions::render_section(conn, site_id, s, deps).await?,
        _ => {
            // A site-built section type: its fields as a plain list of details.
            let mut out = format!(
                "<section class=\"section-{}\"{labelled}>\n{h2}",
                escape(&class)
            );
            for f in fields.iter().filter(|f| f.name != "heading") {
                if let Some(val) = v.get(&f.name).filter(|x| !x.is_null()) {
                    let html = render_value(conn, site_id, f, val, deps).await?;
                    if !html.is_empty() {
                        out.push_str(&format!(
                            "<div class=\"field-{}\">{html}</div>\n",
                            escape(&f.name)
                        ));
                    }
                }
            }
            out.push_str("</section>\n");
            out
        }
    })
}

/// A date field's value on a page: the day as listings write it (`Dec 14, 2026`) and, for a
/// date with a time, the time on the clock it was given in (`Dec 14, 2026, 6:30 pm`), in a
/// `<time>` that keeps the value itself. A value that does not read as a date is shown as it is.
fn date_html(s: &str, with_time: bool) -> String {
    let day = |d: &str| crate::listings::human_day(d);
    let shown = if with_time {
        chrono::DateTime::parse_from_rfc3339(s).ok().map(|t| {
            format!(
                "{}, {}",
                day(&t.format("%Y-%m-%d").to_string()),
                t.format("%-I:%M %P")
            )
        })
    } else {
        chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
            .ok()
            .map(|_| day(s))
    };
    match shown {
        Some(shown) => format!("<time datetime=\"{}\">{}</time>", escape(s), escape(&shown)),
        None => escape(s),
    }
}

/// One field value as HTML (for details and site-built sections).
pub(super) async fn render_value(
    conn: &mut PgConnection,
    site_id: Uuid,
    f: &FieldDef,
    v: &Value,
    deps: &mut BTreeSet<String>,
) -> Result<String> {
    if is_file_field(&f.kind) {
        return files_html(conn, v, deps).await;
    }
    if let Value::Array(items) = v {
        let mut parts = Vec::new();
        for item in items {
            let one = render_one(conn, site_id, f, item, deps).await?;
            if !one.is_empty() {
                parts.push(one);
            }
        }
        return Ok(parts.join(", "));
    }
    render_one(conn, site_id, f, v, deps).await
}

/// A field that holds files of the media library: "Image or file", or a reference to media.
fn is_file_field(k: &FieldKind) -> bool {
    matches!(
        k,
        FieldKind::Media
            | FieldKind::Reference {
                target: RefTarget::Media,
                ..
            }
    )
}

/// A file field's value, one file or several (docs/theme.md): each picture as a `<picture>`,
/// each other file as a link to it by its name, with its type and size
/// (`crate::theme::field_file`). One file is drawn alone, in the field's own wrapper; several
/// with a link among them are a list, `ul.files`, so a screen reader says how many there are.
/// Pictures alone stay as they were, one after another. A file that is not in the library any
/// more is left out, and a field left with none draws nothing.
async fn files_html(
    conn: &mut PgConnection,
    v: &Value,
    deps: &mut BTreeSet<String>,
) -> Result<String> {
    let values: Vec<&Value> = match v {
        Value::Array(items) => items.iter().collect(),
        one => vec![one],
    };
    let mut parts = Vec::new();
    let mut links = false;
    for id in values
        .into_iter()
        .filter_map(|x| x.as_str().and_then(|s| Uuid::parse_str(s).ok()))
    {
        match crate::theme::field_file(conn, id, "(min-width: 48rem) 22rem, 50vw", deps).await? {
            Some(crate::theme::FieldFile::Picture(html)) => parts.push(html),
            Some(crate::theme::FieldFile::Link(html)) => {
                links = true;
                parts.push(html);
            }
            None => {}
        }
    }
    if links && parts.len() > 1 {
        let items: String = parts.iter().map(|p| format!("<li>{p}</li>\n")).collect();
        return Ok(format!("<ul class=\"files\">\n{items}</ul>"));
    }
    Ok(parts.join(", "))
}

async fn render_one(
    conn: &mut PgConnection,
    site_id: Uuid,
    f: &FieldDef,
    v: &Value,
    deps: &mut BTreeSet<String>,
) -> Result<String> {
    Ok(match &f.kind {
        FieldKind::Text { .. } => table::text_or_link(v.as_str().unwrap_or("")),
        FieldKind::Date { with_time } => date_html(v.as_str().unwrap_or(""), *with_time),
        FieldKind::FormattedText { .. } => {
            super::html::drawn(v.as_str().unwrap_or("")).into_owned()
        }
        FieldKind::Number { decimals, show, .. } => v
            .as_f64()
            .map(|n| escape(&show.format(n, *decimals)))
            .unwrap_or_default(),
        FieldKind::Boolean => if v.as_bool() == Some(true) {
            "Yes"
        } else {
            "No"
        }
        .into(),
        FieldKind::Link => link_html(v),
        FieldKind::Email => super::html::email_link(v.as_str().unwrap_or("")),
        FieldKind::List { options } => {
            let s = v.as_str().unwrap_or("");
            escape(
                options
                    .iter()
                    .find(|o| o.value == s)
                    .map_or(s, |o| &o.label),
            )
        }
        FieldKind::Reference {
            target: RefTarget::Content,
            ..
        } => {
            let Some(id) = v.as_str().and_then(|s| Uuid::parse_str(s).ok()) else {
                return Ok(String::new());
            };
            deps.insert(format!("item:{id}"));
            let row: Option<(String, String)> = timing::db(
                sqlx::query_as(
                    "SELECT i.path, r.title FROM content_item i
                       JOIN content_revision r ON r.id = i.published_revision_id
                      WHERE i.id = $1 AND i.site_id = $2 AND i.trashed_at IS NULL",
                )
                .bind(id)
                .bind(site_id)
                .fetch_optional(&mut *conn),
            )
            .await?;
            row.map(|(path, title)| format!("<a href=\"{}\">{}</a>", escape(&path), escape(&title)))
                .unwrap_or_default()
        }
        FieldKind::Reference {
            target: RefTarget::Term,
            ..
        } => crate::theme::term_html(conn, v.as_str().unwrap_or(""), deps).await?,
        FieldKind::Reference {
            target: RefTarget::Media,
            ..
        }
        | FieldKind::Media => files_html(conn, v, deps).await?,
    })
}

// ---------------------------------------------------------------------------------------------
// Serving

/// `max-age` and `s-maxage` of a `Cache-Control`, at most `secs`: a cache in front of the site
/// must not keep a page past the moment it stops being right.
fn capped(control: &str, secs: i64) -> String {
    control
        .split(", ")
        .map(|part| match part.split_once('=') {
            Some((k @ ("max-age" | "s-maxage"), n)) => {
                let n: i64 = n.parse().unwrap_or(0);
                format!("{k}={}", n.min(secs.max(0)))
            }
            _ => part.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// `left`: the seconds the page is still right for, when it says which day it is.
fn page_response(html: String, etag: &str, left: Option<i64>, headers: &HeaderMap) -> Response {
    #[cfg(not(feature = "manage"))]
    let html = without_forms(html);
    response(html, "text/html; charset=utf-8", etag, left, headers)
}

/// A stored page or file as a response: `304` when the caller has it, and the `Cache-Control`
/// of the site's pages.
pub(crate) fn response(
    body: String,
    content_type: &'static str,
    etag: &str,
    left: Option<i64>,
    headers: &HeaderMap,
) -> Response {
    let mut res = if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag))
    {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let mut r = Response::new(Body::from(body));
        r.headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        r
    };
    let h = res.headers_mut();
    if let Ok(v) = HeaderValue::from_str(etag) {
        h.insert(header::ETAG, v);
    }
    // Settings › Speed and cache, once saved; until then, revalidate every time.
    let control = crate::settings::runtime::page_cache_control().unwrap_or(
        HeaderValue::from_static("public, max-age=0, must-revalidate"),
    );
    let control = match (left, control.to_str()) {
        (Some(secs), Ok(c)) => HeaderValue::from_str(&capped(c, secs)).unwrap_or(control),
        _ => control,
    };
    h.insert(header::CACHE_CONTROL, control);
    res
}

/// A page just drawn, as a response.
fn drawn_response(p: Rendered, headers: &HeaderMap) -> Response {
    let left = p
        .fresh_until
        .map(|t| (t - calendar::now_or(Utc::now())).num_seconds());
    page_response(p.html, &p.etag, left, headers)
}

/// The public edition takes no submissions: a stored page's forms (`<!--form:…-->` to
/// `<!--/form:…-->`, as `forms::public` marks them) are left out.
#[cfg(not(feature = "manage"))]
pub(crate) fn without_forms(mut html: String) -> String {
    while let Some(a) = html.find("<!--form:") {
        let Some(id_end) = html[a + 9..].find("-->") else {
            break;
        };
        let id = html[a + 9..a + 9 + id_end].to_owned();
        let close = format!("<!--/form:{id}-->");
        let Some(b) = html[a..].find(&close) else {
            break;
        };
        html.replace_range(a..a + b + close.len(), "");
    }
    html
}

/// The plain not-found page: for when the site's own cannot be drawn (no site yet, database
/// trouble), and the words of an error page.
pub(crate) fn not_found() -> Response {
    html_404(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Page not found</title></head>\
         <body><main><h1>Page not found</h1><p>There is no page at this address. <a href=\"/\">Go to the home page</a>.</p></main></body></html>"
            .to_owned(),
    )
}

fn html_404(html: String) -> Response {
    let mut r = Response::new(Body::from(html));
    *r.status_mut() = StatusCode::NOT_FOUND;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    r
}

/// The not-found page of `site` (404), in its frame, in the language of the address: `lang` is
/// the live language an address starts with (`/es/…`), `None` for the default. Drawn once per
/// site and language and kept in `not_found_page`, so a miss costs one lookup and random
/// addresses add no rows; [`invalidate`] drops it with the pages whose keys it shares. When it
/// cannot be drawn, the plain page.
async fn not_found_page(state: &AppState, site: Uuid, lang: Option<&str>) -> Response {
    match not_found_html(state, site, lang).await {
        Ok(html) => html_404(html),
        Err(p) => {
            tracing::error!(error = %p, "content: the not-found page could not be drawn");
            not_found()
        }
    }
}

async fn not_found_html(state: &AppState, site: Uuid, lang: Option<&str>) -> Result<String> {
    let key = lang.unwrap_or("");
    let kept: Option<String> = timing::db(
        sqlx::query_scalar("SELECT html FROM not_found_page WHERE site_id = $1 AND lang = $2")
            .bind(site)
            .bind(key)
            .fetch_optional(&state.db),
    )
    .await?;
    if let Some(html) = kept {
        return Ok(html);
    }
    let mut tx = state.db.begin().await?;
    let (html, deps) = draw_not_found(&mut tx, site, lang).await?;
    // Keep it. The public edition draws it each time and keeps nothing (its database is
    // read-only): this is not compiled there.
    #[cfg(not(feature = "manage"))]
    let _ = deps;
    #[cfg(feature = "manage")]
    {
        timing::db(
            sqlx::query(
                "INSERT INTO not_found_page (site_id, lang, html, dependencies) VALUES ($1, $2, $3, $4)
                 ON CONFLICT (site_id, lang) DO UPDATE SET
                    html = excluded.html, dependencies = excluded.dependencies, rendered_at = now()",
            )
            .bind(site)
            .bind(key)
            .bind(&html)
            .bind(&deps)
            .execute(&mut *tx),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(html)
}

/// Draws the not-found page: the site's frame (header, menus, footer, its stylesheet) around a
/// heading and a link home in the theme's own words, a search box, and the links of the site's
/// `popular` menu if it has one (`crate::theme::popular`). It is at no address, so nothing in it
/// is marked as the current page, with no canonical address and `noindex`.
async fn draw_not_found(
    conn: &mut PgConnection,
    site: Uuid,
    lang: Option<&str>,
) -> Result<(String, Vec<String>)> {
    let (name, origin): (String, String) = timing::db(
        sqlx::query_as("SELECT name, origin FROM site WHERE id = $1")
            .bind(site)
            .fetch_one(&mut *conn),
    )
    .await?;
    let origin = crate::sites::shown_origin(origin);
    let langs = super::languages::load(conn, site).await?;
    let default = langs.default_language().clone();
    let shown = lang
        .and_then(|code| langs.get(code))
        .filter(|l| l.live && !l.is_default)
        .unwrap_or(&default)
        .clone();
    // Menus, addresses and the theme's words follow the address's language, as on its pages.
    let ctx = Arc::new(crate::theme::PageLangCtx {
        lang: shown.code.clone(),
        chain: langs
            .chain(&shown.code)
            .into_iter()
            .filter(|l| !l.is_default)
            .map(|l| l.code.clone())
            .collect(),
        default: default.code.clone(),
        prefix: (!shown.is_default).then(|| shown.clone()),
    });
    let mut deps = BTreeSet::new();
    deps.insert(super::languages::KEY.to_owned());
    let w = crate::theme::words::for_lang(&shown.code);
    // ` lang="en"` where Baseline has no words in the page's language.
    let w_lang = w.attr(&shown.code);
    let head = format!(
        "<header class=\"page-head\"{w_lang}>\n<h1>{}</h1>\n<div class=\"summary\"><p>{} <a href=\"{}\">{}</a>.</p></div>\n</header>\n",
        escape(w.not_found),
        escape(w.not_found_text),
        escape(&ctx.localize("/")),
        escape(w.go_home)
    );
    let parts = crate::theme::PageParts {
        site_id: site,
        site_name: &name,
        origin: &origin,
        lang: &shown.code,
        type_name: crate::theme::NOT_FOUND_TYPE,
        title: w.not_found,
        description: w.not_found_text,
        path: "",
        body: "",
        search_title: "",
        share_image: None,
        i18n: Some(crate::theme::PageLang {
            alternates: &[],
            frame_lang: (!shown.is_default).then_some(default.code.as_str()),
            notice: None,
            public_path: "",
        }),
        not_found: true,
    };
    let html = crate::theme::PAGE_LANG
        .scope(ctx, async {
            // In the page's language, as its frame is.
            let search = search_box::html("q-not-found", "", "", "", &mut deps);
            let popular = crate::theme::popular::html(conn, site, &mut deps).await?;
            let body = format!("{head}{search}{popular}");
            let parts = crate::theme::PageParts {
                body: &body,
                ..parts
            };
            crate::theme::render_page(conn, &parts, &mut deps).await
        })
        .await?;
    Ok((html, deps.into_iter().collect()))
}

/// A redirect's target and status for `$1` (site) and `$2` (the old address), counting the hit.
#[cfg(feature = "manage")]
const REDIRECT_SQL: &str = "UPDATE redirect SET hits = hits + 1, last_hit_at = now()
                  WHERE site_id = $1 AND from_path = $2 RETURNING to_path, status_code";
/// The public edition looks redirects up without counting (its database is read-only).
#[cfg(not(feature = "manage"))]
const REDIRECT_SQL: &str =
    "SELECT to_path, status_code FROM redirect WHERE site_id = $1 AND from_path = $2";

pub(crate) fn redirect(to: &str, code: i16) -> Response {
    let status = if code == 302 {
        StatusCode::FOUND
    } else {
        StatusCode::MOVED_PERMANENTLY
    };
    let mut r = status.into_response();
    if let Ok(v) = HeaderValue::from_str(to) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    r
}

impl crate::manifest::Routes {
    /// Samples of what a visitor's address draws for the request and nothing stores, once
    /// `/{*path}` ([`serve`]) is mounted: another month of a calendar, a list narrowed to one
    /// value, a calendar's feed. The page is the reference seed's.
    pub(crate) fn drawn_on_request(self) -> Self {
        use crate::manifest::{Kind, Route};
        const PAGE: Route = Route {
            path: "/{*path}",
            params: &[("path", "meetings")],
            templates: &["crates/baseline/templates/theme/default/page.html"],
            ..Route::GET
        };
        self.sample(Route {
            query: "month=2027-06",
            ..PAGE
        })
        .sample(Route {
            query: "type=select-board",
            ..PAGE
        })
        .sample(Route {
            params: &[("path", "meetings/calendar.ics")],
            kind: Kind::Text,
            templates: &[],
            ..PAGE
        })
    }
}

/// The public site: the router's fallback for anything no other route claims.
pub async fn serve(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return not_found();
    }
    #[cfg(feature = "manage")]
    if let Some(r) = crate::forms::public::sent(&state, &uri).await {
        return r;
    }
    // `?page=N` (N ≥ 2): a later page of the page's listings; `?month=YYYY-MM`: a month of its
    // calendars.
    let view = View::asked(uri.query());
    // Extension code never runs while a visitor waits (`crate::extensions`).
    let res = crate::extensions::on_request_path(async {
        if super::ics::is_file(uri.path())
            && let Some(r) = super::ics::serve(&state, uri.path(), &headers).await?
        {
            return Ok(r);
        }
        if view != View::default()
            && let Some(r) = serve_listing_page(&state, uri.path(), view, &headers).await?
        {
            return Ok(r);
        }
        serve_inner(&state, uri.path(), &headers).await
    })
    .await;
    match res {
        Ok(r) => r,
        // The public edition, its database busy: 503 with `Retry-After`.
        #[cfg(not(feature = "manage"))]
        Err(p) if p.status == StatusCode::SERVICE_UNAVAILABLE => crate::public::limits::busy(),
        Err(p) => {
            tracing::error!(error = %p, path = uri.path(), "content: public page failed");
            let mut r = not_found();
            *r.status_mut() = p.status;
            r
        }
    }
}

/// The page at an address, drawn as `view` asks. `None` when there is none to draw: the address
/// alone says what is there then (a redirect, another form of it, nothing).
async fn serve_listing_page(
    state: &AppState,
    req_path: &str,
    view: View,
    headers: &HeaderMap,
) -> Result<Option<Response>> {
    let mut conn = state.db.acquire().await?;
    let site = super::items::current_site(&mut conn).await?;
    let langs = super::languages::load(&mut conn, site).await?;
    let (lang, req_path) = match langs.split_path(req_path) {
        Some((l, rest)) => (Some(l.code.clone()), rest),
        None => (None, req_path),
    };
    let item: Option<Uuid> = timing::db(
        sqlx::query_scalar(
            "SELECT id FROM content_item
              WHERE site_id = $2 AND path = $1
                AND published_revision_id IS NOT NULL AND trashed_at IS NULL",
        )
        .bind(req_path)
        .bind(site)
        .fetch_optional(&mut *conn),
    )
    .await?;
    if let Some(id) = item
        && let Some(p) = render_item_page(&mut conn, id, view, lang.as_deref()).await?
    {
        return Ok(Some(drawn_response(p, headers)));
    }
    Ok(None)
}

async fn serve_inner(state: &AppState, req_path: &str, headers: &HeaderMap) -> Result<Response> {
    // Hot path: one indexed lookup, on the request's site (`crate::sites`).
    #[allow(clippy::type_complexity)]
    let hit: Option<(String, String, Option<DateTime<Utc>>, DateTime<Utc>)> = timing::db(
        sqlx::query_as(
            "SELECT html, etag, fresh_until, now() FROM rendered_page
              WHERE site_id = COALESCE($2::uuid, site_only()) AND path = $1",
        )
        .bind(req_path)
        .bind(crate::sites::current())
        .fetch_optional(&state.db),
    )
    .await?;
    if let Some((html, etag, fresh_until, now)) = hit {
        let left = fresh_until.map(|t| (t - calendar::now_or(now)).num_milliseconds());
        // Drawn on a day that is over: a miss.
        if left.is_none_or(|ms| ms > 0) {
            return Ok(page_response(
                html,
                &etag,
                left.map(|ms| ms / 1000),
                headers,
            ));
        }
    }
    // Slow path: render on demand, then redirects, then the canonical form of the address.
    let mut tx = state.db.begin().await?;
    let site: Option<Uuid> = timing::db(
        sqlx::query_scalar("SELECT id FROM site WHERE id = COALESCE($1::uuid, site_only())")
            .bind(crate::sites::current())
            .fetch_optional(&mut *tx),
    )
    .await?;
    let Some(site_id) = site else {
        return Ok(not_found());
    };
    // Another language's address: /es/about.
    let langs = super::languages::load(&mut tx, site_id).await?;
    if let Some((lang, rest)) = langs.split_path(req_path) {
        let code = lang.code.clone();
        let rest = rest.to_owned();
        tx.commit().await?;
        return serve_translated(state, site_id, req_path, &code, &rest, headers).await;
    }
    let item: Option<Uuid> = timing::db(
        sqlx::query_scalar(
            "SELECT id FROM content_item
              WHERE site_id = $1 AND path = $2 AND published_revision_id IS NOT NULL
                AND trashed_at IS NULL",
        )
        .bind(site_id)
        .bind(req_path)
        .fetch_optional(&mut *tx),
    )
    .await?;
    if let Some(id) = item
        && let Some(page) = draw_for_visitor(&mut tx, id, None).await?.page()
    {
        tx.commit().await?;
        return Ok(drawn_response(page, headers));
    }
    if crate::extensions::builtin::on(crate::extensions::builtin::REDIRECTS)
        && let Ok(from) = path::normalise_legacy(req_path)
    {
        let hit: Option<(String, i16)> = timing::db(
            sqlx::query_as(REDIRECT_SQL)
                .bind(site_id)
                .bind(from)
                .fetch_optional(&mut *tx),
        )
        .await?;
        if let Some((to, code)) = hit {
            tx.commit().await?;
            return Ok(redirect(&to, code));
        }
    }
    tx.commit().await?;
    if let Ok(canon) = path::normalise(req_path)
        && canon != req_path
    {
        return Ok(redirect(&canon, 301));
    }
    Ok(not_found_page(state, site_id, None).await)
}

/// A miss on another language's address: draw it, or follow its original's redirects.
async fn serve_translated(
    state: &AppState,
    site_id: Uuid,
    req_path: &str,
    code: &str,
    rest: &str,
    headers: &HeaderMap,
) -> Result<Response> {
    if req_path.len() > 1 && req_path.ends_with('/') {
        return Ok(redirect(req_path.trim_end_matches('/'), 301));
    }
    let mut tx = state.db.begin().await?;
    let item: Option<Uuid> = timing::db(
        sqlx::query_scalar(
            "SELECT id FROM content_item
              WHERE site_id = $1 AND path = $2 AND published_revision_id IS NOT NULL
                AND trashed_at IS NULL",
        )
        .bind(site_id)
        .bind(rest)
        .fetch_optional(&mut *tx),
    )
    .await?;
    if let Some(id) = item {
        let out = draw_for_visitor(&mut tx, id, Some(code)).await?;
        tx.commit().await?;
        return Ok(match out {
            Outcome::Page(p) => drawn_response(p, headers),
            Outcome::Redirect(to) => redirect(&to, 302),
            Outcome::Gone => not_found_page(state, site_id, Some(code)).await,
        });
    }
    // An old address of the original: send visitors to the new one, in their language.
    if crate::extensions::builtin::on(crate::extensions::builtin::REDIRECTS)
        && let Ok(from) = path::normalise_legacy(rest)
    {
        let hit: Option<(String, i16)> = timing::db(
            sqlx::query_as(REDIRECT_SQL)
                .bind(site_id)
                .bind(from)
                .fetch_optional(&mut *tx),
        )
        .await?;
        if let Some((to, status)) = hit {
            tx.commit().await?;
            let to = if to.starts_with('/') {
                format!("/{code}{}", if to == "/" { "" } else { to.as_str() })
            } else {
                to
            };
            return Ok(redirect(&to, status));
        }
    }
    tx.commit().await?;
    if let Ok(canon) = path::normalise(rest)
        && canon != rest
    {
        return Ok(redirect(&format!("/{code}{canon}"), 301));
    }
    Ok(not_found_page(state, site_id, Some(code)).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(feature = "manage"))]
    #[test]
    fn the_public_edition_leaves_forms_out() {
        let page = "<main><p>Before</p><!--form:abc--><section class=\"form\"><form method=\"post\" action=\"/forms/abc\"></form></section><!--/form:abc--><p>After</p></main>";
        assert_eq!(
            without_forms(page.to_owned()),
            "<main><p>Before</p><p>After</p></main>"
        );
        assert_eq!(without_forms("<!--form:x-->".into()), "<!--form:x-->");
    }

    #[test]
    fn a_cache_keeps_a_page_no_longer_than_it_is_right() {
        let c = "public, max-age=0, s-maxage=900, must-revalidate";
        assert_eq!(capped(c, 3600), c);
        assert_eq!(
            capped(c, 60),
            "public, max-age=0, s-maxage=60, must-revalidate"
        );
        assert_eq!(
            capped(c, -5),
            "public, max-age=0, s-maxage=0, must-revalidate"
        );
        assert_eq!(capped("no-cache", 60), "no-cache");
    }

    #[test]
    fn an_address_asks_for_a_page_or_a_month() {
        let v = View::asked(Some("page=3&month=2027-01"));
        assert_eq!((v.page, v.month), (Some(3), Month::parse("2027-01")));
        let v = View::asked(Some("type=public-hearing&page=2"));
        assert_eq!(
            (v.page, v.narrow.as_deref()),
            (Some(2), Some("public-hearing"))
        );
        for plain in [
            "page=1",
            "page=0",
            "month=soon",
            "q=x",
            "",
            "type=",
            "type=%3Cb%3E",
            "type=A",
        ] {
            assert_eq!(View::asked(Some(plain)), View::default(), "{plain}");
        }
    }

    #[test]
    fn a_link_to_the_page_itself_is_recognised() {
        let o = "https://portalder.gov";
        assert!(same_page("/about", "/about", o));
        assert!(same_page("/About/", "/about", o));
        assert!(same_page("https://portalder.gov/about#team", "/about", o));
        assert!(!same_page("/about-us", "/about", o));
        assert!(!same_page("https://other.gov/about", "/about", o));
    }

    #[test]
    fn a_date_reads_as_on_a_listing_and_keeps_its_value() {
        assert_eq!(
            date_html("2026-12-14", false),
            "<time datetime=\"2026-12-14\">Dec 14, 2026</time>"
        );
        assert_eq!(
            date_html("2026-12-09T18:30:00-05:00", true),
            "<time datetime=\"2026-12-09T18:30:00-05:00\">Dec 9, 2026, 6:30 pm</time>",
            "the time on the clock it was given in"
        );
        assert_eq!(date_html("soon", false), "soon");
        assert_eq!(date_html("<b>", true), "&lt;b&gt;");
        assert_eq!(date_html("", false), "");
    }
}
