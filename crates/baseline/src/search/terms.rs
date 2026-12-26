//! What visitors searched for on the public site (R06), and the public search page that counts it.
//!
//! - `GET /search?q=` is the site search: published pages, by their published revision alone,
//!   and the files on them by their title, ranked by [`visitors`] (with the site's synonyms and
//!   pinned results). Each result says its type and its date. `&type=` keeps one type.
//! - Each search adds one to its term's count for the day, on the request's site
//!   (`crate::sites`), in `search_term_day` (migration 0900),
//!   with whether it found nothing. Only the words are kept: no address, cookie, session or
//!   time of day, and terms that look like an email address or a phone or card number are not
//!   kept at all. Rows go when Privacy and retention says activity logs go (`checks::retention`).
//! - [`most_searched`] and [`found_nothing`] are what R06 and `reports.search_terms` show.
use super::visitors::{self, DOCUMENT, Found, TypeCount, VisitorQuery};
use crate::AppState;
use crate::content::dates::{self, When};
use crate::content::html::escape;
use crate::content::languages::SITE_LANG;
use crate::content::schema::FieldDef;
use crate::listings::calendar;
use crate::manifest::{Route, Routes};
use crate::theme::PageLangCtx;
use crate::theme::words::{self, Words};
use crate::timing;
use axum::{
    extract::{Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use jiff::tz::TimeZone;
use serde::Deserialize;
use sqlx::{PgConnection, PgPool};
use std::collections::{BTreeSet, HashMap};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use uuid::Uuid;

/// The periods R06 offers, in days.
pub const PERIODS: &[(i64, &str)] = &[
    (7, "Last 7 days"),
    (30, "Last 30 days"),
    (90, "Last 90 days"),
    (365, "Last year"),
];

/// The period's words, for a number of days R06 offers (30 otherwise).
pub fn period(days: i64) -> (i64, &'static str) {
    PERIODS
        .iter()
        .copied()
        .find(|(d, _)| *d == days)
        .unwrap_or((30, "Last 30 days"))
}

/// The term as it is counted: lower case, spaces collapsed, at most 100 characters. `None` for
/// nothing, or for something that may identify a person (an email address, or seven or more
/// digits: a phone, card or account number).
pub fn term_of(q: &str) -> Option<String> {
    let t: String = q
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
        .chars()
        .take(100)
        .collect();
    let digits = t.chars().filter(char::is_ascii_digit).count();
    if t.is_empty() || t.contains('@') || digits >= 7 {
        return None;
    }
    Some(t)
}

/// How long a counted search waits before it is written. Searches for the same term on the same
/// site in that time become one write.
pub const FLUSH_AFTER: Duration = Duration::from_secs(2);

/// One term's searches not yet written.
#[derive(Default)]
struct Count {
    searches: i64,
    empty: i64,
    /// What the latest search found.
    results: i32,
}

struct Pending {
    db: PgPool,
    counts: HashMap<(Uuid, String), Count>,
}

/// Counted searches waiting to be written, per database (the tests run many at once).
static PENDING: LazyLock<Mutex<HashMap<String, Pending>>> = LazyLock::new(Default::default);

fn database(db: &PgPool) -> String {
    db.connect_options()
        .get_database()
        .unwrap_or_default()
        .to_owned()
}

/// Counts one search for `q` on `site` that found `results`.
///
/// The count is kept in memory and written within [`FLUSH_AFTER`], one upsert for all the terms
/// searched meanwhile. Writing it on the request would make every search for a popular term wait
/// on the one `(site, day, term)` row, and on a commit, in turn. A crash loses at most those few
/// seconds of counts; a clean shutdown writes them ([`flush_all`]).
pub fn record(db: &PgPool, site: Uuid, q: &str, results: i64) {
    let Some(term) = term_of(q) else {
        return;
    };
    let key = database(db);
    let first = {
        let mut all = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        let p = all.entry(key.clone()).or_insert_with(|| Pending {
            db: db.clone(),
            counts: HashMap::new(),
        });
        let first = p.counts.is_empty();
        let c = p.counts.entry((site, term)).or_default();
        c.searches += 1;
        c.empty += i64::from(results == 0);
        c.results = results.clamp(0, i32::MAX as i64) as i32;
        first
    };
    if first {
        tokio::spawn(async move {
            tokio::time::sleep(FLUSH_AFTER).await;
            if let Err(e) = flush_database(&key).await {
                tracing::warn!(error = %e, "search terms: writing counts failed");
            }
        });
    }
}

/// Writes this database's counted searches now (tests, and before reading them back).
pub async fn flush(db: &PgPool) -> sqlx::Result<()> {
    flush_database(&database(db)).await
}

/// Writes every counted search now: on shutdown.
pub async fn flush_all() {
    let keys: Vec<String> = PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .keys()
        .cloned()
        .collect();
    for k in keys {
        if let Err(e) = flush_database(&k).await {
            tracing::warn!(error = %e, "search terms: writing counts failed");
        }
    }
}

/// One flush at a time, so a flush (before a report reads) waits for one already writing.
static FLUSHING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn flush_database(key: &str) -> sqlx::Result<()> {
    let _one = FLUSHING.lock().await;
    let (db, counts) = {
        let mut all = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        match all.get_mut(key) {
            Some(p) if !p.counts.is_empty() => (p.db.clone(), std::mem::take(&mut p.counts)),
            _ => return Ok(()),
        }
    };
    let n = counts.len();
    let (mut sites, mut terms) = (Vec::with_capacity(n), Vec::with_capacity(n));
    let (mut searches, mut empty, mut results) = (
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
    );
    for ((site, term), c) in counts {
        sites.push(site);
        terms.push(term);
        searches.push(c.searches);
        empty.push(c.empty);
        results.push(c.results);
    }
    sqlx::query(
        "INSERT INTO search_term_day (site_id, day, term, searches, empty, results)
         SELECT s, current_date, t, n, e, r
           FROM unnest($1::uuid[], $2::text[], $3::bigint[], $4::bigint[], $5::int[]) AS u(s, t, n, e, r)
         ON CONFLICT (site_id, day, term) DO UPDATE SET
             searches = search_term_day.searches + excluded.searches,
             empty = search_term_day.empty + excluded.empty, results = excluded.results",
    )
    .bind(sites)
    .bind(terms)
    .bind(searches)
    .bind(empty)
    .bind(results)
    .execute(&db)
    .await?;
    Ok(())
}

/// A term and how many times it was searched in the period.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Term {
    pub term: String,
    pub count: i64,
    /// A published page's title is close to it, so a synonym would likely help (R06 offers
    /// "Add a synonym"); otherwise the site may need a page ("Create a page"). Only for
    /// [`found_nothing`].
    pub near: bool,
    /// Its latest search found nothing (R06 marks it "No results" under Most searched).
    pub nothing: bool,
}

/// The most searched terms in the last `days` days, most first.
pub async fn most_searched(
    db: &PgPool,
    site: Uuid,
    days: i64,
    limit: i64,
) -> sqlx::Result<Vec<Term>> {
    // What was searched in the last few seconds too.
    flush(db).await?;
    let rows: Vec<(String, i64, bool)> = timing::db(
        sqlx::query_as(
            "SELECT term, sum(searches)::bigint, (array_agg(results ORDER BY day DESC))[1] = 0
               FROM search_term_day
              WHERE site_id = $3 AND day > current_date - $1::int
              GROUP BY term ORDER BY 2 DESC, term LIMIT $2",
        )
        .bind(days as i32)
        .bind(limit)
        .bind(site)
        .fetch_all(db),
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|(term, count, nothing)| Term {
            term,
            count,
            near: false,
            nothing,
        })
        .collect())
}

/// Terms whose searches found nothing in the last `days` days, most first. A term counts while
/// its latest search still finds nothing (a synonym, pin or new page clears it).
pub async fn found_nothing(
    db: &PgPool,
    site: Uuid,
    days: i64,
    limit: i64,
) -> sqlx::Result<Vec<Term>> {
    // What was searched in the last few seconds too.
    flush(db).await?;
    let rows: Vec<(String, i64, bool)> = timing::db(
        sqlx::query_as(
            "WITH t AS (
                SELECT term, sum(empty)::bigint AS n,
                       (array_agg(results ORDER BY day DESC))[1] AS latest
                  FROM search_term_day
                 WHERE site_id = $3 AND day > current_date - $1::int
                 GROUP BY term HAVING sum(empty) > 0)
             SELECT t.term, t.n, EXISTS (
                        SELECT 1 FROM search_word w WHERE w.site_id = $3 AND w.published
                                                   AND w.word % ANY (string_to_array(t.term, ' ')))
               FROM t WHERE t.latest = 0
              ORDER BY t.n DESC, t.term LIMIT $2",
        )
        .bind(days as i32)
        .bind(limit)
        .bind(site)
        .fetch_all(db),
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|(term, count, near)| Term {
            term,
            count,
            near,
            nothing: true,
        })
        .collect())
}

/// Deletes counts older than `days` days (Privacy and retention: activity logs).
pub async fn forget_older_than(db: &PgPool, days: i64) -> sqlx::Result<u64> {
    Ok(timing::db(
        sqlx::query("DELETE FROM search_term_day WHERE day < current_date - $1::int")
            .bind(days.clamp(1, 36500) as i32)
            .execute(db),
    )
    .await?
    .rows_affected())
}

// ---- The public search page ------------------------------------------------------------------

/// Samples of the search asked for one type, of a word that is on most pages: the best first,
/// and by date ([`Routes::sample`]).
pub(crate) const ONE_TYPE: Route = Route {
    query: "q=permit&type=news",
    ..NARROWED
};
pub(crate) const NARROWED: Route = Route {
    path: "/search",
    query: "q=permit&type=news&sort=newest",
    templates: &["crates/baseline/templates/theme/default/page.html"],
    ..Route::GET
};

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/search",
            query: "q=permit",
            // Drawn in the public theme (raw HTML: browser-sized targets; see tools/lib).
            templates: &["crates/baseline/templates/theme/default/page.html"],
            ..Route::GET
        },
        // Off when Search is turned off in Extend › Extensions.
        get(page).layer(axum::middleware::from_fn(
            crate::extensions::builtin::gate_search,
        )),
    )
    .sample(ONE_TYPE)
    .sample(NARROWED)
}

#[derive(Deserialize, Default)]
pub struct PageQ {
    #[serde(default)]
    q: String,
    #[serde(default)]
    page: Option<i64>,
    /// Only results of this type: a content type's machine name, or `document`.
    #[serde(default, rename = "type")]
    type_name: Option<String>,
    /// `newest`: by date, not best first.
    #[serde(default)]
    sort: Option<String>,
}

const PER_PAGE: i64 = 20;
/// `?sort=` for results by date.
const NEWEST: &str = "newest";

/// `GET /search?q=&type=`: the site search, in the site's frame. Counts the term on the first
/// page of all its results.
pub async fn page(State(s): State<AppState>, Query(f): Query<PageQ>) -> Response {
    // Each site searches only its own pages; a host no site claims has no search.
    if crate::sites::scoped() && crate::sites::current().is_none() {
        #[cfg(feature = "manage")]
        return crate::admin::gate::not_found();
        #[cfg(not(feature = "manage"))]
        return crate::public::not_found();
    }
    match render(&s, &f).await {
        Ok(html) => {
            let mut r = (StatusCode::OK, Html(html)).into_response();
            r.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            r
        }
        Err(e) => {
            tracing::warn!(error = %e, "site search failed");
            #[cfg(feature = "manage")]
            {
                crate::admin::gate::internal(e)
            }
            #[cfg(not(feature = "manage"))]
            {
                match e.downcast::<sqlx::Error>() {
                    Ok(db) => crate::public::unread(db),
                    Err(e) => crate::public::internal(e),
                }
            }
        }
    }
}

/// A site as its search page needs it: id, name, address, time zone.
type Site = (Uuid, String, String, String);

async fn render(s: &AppState, f: &PageQ) -> anyhow::Result<String> {
    // One connection for the whole page, frame and all (`visitors`).
    let mut c = s.db.acquire().await?;
    let row: Option<(Uuid, String, String, String, String)> = match crate::sites::id(&mut *c).await
    {
        Ok(id) => {
            timing::db(
                sqlx::query_as(&format!(
                    "SELECT s.id, s.name, s.origin, s.time_zone, {SITE_LANG}
                       FROM site s WHERE s.id = $1"
                ))
                .bind(id)
                .fetch_optional(&mut *c),
            )
            .await?
        }
        Err(_) => None,
    };
    // Before install there is no site to ask.
    let lang = row.as_ref().map_or("en", |r| r.4.as_str()).to_owned();
    let site =
        row.map(|(id, name, origin, zone, _)| (id, name, crate::sites::shown_origin(origin), zone));
    // All of it in the site's language: the search, the links under it and the frame.
    crate::theme::PAGE_LANG
        .scope(PageLangCtx::site(&lang), draw(s, f, &mut c, site, &lang))
        .await
}

async fn draw(
    // For the count of the terms, which the public edition does not keep.
    #[cfg_attr(not(feature = "manage"), allow(unused_variables))] s: &AppState,
    f: &PageQ,
    c: &mut PgConnection,
    site: Option<Site>,
    lang: &str,
) -> anyhow::Result<String> {
    let q = super::clean(&f.q);
    let page = f.page.unwrap_or(1).clamp(1, 50);
    let asked = super::clean_type(f.type_name.as_deref());
    let newest = f.sort.as_deref() == Some(NEWEST);
    let w = words::for_lang(lang);
    // A type the site does not have narrows nothing.
    let only = match (&site, &asked) {
        (_, None) | (None, _) => None,
        (Some(site), Some(t)) => type_label(c, site.0, t).await?,
    };
    let found = visitors::search(
        c,
        &VisitorQuery {
            q: &q,
            type_name: only.as_ref().map(|t| t.type_name.as_str()),
            documents: true,
            counts: true,
            newest,
            limit: PER_PAGE,
            offset: (page - 1) * PER_PAGE,
        },
    )
    .await?;
    // The public edition counts nothing (its database is read-only). Narrowing a search to one
    // type, or sorting it, is the same search.
    #[cfg(feature = "manage")]
    if let (false, 1, false, Some(site), None) = (q.is_empty(), page, newest, &site, &only) {
        record(&s.db, site.0, &q, found.total);
    }
    let mut deps = BTreeSet::new();
    let v = View {
        w,
        lang,
        attr: w.attr(lang),
        q: &q,
        q_enc: crate::content::html::enc(&q),
        only: only.as_ref(),
        newest,
        page,
    };
    let mut body = v.form();
    if !q.is_empty() {
        body.push_str(&v.count(found.total, &found.types));
        body.push_str(&v.types(&found.types));
        if found.dated || newest {
            body.push_str(&v.sorts());
        }
        if found.hits.is_empty() {
            let popular = match &site {
                Some(site) => crate::theme::popular::html(c, site.0, &mut deps)
                    .await
                    .map_err(|p| anyhow::anyhow!("{}", p.title))?,
                None => String::new(),
            };
            body.push_str(&v.help(&popular));
        } else {
            let zone = crate::fmt::tz(site.as_ref().map_or("UTC", |s| s.3.as_str()));
            let whens = whens(c, site.as_ref().map(|s| s.0), &found.hits, &zone).await?;
            body.push_str(&v.results(&found.hits, &whens));
        }
        body.push_str(&v.pager(found.total));
    }
    let title = if q.is_empty() {
        w.search_heading.to_owned()
    } else {
        format!("{}: {q}", w.search_heading)
    };
    let Some(site) = site else {
        // Before install there is no frame: the form and results alone.
        return Ok(format!(
            "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>Search</title></head><body><main>{body}</main></body></html>\n"
        ));
    };
    crate::theme::render_page(
        c,
        &crate::theme::PageParts {
            site_id: site.0,
            site_name: &site.1,
            origin: &site.2,
            lang,
            type_name: crate::theme::SEARCH_TYPE,
            title: &title,
            description: w.search_this_site,
            path: "/search",
            body: &body,
            search_title: "",
            share_image: None,
            i18n: None,
            not_found: false,
        },
        &mut deps,
    )
    .await
    .map_err(|p| anyhow::anyhow!("{}", p.title))
}

/// The type `?type=` names, with its label; `None` when the site has no such type.
async fn type_label(
    conn: &mut PgConnection,
    site: Uuid,
    name: &str,
) -> sqlx::Result<Option<TypeCount>> {
    let label: Option<String> = timing::db(
        sqlx::query_scalar(
            "SELECT label FROM content_type WHERE site_id = $1 AND machine_name = $2",
        )
        .bind(site)
        .bind(name)
        .fetch_optional(conn),
    )
    .await?;
    let label = match label {
        None if name == DOCUMENT => String::new(),
        None => return Ok(None),
        Some(l) => l,
    };
    Ok(Some(TypeCount {
        type_name: name.to_owned(),
        label,
        count: 0,
    }))
}

/// The date of each result that has one. The time of day too when two results have the same
/// title and day, to tell their links apart; that takes the types' fields.
async fn whens(
    conn: &mut PgConnection,
    site: Option<Uuid>,
    hits: &[Found],
    zone: &TimeZone,
) -> anyhow::Result<Vec<Option<When>>> {
    let mut out: Vec<Option<When>> = hits
        .iter()
        .map(|h| dates::day_of(h.date.as_deref()?, zone).map(|(day, _)| When::on(day)))
        .collect();
    let mut seen = HashMap::new();
    for (h, d) in hits.iter().zip(&out) {
        if let Some(d) = d {
            *seen
                .entry((h.title.trim().to_lowercase(), d.day))
                .or_insert(0) += 1;
        }
    }
    if !seen.values().any(|n| *n > 1) {
        return Ok(out);
    }
    let rows: Vec<(String, serde_json::Value)> = timing::db(
        sqlx::query_as(
            "SELECT machine_name, fields FROM content_type WHERE site_id = $1 AND machine_name = ANY ($2)",
        )
        .bind(site)
        .bind(hits.iter().map(|h| h.type_name.as_str()).collect::<Vec<_>>())
        .fetch_all(conn),
    )
    .await?;
    let types: HashMap<String, Vec<FieldDef>> = rows
        .into_iter()
        .filter_map(|(n, f)| Some((n, serde_json::from_value(f).ok()?)))
        .collect();
    for (h, d) in hits.iter().zip(&mut out) {
        if let Some(whole) = types
            .get(&h.type_name)
            .and_then(|f| dates::of(f))
            .and_then(|f| f.read(&h.values, zone))
            .filter(|_| d.is_some())
        {
            *d = Some(whole);
        }
    }
    Ok(out)
}

/// The search page's own parts (docs/theme.md, Search), in the site's default language: the
/// search reads the original of each page.
struct View<'a> {
    w: &'static Words,
    lang: &'a str,
    /// ` lang="en"` where Baseline has no words in that language.
    attr: String,
    q: &'a str,
    q_enc: String,
    /// The one type shown, when one is.
    only: Option<&'a TypeCount>,
    /// Sorted by date.
    newest: bool,
    page: i64,
}

impl View<'_> {
    fn form(&self) -> String {
        let (w, a) = (self.w, &self.attr);
        format!(
            "<header class=\"page-head\">\n<h1{a}>{}</h1>\n</header>\n<form class=\"site-search\" method=\"get\" action=\"/search\" role=\"search\">\n<label for=\"site-search-q\"{a}>{}</label>\n<input id=\"site-search-q\" name=\"q\" type=\"search\" value=\"{}\">\n<button type=\"submit\"{a}>{}</button>\n</form>\n",
            escape(w.search_heading),
            escape(w.search_this_site),
            escape(self.q),
            escape(w.search)
        )
    }

    /// "4 results for “mooring”". Only so many can be paged through: past that, "More than 200".
    fn count(&self, total: i64, types: &[TypeCount]) -> String {
        let w = self.w;
        let matched: i64 = types
            .iter()
            .filter(|t| self.only.is_none_or(|o| o.type_name == t.type_name))
            .map(|t| t.count)
            .sum();
        let words = match total {
            0 => w.results_none,
            1 => w.result_one,
            n if n.max(matched) > visitors::SHOWN => w.results_over,
            _ => w.results_many,
        };
        format!(
            "<p class=\"site-search-count\" role=\"status\"{}>{}</p>\n",
            self.attr,
            escape(words)
                .replace("{n}", &total.min(visitors::SHOWN).to_string())
                .replace("{q}", &escape(self.q))
        )
    }

    /// `?q=mooring`, of one type when `t` is given, and by date when `newest`.
    fn href(&self, t: Option<&str>, newest: bool) -> String {
        let mut href = format!("?q={}", self.q_enc);
        if let Some(t) = t {
            href.push_str(&format!("&amp;type={}", crate::content::html::enc(t)));
        }
        if newest {
            href.push_str(&format!("&amp;sort={NEWEST}"));
        }
        href
    }

    /// Links to the two orders results can be in. For results with a date among them.
    fn sorts(&self) -> String {
        let (w, a) = (self.w, &self.attr);
        let only = self.only.map(|t| t.type_name.as_str());
        let li: String = [(w.best_match, false), (w.newest_first, true)]
            .iter()
            .map(|(words, newest)| {
                let current = if self.newest == *newest {
                    " aria-current=\"true\""
                } else {
                    ""
                };
                format!(
                    "<li><a href=\"{}\"{current}{a}>{}</a></li>\n",
                    self.href(only, *newest),
                    escape(words)
                )
            })
            .collect();
        format!(
            "<nav class=\"search-sort\" aria-labelledby=\"search-sort\">\n<p id=\"search-sort\"{a}>{}</p>\n<ul>\n{li}</ul>\n</nav>\n",
            escape(w.sort_by)
        )
    }

    /// Links to keep one type of result, each with how many there are. Nothing when all are of
    /// one type already.
    fn types(&self, types: &[TypeCount]) -> String {
        if types.is_empty() || (types.len() == 1 && self.only.is_none()) {
            return String::new();
        }
        let w = self.w;
        let link = |href: String, words: &str, attr: &str, n: i64, current: bool| {
            let n = if n > visitors::SHOWN {
                format!("{}+", visitors::SHOWN)
            } else {
                n.to_string()
            };
            let current = if current {
                " aria-current=\"true\""
            } else {
                ""
            };
            format!(
                "<li><a href=\"{href}\"{current}{attr}>{} <span class=\"n\">{n}</span></a></li>\n",
                escape(words)
            )
        };
        let mut li = link(
            self.href(None, self.newest),
            w.all,
            &self.attr,
            types.iter().map(|t| t.count).sum(),
            self.only.is_none(),
        );
        let is_only = |t: &TypeCount| self.only.is_some_and(|o| o.type_name == t.type_name);
        // The type asked for, though nothing of it was found.
        let none = self
            .only
            .filter(|_| !types.iter().any(is_only))
            .map(|o| (*o).clone());
        for t in types.iter().chain(&none) {
            let (words, attr) = if t.label.is_empty() {
                (w.documents.to_owned(), self.attr.as_str())
            } else {
                (plural(&t.label, self.lang), "")
            };
            li.push_str(&link(
                self.href(Some(&t.type_name), self.newest),
                &words,
                attr,
                t.count,
                is_only(t),
            ));
        }
        format!(
            "<nav class=\"search-types\" aria-labelledby=\"search-types\">\n<p id=\"search-types\"{}>{}</p>\n<ul>\n{li}</ul>\n</nav>\n",
            self.attr,
            escape(w.show)
        )
    }

    fn results(&self, hits: &[Found], whens: &[Option<When>]) -> String {
        let w = self.w;
        let titles: Vec<(&str, Option<&When>)> = hits
            .iter()
            .zip(whens)
            .map(|(h, d)| (h.title.as_str(), d.as_ref()))
            .collect();
        let tails = calendar::told_apart(&titles, calendar::Tell::Shared, w);
        let mut out = String::from("<ol class=\"site-search-results\">\n");
        for ((h, when), tail) in hits.iter().zip(whens).zip(&tails) {
            let (kind, attr) = match &h.file {
                Some(m) => (
                    format!("{} · {}", w.document, crate::media::html::file_kind(m)),
                    self.attr.as_str(),
                ),
                None => (h.type_label.clone(), ""),
            };
            let link = match &h.file {
                Some(m) => crate::media::html::result_link(m),
                None => calendar::item_link(&h.path, &h.title, tail, w, self.lang),
            };
            let date = when
                .as_ref()
                .map(|d| {
                    format!(
                        "\n<p class=\"result-date\"><time datetime=\"{}\"{}>{}</time></p>",
                        d.day,
                        self.attr,
                        escape(&w.long_day(d.day))
                    )
                })
                .unwrap_or_default();
            let summary = h
                .summary()
                .map(summary_text)
                .filter(|t| !t.is_empty())
                .map(|t| format!("\n<p>{}</p>", escape(&t)))
                .unwrap_or_default();
            out.push_str(&format!(
                "<li><p class=\"result-type\"{attr}>{}</p>\n{link}{date}{summary}</li>\n",
                escape(&kind)
            ));
        }
        out.push_str("</ol>\n");
        out
    }

    /// The pages of results, as a listing's pages are (`nav.pager`: where you are, then Previous
    /// and Next), so one rule of a site's stylesheet draws both. Empty when they fit on one page.
    fn pager(&self, total: i64) -> String {
        let (w, a, page) = (self.w, &self.attr, self.page);
        // A page past the last (`?page=` is at most 50) has no Next.
        let pages = ((total + PER_PAGE - 1) / PER_PAGE).clamp(1, 50);
        if pages < 2 {
            return String::new();
        }
        let href = self.href(self.only.map(|t| t.type_name.as_str()), self.newest);
        let mut links = String::new();
        for (n, rel, words) in [
            (page - 1, "prev", w.previous_page),
            (page + 1, "next", w.next_page),
        ] {
            if (1..=pages).contains(&n) {
                links.push_str(&format!(
                    "<li><a href=\"{href}&amp;page={n}\" rel=\"{rel}\"{a}>{}</a></li>",
                    escape(words)
                ));
            }
        }
        let place = w
            .page_of
            .replace("{page}", &page.min(pages).to_string())
            .replace("{pages}", &pages.to_string());
        format!(
            "<nav class=\"pager\" aria-label=\"{}\"><p{a}>{}</p><ul>{links}</ul></nav>\n",
            escape(w.result_pages),
            escape(&place)
        )
    }

    /// What a search that finds nothing offers after the count: ways to ask again, and `popular`,
    /// the site's menu of that name (`theme::popular`).
    fn help(&self, popular: &str) -> String {
        let (w, a) = (self.w, &self.attr);
        let tips: String = w
            .tips
            .iter()
            .map(|t| format!("<li>{}</li>\n", escape(t)))
            .collect();
        format!(
            "<div class=\"search-help\">\n<h2{a}>{}</h2>\n<ul{a}>\n{tips}</ul>\n<p{a}>{}</p>\n{popular}</div>\n",
            escape(w.search_tips),
            escape(w.search_contact)
        )
    }
}

/// A content type's label for several: "Notices", "Agencies", "People". Labels are the site's
/// own words, and only English ones can be told how: in another language, as they are.
fn plural(label: &str, lang: &str) -> String {
    let l = label.trim();
    let lower = l.to_lowercase();
    if lang.split('-').next() != Some("en") || !l.ends_with(|c: char| c.is_ascii_lowercase()) {
        return l.to_owned();
    }
    let ends = |all: &[&str]| all.iter().any(|e| lower.ends_with(e));
    if ends(&["person"]) {
        return format!("{}{}", &l[..l.len() - 5], "eople");
    }
    if ends(&["staff", "news", "info", "information"]) {
        return l.to_owned();
    }
    if ends(&["y"]) && !ends(&["ay", "ey", "oy", "uy"]) {
        return format!("{}ies", &l[..l.len() - 1]);
    }
    if ends(&["ss", "sh", "ch", "x", "z"]) {
        return format!("{l}es");
    }
    if ends(&["s"]) {
        return l.to_owned();
    }
    format!("{l}s")
}

/// A published page's summary (HTML) as plain text, at most 240 characters, for the results
/// list. It comes with the results ([`super::ContentHit::summary`]), not from another query.
fn summary_text(html: &str) -> String {
    let Ok(checked) = crate::content::html::check(html) else {
        return String::new();
    };
    let text = checked
        .text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.chars().count() > 240 {
        let cut: String = text.chars().take(239).collect();
        format!("{}…", cut.trim_end())
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view<'a>(q: &'a str, only: Option<&'a TypeCount>, page: i64) -> View<'a> {
        View {
            w: &words::EN,
            lang: "en",
            attr: String::new(),
            q,
            q_enc: crate::content::html::enc(q),
            only,
            newest: false,
            page,
        }
    }

    fn of(type_name: &str, label: &str, count: i64) -> TypeCount {
        TypeCount {
            type_name: type_name.into(),
            label: label.into(),
            count,
        }
    }

    #[test]
    fn the_search_pager_is_drawn_as_a_listings_pager() {
        assert_eq!(view("x", None, 1).pager(PER_PAGE), "");
        assert_eq!(
            view("harbor ferry", None, 1).pager(PER_PAGE * 2 + 1),
            "<nav class=\"pager\" aria-label=\"Search result pages\"><p>Page 1 of 3</p><ul>\
             <li><a href=\"?q=harbor+ferry&amp;page=2\" rel=\"next\">Next page</a></li></ul></nav>\n"
        );
        let middle = view("x", None, 2).pager(PER_PAGE * 3);
        assert!(middle.contains("<p>Page 2 of 3</p><ul><li><a href=\"?q=x&amp;page=1\" rel=\"prev\">Previous page</a></li><li>"));
        assert!(middle.contains("rel=\"next\""));
        let last = view("x", None, 3).pager(PER_PAGE * 3);
        assert!(last.contains("rel=\"prev\"") && !last.contains("rel=\"next\""));
        // At most 50 pages are offered, as `?page=` goes no further.
        assert!(
            !view("x", None, 50)
                .pager(PER_PAGE * 60)
                .contains("rel=\"next\"")
        );
        // The type and the order stay.
        let meetings = of("meeting", "Meeting", 60);
        assert!(
            view("x", Some(&meetings), 1)
                .pager(PER_PAGE * 3)
                .contains("href=\"?q=x&amp;type=meeting&amp;page=2\"")
        );
        let newest = View {
            newest: true,
            ..view("x", Some(&meetings), 1)
        };
        assert!(
            newest
                .pager(PER_PAGE * 3)
                .contains("href=\"?q=x&amp;type=meeting&amp;sort=newest&amp;page=2\"")
        );
        assert_eq!(
            newest.sorts(),
            "<nav class=\"search-sort\" aria-labelledby=\"search-sort\">\n<p id=\"search-sort\">Sort by</p>\n<ul>\n\
             <li><a href=\"?q=x&amp;type=meeting\">Best match</a></li>\n\
             <li><a href=\"?q=x&amp;type=meeting&amp;sort=newest\" aria-current=\"true\">Newest first</a></li>\n\
             </ul>\n</nav>\n"
        );
    }

    #[test]
    fn the_types_are_links_with_how_many() {
        let types = [
            of("document", "", 1),
            of("meeting", "Meeting", 201),
            of("notice", "Notice", 1),
        ];
        let notices = of("notice", "Notice", 0);
        let html = view("a&b", Some(&notices), 1).types(&types);
        assert_eq!(
            html,
            "<nav class=\"search-types\" aria-labelledby=\"search-types\">\n<p id=\"search-types\">Show</p>\n<ul>\n\
             <li><a href=\"?q=a%26b\">All <span class=\"n\">200+</span></a></li>\n\
             <li><a href=\"?q=a%26b&amp;type=document\">Documents <span class=\"n\">1</span></a></li>\n\
             <li><a href=\"?q=a%26b&amp;type=meeting\">Meetings <span class=\"n\">200+</span></a></li>\n\
             <li><a href=\"?q=a%26b&amp;type=notice\" aria-current=\"true\">Notices <span class=\"n\">1</span></a></li>\n\
             </ul>\n</nav>\n"
        );
        // One type of result: nothing to choose, unless another was asked for.
        assert_eq!(view("x", None, 1).types(&types[2..]), "");
        let html = view("x", Some(&notices), 1).types(&types[1..2]);
        assert!(
            html.contains("aria-current=\"true\">Notices <span class=\"n\">0</span>"),
            "{html}"
        );
        assert_eq!(view("x", None, 1).types(&[]), "");
    }

    #[test]
    fn labels_are_made_plural_in_english_alone() {
        for (one, many) in [
            ("Notice", "Notices"),
            ("News", "News"),
            ("Policy", "Policies"),
            ("Survey", "Surveys"),
            ("Person", "People"),
            ("Business", "Businesses"),
            ("FAQ", "FAQ"),
        ] {
            assert_eq!(plural(one, "en"), many);
        }
        assert_eq!(plural("Reunión", "es"), "Reunión");
    }

    #[test]
    fn terms_keep_only_words() {
        assert_eq!(
            term_of("  Building   PERMIT "),
            Some("building permit".into())
        );
        assert_eq!(term_of("me@example.org"), None);
        assert_eq!(term_of("call 555 123 4567"), None);
        assert_eq!(term_of("form 1040"), Some("form 1040".into()));
        assert_eq!(term_of("   "), None);
        assert_eq!(term_of(&"a".repeat(300)).unwrap().len(), 100);
    }

    #[test]
    fn periods_default_to_thirty_days() {
        assert_eq!(period(7), (7, "Last 7 days"));
        assert_eq!(period(12), (30, "Last 30 days"));
    }
}
