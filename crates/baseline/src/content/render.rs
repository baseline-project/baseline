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
//! - **Serving.** A public GET is one primary-key lookup on `(site_id, path)` returning the
//!   stored HTML. Misses fall through to on-demand rendering, then redirects, then 404.

use super::error::{Problem, Result};
use super::html::escape;
use super::path;
use super::schema::{FieldDef, FieldKind, RefTarget};
use super::types;
use super::validate::Section;
use crate::AppState;
use crate::timing;
use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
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
        .fetch_all(conn),
    )
    .await?;
    Ok(Purge(
        rows.into_iter()
            .map(|(site_id, path)| PurgeTarget { site_id, path })
            .collect(),
    ))
}

/// After an item changes in a way visitors can see (publish, unpublish, archive, trash, new
/// address): drop its page and every page that shows it, then render it again if it is live.
pub async fn item_changed(
    conn: &mut PgConnection,
    site_id: Uuid,
    item_id: Uuid,
    type_name: &str,
) -> Result<Purge> {
    let purge = invalidate(
        conn,
        Some(site_id),
        &[format!("item:{item_id}"), format!("listing:{type_name}")],
    )
    .await?;
    render_item(conn, item_id).await?;
    Ok(purge)
}

// ---------------------------------------------------------------------------------------------
// Rendering

#[derive(askama::Template)]
#[template(path = "content/page.html")]
struct PageTemplate<'a> {
    lang: &'a str,
    site_name: &'a str,
    title: &'a str,
    description: &'a str,
    path: &'a str,
    body: &'a str,
}

/// A stored page.
#[derive(Debug)]
pub struct Rendered {
    pub path: String,
    pub html: String,
    pub etag: String,
    pub dependencies: Vec<String>,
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
}

/// Renders the published revision of an item and stores it. Returns `None` (and stores
/// nothing) when the item has nothing visitors can see.
pub async fn render_item(conn: &mut PgConnection, item_id: Uuid) -> Result<Option<Rendered>> {
    let row: Option<LiveRow> = timing::db(
        sqlx::query_as(
            "SELECT i.site_id, i.type AS type_name, i.path, r.id AS revision_id, r.title,
                    r.field_values, r.sections, s.name AS site_name
               FROM content_item i
               JOIN content_revision r ON r.id = i.published_revision_id
               JOIN site s ON s.id = i.site_id
              WHERE i.id = $1 AND i.trashed_at IS NULL",
        )
        .bind(item_id)
        .fetch_optional(&mut *conn),
    )
    .await?;
    let Some(row) = row else {
        timing::db(
            sqlx::query("DELETE FROM rendered_page WHERE item_id = $1")
                .bind(item_id)
                .execute(&mut *conn),
        )
        .await?;
        crate::admin::content::forget_checks(conn, item_id).await?;
        return Ok(None);
    };
    let ct = types::content_type(conn, &row.type_name)
        .await?
        .ok_or_else(|| Problem::not_found("Content type"))?;
    let section_types = types::section_types(conn).await?;
    let values: Map<String, Value> = serde_json::from_value(row.field_values)?;
    let sections: Vec<Section> = serde_json::from_value(row.sections)?;

    let mut deps = BTreeSet::new();
    deps.insert(format!("item:{item_id}"));
    deps.insert(format!("type:{}", row.type_name));

    let summary = values.get("summary").and_then(Value::as_str).unwrap_or("");
    let mut body = String::new();
    let head = {
        let mut h = format!(
            "<header class=\"page-head\">\n<h1>{}</h1>\n",
            escape(&row.title)
        );
        if !summary.is_empty() {
            // Formatted text, validated on save.
            h.push_str(&format!("<div class=\"summary\">{summary}</div>\n"));
        }
        h.push_str("</header>\n");
        h
    };
    if !sections.iter().any(|s| s.section_type == "page_head") {
        body.push_str(&head);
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
        body.push_str(&render_section(conn, row.site_id, s, &st.fields, &mut deps).await?);
    }
    // Item fields with no place in a section: shown as a short list of details.
    let details: Vec<&FieldDef> = ct
        .fields
        .iter()
        .filter(|f| f.name != "title" && f.name != "summary")
        .filter(|f| values.get(&f.name).is_some_and(|v| !v.is_null()))
        .collect();
    let mut dl = String::new();
    for f in details {
        let v = render_value(conn, f, &values[&f.name], &mut deps).await?;
        if !v.is_empty() {
            dl.push_str(&format!("<dt>{}</dt><dd>{v}</dd>\n", escape(&f.label)));
        }
    }
    if !dl.is_empty() {
        body.push_str(&format!(
            "<section class=\"details\" aria-label=\"Details\">\n<dl>\n{dl}</dl>\n</section>\n"
        ));
    }

    let description = super::html::check(summary)
        .map(|c| c.text.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    let html = timing::render(&PageTemplate {
        lang: "en",
        site_name: &row.site_name,
        title: &row.title,
        description: &description,
        path: &row.path,
        body: &body,
    })
    .map_err(|e| {
        tracing::error!(error = %e, "content: template failed");
        Problem::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "render",
            "The page could not be rendered",
        )
    })?;
    let etag = format!("\"{:016x}\"", fnv1a(html.as_bytes()));
    let deps: Vec<String> = deps.into_iter().collect();
    timing::db(
        sqlx::query("DELETE FROM rendered_page WHERE item_id = $1 AND path <> $2")
            .bind(item_id)
            .bind(&row.path)
            .execute(&mut *conn),
    )
    .await?;
    timing::db(
        sqlx::query(
            "INSERT INTO rendered_page (site_id, path, item_id, revision_id, html, etag, dependencies)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (site_id, path) DO UPDATE SET
                item_id = excluded.item_id, revision_id = excluded.revision_id, html = excluded.html,
                etag = excluded.etag, dependencies = excluded.dependencies, rendered_at = now()",
        )
        .bind(row.site_id)
        .bind(&row.path)
        .bind(item_id)
        .bind(row.revision_id)
        .bind(&html)
        .bind(&etag)
        .bind(&deps)
        .execute(&mut *conn),
    )
    .await?;
    crate::admin::content::record_checks(conn, row.site_id, item_id, row.revision_id, &html)
        .await?;
    Ok(Some(Rendered {
        path: row.path,
        html,
        etag,
        dependencies: deps,
    }))
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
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
    format!("<a href=\"{}\">{}</a>", escape(url), escape(title))
}

fn heading(id: Uuid, text: &str) -> (String, String) {
    let hid = format!("s-{}", &id.simple().to_string()[..12]);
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
    Ok(match s.section_type.as_str() {
        "text" => format!("<div class=\"text\">{}</div>\n", str_of(v, "body")),
        "steps" => {
            let items: String = v
                .get("steps")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|t| format!("<li>{}</li>\n", escape(t)))
                .collect();
            format!("<section class=\"steps\"{labelled}>\n{h2}<ol>\n{items}</ol>\n</section>\n")
        }
        "image" => {
            let caption = str_of(v, "caption");
            let id = v
                .get("image")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok());
            let media: Option<crate::media::Media> = match id {
                Some(id) => {
                    deps.insert(format!("media:{id}"));
                    timing::db(
                        sqlx::query_as(&format!(
                            "SELECT {} FROM media WHERE id = $1",
                            crate::media::COLUMNS
                        ))
                        .bind(id)
                        .fetch_optional(&mut *conn),
                    )
                    .await?
                }
                None => None,
            };
            let figcaption = if caption.is_empty() {
                String::new()
            } else {
                format!("<figcaption>{}</figcaption>", escape(caption))
            };
            match media {
                Some(m) => format!(
                    "<figure class=\"image\" data-media-id=\"{}\">{}{figcaption}</figure>\n",
                    m.id,
                    crate::media::html::picture(
                        &m,
                        &crate::media::html::Pic::new("(min-width: 44rem) 44rem, 100vw")
                    )
                ),
                // No file (not chosen, or deleted): the caption alone, or nothing.
                None if caption.is_empty() => "<!-- image -->\n".to_string(),
                None => format!("<figure class=\"image\">{figcaption}</figure>\n"),
            }
        }
        "callout" => {
            let tone = str_of(v, "tone");
            let tone_words = match tone {
                "warning" => "<p class=\"tone\"><strong>Warning</strong></p>\n",
                "good_news" => "<p class=\"tone\"><strong>Good news</strong></p>\n",
                _ => "",
            };
            let link = v
                .get("link")
                .filter(|l| !l.is_null())
                .map(|l| format!("<p>{}</p>\n", link_html(l)))
                .unwrap_or_default();
            format!(
                "<aside class=\"callout callout-{}\"{labelled}>\n{tone_words}{h2}{}\n{link}</aside>\n",
                escape(tone),
                str_of(v, "message")
            )
        }
        "contact" => {
            let (labelled, h2) = heading(s.id, "Contact");
            let mut lines = format!(
                "<p><strong>{}</strong></p>\n<ul>\n",
                escape(str_of(v, "name"))
            );
            let email = str_of(v, "email");
            if !email.is_empty() {
                lines.push_str(&format!(
                    "<li>Email: <a href=\"mailto:{0}\">{0}</a></li>\n",
                    escape(email)
                ));
            }
            let phone = str_of(v, "phone");
            if !phone.is_empty() {
                let digits: String = phone
                    .chars()
                    .filter(|c| c.is_ascii_digit() || *c == '+')
                    .collect();
                lines.push_str(&format!(
                    "<li>Phone: <a href=\"tel:{}\">{}</a></li>\n",
                    escape(&digits),
                    escape(phone)
                ));
            }
            let hours = str_of(v, "hours");
            if !hours.is_empty() {
                lines.push_str(&format!("<li>Hours: {}</li>\n", escape(hours)));
            }
            lines.push_str("</ul>\n");
            format!("<section class=\"contact\"{labelled}>\n{h2}{lines}</section>\n")
        }
        "listing" => {
            let type_name = str_of(v, "content_type");
            let limit = v
                .get("limit")
                .and_then(Value::as_i64)
                .unwrap_or(5)
                .clamp(1, 50);
            deps.insert(format!("listing:{type_name}"));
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
                            "<li><a href=\"{}\">{}</a></li>\n",
                            escape(path),
                            escape(title)
                        )
                    })
                    .collect();
                format!("<ul>\n{li}</ul>\n")
            };
            format!("<section class=\"listing\"{labelled}>\n{h2}{list}</section>\n")
        }
        "related_links" => {
            let li: String = v
                .get("links")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|l| format!("<li>{}</li>\n", link_html(l)))
                .collect();
            let (labelled, h2) = heading(s.id, if head.is_empty() { "Related" } else { head });
            format!("<nav class=\"related-links\"{labelled}>\n{h2}<ul>\n{li}</ul>\n</nav>\n")
        }
        _ => {
            // A site-built section type: its fields as a plain list of details.
            let mut out = format!(
                "<section class=\"section-{}\"{labelled}>\n{h2}",
                escape(&class)
            );
            for f in fields.iter().filter(|f| f.name != "heading") {
                if let Some(val) = v.get(&f.name).filter(|x| !x.is_null()) {
                    let html = render_value(conn, f, val, deps).await?;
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

/// One field value as HTML (for details and site-built sections).
async fn render_value(
    conn: &mut PgConnection,
    f: &FieldDef,
    v: &Value,
    deps: &mut BTreeSet<String>,
) -> Result<String> {
    if let Value::Array(items) = v {
        let mut parts = Vec::new();
        for item in items {
            let one = render_one(conn, f, item, deps).await?;
            if !one.is_empty() {
                parts.push(one);
            }
        }
        return Ok(parts.join(", "));
    }
    render_one(conn, f, v, deps).await
}

async fn render_one(
    conn: &mut PgConnection,
    f: &FieldDef,
    v: &Value,
    deps: &mut BTreeSet<String>,
) -> Result<String> {
    Ok(match &f.kind {
        FieldKind::Text { .. } | FieldKind::Date { .. } => escape(v.as_str().unwrap_or("")),
        FieldKind::FormattedText { .. } => v.as_str().unwrap_or("").to_string(),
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
        FieldKind::Email => {
            let e = escape(v.as_str().unwrap_or(""));
            format!("<a href=\"mailto:{e}\">{e}</a>")
        }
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
                      WHERE i.id = $1 AND i.trashed_at IS NULL",
                )
                .bind(id)
                .fetch_optional(&mut *conn),
            )
            .await?;
            row.map(|(path, title)| format!("<a href=\"{}\">{}</a>", escape(&path), escape(&title)))
                .unwrap_or_default()
        }
        // TODO(taxonomy, media): render once those tables exist.
        FieldKind::Reference { .. } | FieldKind::Media => String::new(),
    })
}

// ---------------------------------------------------------------------------------------------
// Serving

fn page_response(html: String, etag: &str, headers: &HeaderMap) -> Response {
    let mut res = if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag))
    {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let mut r = Response::new(Body::from(html));
        r.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        r
    };
    let h = res.headers_mut();
    if let Ok(v) = HeaderValue::from_str(etag) {
        h.insert(header::ETAG, v);
    }
    // Settings › Speed and cache, once saved; until then, revalidate every time.
    h.insert(
        header::CACHE_CONTROL,
        crate::admin::settings::runtime::page_cache_control().unwrap_or(HeaderValue::from_static(
            "public, max-age=0, must-revalidate",
        )),
    );
    res
}

fn not_found() -> Response {
    let mut r = Response::new(Body::from(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Page not found</title></head>\
         <body><main><h1>Page not found</h1><p>There is no page at this address. <a href=\"/\">Go to the home page</a>.</p></main></body></html>",
    ));
    *r.status_mut() = StatusCode::NOT_FOUND;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    r
}

fn redirect(to: &str, code: i16) -> Response {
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
    match serve_inner(&state, uri.path(), &headers).await {
        Ok(r) => r,
        Err(p) => {
            tracing::error!(error = %p, path = uri.path(), "content: public page failed");
            let mut r = not_found();
            *r.status_mut() = p.status;
            r
        }
    }
}

async fn serve_inner(state: &AppState, req_path: &str, headers: &HeaderMap) -> Result<Response> {
    // Hot path: one indexed lookup.
    // TODO(sites): resolve the site from the Host header once there is more than one.
    let hit: Option<(String, String)> = timing::db(
        sqlx::query_as(
            "SELECT html, etag FROM rendered_page
              WHERE site_id = (SELECT id FROM site ORDER BY created_at, id LIMIT 1) AND path = $1",
        )
        .bind(req_path)
        .fetch_optional(&state.db),
    )
    .await?;
    if let Some((html, etag)) = hit {
        return Ok(page_response(html, &etag, headers));
    }
    // Slow path: render on demand, then redirects, then the canonical form of the address.
    let mut tx = state.db.begin().await?;
    let site: Option<Uuid> = timing::db(
        sqlx::query_scalar("SELECT id FROM site ORDER BY created_at, id LIMIT 1")
            .fetch_optional(&mut *tx),
    )
    .await?;
    let Some(site_id) = site else {
        return Ok(not_found());
    };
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
        && let Some(page) = render_item(&mut tx, id).await?
    {
        tx.commit().await?;
        return Ok(page_response(page.html, &page.etag, headers));
    }
    if let Ok(from) = path::normalise_legacy(req_path) {
        let hit: Option<(String, i16)> = timing::db(
            sqlx::query_as(
                "UPDATE redirect SET hits = hits + 1, last_hit_at = now()
                  WHERE site_id = $1 AND from_path = $2 RETURNING to_path, status_code",
            )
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
    Ok(not_found())
}
