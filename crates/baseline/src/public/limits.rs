//! Limits for a public box with no sign-in: what one address may ask, and how much.
//!
//! - **Rates, per client address and per minute** ([`Limiter`], a token bucket): the site
//!   search (`/search` and the API's search), the content API, and MCP each have their own.
//!   Over the rate is `429 Too Many Requests` with `Retry-After`. Defaults below; set with
//!   `BASELINE_PUBLIC_RATE_SEARCH`, `…_RATE_API` and `…_RATE_MCP` (requests a minute, 0 for no
//!   limit).
//! - **The client address** is the connection's. Behind a proxy that appends the client to
//!   `X-Forwarded-For`, set `BASELINE_PUBLIC_TRUST_PROXY=1` to use its last entry instead.
//! - **Query length** ([`MAX_QUERY`]): a longer `q` (or MCP `query`) is refused with 400.
//!   Search reads only the first 100 characters anyway (`search::clean`).
//! - **Result size**: at most [`MAX_LIMIT`] items a page; search pages are 20 results, 50 pages.
//! - **MCP request body**: at most [`MCP_BODY_MAX`] bytes (413 past that).
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// The longest query accepted, in characters.
pub const MAX_QUERY: usize = 200;
/// The most items in one page of an API or MCP list.
pub const MAX_LIMIT: i64 = 50;
/// The largest MCP request body, in bytes.
pub const MCP_BODY_MAX: usize = 64 * 1024;

/// Default requests a minute per address.
pub const SEARCH_PER_MINUTE: u32 = 30;
pub const API_PER_MINUTE: u32 = 120;
pub const MCP_PER_MINUTE: u32 = 60;

/// Addresses remembered at most; past that, the fullest buckets (the quiet addresses) go.
const MAX_ADDRESSES: usize = 100_000;

/// A token bucket per address: `per_minute` requests, refilled evenly.
pub struct Limiter {
    pub name: &'static str,
    per_minute: u32,
    trust_proxy: bool,
    buckets: Mutex<HashMap<IpAddr, (f64, Instant)>>,
}

impl Limiter {
    pub fn new(name: &'static str, per_minute: u32, trust_proxy: bool) -> Arc<Self> {
        Arc::new(Self {
            name,
            per_minute,
            trust_proxy,
            buckets: Mutex::new(HashMap::new()),
        })
    }

    /// Takes one request for `ip`: `Err(seconds to wait)` when it has none left.
    pub fn take(&self, ip: IpAddr) -> Result<(), u64> {
        if self.per_minute == 0 {
            return Ok(());
        }
        let cap = f64::from(self.per_minute);
        let per_sec = cap / 60.0;
        let now = Instant::now();
        let Ok(mut map) = self.buckets.lock() else {
            return Ok(());
        };
        if map.len() >= MAX_ADDRESSES && !map.contains_key(&ip) {
            // Forget the addresses that have been quiet long enough to be full again.
            map.retain(|_, (tokens, at)| {
                *tokens + now.duration_since(*at).as_secs_f64() * per_sec < cap
            });
            if map.len() >= MAX_ADDRESSES {
                map.clear();
            }
        }
        let (tokens, at) = map.entry(ip).or_insert((cap, now));
        *tokens = (*tokens + now.duration_since(*at).as_secs_f64() * per_sec).min(cap);
        *at = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            Ok(())
        } else {
            Err(((1.0 - *tokens) / per_sec).ceil().max(1.0) as u64)
        }
    }

    /// The client's address: the connection's, or with `trust_proxy` the last
    /// `X-Forwarded-For` entry. Unspecified when neither is known (in-process tests).
    pub fn client(&self, req: &Request) -> IpAddr {
        if self.trust_proxy
            && let Some(ip) = req
                .headers()
                .get_all("x-forwarded-for")
                .iter()
                .filter_map(|v| v.to_str().ok())
                .flat_map(|v| v.split(','))
                .filter_map(|s| s.trim().parse::<IpAddr>().ok())
                .next_back()
        {
            return ip;
        }
        req.extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0.ip())
            .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
    }
}

/// The three limiters, one per kind of route.
#[derive(Clone)]
pub struct Limits {
    pub search: Arc<Limiter>,
    pub api: Arc<Limiter>,
    pub mcp: Arc<Limiter>,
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
        Self::new(
            rate("BASELINE_PUBLIC_RATE_SEARCH", SEARCH_PER_MINUTE),
            rate("BASELINE_PUBLIC_RATE_API", API_PER_MINUTE),
            rate("BASELINE_PUBLIC_RATE_MCP", MCP_PER_MINUTE),
            trust,
        )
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
    query.unwrap_or("").split('&').any(|kv| {
        kv.strip_prefix("q=").is_some_and(|v| {
            let v = v.replace('+', " ");
            let decoded: String = url::form_urlencoded::parse(format!("q={v}").as_bytes())
                .map(|(_, v)| v.into_owned())
                .next()
                .unwrap_or_default();
            decoded.chars().count() > MAX_QUERY
        })
    })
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
        let not = Limiter::new("t", 1, false);
        assert_eq!(
            not.client(&req("203.0.113.9")),
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        );
    }
}
