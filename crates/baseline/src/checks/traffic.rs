//! Live traffic, measured without a database write per request.
//!
//! Three things are counted in memory and flushed in batches once a minute
//! ([`flush`], called by `checks::spawn`):
//!
//! - **Server time per route** (R01 "Slowest routes"): the middleware [`record`] times every
//!   request and adds it to a histogram for its route template (`GET /admin/content/{id}`).
//!   The hot path is one read lock, one map lookup by `&str` and three relaxed atomic adds.
//! - **Visitors' TTFB** (R01 "Real visitors"): public pages carry a tiny inline script
//!   ([`BEACON_JS`], added by [`record`] to every public HTML page) that posts
//!   `responseStart - startTime` from Navigation Timing to `POST /beacon` once the page has
//!   loaded, with `credentials: "omit"`. The endpoint sets and reads no cookies and stores no
//!   address: only the path and the time, into a histogram per path. Each beacon also counts as
//!   one visit to that path (`page_visit_day`, "Visits, 30 days" on R08 and R09).
//! - **Not found** (R05): a GET that answers 404 from the public site counts against its path,
//!   with the referring host.
//!
//! Histograms are log-spaced ([`BOUNDS_US`], 50µs to about 60s, ±20%), so percentiles from the
//! rolled-up rows are good to a bucket. Each server process flushes its own counts; rows add up.
//! Memory is bounded: at most [`MAX_KEYS`] paths per kind between flushes, the rest count as
//! `(other)`.
use crate::AppState;
use axum::{
    body::Body,
    extract::{MatchedPath, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::Instant;

/// Number of histogram buckets.
pub const NB: usize = 44;

/// Upper bound of each bucket in microseconds: 50µs × 1.4^i. The last is open-ended.
pub static BOUNDS_US: LazyLock<[u64; NB]> = LazyLock::new(|| {
    let mut b = [0u64; NB];
    let mut v = 50.0f64;
    for x in b.iter_mut() {
        *x = v.round() as u64;
        v *= 1.4;
    }
    b
});

fn bucket(us: u64) -> usize {
    BOUNDS_US.partition_point(|&b| b < us).min(NB - 1)
}

/// The most distinct keys (paths) kept per kind between flushes.
pub const MAX_KEYS: usize = 5000;
const OTHER: &str = "(other)";
/// Every public page together, for the overall TTFB line.
pub const ALL: &str = "(all)";

pub struct Hist {
    n: AtomicU64,
    total_us: AtomicU64,
    buckets: [AtomicU64; NB],
}

impl Hist {
    fn new() -> Self {
        Hist {
            n: AtomicU64::new(0),
            total_us: AtomicU64::new(0),
            buckets: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }
    fn add(&self, us: u64) {
        self.n.fetch_add(1, Relaxed);
        self.total_us.fetch_add(us, Relaxed);
        self.buckets[bucket(us)].fetch_add(1, Relaxed);
    }
    /// Takes the counts, leaving zeros.
    fn take(&self) -> Option<Snapshot> {
        let n = self.n.swap(0, Relaxed);
        if n == 0 {
            return None;
        }
        Some(Snapshot {
            n: n as i64,
            total_us: self.total_us.swap(0, Relaxed) as i64,
            buckets: self
                .buckets
                .iter()
                .map(|b| b.swap(0, Relaxed) as i64)
                .collect(),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub n: i64,
    pub total_us: i64,
    pub buckets: Vec<i64>,
}

/// One kind's histograms by key. Read-locked on the hot path; a new key takes the write lock once.
#[derive(Default)]
struct Table(RwLock<HashMap<Box<str>, Arc<Hist>>>);

impl Table {
    fn add(&self, key: &str, us: u64) {
        if let Ok(map) = self.0.read()
            && let Some(h) = map.get(key)
        {
            h.add(us);
            return;
        }
        let Ok(mut map) = self.0.write() else { return };
        let key = if map.len() >= MAX_KEYS && !map.contains_key(key) {
            OTHER
        } else {
            key
        };
        map.entry(key.into())
            .or_insert_with(|| Arc::new(Hist::new()))
            .add(us);
    }
    fn take(&self) -> Vec<(String, Snapshot)> {
        let Ok(mut map) = self.0.write() else {
            return Vec::new();
        };
        let out = map
            .iter()
            .filter_map(|(k, h)| h.take().map(|s| (k.to_string(), s)))
            .collect();
        // Start each minute small again, so a burst of odd paths doesn't stay in memory.
        if map.len() > MAX_KEYS / 2 {
            map.clear();
        }
        out
    }
}

static SERVER: LazyLock<[Table; 5]> = LazyLock::new(Default::default);
static TTFB: LazyLock<Table> = LazyLock::new(Table::default);
/// 404s: path → (hits, referrer → hits).
type NotFound = HashMap<String, (i64, HashMap<String, i64>)>;
static NOT_FOUND: LazyLock<Mutex<NotFound>> = LazyLock::new(Default::default);

const METHODS: [&str; 5] = ["GET", "POST", "PUT", "PATCH", "DELETE"];

fn method_index(m: &Method) -> Option<usize> {
    Some(match *m {
        Method::GET | Method::HEAD => 0,
        Method::POST => 1,
        Method::PUT => 2,
        Method::PATCH => 3,
        Method::DELETE => 4,
        _ => return None,
    })
}

/// Adds one server time for a route (used by [`record`]; public for tests and the seed).
pub fn add_server(method: &Method, route: &str, us: u64) {
    if let Some(i) = method_index(method) {
        SERVER[i].add(route, us);
    }
}

/// Visitors' numbers are kept per site: `<site>\t<path>` (see [`split_site`]).
fn site_key(site: uuid::Uuid, path: &str) -> String {
    format!("{site}\t{path}")
}

/// `(site, path)` from a [`site_key`]; a key without a site (the overflow key) is the install's.
fn split_site(key: &str) -> (uuid::Uuid, &str) {
    match key.split_once('\t') {
        Some((site, path)) => (site.parse().unwrap_or(crate::sites::INSTALL), path),
        None => (crate::sites::INSTALL, key),
    }
}

/// Adds one visitor TTFB for a public path on this request's site.
pub fn add_ttfb(path: &str, us: u64) {
    let Some(site) = crate::sites::current() else {
        return;
    };
    TTFB.add(&site_key(site, path), us);
    TTFB.add(&site_key(site, ALL), us);
}

/// Counts a 404 for a public path on this request's site.
pub fn add_not_found(path: &str, referrer: &str) {
    let Some(site) = crate::sites::current() else {
        return;
    };
    let key = site_key(site, path);
    let Ok(mut m) = NOT_FOUND.lock() else { return };
    if m.len() >= MAX_KEYS && !m.contains_key(&key) {
        return;
    }
    let e = m.entry(key).or_default();
    e.0 += 1;
    if e.1.len() < 8 || e.1.contains_key(referrer) {
        *e.1.entry(referrer.to_string()).or_default() += 1;
    }
}

/// Public pages: the site's own pages, served by the content fallback routes.
fn is_public_page(route: Option<&str>) -> bool {
    matches!(route, Some("/") | Some("/{*path}"))
}

/// Paths that are never visitors' pages, so their 404s are not R05's business.
fn is_system_path(path: &str) -> bool {
    [
        "/admin",
        "/api/",
        "/assets/",
        "/static/",
        "/media/",
        "/site-theme/",
        "/_kit",
        "/mcp",
        "/oauth/",
        "/sso/",
        "/scim/",
        "/beacon",
    ]
    .iter()
    .any(|p| path.starts_with(p))
}

/// The referring host and path, shortened: `portalder.gov/services`, `www.google.com`.
pub fn referrer_label(referer: Option<&str>) -> String {
    let Some(r) = referer.and_then(|r| url::Url::parse(r).ok()) else {
        return String::new();
    };
    let host = r.host_str().unwrap_or("").trim_start_matches("www.");
    let path = r.path().trim_end_matches('/');
    let mut s = String::with_capacity(host.len() + path.len());
    s.push_str(host);
    if !path.is_empty() && !host.contains("google.") && !host.contains("bing.") {
        s.push_str(path);
    }
    s.chars().take(120).collect()
}

/// The inline script on public pages: one POST of Navigation Timing TTFB after load, without
/// cookies. 300 bytes; no external file, so it costs visitors no request.
pub const BEACON_JS: &str = "<script>addEventListener(\"load\",function(){setTimeout(function(){try{var n=performance.getEntriesByType(\"navigation\")[0];if(!n||n.responseStart<=0)return;fetch(\"/beacon\",{method:\"POST\",keepalive:true,credentials:\"omit\",headers:{\"content-type\":\"text/plain\"},body:JSON.stringify({p:location.pathname,t:n.responseStart-n.startTime})})}catch(e){}},0)})</script>";

/// Middleware (registered in `routes::router`): times the request for its route, counts
/// public 404s, and adds the beacon to public HTML pages. When Settings › Site basics says
/// "Only signed-in people", public pages send visitors without a session to sign in.
pub async fn record(State(app): State<AppState>, req: Request, next: Next) -> Response {
    let start = Instant::now();
    let req = match signed_in_only(&app, req).await {
        Ok(req) => req,
        Err(res) => return res,
    };
    let method = req.method().clone();
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|m| m.as_str().to_owned());
    let path_404 = (method == Method::GET && !is_system_path(req.uri().path()))
        .then(|| req.uri().path().to_owned());
    let referer = req
        .headers()
        .get(header::REFERER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let mut res = next.run(req).await;
    let public = is_public_page(route.as_deref());
    if public && res.status() == StatusCode::OK && method == Method::GET {
        res = add_beacon(res).await;
    }
    let us = start.elapsed().as_micros() as u64;
    add_server(&method, route.as_deref().unwrap_or("(no route)"), us);
    if res.status() == StatusCode::NOT_FOUND
        && (public || route.is_none())
        && let Some(p) = path_404
    {
        let p: String = p.chars().take(300).collect();
        add_not_found(&p, &referrer_label(referer.as_deref()));
    }
    res
}

async fn signed_in_only(app: &AppState, req: Request) -> Result<Request, Response> {
    if !crate::admin::settings::runtime::signed_in_only() {
        return Ok(req);
    }
    // The pages, and the search over them (its results are their titles and words).
    let route = req.extensions().get::<MatchedPath>().map(|m| m.as_str());
    let public = is_public_page(route) || route == Some("/search");
    if !public {
        return Ok(req);
    }
    let (mut parts, body) = req.into_parts();
    let who = <crate::auth::CurrentPrincipal as axum::extract::OptionalFromRequestParts<
        AppState,
    >>::from_request_parts(&mut parts, app)
    .await;
    match who {
        Ok(Some(_)) => Ok(Request::from_parts(parts, body)),
        _ => {
            let here = parts.uri.path_and_query().map_or("/", |p| p.as_str());
            Err(crate::admin::gate::see_other(
                &crate::admin::gate::sign_in_url(here),
            ))
        }
    }
}

async fn add_beacon(res: Response) -> Response {
    let is_html = res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/html"));
    if !is_html {
        return res;
    }
    let (mut parts, body) = res.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 8 << 20).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let html = String::from_utf8_lossy(&bytes);
    let out = match html.rfind("</body>") {
        Some(at) => {
            let mut s = String::with_capacity(html.len() + BEACON_JS.len());
            s.push_str(&html[..at]);
            s.push_str(BEACON_JS);
            s.push_str(&html[at..]);
            s
        }
        None => html.into_owned(),
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    Response::from_parts(parts, Body::from(out))
}

/// `POST /beacon`, public: what public pages send.
pub fn routes(r: crate::manifest::Routes) -> crate::manifest::Routes {
    use crate::manifest::{Body as RouteBody, Kind, Route};
    r.add(
        Route {
            path: "/beacon",
            body: Some(RouteBody {
                content_type: "text/plain",
                data: "{\"p\":\"/about\",\"t\":18.5}",
            }),
            kind: Kind::Text,
            expect_status: 204,
            ..Route::POST
        },
        axum::routing::post(beacon),
    )
}

/// `POST /beacon`: one visitor's TTFB. Always 204, so a bad beacon tells nobody anything.
pub async fn beacon(body: axum::body::Bytes) -> Response {
    if body.len() <= 1024
        && let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body)
        && let (Some(p), Some(t)) = (v["p"].as_str(), v["t"].as_f64())
        && p.starts_with('/')
        && p.len() <= 300
        && !is_system_path(p)
        && (0.0..120_000.0).contains(&t)
    {
        add_ttfb(p, (t * 1000.0) as u64);
    }
    let mut r = StatusCode::NO_CONTENT.into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// Writes the counts so far to `traffic_hour`, `page_visit_day` and `not_found_day`, in one
/// transaction. Called once a minute; on failure the counts are lost, never the request.
pub async fn flush(db: &PgPool) -> sqlx::Result<usize> {
    let mut rows: Vec<(&str, uuid::Uuid, String, Snapshot)> = Vec::new();
    for (i, t) in SERVER.iter().enumerate() {
        for (route, s) in t.take() {
            rows.push((
                "server",
                crate::sites::INSTALL,
                format!("{} {route}", METHODS[i]),
                s,
            ));
        }
    }
    let ttfb: Vec<(uuid::Uuid, String, Snapshot)> = TTFB
        .take()
        .into_iter()
        .map(|(k, s)| {
            let (site, path) = split_site(&k);
            (site, path.to_owned(), s)
        })
        .collect();
    for (site, path, s) in &ttfb {
        rows.push(("ttfb", *site, path.clone(), s.clone()));
    }
    let nf: NotFound = NOT_FOUND
        .lock()
        .map(|mut m| std::mem::take(&mut *m))
        .unwrap_or_default();
    if rows.is_empty() && nf.is_empty() {
        return Ok(0);
    }
    let mut tx = db.begin().await?;
    for (kind, site, key, s) in &rows {
        sqlx::query(
            "INSERT INTO traffic_hour (kind, hour, key, n, total_us, buckets, site_id)
             VALUES ($1, date_trunc('hour', now()), $2, $3, $4, $5, $6)
             ON CONFLICT (kind, site_id, hour, key) DO UPDATE SET
                n = traffic_hour.n + excluded.n,
                total_us = traffic_hour.total_us + excluded.total_us,
                buckets = ARRAY(SELECT coalesce(a, 0) + coalesce(b, 0)
                                  FROM unnest(traffic_hour.buckets, excluded.buckets) AS u(a, b))",
        )
        .bind(kind)
        .bind(key)
        .bind(s.n)
        .bind(s.total_us)
        .bind(&s.buckets)
        .bind(site)
        .execute(&mut *tx)
        .await?;
    }
    if !ttfb.is_empty() {
        let pages = ttfb
            .iter()
            .filter(|(site, p, _)| *site != crate::sites::INSTALL && p != ALL && p != OTHER);
        let sites: Vec<uuid::Uuid> = pages.clone().map(|(site, _, _)| *site).collect();
        let paths: Vec<&str> = pages.clone().map(|(_, p, _)| p.as_str()).collect();
        let visits: Vec<i64> = pages.map(|(_, _, s)| s.n).collect();
        // A site deleted since the visit is skipped.
        sqlx::query(
            "INSERT INTO page_visit_day (site_id, path, day, visits)
             SELECT u.s, u.p, current_date, u.v
               FROM unnest($3::uuid[], $1::text[], $2::bigint[]) AS u(s, p, v)
              WHERE EXISTS (SELECT 1 FROM site WHERE id = u.s)
             ON CONFLICT (site_id, path, day) DO UPDATE SET visits = page_visit_day.visits + excluded.visits",
        )
        .bind(&paths)
        .bind(&visits)
        .bind(&sites)
        .execute(&mut *tx)
        .await?;
    }
    if !nf.is_empty() {
        let mut sites = Vec::with_capacity(nf.len());
        let mut paths = Vec::with_capacity(nf.len());
        let mut hits = Vec::with_capacity(nf.len());
        let mut refs = Vec::with_capacity(nf.len());
        for (k, (n, r)) in &nf {
            let (site, p) = split_site(k);
            sites.push(site);
            paths.push(p);
            hits.push(*n);
            refs.push(
                r.iter()
                    .filter(|(k, _)| !k.is_empty())
                    .max_by_key(|(k, v)| (**v, std::cmp::Reverse((*k).clone())))
                    .map(|(k, _)| k.as_str())
                    .unwrap_or(""),
            );
        }
        sqlx::query(
            "INSERT INTO not_found_day (site_id, path, day, hits, referrer)
             SELECT u.s, u.p, current_date, u.h, u.r
               FROM unnest($4::uuid[], $1::text[], $2::bigint[], $3::text[]) AS u(s, p, h, r)
              WHERE EXISTS (SELECT 1 FROM site WHERE id = u.s)
             ON CONFLICT (site_id, path, day) DO UPDATE SET hits = not_found_day.hits + excluded.hits,
                referrer = CASE WHEN excluded.referrer = '' THEN not_found_day.referrer
                                ELSE excluded.referrer END",
        )
        .bind(&paths)
        .bind(&hits)
        .bind(&refs)
        .bind(&sites)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(rows.len() + nf.len())
}

pub const ROLLUP_JOB: &str = "traffic.rollup";

pub fn handlers(h: crate::jobs::Handlers) -> crate::jobs::Handlers {
    h.on(ROLLUP_JOB, |db, _| {
        Box::pin(async move {
            rollup(&db).await?;
            Ok(())
        })
    })
}

/// The roll-ups reports read: `page_visits` (visits per path, 30 days), `traffic_24h` (each
/// route's and page's last 24 hours) and `not_found_30d`. Runs every five minutes.
pub async fn rollup(db: &PgPool) -> sqlx::Result<()> {
    let mut tx = db.begin().await?;
    for sql in [
        "DELETE FROM page_visits",
        "INSERT INTO page_visits (site_id, path, visits_30d)
         SELECT site_id, path, sum(visits)::bigint FROM page_visit_day WHERE day > current_date - 30
          GROUP BY site_id, path",
        "DELETE FROM traffic_24h",
        "INSERT INTO traffic_24h (kind, site_id, key, n, total_us, mean_us, buckets)
         SELECT t.kind, t.site_id, t.key, sum(t.n)::bigint, sum(t.total_us)::bigint,
                (sum(t.total_us) / greatest(sum(t.n), 1))::bigint,
                (SELECT array_agg(s ORDER BY i) FROM (
                    SELECT u.i, sum(u.v)::bigint AS s FROM traffic_hour t2,
                           unnest(t2.buckets) WITH ORDINALITY AS u(v, i)
                     WHERE t2.kind = t.kind AND t2.site_id = t.site_id AND t2.key = t.key
                       AND t2.hour > now() - interval '24 hours'
                     GROUP BY u.i) b)
           FROM traffic_hour t WHERE t.hour > now() - interval '24 hours'
          GROUP BY t.kind, t.site_id, t.key",
        "DELETE FROM not_found_30d",
        "INSERT INTO not_found_30d (site_id, path, hits, referrer)
         SELECT n.site_id, n.path, sum(n.hits)::bigint,
                coalesce((array_agg(n.referrer ORDER BY n.day DESC) FILTER (WHERE n.referrer <> ''))[1], '')
           FROM not_found_day n WHERE n.day > current_date - 30 GROUP BY n.site_id, n.path",
    ] {
        sqlx::query(sql).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    // R08 and R09 sort by the visit counts.
    crate::admin::reports::cache::forget();
    Ok(())
}

/// Percentile (0..=1) in milliseconds from summed buckets: the bucket's upper bound, so it
/// reads "at most this".
pub fn percentile_ms(buckets: &[i64], q: f64) -> Option<f64> {
    let total: i64 = buckets.iter().sum();
    if total <= 0 {
        return None;
    }
    let want = ((total as f64) * q).ceil().max(1.0) as i64;
    let mut seen = 0;
    for (i, n) in buckets.iter().enumerate() {
        seen += n;
        if seen >= want {
            return Some(BOUNDS_US[i.min(NB - 1)] as f64 / 1000.0);
        }
    }
    Some(BOUNDS_US[NB - 1] as f64 / 1000.0)
}

/// Adds `b` into `a`, element by element.
pub fn sum_into(a: &mut Vec<i64>, b: &[i64]) {
    if a.len() < b.len() {
        a.resize(b.len(), 0);
    }
    for (x, y) in a.iter_mut().zip(b) {
        *x += y;
    }
}

/// One key's percentiles over a window.
#[derive(Clone, Debug)]
pub struct Line {
    pub key: String,
    pub n: i64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
}

/// Whose numbers `kind` reads: the install's server timings, or this site's visitors.
const WHOSE: &str = "CASE WHEN $1 = 'server' THEN '00000000-0000-0000-0000-000000000000'::uuid
                          ELSE COALESCE($9::uuid, site_only()) END";

/// The `limit` slowest keys of `kind` over the last 24 hours (as of the last roll-up), by
/// mean, with their p50, p95 and p99, slowest p95 first.
pub async fn slowest(db: &PgPool, kind: &str, limit: i64, min_n: i64) -> sqlx::Result<Vec<Line>> {
    let rows: Vec<(String, i64, Vec<i64>)> = crate::timing::db(
        sqlx::query_as(&format!(
            "SELECT key, n, buckets FROM traffic_24h
              WHERE kind = $1 AND site_id = {} AND key NOT IN ('(other)', '(all)') AND n >= $3
              ORDER BY mean_us DESC, key LIMIT $2",
            WHOSE.replace("$9", "$4")
        ))
        .bind(kind)
        .bind(limit)
        .bind(min_n)
        .bind(crate::sites::current())
        .fetch_all(db),
    )
    .await?;
    let mut out: Vec<Line> = rows.into_iter().map(|(k, n, b)| line(k, n, &b)).collect();
    out.sort_by(|a, b| b.p95.total_cmp(&a.p95).then(a.key.cmp(&b.key)));
    Ok(out)
}

fn line(key: String, n: i64, b: &[i64]) -> Line {
    Line {
        key,
        n,
        p50: percentile_ms(b, 0.5).unwrap_or(0.0),
        p95: percentile_ms(b, 0.95).unwrap_or(0.0),
        p99: percentile_ms(b, 0.99).unwrap_or(0.0),
    }
}

/// Every public page together over the last 24 hours (the `(all)` key).
pub async fn overall(db: &PgPool, kind: &str) -> sqlx::Result<Option<Line>> {
    let row: Option<(i64, Vec<i64>)> = crate::timing::db(
        sqlx::query_as(&format!(
            "SELECT n, buckets FROM traffic_24h WHERE kind = $1 AND site_id = {} AND key = '(all)'",
            WHOSE.replace("$9", "$2")
        ))
        .bind(kind)
        .bind(crate::sites::current())
        .fetch_optional(db),
    )
    .await?;
    Ok(row
        .filter(|(n, _)| *n > 0)
        .map(|(n, b)| line(ALL.into(), n, &b)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_are_log_spaced() {
        assert_eq!(BOUNDS_US[0], 50);
        assert_eq!(bucket(0), 0);
        assert_eq!(bucket(50), 0);
        assert_eq!(bucket(51), 1);
        assert_eq!(bucket(u64::MAX), NB - 1);
        assert!(BOUNDS_US[NB - 1] > 30_000_000);
    }

    #[test]
    fn percentiles_read_upper_bounds() {
        let mut b = vec![0i64; NB];
        b[bucket(1_000)] = 90;
        b[bucket(20_000)] = 10;
        let p50 = percentile_ms(&b, 0.5).unwrap();
        let p95 = percentile_ms(&b, 0.95).unwrap();
        assert!((1.0..1.5).contains(&p50), "{p50}");
        assert!((20.0..28.1).contains(&p95), "{p95}");
        assert_eq!(percentile_ms(&[0, 0], 0.5), None);
    }

    #[test]
    fn hist_take_resets() {
        let t = Table::default();
        t.add("GET /x", 100);
        t.add("GET /x", 300);
        let got = t.take();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1.n, 2);
        assert_eq!(got[0].1.total_us, 400);
        assert!(t.take().is_empty());
    }

    #[test]
    fn keys_are_capped() {
        let t = Table::default();
        for i in 0..MAX_KEYS + 10 {
            t.add(&format!("/p{i}"), 1);
        }
        let got = t.take();
        assert_eq!(got.len(), MAX_KEYS + 1);
        assert_eq!(
            got.iter().find(|(k, _)| k == OTHER).map(|(_, s)| s.n),
            Some(10)
        );
    }

    #[test]
    fn referrers_are_short() {
        assert_eq!(
            referrer_label(Some("https://www.google.com/search?q=x")),
            "google.com"
        );
        assert_eq!(
            referrer_label(Some("https://portalder.gov/services/")),
            "portalder.gov/services"
        );
        assert_eq!(referrer_label(None), "");
    }

    #[test]
    fn beacon_is_small_and_cookieless() {
        assert!(BEACON_JS.len() < 400);
        assert!(BEACON_JS.contains("credentials:\"omit\""));
    }
}
