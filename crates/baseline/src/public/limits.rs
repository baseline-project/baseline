//! Limits for a public box with no sign-in: what one address may ask, and how much.
//!
//! - **Rates, per client address and per minute** ([`Limiter`], a token bucket): the site
//!   search (`/search` and the API's search), the content API, MCP and the site's pages each
//!   have their own. Over the rate is `429 Too Many Requests` with `Retry-After`. Defaults
//!   below; set with `BASELINE_PUBLIC_RATE_SEARCH`, `…_RATE_API`, `…_RATE_MCP` and
//!   `…_RATE_PAGES` (requests a minute, 0 for no limit).
//! - **Per address** means per IPv4 address, or per IPv6 /64 ([`key_of`]). At most 100,000 are
//!   remembered; past that the least recently seen is forgotten (RT-PUB-5).
//! - **The client address** is the connection's. Behind a proxy that appends the client to
//!   `X-Forwarded-For`, set `BASELINE_PUBLIC_TRUST_PROXY=1` to use that header's last entry:
//!   only if it is exactly an address, otherwise the connection's (RT-PUB-6).
//! - **Query length** ([`MAX_QUERY`]): a longer `q` (or MCP `query`) is refused with 400.
//!   Search reads only the first 100 characters anyway (`search::clean`).
//! - **Result size**: at most [`MAX_LIMIT`] items a page; search pages are 20 results, 50 pages.
//! - **MCP request body**: at most [`MCP_BODY_MAX`] bytes (413 past that), and all of it
//!   within [`MCP_BODY_WAIT`] (408 past that).
//! - **Database connections** ([`Shared`]): the content API, MCP and the site search share
//!   [`SHARED_CONNECTIONS`] of the server's connections, half of them. A request that finds
//!   them all in use waits up to [`SHARED_WAIT`], then answers `503 Service Unavailable` with
//!   `Retry-After`. The site's pages, its files, the sitemap and the feed use the rest and
//!   never wait for these. An API or search request takes its connection as it starts; an MCP
//!   tool call takes its once the request has been read.
//! - **A busy database**: a request that finds every connection of the server in use waits up
//!   to [`super::POOL_WAIT`], then answers 503 with `Retry-After` ([`busy`]).
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The longest query accepted, in characters.
pub const MAX_QUERY: usize = 200;
/// The most items in one page of an API or MCP list.
pub const MAX_LIMIT: i64 = 50;
/// The largest MCP request body, in bytes.
pub const MCP_BODY_MAX: usize = 64 * 1024;
/// How long an MCP request's body has to arrive.
pub const MCP_BODY_WAIT: Duration = Duration::from_secs(10);

/// Default requests a minute per address.
pub const SEARCH_PER_MINUTE: u32 = 30;
pub const API_PER_MINUTE: u32 = 120;
pub const MCP_PER_MINUTE: u32 = 60;

/// Requests a minute per address for the site's pages (`/`, any page's address).
pub const PAGES_PER_MINUTE: u32 = 600;

/// Addresses remembered at most; past that, the least recently seen is forgotten.
const MAX_ADDRESSES: usize = 100_000;

/// Of the server's database connections ([`super::POOL_CONNECTIONS`]), how many the content
/// API, MCP and the site search may hold between them: half, so the pages always have the
/// other half.
pub const SHARED_CONNECTIONS: usize = (super::POOL_CONNECTIONS / 2) as usize;
/// How long a request waits for one of them before it answers 503.
pub const SHARED_WAIT: Duration = Duration::from_secs(1);
/// What a 503's `Retry-After` says, in seconds ([`busy`]).
pub const RETRY_AFTER: u64 = 2;

/// What a bucket is kept under: an IPv4 address, or an IPv6 address's /64 (one subscriber's
/// network is usually a whole /64, and IPv4 written as IPv6 counts as IPv4).
pub fn key_of(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(Ipv6Addr::from(
                u128::from(v6) & 0xffff_ffff_ffff_ffff_0000_0000_0000_0000,
            )),
        },
    }
}

/// The buckets, with the order they were last used in (least recent first), so a full table
/// forgets one quiet address at a time and never resets anyone's.
#[derive(Default)]
struct Buckets {
    by_key: HashMap<IpAddr, (f64, Instant, u64)>,
    order: BTreeMap<u64, IpAddr>,
    next: u64,
}

/// A token bucket per address: `per_minute` requests, refilled evenly.
pub struct Limiter {
    pub name: &'static str,
    per_minute: u32,
    trust_proxy: bool,
    max: usize,
    buckets: Mutex<Buckets>,
}

impl Limiter {
    pub fn new(name: &'static str, per_minute: u32, trust_proxy: bool) -> Arc<Self> {
        Self::with_capacity(name, per_minute, trust_proxy, MAX_ADDRESSES)
    }

    /// With room for `max` addresses (tests).
    pub fn with_capacity(
        name: &'static str,
        per_minute: u32,
        trust_proxy: bool,
        max: usize,
    ) -> Arc<Self> {
        Arc::new(Self {
            name,
            per_minute,
            trust_proxy,
            max: max.max(1),
            buckets: Mutex::new(Buckets::default()),
        })
    }

    /// How many addresses it remembers now.
    pub fn remembered(&self) -> usize {
        self.buckets.lock().map_or(0, |b| b.by_key.len())
    }

    /// Takes one request for `ip` (by [`key_of`]): `Err(seconds to wait)` when it has none left.
    pub fn take(&self, ip: IpAddr) -> Result<(), u64> {
        if self.per_minute == 0 {
            return Ok(());
        }
        let key = key_of(ip);
        let cap = f64::from(self.per_minute);
        let per_sec = cap / 60.0;
        let now = Instant::now();
        let Ok(mut b) = self.buckets.lock() else {
            return Ok(());
        };
        let stamp = b.next;
        b.next += 1;
        let (mut tokens, at) = match b.by_key.get(&key) {
            Some(&(tokens, at, old)) => {
                b.order.remove(&old);
                (tokens, at)
            }
            None => {
                while b.by_key.len() >= self.max {
                    let Some((_, oldest)) = b.order.pop_first() else {
                        break;
                    };
                    b.by_key.remove(&oldest);
                }
                (cap, now)
            }
        };
        tokens = (tokens + now.duration_since(at).as_secs_f64() * per_sec).min(cap);
        let out = if tokens >= 1.0 {
            tokens -= 1.0;
            Ok(())
        } else {
            Err(((1.0 - tokens) / per_sec).ceil().max(1.0) as u64)
        };
        b.by_key.insert(key, (tokens, now, stamp));
        b.order.insert(stamp, key);
        out
    }

    /// The client's address: the connection's; or, with `trust_proxy`, the last
    /// `X-Forwarded-For` entry, the one the proxy in front added. That entry must be an address
    /// and nothing else: anything else, or no header, is the connection's address.
    /// Unspecified when neither is known (in-process tests).
    pub fn client(&self, req: &Request) -> IpAddr {
        let socket = req
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0.ip())
            .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        if !self.trust_proxy {
            return socket;
        }
        forwarded_for(req.headers()).unwrap_or(socket)
    }
}

/// The right-most `X-Forwarded-For` entry, if it is exactly an IP address.
pub fn forwarded_for(headers: &axum::http::HeaderMap) -> Option<IpAddr> {
    let last_header = headers.get_all("x-forwarded-for").iter().next_back()?;
    let last = last_header.to_str().ok()?.rsplit(',').next()?.trim();
    last.parse::<IpAddr>().ok()
}

/// The database connections the content API, MCP and the site search share: `size` requests
/// to them run at a time, each on one connection, and one more waits up to `wait` for its turn.
pub struct Shared {
    turns: tokio::sync::Semaphore,
    size: usize,
    wait: Duration,
}

impl Shared {
    pub fn new(size: usize, wait: Duration) -> Arc<Self> {
        let size = size.max(1);
        Arc::new(Self {
            turns: tokio::sync::Semaphore::new(size),
            size,
            wait,
        })
    }

    /// How many requests run at a time.
    pub fn size(&self) -> usize {
        self.size
    }

    /// A turn, kept for as long as the answer is held; `None` when none came free in time.
    pub async fn turn(&self) -> Option<tokio::sync::SemaphorePermit<'_>> {
        tokio::time::timeout(self.wait, self.turns.acquire())
            .await
            .ok()?
            .ok()
    }
}

/// The limiters, one per kind of route, and the connections the API, MCP and search share.
#[derive(Clone)]
pub struct Limits {
    pub search: Arc<Limiter>,
    pub api: Arc<Limiter>,
    pub mcp: Arc<Limiter>,
    pub pages: Arc<Limiter>,
    pub shared: Arc<Shared>,
    /// How long an MCP request's body has to arrive ([`MCP_BODY_WAIT`]).
    pub mcp_body_wait: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self::new(SEARCH_PER_MINUTE, API_PER_MINUTE, MCP_PER_MINUTE, false)
    }
}

impl Limits {
    pub fn new(search: u32, api: u32, mcp: u32, trust_proxy: bool) -> Self {
        Self {
            search: Limiter::new("search", search, trust_proxy),
            api: Limiter::new("api", api, trust_proxy),
            mcp: Limiter::new("mcp", mcp, trust_proxy),
            pages: Limiter::new("pages", PAGES_PER_MINUTE, trust_proxy),
            shared: Shared::new(SHARED_CONNECTIONS, SHARED_WAIT),
            mcp_body_wait: MCP_BODY_WAIT,
        }
    }

    /// From `BASELINE_PUBLIC_RATE_*` and `BASELINE_PUBLIC_TRUST_PROXY`, else the defaults.
    pub fn from_env() -> Self {
        let rate = |name: &str, default: u32| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(default)
        };
        let trust = std::env::var("BASELINE_PUBLIC_TRUST_PROXY")
            .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes" | "on"));
        let mut limits = Self::new(
            rate("BASELINE_PUBLIC_RATE_SEARCH", SEARCH_PER_MINUTE),
            rate("BASELINE_PUBLIC_RATE_API", API_PER_MINUTE),
            rate("BASELINE_PUBLIC_RATE_MCP", MCP_PER_MINUTE),
            trust,
        );
        limits.pages = Limiter::new(
            "pages",
            rate("BASELINE_PUBLIC_RATE_PAGES", PAGES_PER_MINUTE),
            trust,
        );
        limits
    }
}

/// Middleware holding a route to its limiter's rate:
/// `from_fn_with_state(limits.api.clone(), limits::rate)`.
pub async fn rate(State(limiter): State<Arc<Limiter>>, req: Request, next: Next) -> Response {
    let ip = limiter.client(&req);
    match limiter.take(ip) {
        Ok(()) => next.run(req).await,
        Err(wait) => {
            tracing::info!(limit = limiter.name, %ip, "public: over the rate limit");
            too_many(wait)
        }
    }
}

/// Middleware giving a route one of the shared database connections for as long as it works:
/// `from_fn_with_state(limits.shared.clone(), limits::share)`. Inside the route's rate limit,
/// so a request over its rate is refused before it waits.
pub async fn share(State(shared): State<Arc<Shared>>, req: Request, next: Next) -> Response {
    match shared.turn().await {
        Some(_turn) => next.run(req).await,
        None => {
            tracing::info!(
                path = req.uri().path(),
                "public: the shared connections are busy"
            );
            busy()
        }
    }
}

/// 503 with `Retry-After`: the shared connections, or all of the server's, are in use.
pub fn busy() -> Response {
    let mut r = (
        StatusCode::SERVICE_UNAVAILABLE,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        "The site is busy. Wait a little and try again.",
    )
        .into_response();
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(RETRY_AFTER));
    r
}

/// 429 with `Retry-After`.
pub fn too_many(wait: u64) -> Response {
    let mut r = (
        StatusCode::TOO_MANY_REQUESTS,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "Too many requests from this address. Wait a little and try again.",
    )
        .into_response();
    if let Ok(v) = HeaderValue::from_str(&wait.to_string()) {
        r.headers_mut().insert(header::RETRY_AFTER, v);
    }
    r
}

/// Whether the query string's `q` is longer than [`MAX_QUERY`] characters.
pub fn query_too_long(query: Option<&str>) -> bool {
    // Keys decoded as the handlers decode them (`%71` is `q`).
    url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .any(|(k, v)| k == "q" && v.chars().count() > MAX_QUERY)
}

/// Middleware: 400 for a `q` over [`MAX_QUERY`] characters.
pub async fn cap_query(req: Request, next: Next) -> Response {
    if query_too_long(req.uri().query()) {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            "That search is too long. Use fewer words.",
        )
            .into_response();
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bucket_empties_and_refills() {
        let l = Limiter::new("t", 3, false);
        let a: IpAddr = "203.0.113.7".parse().unwrap();
        let b: IpAddr = "203.0.113.8".parse().unwrap();
        assert!(l.take(a).is_ok());
        assert!(l.take(a).is_ok());
        assert!(l.take(a).is_ok());
        let wait = l.take(a).unwrap_err();
        assert!((1..=20).contains(&wait), "{wait}");
        // Another address has its own.
        assert!(l.take(b).is_ok());
        // No limit at 0.
        let off = Limiter::new("t", 0, false);
        for _ in 0..1000 {
            assert!(off.take(a).is_ok());
        }
    }

    #[test]
    fn long_queries_are_caught_decoded() {
        assert!(!query_too_long(Some("q=permit&page=2")));
        assert!(!query_too_long(None));
        let long = "a".repeat(MAX_QUERY + 1);
        assert!(query_too_long(Some(&format!("q={long}"))));
        // 200 characters that are 600 bytes encoded are fine.
        let accents = "%C3%A9".repeat(MAX_QUERY);
        assert!(!query_too_long(Some(&format!("q={accents}"))));
        // The key decoded, as the handlers read it (RT-PUB-9).
        assert!(query_too_long(Some(&format!("%71={long}"))));
    }

    #[test]
    fn ipv6_counts_by_its_64() {
        let l = Limiter::new("t", 2, false);
        let a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:ffff:1:2:3".parse().unwrap();
        let other: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        assert!(l.take(a).is_ok());
        assert!(l.take(b).is_ok());
        assert!(l.take(a).is_err(), "the same /64");
        assert!(l.take(other).is_ok(), "another /64");
        let mapped: IpAddr = "::ffff:203.0.113.5".parse().unwrap();
        assert_eq!(key_of(mapped), "203.0.113.5".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn a_full_table_forgets_the_least_recent_and_resets_no_one() {
        let l = Limiter::with_capacity("t", 1, false, 3);
        let busy: IpAddr = "203.0.113.1".parse().unwrap();
        assert!(l.take(busy).is_ok());
        assert!(l.take(busy).is_err());
        // Many new addresses, the busy one asking again between them.
        for i in 0..50u8 {
            assert!(l.take(IpAddr::V4(Ipv4Addr::new(198, 51, 100, i))).is_ok());
            assert!(l.take(busy).is_err(), "still held after {i}");
        }
        assert_eq!(l.remembered(), 3);
    }

    #[test]
    fn the_proxy_is_trusted_only_when_told() {
        let req = |xff: &str| {
            Request::builder()
                .header("x-forwarded-for", xff)
                .body(axum::body::Body::empty())
                .unwrap()
        };
        let trusting = Limiter::new("t", 1, true);
        assert_eq!(
            trusting.client(&req("198.51.100.1, 203.0.113.9")),
            "203.0.113.9".parse::<IpAddr>().unwrap()
        );
        // The last entry must be exactly an address; anything else is the connection's.
        for bad in [
            "203.0.113.9, garbage",
            "203.0.113.9, ",
            "203.0.113.9, 198.51.100.1:80",
        ] {
            assert_eq!(
                trusting.client(&req(bad)),
                IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                "{bad}"
            );
        }
        let not = Limiter::new("t", 1, false);
        assert_eq!(
            not.client(&req("203.0.113.9")),
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        );
    }
}
