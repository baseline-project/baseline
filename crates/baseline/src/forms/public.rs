//! Forms on public pages: the Form section's markup, `POST /forms/{id}`, the confirmation and
//! the rate limit.
//!
//! **The page stays static.** The section is rendered into the stored page like any other,
//! between `<!--form:<id>-->` markers. The form posts to `/forms/{id}`, the only dynamic part:
//!
//! | Outcome | Answer |
//! |---|---|
//! | Sent | `303` to `<page>?sent=<form id>#form-<id>`: the stored page with the confirmation spliced in place of the form ([`sent`], called by the public page handler) |
//! | Something to fix | `422`: the stored page with the form spliced back in, the error summary at its top linking to each question, each answer kept as typed |
//! | Too many from one address | `429`: the same, with the reason at the top |
//! | Token not ours, unknown or draft form | `303` back to the page (nothing kept) |
//! | Honeypot filled, or sent within two seconds of a fresh render | `303` as if sent (nothing kept) |
//!
//! Rules are checked on the server when the form arrives; a 600-byte inline script hides and
//! shows ruled questions as people answer, and without it every question shows with a line
//! saying when to answer it.
//!
//! **Rate limit.** Per address and form, in memory: [`limit`] posts in ten minutes
//! (`BASELINE_FORM_LIMIT`, default 20; 0 turns it off). Behind a proxy, set
//! `BASELINE_TRUST_PROXY=1` so the address is the visitor's, not the proxy's. With several
//! servers each counts on its own.
use super::{Entry, Form, Kind, Question, Upload, token};
use crate::AppState;
use crate::content::error::Result;
use crate::content::html::escape;
use crate::manifest::{Body, Route, Routes};
use crate::timing;
use askama::Template;
use axum::extract::{DefaultBodyLimit, FromRequest, Multipart, Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::post;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::{BTreeSet, HashMap};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Stands for the page's own path in a rendered section; `content::render` fills it in.
pub const PAGE_PLACEHOLDER: &str = "__BASELINE_FORM_PAGE__";

/// `baseline-loadtest id form 5`: the seeded "Website feedback" form (saved here only).
const SAMPLE_FORM: &str = "2ffea442-c24d-8e05-b763-c086b6011f5f";

pub fn routes(r: Routes) -> Routes {
    let r = super::api::routes(r);
    r.add(
        Route {
            path: "/forms/{id}",
            params: &[("id", SAMPLE_FORM)],
            // `$BASELINE_FORM_TOKEN` is a fresh token from `baseline form-token` in the gates
            // (baseline-loadtest fills it in): then this measures a real, stored submission.
            // Without it the token is refused, which answers 303 too.
            body: Some(Body {
                content_type: "application/x-www-form-urlencoded",
                data: "_page=%2Fservices%2Fwebsite-feedback&_t=$BASELINE_FORM_TOKEN&website=&qhelp01=Yes&qtext01=The+bus+times+page+is+great.",
            }),
            ..Route::POST
        },
        post(submit)
            .layer(DefaultBodyLimit::max(TOTAL_UPLOAD))
            // Off when Forms is turned off in Extend › Extensions.
            .layer(axum::middleware::from_fn(
                crate::extensions::builtin::gate_forms,
            )),
    )
}

/// The most one post may carry: two 25 MB files and the answers.
const TOTAL_UPLOAD: usize = 52_000_000;
/// The most a post without files may carry.
const TEXT_LIMIT: usize = 256 * 1024;

// ---------------------------------------------------------------------------------------------
// The section

struct Opt {
    id: String,
    value: String,
    checked: bool,
}

struct QView {
    id: String,
    kind: &'static str,
    label: String,
    help: String,
    optional: bool,
    error: String,
    /// `text`, `email`, `tel`, `date`.
    input_type: &'static str,
    autocomplete: &'static str,
    inputmode: &'static str,
    value: String,
    checked: bool,
    options: Vec<Opt>,
    accept: String,
    rule_src: String,
    rule_eq: String,
    rule_text: String,
    describedby: String,
}

#[derive(Template)]
#[template(path = "forms/form.html")]
struct SectionView<'a> {
    id: String,
    heading: &'a str,
    heading_id: &'a str,
    page: &'a str,
    token: String,
    honeypot: bool,
    multipart: bool,
    rules: bool,
    submit: &'a str,
    error_title: String,
    errors: Vec<(String, String)>,
    questions: Vec<QView>,
    /// Some questions are optional, so say once that the rest must be answered.
    say_required: bool,
}

#[derive(Template)]
#[template(path = "forms/sent.html")]
struct SentView<'a> {
    id: String,
    heading: &'a str,
    heading_id: &'a str,
    message: Vec<&'a str>,
    again: String,
    reference: &'a str,
}

/// What the form shows besides its questions: the visitor's answers and what to fix.
#[derive(Default)]
pub struct FormState<'a> {
    pub entry: Option<&'a Entry>,
    /// `(question id, message)`; an empty id is about the whole form.
    pub errors: Vec<(String, String)>,
    pub title: String,
}

/// File types a file question accepts, for `accept`.
fn accept() -> String {
    crate::media::sniff::ACCEPTED
        .iter()
        .filter(|t| {
            matches!(
                t.kind,
                crate::media::Kind::Image | crate::media::Kind::Document
            )
        })
        .map(|t| format!(".{}", t.ext))
        .collect::<Vec<_>>()
        .join(",")
}

fn question_view(f: &Form, q: &Question, st: &FormState<'_>) -> QView {
    let e = st.entry;
    let value = e.map(|e| e.get(&q.id).to_owned()).unwrap_or_default();
    let error = st
        .errors
        .iter()
        .find(|(k, _)| *k == q.id)
        .map(|(_, m)| m.clone())
        .unwrap_or_default();
    let (input_type, autocomplete, inputmode) = match q.kind {
        Kind::Email => ("email", "email", ""),
        Kind::Phone => ("tel", "tel", ""),
        Kind::Number => ("text", "off", "decimal"),
        Kind::Date => ("date", "off", ""),
        _ => ("text", "", ""),
    };
    let picked: Vec<&str> = e.map(|e| e.all(&q.id)).unwrap_or_default();
    let options = q
        .options
        .iter()
        .enumerate()
        .map(|(k, o)| Opt {
            id: format!("f-{}-{k}", q.id),
            value: o.clone(),
            checked: picked.contains(&o.as_str()),
        })
        .collect();
    let (rule_src, rule_eq, rule_text) = match &q.show_if {
        Some(r) => {
            let src = f.question(&r.question);
            let label = src.map_or(r.question.as_str(), |s| s.label.as_str());
            let text = match src.map(|s| s.kind) {
                Some(Kind::Checkbox) if r.equals.eq_ignore_ascii_case("yes") => {
                    format!("Answer this only if you ticked “{label}”.")
                }
                Some(Kind::Checkbox) => format!("Answer this only if you did not tick “{label}”."),
                _ if r.equals.trim().is_empty() => {
                    format!("Answer this only if you answered “{label}”.")
                }
                _ => format!(
                    "Answer this only if your answer to “{label}” is “{}”.",
                    r.equals
                ),
            };
            (r.question.clone(), r.equals.clone(), text)
        }
        None => Default::default(),
    };
    let mut described = Vec::new();
    if !q.help.is_empty() || !rule_text.is_empty() || q.kind == Kind::File {
        described.push(format!("f-{}-hint", q.id));
    }
    if !error.is_empty() {
        described.push(format!("f-{}-error", q.id));
    }
    let mut help = q.help.clone();
    if q.kind == Kind::File {
        let note = format!(
            "A photo, PDF or Office file, up to {} MB.",
            q.max_bytes() / 1_000_000
        );
        help = if help.is_empty() {
            note
        } else {
            format!("{help} {note}")
        };
        if st.entry.is_some() && !st.errors.is_empty() {
            help.push_str(" Files are not kept when something needs fixing: choose it again.");
        }
    }
    QView {
        id: q.id.clone(),
        kind: q.kind.as_str(),
        label: q.label.clone(),
        help,
        optional: !q.required,
        error,
        input_type,
        autocomplete,
        inputmode,
        checked: !value.is_empty(),
        value,
        options,
        accept: if q.kind == Kind::File {
            accept()
        } else {
            String::new()
        },
        rule_src,
        rule_eq,
        rule_text,
        describedby: described.join(" "),
    }
}

/// The section's markup for `f`, with a token made at `issued`.
pub fn form_html(
    f: &Form,
    heading: &str,
    heading_id: &str,
    page: &str,
    key: &[u8; 32],
    issued: i64,
    st: &FormState<'_>,
) -> String {
    let heading = if heading.trim().is_empty() {
        f.label.as_str()
    } else {
        heading
    };
    let errors: Vec<(String, String)> = st
        .errors
        .iter()
        .map(|(k, m)| {
            let href = match f.question(k) {
                Some(q) if q.kind.has_options() => format!("f-{k}-0"),
                Some(_) => format!("f-{k}"),
                None => format!("form-{}-submit", f.id.simple()),
            };
            (href, m.clone())
        })
        .collect();
    let v = SectionView {
        id: f.id.simple().to_string(),
        heading,
        heading_id,
        page,
        token: token::make(key, f.id, issued),
        honeypot: f.spam_check,
        multipart: f.has_files(),
        rules: f.has_rules(),
        submit: &f.submit_label,
        error_title: if !st.title.is_empty() {
            st.title.clone()
        } else if errors.len() == 1 {
            "Your answers were not sent. Fix this:".into()
        } else {
            format!(
                "Your answers were not sent. Fix these {} problems:",
                errors.len()
            )
        },
        errors,
        questions: f
            .questions
            .iter()
            .map(|q| question_view(f, q, st))
            .collect(),
        say_required: f.questions.iter().any(|q| q.required),
    };
    timing::render(&v).unwrap_or_else(|e| {
        tracing::error!(error = %e, "forms: section template failed");
        String::new()
    })
}

/// The Form section as stored in the page: nothing for a draft or a missing form.
pub async fn section(
    conn: &mut PgConnection,
    site: Uuid,
    name: &str,
    heading: &str,
    heading_id: &str,
    deps: &mut BTreeSet<String>,
) -> Result<String> {
    deps.insert(super::dep_key(name));
    deps.insert(super::ANY_FORM.into());
    let Some(row) = super::find(conn, site, name.trim()).await? else {
        return Ok(String::new());
    };
    let f = row.form();
    if f.status != super::Status::Published {
        return Ok(String::new());
    }
    let key = token::key(&mut *conn).await?;
    Ok(form_html(
        &f,
        heading,
        heading_id,
        PAGE_PLACEHOLDER,
        &key,
        chrono::Utc::now().timestamp(),
        &FormState::default(),
    ))
}

/// Fills in the page's path in its forms (`content::render` calls this for every page).
pub fn fill_page(body: &str, path: &str) -> String {
    if body.contains(PAGE_PLACEHOLDER) {
        body.replace(PAGE_PLACEHOLDER, &escape(path))
    } else {
        body.to_owned()
    }
}

// ---------------------------------------------------------------------------------------------
// Splicing into the stored page

fn markers(id: Uuid) -> (String, String) {
    let s = id.simple();
    (format!("<!--form:{s}-->"), format!("<!--/form:{s}-->"))
}

/// `page` with the form's section replaced by `section`, and the title prefixed. `None` when
/// the page doesn't hold the form.
fn splice(page: &str, id: Uuid, section: &str, title_prefix: &str) -> Option<String> {
    let (open, close) = markers(id);
    let a = page.find(&open)?;
    let b = page[a..].find(&close)? + a + close.len();
    let mut out = String::with_capacity(page.len() + section.len());
    out.push_str(&page[..a]);
    out.push_str(section);
    out.push_str(&page[b..]);
    if !title_prefix.is_empty() {
        out = out.replacen("<title>", &format!("<title>{title_prefix}"), 1);
    }
    // Answers and confirmations are never indexed.
    out = out.replacen(
        "<meta charset=\"utf-8\">",
        "<meta charset=\"utf-8\">\n<meta name=\"robots\" content=\"noindex\">",
        1,
    );
    Some(out)
}

/// The stored page at `path` (rendering it if it was dropped).
async fn page_html(db: &sqlx::PgPool, path: &str) -> Result<Option<String>> {
    let site = crate::sites::id(db).await?;
    let hit: Option<String> = timing::db(
        sqlx::query_scalar(
            "SELECT html FROM rendered_page
              WHERE site_id = $2 AND path = $1",
        )
        .bind(path)
        .bind(site)
        .fetch_optional(db),
    )
    .await?;
    if hit.is_some() {
        return Ok(hit);
    }
    let mut tx = db.begin().await?;
    let item: Option<Uuid> = timing::db(
        sqlx::query_scalar(
            "SELECT id FROM content_item
              WHERE site_id = $2 AND path = $1
                AND published_revision_id IS NOT NULL AND trashed_at IS NULL",
        )
        .bind(path)
        .bind(site)
        .fetch_optional(&mut *tx),
    )
    .await?;
    let Some(item) = item else { return Ok(None) };
    let page = crate::content::render::render_item(&mut tx, item).await?;
    tx.commit().await?;
    Ok(page.map(|p| p.html))
}

/// A page for the form alone, in the site's frame (when the page it came from is gone).
async fn bare_page(db: &sqlx::PgPool, f: &Form, section: &str) -> Result<String> {
    let mut c = db.acquire().await?;
    let site_id = crate::sites::id(&mut *c).await?;
    let site: (Uuid, String, String, String) = timing::db(
        sqlx::query_as(&format!(
            "SELECT s.id, s.name, s.origin, {} FROM site s WHERE s.id = $1",
            crate::content::languages::SITE_LANG
        ))
        .bind(site_id)
        .fetch_one(&mut *c),
    )
    .await?;
    let mut deps = BTreeSet::new();
    let path = format!("/forms/{}", f.id);
    let body = format!(
        "<header class=\"page-head\">\n<h1>{}</h1>\n</header>\n{section}",
        escape(&f.label)
    );
    let parts = crate::theme::PageParts {
        site_id: site.0,
        site_name: &site.1,
        origin: &site.2,
        lang: &site.3,
        type_name: "page",
        title: &f.label,
        description: &f.label,
        path: &path,
        body: &body,
        search_title: "",
        share_image: None,
        i18n: None,
        not_found: false,
    };
    crate::theme::PAGE_LANG
        .scope(
            crate::theme::PageLangCtx::site(&site.3),
            crate::theme::render_page(&mut c, &parts, &mut deps),
        )
        .await
}

fn html_response(status: StatusCode, html: String) -> Response {
    let mut r = (status, Html(html)).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// The page with `section` in place of the form, or the form on a page of its own.
async fn respond(
    db: &sqlx::PgPool,
    status: StatusCode,
    f: &Form,
    page: &str,
    section: &str,
    title_prefix: &str,
) -> Response {
    let spliced = match page_html(db, page).await {
        Ok(Some(html)) => splice(&html, f.id, section, title_prefix),
        Ok(None) => None,
        Err(e) => {
            tracing::warn!(error = %e, page, "forms: could not load the page");
            None
        }
    };
    let html = match spliced {
        Some(h) => h,
        None => match bare_page(db, f, section).await {
            Ok(h) => splice(&h, f.id, section, title_prefix).unwrap_or(h),
            Err(e) => {
                tracing::error!(error = %e, "forms: could not draw the form's page");
                return html_response(StatusCode::INTERNAL_SERVER_ERROR, String::new());
            }
        },
    };
    html_response(status, html)
}

/// The section's heading and its id, read back from the stored section.
fn heading_of(page: &str, id: Uuid) -> (String, String) {
    let (open, close) = markers(id);
    let Some(a) = page.find(&open) else {
        return Default::default();
    };
    let Some(len) = page[a..].find(&close) else {
        return Default::default();
    };
    let sec = &page[a..a + len];
    let grab = |pre: &str, end: char| -> Option<String> {
        let i = sec.find(pre)? + pre.len();
        Some(sec[i..].split(end).next()?.to_owned())
    };
    let hid = grab("aria-labelledby=\"", '"').unwrap_or_default();
    let text = grab(&format!("<h2 id=\"{hid}\">"), '<').unwrap_or_default();
    (unescape(&text), hid)
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&amp;", "&")
}

// ---------------------------------------------------------------------------------------------
// The confirmation

/// For the public page handler: `<page>?sent=<form id>` shows the page with the form's
/// confirmation in its place. `None` for anything else (served as usual).
pub async fn sent(state: &AppState, uri: &Uri) -> Option<Response> {
    let q = uri.query()?;
    let id = q
        .split('&')
        .find_map(|p| p.strip_prefix("sent="))
        .and_then(|v| Uuid::parse_str(v).ok())?;
    let mut c = state.db.acquire().await.ok()?;
    let row = super::by_id(&mut c, id).await.ok()??;
    drop(c);
    let f = row.form();
    let page = page_html(&state.db, uri.path()).await.ok()??;
    let (heading, hid) = heading_of(&page, f.id);
    // The reference, shown back only in its own shape (it is the visitor's own URL).
    let reference = q
        .split('&')
        .find_map(|p| p.strip_prefix("ref="))
        .and_then(super::reference_hex)
        .filter(|_| f.store)
        .map(|h| format!("{}-{}", h[..4].to_uppercase(), h[4..].to_uppercase()))
        .unwrap_or_default();
    let section = sent_html(&f, &heading, &hid, uri.path(), &reference);
    let html = splice(&page, f.id, &section, "Sent: ")?;
    Some(html_response(StatusCode::OK, html))
}

fn sent_html(f: &Form, heading: &str, heading_id: &str, page: &str, reference: &str) -> String {
    let heading = if heading.is_empty() {
        f.label.as_str()
    } else {
        heading
    };
    let hid = if heading_id.is_empty() {
        format!("form-{}-h", f.id.simple())
    } else {
        heading_id.to_owned()
    };
    timing::render(&SentView {
        id: f.id.simple().to_string(),
        heading,
        heading_id: &hid,
        message: f
            .confirmation
            .split("\n\n")
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect(),
        again: format!("{}#form-{}", escape(page), f.id.simple()),
        reference,
    })
    .unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// The rate limit

static LIMIT: LazyLock<u32> = LazyLock::new(|| {
    std::env::var("BASELINE_FORM_LIMIT")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(20)
});
const WINDOW: Duration = Duration::from_secs(600);

/// Posts allowed per address and form in ten minutes; 0 means no limit.
pub fn limit() -> u32 {
    *LIMIT
}

/// `(address, form)` → when its window started and how many posts since.
type Seen = HashMap<(String, Uuid), (Instant, u32)>;

static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Counts a post from `ip` to `form`; false once over the limit.
fn allow(ip: &str, form: Uuid) -> bool {
    let max = limit();
    if max == 0 {
        return true;
    }
    let now = Instant::now();
    let Ok(mut seen) = SEEN.lock() else {
        return true;
    };
    if seen.len() > 50_000 {
        seen.retain(|_, (start, _)| now.duration_since(*start) < WINDOW);
        // Still full: fifty thousand addresses in ten minutes is a flood no per-address
        // count will stop. Start again rather than grow without end.
        if seen.len() > 50_000 {
            seen.clear();
        }
    }
    let e = seen.entry((ip.to_owned(), form)).or_insert((now, 0));
    if now.duration_since(e.0) >= WINDOW {
        *e = (now, 0);
    }
    e.1 += 1;
    e.1 <= max
}

/// Posts with files being taken in right now. Each may hold [`TOTAL_UPLOAD`] in memory until
/// its files are stored, and anyone may send one, so only a few run at a time: the rest are
/// told to try again. (The count per address cannot do this alone: it is only checked once
/// the body, which carries the token, has been read.)
static UPLOADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const MAX_UPLOADS: usize = 4;

/// One of the [`MAX_UPLOADS`] places; given back when dropped.
struct UploadSlot;

impl UploadSlot {
    fn take() -> Option<Self> {
        use std::sync::atomic::Ordering::SeqCst;
        UPLOADS
            .try_update(SeqCst, SeqCst, |n| (n < MAX_UPLOADS).then_some(n + 1))
            .ok()
            .map(|_| UploadSlot)
    }
}

impl Drop for UploadSlot {
    fn drop(&mut self) {
        UPLOADS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn is_multipart(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("multipart/form-data"))
}

fn try_later(status: StatusCode, words: &'static str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        words,
    )
        .into_response()
}

// ---------------------------------------------------------------------------------------------
// The post

async fn read_entry(req: Request, multipart: bool) -> std::result::Result<Entry, StatusCode> {
    let is_multipart = is_multipart(req.headers());
    let mut e = Entry::default();
    if is_multipart {
        if !multipart {
            return Err(StatusCode::BAD_REQUEST);
        }
        let mut mp = Multipart::from_request(req, &())
            .await
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        while let Ok(Some(field)) = mp.next_field().await {
            let name = field.name().unwrap_or("").to_owned();
            match field.file_name().map(str::to_owned) {
                Some(filename) => {
                    let bytes = field
                        .bytes()
                        .await
                        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
                    e.files.push(Upload {
                        name,
                        filename,
                        bytes,
                    });
                }
                None => {
                    let text = field.text().await.map_err(|_| StatusCode::BAD_REQUEST)?;
                    e.values.push((name, text));
                }
            }
        }
    } else {
        // Read no more than a post without files may carry. (The route's own limit is the
        // size of two files; taking that much first let anyone make the server hold 52 MB
        // per request, for a form with no file question or no form at all.)
        let bytes = axum::body::to_bytes(req.into_body(), TEXT_LIMIT)
            .await
            .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        e.values = crate::admin::structure::Form::parse(&String::from_utf8_lossy(&bytes)).0;
    }
    Ok(e)
}

fn back(page: &str, id: Uuid) -> Response {
    let to = crate::admin::gate::safe_next(page).unwrap_or_else(|| "/".into());
    crate::admin::gate::see_other(&format!("{to}#form-{}", id.simple()))
}

/// To the page with the confirmation; `stored` gives the visitor its reference. A robot gets a
/// made-up one, so a dropped post looks like any other.
fn thanks(page: &str, id: Uuid, stored: Option<Uuid>) -> Response {
    let to = crate::admin::gate::safe_next(page).unwrap_or_else(|| "/".into());
    let path = to.split(['?', '#']).next().unwrap_or("/");
    let r = stored
        .map(|s| format!("&ref={}", super::reference(s)))
        .unwrap_or_default();
    crate::admin::gate::see_other(&format!("{path}?sent={id}{r}#form-{}", id.simple()))
}

fn client_ip(state: &AppState, headers: &HeaderMap, req: &Request) -> String {
    if let Some(ip) = crate::auth::config::forwarded_ip(headers, state.auth.config.trust_proxy) {
        return ip;
    }
    req.extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| c.0.ip().to_string())
        .unwrap_or_default()
}

/// `POST /forms/{id}`.
async fn submit(State(state): State<AppState>, Path(id): Path<String>, req: Request) -> Response {
    let headers = req.headers().clone();
    if let Err(r) = crate::admin::gate::same_origin(&headers, &state) {
        return r;
    }
    let ip = client_ip(&state, &headers, &req);
    let row = match Uuid::parse_str(&id) {
        Ok(id) => {
            let mut c = match state.db.acquire().await {
                Ok(c) => c,
                Err(e) => return crate::admin::gate::internal(e),
            };
            match super::by_id(&mut c, id).await {
                Ok(r) => r,
                Err(e) => return crate::admin::gate::internal(e),
            }
        }
        Err(_) => None,
    };
    let multipart = row.as_ref().is_some_and(|r| r.form().has_files());
    // A post with files is big before anything in it can be checked: count it against the
    // address first, and take one of the few places for the whole of this request.
    let _slot = if multipart && is_multipart(&headers) {
        let form = row.as_ref().map(|r| r.form().id).unwrap_or_default();
        if !allow(&format!("files:{ip}"), form) {
            return try_later(
                StatusCode::TOO_MANY_REQUESTS,
                "This form has been sent many times from your network. Wait ten minutes, then go back and send it again.",
            );
        }
        match UploadSlot::take() {
            Some(slot) => Some(slot),
            None => {
                return try_later(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "This form is busy. Go back and send it again in a minute.",
                );
            }
        }
    } else {
        None
    };
    let entry = match read_entry(req, multipart).await {
        Ok(e) => e,
        Err(s) => return s.into_response(),
    };
    let page = entry.get("_page").to_owned();
    let Some(row) = row else {
        // Gone, or never was: back to where they came from.
        return crate::admin::gate::see_other(
            &crate::admin::gate::safe_next(&page).unwrap_or_else(|| "/".into()),
        );
    };
    let f = row.form();
    if f.status != super::Status::Published {
        return back(&page, f.id);
    }
    let key = match token::key(&state.db).await {
        Ok(k) => k,
        Err(e) => return crate::admin::gate::internal(e),
    };
    let now = chrono::Utc::now().timestamp();
    let t = entry.get("_t");
    let issued = match token::check(&key, f.id, t, now) {
        token::Check::Bad => return back(&page, f.id),
        token::Check::Stale => {
            let st = FormState {
                entry: Some(&entry),
                errors: vec![(
                    String::new(),
                    "Check your answers and send them again.".into(),
                )],
                title: "This page was open a long time, so your answers were not sent.".into(),
            };
            return error_page(
                &state,
                &f,
                &page,
                &key,
                now,
                &st,
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await;
        }
        token::Check::Fresh(age) => {
            if f.spam_check && (age < token::MIN_AGE || !entry.get("website").is_empty()) {
                tracing::info!(form = %f.machine_name, age, "forms: a robot's post was dropped");
                return thanks(&page, f.id, f.store.then(Uuid::now_v7));
            }
            token::issued(t).unwrap_or(now)
        }
    };
    if !allow(&ip, f.id) {
        let st = FormState {
            entry: Some(&entry),
            errors: vec![(String::new(), "Wait ten minutes, then send it again.".into())],
            title: "This form has been sent many times from your network, so your answers were not sent."
                .into(),
        };
        return error_page(
            &state,
            &f,
            &page,
            &key,
            issued,
            &st,
            StatusCode::TOO_MANY_REQUESTS,
        )
        .await;
    }
    let checked = match super::validate(&f, &entry) {
        Ok(c) => c,
        Err(errors) => {
            let st = FormState {
                entry: Some(&entry),
                errors,
                title: String::new(),
            };
            return error_page(
                &state,
                &f,
                &page,
                &key,
                issued,
                &st,
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await;
        }
    };
    let page_path = crate::admin::gate::safe_next(&page)
        .map(|p| p.split(['?', '#']).next().unwrap_or("").to_owned())
        .unwrap_or_default();
    match super::work::accept(&state.db, &f, checked, &page_path).await {
        Ok(stored) => thanks(&page, f.id, stored),
        Err(e) => crate::admin::gate::internal(e),
    }
}

async fn error_page(
    state: &AppState,
    f: &Form,
    page: &str,
    key: &[u8; 32],
    issued: i64,
    st: &FormState<'_>,
    status: StatusCode,
) -> Response {
    let path = crate::admin::gate::safe_next(page)
        .map(|p| p.split(['?', '#']).next().unwrap_or("/").to_owned())
        .unwrap_or_else(|| "/".into());
    let stored = page_html(&state.db, &path).await.ok().flatten();
    let (heading, hid) = stored
        .as_deref()
        .map(|p| heading_of(p, f.id))
        .unwrap_or_default();
    let hid = if hid.is_empty() {
        format!("form-{}-h", f.id.simple())
    } else {
        hid
    };
    let section = form_html(f, &heading, &hid, &path, key, issued, st);
    respond(&state.db, status, f, &path, &section, "Error: ").await
}

/// For tests and the CLI: a token for `form` made now.
pub async fn fresh_token(db: &sqlx::PgPool, form: Uuid, age_secs: i64) -> sqlx::Result<String> {
    let key = token::key(db).await?;
    Ok(token::make(
        &key,
        form,
        chrono::Utc::now().timestamp() - age_secs,
    ))
}

/// `baseline form-token <form>`: a token for the named form, made a minute ago (old enough to
/// pass the too-fast check), for the load test's form post.
pub async fn cli_token(db: &sqlx::PgPool, name: &str) -> anyhow::Result<String> {
    let id: Uuid = sqlx::query_scalar(
        "SELECT id FROM form WHERE machine_name = $1 ORDER BY created_at LIMIT 1",
    )
    .bind(name)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| anyhow::anyhow!("there is no form called {name}"))?;
    Ok(fresh_token(db, id, 60).await?)
}

/// The answers of a stored submission, as `(question, text)` in the form's order (and any
/// answer to a question since removed, by its id).
pub fn answer_lines(f: &Form, answers: &Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = f
        .questions
        .iter()
        .map(|q| (q.label.clone(), super::answer_text(q, answers.get(&q.id))))
        .collect();
    if let Value::Object(m) = answers {
        for (k, v) in m {
            if f.question(k).is_none() {
                out.push((
                    format!("Removed question ({k})"),
                    match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    },
                ));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two sites, one in English and one in Spanish: a form on a page of its own is in its
    /// site's language, whichever site's languages were read last.
    #[tokio::test]
    async fn a_page_for_a_form_alone_is_in_its_sites_language() {
        let t = crate::sites::tests::two().await;
        sqlx::raw_sql(&format!(
            "DELETE FROM site_language WHERE site_id = '{0}';
             INSERT INTO site_language (site_id, code, name, native_name, is_default, live)
             VALUES ('{0}', 'es', 'Spanish', 'Español', true, true);",
            t.b
        ))
        .execute(&t.db)
        .await
        .unwrap();
        t.admin_of(t.b).await;
        let mut c = t.db.acquire().await.unwrap();
        for host in ["portalder.gov", "parks.portalder.gov"] {
            let (s, b) = t
                .send(
                    "POST",
                    host,
                    "/api/v1/forms",
                    Some(serde_json::json!({"label": "Ask us", "questions": [
                        {"id": "q", "kind": "short_text", "label": "Question"}]})),
                )
                .await;
            assert!(s.is_success(), "{b}");
        }
        for (site, last, lang) in [(t.a, t.b, "en"), (t.b, t.a, "es")] {
            let form = crate::sites::scope(site, super::super::list(&mut c, site))
                .await
                .unwrap()
                .remove(0)
                .form();
            crate::content::languages::load(&mut c, last).await.unwrap();
            let html = crate::sites::scope(site, bare_page(&t.db, &form, "<p>Sent.</p>"))
                .await
                .unwrap();
            let w = crate::theme::words::for_lang(lang);
            for part in [
                format!("<html lang=\"{lang}\""),
                format!("<a href=\"/\">{}</a>", w.home),
                format!(">{}</a>", w.skip),
            ] {
                assert!(html.contains(&part), "{part}: {html}");
            }
        }
    }

    #[test]
    fn splices_between_markers_only() {
        let id = Uuid::now_v7();
        let (a, b) = markers(id);
        let page = format!(
            "<html><head><meta charset=\"utf-8\"><title>T</title></head><body><p>x</p>{a}<section>old</section>{b}<p>y</p></body></html>"
        );
        let out = splice(&page, id, "NEW", "Error: ").unwrap();
        assert!(out.contains("<p>x</p>NEW<p>y</p>"));
        assert!(out.contains("<title>Error: T</title>"));
        assert!(out.contains("noindex"));
        assert!(splice(&page, Uuid::now_v7(), "NEW", "").is_none());
    }

    /// Only a few posts with files are held in memory at once.
    #[test]
    fn only_a_few_posts_with_files_at_a_time() {
        let held: Vec<UploadSlot> = std::iter::from_fn(UploadSlot::take).collect();
        assert!(held.len() <= MAX_UPLOADS && !held.is_empty());
        assert!(UploadSlot::take().is_none(), "full");
        drop(held);
        assert!(UploadSlot::take().is_some(), "places come back");
    }

    #[test]
    fn limit_counts_per_address_and_form() {
        let f = Uuid::now_v7();
        let max = limit();
        if max == 0 {
            return;
        }
        for _ in 0..max {
            assert!(allow("192.0.2.1", f));
        }
        assert!(!allow("192.0.2.1", f));
        assert!(allow("192.0.2.2", f));
        assert!(allow("192.0.2.1", Uuid::now_v7()));
    }
}
