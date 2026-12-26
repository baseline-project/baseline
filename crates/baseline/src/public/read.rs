//! What the content API and MCP read: published pages only, in the words and fields a visitor
//! sees on them. No drafts, revisions, authors or item ids; media ids are on the pages already
//! (`data-media-id`), so they are shown. All in the request's site (`crate::sites`), in the
//! site's default language.
use super::limits::MAX_LIMIT;
use crate::content::details::{self, Details};
use crate::content::error::Result;
use crate::content::languages::SITE_LANG;
use crate::theme::PageLangCtx;
use crate::timing;
use serde::Serialize;
use serde_json::{Map, Value};
use sqlx::{PgConnection, PgPool};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct SummaryRow {
    path: String,
    title: String,
    type_name: String,
    fields: Value,
    published_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// One page in a list.
#[derive(Debug, Serialize)]
pub struct PageSummary {
    pub path: String,
    pub title: String,
    /// The content type's machine name (`page`, `news`).
    #[serde(rename = "type")]
    pub type_name: String,
    /// The summary as plain words.
    pub summary: String,
    pub published_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// A page as a visitor reads it.
#[derive(Debug, Serialize)]
pub struct Page {
    pub path: String,
    pub title: String,
    #[serde(rename = "type")]
    pub type_name: String,
    /// The summary as plain words.
    pub summary: String,
    pub published_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The page's main content as drawn (`<main>`'s inside), without forms.
    pub html: String,
    /// The same as plain text.
    pub text: String,
}

/// One section of a page, as drawn.
#[derive(Debug, Serialize)]
pub struct SectionView {
    #[serde(rename = "type")]
    pub section_type: String,
    pub heading: String,
    pub html: String,
}

/// A file shown on a published page.
#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct MediaView {
    pub id: Uuid,
    pub kind: String,
    pub mime: String,
    #[sqlx(skip)]
    pub url: String,
    #[serde(skip)]
    pub sha256: String,
    #[serde(skip)]
    pub ext: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub alt_text: String,
    pub caption: String,
    pub credit: String,
    /// For a file that is not a picture: the words pages show as the link to it
    /// (`media::Media::title`). Empty for a picture, whose words are its alt text.
    pub title: String,
    /// What a title falls back to; never shown.
    #[serde(skip)]
    pub filename: String,
}

/// A search result: a page, or a file on one.
#[derive(Debug, Serialize)]
pub struct Hit {
    /// The page's address; for a file, where the file is.
    pub path: String,
    pub title: String,
    pub summary: String,
    /// The content type's machine name (`meeting`), or `document` for a file.
    #[serde(rename = "type")]
    pub type_name: String,
    /// The type as visitors read it ("Meeting").
    pub type_label: String,
    /// The day in the page's date field, on the site's clock; null for a page without one.
    pub date: Option<chrono::NaiveDate>,
}

/// A page of results.
#[derive(Debug, Serialize)]
pub struct List<T> {
    pub items: Vec<T>,
    /// Pass as `cursor` for the next page; absent on the last.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

pub fn clamp_limit(limit: Option<i64>) -> i64 {
    limit.unwrap_or(20).clamp(1, MAX_LIMIT)
}

/// Drawn HTML as the API and MCP give it: no forms, and email addresses in one piece.
fn as_data(html: String) -> String {
    crate::content::html::without_email_breaks(crate::content::render::without_forms(html))
}

/// Plain words of formatted text.
fn plain(html: &str) -> String {
    crate::content::html::check(html)
        .map(|c| c.text)
        .unwrap_or_default()
}

const LIVE: &str = "i.site_id = COALESCE($1::uuid, site_only())
                AND i.published_revision_id IS NOT NULL AND i.trashed_at IS NULL";

/// Published pages, by address, after `cursor` (an address).
pub async fn pages(
    db: &PgPool,
    cursor: Option<&str>,
    limit: Option<i64>,
) -> Result<List<PageSummary>> {
    let cursor = cursor.filter(|c| !c.contains('\0'));
    let limit = clamp_limit(limit);
    let rows: Vec<SummaryRow> = timing::db(
        sqlx::query_as(&format!(
            "SELECT i.path, r.title, i.type AS type_name, r.field_values AS fields, i.published_at
               FROM content_item i JOIN content_revision r ON r.id = i.published_revision_id
              WHERE {LIVE} AND ($2::text IS NULL OR i.path > $2)
              ORDER BY i.path LIMIT $3"
        ))
        .bind(crate::sites::current())
        .bind(cursor)
        .bind(limit + 1)
        .fetch_all(db),
    )
    .await?;
    let more = rows.len() as i64 > limit;
    let items: Vec<PageSummary> = rows
        .into_iter()
        .take(limit as usize)
        .map(|r| PageSummary {
            summary: plain(
                r.fields
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            ),
            path: r.path,
            title: r.title,
            type_name: r.type_name,
            published_at: r.published_at,
        })
        .collect();
    let next = more.then(|| items.last().map(|p| p.path.clone())).flatten();
    Ok(List { items, next })
}

#[derive(sqlx::FromRow)]
struct Live {
    id: Uuid,
    site_id: Uuid,
    path: String,
    title: String,
    type_name: String,
    fields: Value,
    sections: Value,
    published_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The site's language, which the page is in.
    lang: String,
}

async fn live(conn: &mut PgConnection, path: &str) -> Result<Option<Live>> {
    // No address holds a NUL, and the database takes none.
    if path.contains('\0') {
        return Ok(None);
    }
    Ok(timing::db(
        sqlx::query_as(&format!(
            "SELECT i.id, i.site_id, i.path, r.title, i.type AS type_name,
                    r.field_values AS fields, r.sections, i.published_at, {SITE_LANG}
               FROM content_item i JOIN content_revision r ON r.id = i.published_revision_id
               JOIN site s ON s.id = i.site_id
              WHERE {LIVE} AND i.path = $2"
        ))
        .bind(crate::sites::current())
        .bind(path)
        .fetch_optional(&mut *conn),
    )
    .await?)
}

/// The inside of the page's `<main …>`, without forms.
fn main_of(html: &str) -> &str {
    let Some(open) = html.find("<main") else {
        return "";
    };
    let Some(start) = html[open..].find('>').map(|i| open + i + 1) else {
        return "";
    };
    let end = html[start..]
        .rfind("</main>")
        .map_or(html.len(), |i| start + i);
    html[start..end].trim()
}

/// The page at `path`, as drawn for visitors (the stored copy, or drawn now).
pub async fn page(db: &PgPool, path: &str) -> Result<Option<Page>> {
    let mut conn = db.acquire().await?;
    let Some(p) = live(&mut conn, path).await? else {
        return Ok(None);
    };
    // Not one drawn on a day that is over (`content::render`).
    let stored: Option<String> = timing::db(
        sqlx::query_scalar(
            "SELECT html FROM rendered_page WHERE site_id = $1 AND path = $2
                AND (fresh_until IS NULL OR fresh_until > now())",
        )
        .bind(p.site_id)
        .bind(&p.path)
        .fetch_optional(&mut *conn),
    )
    .await?;
    let html = match stored {
        Some(h) => h,
        None => crate::extensions::on_request_path(crate::content::render::draw_for_visitor(
            &mut conn, p.id, None,
        ))
        .await?
        .page()
        .map(|r| r.html)
        .unwrap_or_default(),
    };
    let body = as_data(main_of(&html).to_owned());
    Ok(Some(Page {
        text: plain(&body),
        html: body,
        summary: plain(
            p.fields
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or(""),
        ),
        path: p.path,
        title: p.title,
        type_name: p.type_name,
        published_at: p.published_at,
    }))
}

/// The sections of the page at `path`, each as drawn.
pub async fn sections(db: &PgPool, path: &str) -> Result<Option<Vec<SectionView>>> {
    let mut conn = db.acquire().await?;
    let Some(p) = live(&mut conn, path).await? else {
        return Ok(None);
    };
    // The words around an editor's are in the language of the page.
    let lang = PageLangCtx::site(&p.lang);
    let out = crate::theme::PAGE_LANG.scope(lang, drawn(&mut conn, p));
    Ok(Some(out.await?))
}

async fn drawn(conn: &mut PgConnection, p: Live) -> Result<Vec<SectionView>> {
    let list: Vec<crate::content::validate::Section> = serde_json::from_value(p.sections)?;
    let types = crate::content::types::section_types(&mut *conn).await?;
    let mut out = Vec::new();
    let mut deps = BTreeSet::new();
    // The page's own fields, for the first Details section it has.
    let mut own: Option<Details> = None;
    for s in &list {
        if s.section_type == "form" || s.section_type == "page_head" {
            continue;
        }
        let Some(st) = types.get(&s.section_type) else {
            continue;
        };
        let html = if details::is_details(&s.section_type, &st.fields) {
            if own.is_none() {
                let ct = crate::content::types::content_type(&mut *conn, &p.type_name).await?;
                let values = serde_json::from_value(p.fields.clone()).unwrap_or_default();
                own = ct.map(|ct| Details::new(p.id, ct, values));
            }
            match &own {
                Some(d) => {
                    crate::extensions::on_request_path(
                        d.section(&mut *conn, p.site_id, s, &mut deps),
                    )
                    .await?
                }
                None => String::new(),
            }
        } else {
            crate::extensions::on_request_path(crate::theme::CURRENT_ITEM.scope(
                p.id,
                crate::content::render::render_section(
                    &mut *conn, p.site_id, s, &st.fields, &mut deps,
                ),
            ))
            .await?
        };
        let heading = s
            .values
            .get("heading")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        out.push(SectionView {
            section_type: s.section_type.clone(),
            heading,
            html: as_data(html),
        });
    }
    Ok(out)
}

/// Files shown on published pages, by id, after `cursor` (an id).
///
/// Which files those are is kept in `published_media` (migration 1140) as pages change: a
/// live page that names the file's id in its fields or sections, or has it as its sharing
/// image. The list walks that table's key from one file to the next, so a page of the list
/// costs the same however many files and pages the site has, and however many pages show one
/// file.
pub async fn media(
    db: &PgPool,
    cursor: Option<Uuid>,
    limit: Option<i64>,
) -> Result<List<MediaView>> {
    let limit = clamp_limit(limit);
    // The first file after the cursor (or the first of all), then the one after it, and so
    // on: each step is one descent of the key.
    let after = if cursor.is_some() {
        "AND p.media_id > $2::uuid"
    } else {
        "AND $2::uuid IS NULL"
    };
    let mut rows: Vec<MediaView> = timing::db(
        sqlx::query_as(&format!(
            "WITH RECURSIVE shown (id, n) AS (
                 (SELECT p.media_id, 1
                    FROM published_media p
                   WHERE p.site_id = COALESCE($1::uuid, site_only()) {after}
                   ORDER BY p.media_id LIMIT 1)
                 UNION ALL
                 SELECT (SELECT p.media_id
                           FROM published_media p
                          WHERE p.site_id = COALESCE($1::uuid, site_only())
                            AND p.media_id > shown.id
                          ORDER BY p.media_id LIMIT 1),
                        shown.n + 1
                   FROM shown
                  WHERE shown.id IS NOT NULL AND shown.n < $3
             )
             SELECT m.id, m.kind, m.mime, m.sha256, m.ext, m.width, m.height, m.alt_text,
                    m.caption, m.credit, m.title, m.filename
               FROM shown JOIN media m ON m.id = shown.id
              ORDER BY m.id"
        ))
        .bind(crate::sites::current())
        .bind(cursor)
        .bind(limit + 1)
        .fetch_all(db),
    )
    .await?;
    let more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    for m in &mut rows {
        m.url = crate::media::keys::url(&crate::media::keys::original(&m.sha256, &m.ext));
        // As its link reads on the page: the title, or the name worked out from the file name.
        m.title = match (m.kind.as_str(), m.title.trim()) {
            ("image", _) => String::new(),
            (_, "") => crate::media::title_from_filename(&m.filename),
            (_, t) => t.to_owned(),
        };
    }
    let next = more
        .then(|| rows.last().map(|m| m.id.to_string()))
        .flatten();
    Ok(List { items: rows, next })
}

/// The site search over published pages: one page of 20, at most 50 pages. `type_name` keeps
/// one content type; `document` is the files on published pages, by their title, which are in
/// no other answer.
pub async fn search(
    db: &PgPool,
    q: &str,
    type_name: Option<&str>,
    page: i64,
) -> anyhow::Result<(Vec<Hit>, i64)> {
    use crate::search::visitors::{self, DOCUMENT, VisitorQuery};
    let page = page.clamp(1, 50);
    let type_name = crate::search::clean_type(type_name);
    let type_name = type_name.as_deref();
    let mut conn = db.acquire().await?;
    let found = visitors::search(
        &mut conn,
        &VisitorQuery {
            q,
            type_name,
            documents: type_name == Some(DOCUMENT),
            counts: false,
            newest: false,
            limit: 20,
            offset: (page - 1) * 20,
        },
    )
    .await?;
    // The site's clock, for a date with a time, and its language, for our word for a file.
    let site: Option<(String, String)> = if found
        .hits
        .iter()
        .any(|h| h.date.is_some() || h.type_label.is_empty())
    {
        timing::db(
            sqlx::query_as(&format!(
                "SELECT s.time_zone, {SITE_LANG}
                   FROM site s WHERE s.id = COALESCE($1::uuid, site_only())"
            ))
            .bind(crate::sites::current())
            .fetch_optional(&mut *conn),
        )
        .await?
    } else {
        None
    };
    let (zone, lang) = site.unwrap_or_else(|| ("UTC".into(), "en".into()));
    let zone = crate::fmt::tz(&zone);
    let document = crate::theme::words::for_lang(&lang).document;
    Ok((
        found
            .hits
            .into_iter()
            .map(|h| Hit {
                summary: h.summary().map(plain).unwrap_or_default(),
                date: h
                    .date
                    .as_deref()
                    .and_then(|d| crate::content::dates::day_of(d, &zone))
                    .map(|(d, _)| d),
                type_label: if h.type_label.is_empty() {
                    document.to_owned()
                } else {
                    h.type_label
                },
                path: h.path,
                title: h.title,
                type_name: h.type_name,
            })
            .collect(),
        found.total,
    ))
}

/// `Map` helper for MCP arguments.
pub fn arg<'a>(args: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    args.get(name).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    #[test]
    fn main_is_the_inside_of_main() {
        assert_eq!(
            super::main_of(
                "<body><header>x</header><main id=\"main\" tabindex=\"-1\">\n<h1>Hi</h1>\n</main><footer/></body>"
            ),
            "<h1>Hi</h1>"
        );
        assert_eq!(super::main_of("<p>no main</p>"), "");
    }
}
