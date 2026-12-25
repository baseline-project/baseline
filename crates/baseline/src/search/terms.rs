//! What visitors searched for on the public site (R06), and the public search page that counts it.
//!
//! - `GET /search?q=` is the site search: published pages only, by their published revision
//!   alone, ranked by [`super::content`] (with the site's synonyms and pinned results).
//! - Each search adds one to its term's count for the day, on the request's site
//!   (`crate::sites`), in `search_term_day` (migration 0900),
//!   with whether it found nothing. Only the words are kept: no address, cookie, session or
//!   time of day, and terms that look like an email address or a phone or card number are not
//!   kept at all. Rows go when Privacy and retention says activity logs go (`checks::retention`).
//! - [`most_searched`] and [`found_nothing`] are what R06 and `reports.search_terms` show.
use crate::AppState;
use crate::content::html::escape;
use crate::manifest::{Route, Routes};
use crate::timing;
use axum::{
    extract::{Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use sqlx::PgPool;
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
}

#[derive(Deserialize, Default)]
pub struct PageQ {
    #[serde(default)]
    q: String,
    #[serde(default)]
    page: Option<i64>,
}

const PER_PAGE: i64 = 20;

/// `GET /search?q=`: the site search, in the site's frame. Counts the term on the first page.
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

async fn render(s: &AppState, f: &PageQ) -> anyhow::Result<String> {
    let q = super::clean(&f.q);
    let page = f.page.unwrap_or(1).clamp(1, 50);
    let (hits, total) = if q.is_empty() {
        (Vec::new(), 0)
    } else {
        super::content(
            &s.db,
            &super::ContentQuery {
                q: &q,
                published_only: true,
                limit: PER_PAGE,
                offset: (page - 1) * PER_PAGE,
            },
        )
        .await?
    };
    let site_id = crate::sites::id(&s.db).await;
    // The public edition counts nothing (its database is read-only).
    #[cfg(feature = "manage")]
    if let (false, 1, Ok(site)) = (q.is_empty(), page, &site_id) {
        record(&s.db, *site, &q, total);
    }
    let mut body = String::from(
        "<header class=\"page-head\">\n<h1>Search</h1>\n</header>\n<form class=\"site-search\" method=\"get\" action=\"/search\" role=\"search\">\n<label for=\"site-search-q\">Search this site</label>\n",
    );
    body.push_str(&format!(
        "<input id=\"site-search-q\" name=\"q\" type=\"search\" value=\"{}\">\n<button type=\"submit\">Search</button>\n</form>\n",
        escape(&q)
    ));
    if !q.is_empty() {
        let found = match total {
            0 => format!("Nothing found for “{}”.", escape(&q)),
            1 => format!("1 page found for “{}”.", escape(&q)),
            n => format!("{n} pages found for “{}”.", escape(&q)),
        };
        body.push_str(&format!(
            "<p class=\"site-search-count\" role=\"status\">{found}</p>\n"
        ));
        if hits.is_empty() {
            body.push_str(NOTHING_FOUND);
        } else {
            body.push_str("<ol class=\"site-search-results\">\n");
            for h in &hits {
                let summary = h
                    .summary
                    .as_deref()
                    .map(summary_text)
                    .filter(|t| !t.is_empty())
                    .map(|t| format!("\n<p>{}</p>", escape(&t)))
                    .unwrap_or_default();
                body.push_str(&format!(
                    "<li><a href=\"{}\">{}</a>{summary}</li>\n",
                    escape(&h.path),
                    escape(&h.title)
                ));
            }
            body.push_str("</ol>\n");
        }
        body.push_str(&pager(&crate::content::html::enc(&q), page, total));
    }
    let mut c = s.db.acquire().await?;
    let site: Option<(Uuid, String, String)> = match site_id {
        Ok(id) => timing::db(
            sqlx::query_as("SELECT id, name, origin FROM site WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut *c),
        )
        .await?
        .map(|(id, name, origin)| (id, name, crate::sites::shown_origin(origin))),
        Err(_) => None,
    };
    let Some(site) = site else {
        // Before install there is no frame: the form and results alone.
        return Ok(format!(
            "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>Search</title></head><body><main>{body}</main></body></html>\n"
        ));
    };
    let lang = crate::content::languages::default_cached();
    let title = if q.is_empty() {
        "Search".to_string()
    } else {
        format!("Search: {q}")
    };
    let mut deps = BTreeSet::new();
    crate::theme::render_page(
        &mut c,
        &crate::theme::PageParts {
            site_id: site.0,
            site_name: &site.1,
            origin: &site.2,
            lang: &lang,
            type_name: crate::theme::SEARCH_TYPE,
            title: &title,
            description: "Search this site",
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

/// The pages of results, as a listing's pages are (`nav.pager`: where you are, then Previous and
/// Next), so one rule of a site's stylesheet draws both. Empty when they fit on one page.
fn pager(q_enc: &str, page: i64, total: i64) -> String {
    // A page past the last (`?page=` is at most 50) has no Next.
    let pages = ((total + PER_PAGE - 1) / PER_PAGE).clamp(1, 50);
    if pages < 2 {
        return String::new();
    }
    let mut links = String::new();
    if page > 1 {
        links.push_str(&format!(
            "<li><a href=\"/search?q={q_enc}&amp;page={}\" rel=\"prev\">Previous page</a></li>",
            page - 1
        ));
    }
    if page < pages {
        links.push_str(&format!(
            "<li><a href=\"/search?q={q_enc}&amp;page={}\" rel=\"next\">Next page</a></li>",
            page + 1
        ));
    }
    format!(
        "<nav class=\"pager\" aria-label=\"Search result pages\"><p>Page {} of {pages}</p><ul>{links}</ul></nav>\n",
        page.min(pages)
    )
}

/// What a search that finds nothing says after the count.
const NOTHING_FOUND: &str = "<p>Try fewer words, or other words for the same thing. If you still cannot find it, the contact details at the foot of this page will reach someone who can help.</p>\n";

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

    #[test]
    fn the_search_pager_is_drawn_as_a_listings_pager() {
        assert_eq!(pager("x", 1, PER_PAGE), "");
        assert_eq!(
            pager("harbor+ferry", 1, PER_PAGE * 2 + 1),
            "<nav class=\"pager\" aria-label=\"Search result pages\"><p>Page 1 of 3</p><ul>\
             <li><a href=\"/search?q=harbor+ferry&amp;page=2\" rel=\"next\">Next page</a></li></ul></nav>\n"
        );
        let middle = pager("x", 2, PER_PAGE * 3);
        assert!(middle.contains("<p>Page 2 of 3</p><ul><li><a href=\"/search?q=x&amp;page=1\" rel=\"prev\">Previous page</a></li><li>"));
        assert!(middle.contains("rel=\"next\""));
        let last = pager("x", 3, PER_PAGE * 3);
        assert!(last.contains("rel=\"prev\"") && !last.contains("rel=\"next\""));
        // At most 50 pages are offered, as `?page=` goes no further.
        assert!(!pager("x", 50, PER_PAGE * 60).contains("rel=\"next\""));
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
