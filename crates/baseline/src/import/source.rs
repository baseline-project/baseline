//! Reading a Drupal site through its core JSON:API module: GET only, one request at a time,
//! with a pause between requests so the source site never notices us.

use anyhow::{Context, anyhow, bail};
use axum::body::Bytes;
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use url::Url;

/// The pause between two requests to the source, in milliseconds (`BASELINE_IMPORT_DELAY_MS`,
/// default 250). Tests set it to 0.
pub static DELAY_MS: AtomicU64 = AtomicU64::new(u64::MAX);

fn delay() -> Duration {
    let mut ms = DELAY_MS.load(Ordering::Relaxed);
    if ms == u64::MAX {
        ms = std::env::var("BASELINE_IMPORT_DELAY_MS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(250);
        DELAY_MS.store(ms, Ordering::Relaxed);
    }
    Duration::from_millis(ms)
}

/// How we sign in to the source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Auth {
    None,
    /// A Drupal account (core's basic_auth module).
    Basic(String, String),
    /// An OAuth access token (simple_oauth).
    Bearer(String),
}

/// The most a JSON:API document may be. A page of fifty nodes is well under a megabyte.
const MAX_DOCUMENT: usize = 32 << 20;

pub struct Client {
    http: reqwest::Client,
    /// Where requests may go: the source itself, and public addresses.
    guard: crate::net::Guard,
    /// `https://old.portalder.gov/` (always ends in a slash).
    pub base: Url,
    auth: Auth,
    last: Mutex<Option<Instant>>,
}

/// `https://old.portalder.gov/jsonapi/` → `https://old.portalder.gov`. Keeps a sub-folder
/// (`https://example.org/drupal`). Only http and https.
pub fn normalise_base(raw: &str) -> Result<String, String> {
    let msg = || "Enter the Drupal site address, starting with https://.";
    let mut u = Url::parse(raw.trim()).map_err(|_| msg().to_string())?;
    if !matches!(u.scheme(), "https" | "http") || u.host_str().is_none() {
        return Err(msg().into());
    }
    u.set_query(None);
    u.set_fragment(None);
    let mut path = u.path().trim_end_matches('/').to_string();
    if let Some(p) = path.strip_suffix("/jsonapi") {
        path = p.to_string();
    }
    u.set_path(&path);
    Ok(u.as_str().trim_end_matches('/').to_string())
}

impl Client {
    pub fn new(base: &str, auth: Auth) -> anyhow::Result<Self> {
        let base = Url::parse(&format!("{}/", base.trim_end_matches('/')))
            .context("the Drupal address is not a valid URL")?;
        // The source is the administrator's choice, wherever it is. What the source points
        // at (file addresses, images in its text, redirects) is anyone's who can write on
        // that site: public addresses only (`crate::net`).
        let guard = crate::net::Guard::trusting(&base);
        let http = guard.client(
            reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .connect_timeout(Duration::from_secs(10))
                .user_agent("Baseline importer (read only)"),
            5,
        )?;
        Ok(Client {
            http,
            guard,
            base,
            auth,
            last: Mutex::new(None),
        })
    }

    /// The JSON:API entry point.
    pub fn index_url(&self) -> Url {
        self.base.join("jsonapi").expect("valid path")
    }

    /// A path or address on the source, as a URL.
    pub fn resolve(&self, href: &str) -> Option<Url> {
        self.base.join(href.trim()).ok()
    }

    /// True for addresses on the source site itself.
    pub fn same_site(&self, u: &Url) -> bool {
        u.host_str() == self.base.host_str()
            && u.port_or_known_default() == self.base.port_or_known_default()
    }

    async fn wait_turn(&self) {
        let mut last = self.last.lock().await;
        let d = delay();
        if let Some(t) = *last {
            let since = t.elapsed();
            if since < d {
                tokio::time::sleep(d - since).await;
            }
        }
        *last = Some(Instant::now());
    }

    fn request(&self, u: &Url, accept: &str) -> reqwest::RequestBuilder {
        let mut req = self
            .http
            .get(u.clone())
            .header(reqwest::header::ACCEPT, accept);
        // Credentials only ever go to the source site itself, never to a CDN or elsewhere.
        if self.same_site(u) {
            req = match &self.auth {
                Auth::None => req,
                Auth::Basic(user, pass) => req.basic_auth(user, Some(pass)),
                Auth::Bearer(t) => req.bearer_auth(t),
            };
        }
        req
    }

    async fn send(&self, u: &Url, accept: &str) -> anyhow::Result<reqwest::Response> {
        if let Err(why) = self.guard.check(u) {
            bail!("{why}");
        }
        for attempt in 0..4 {
            self.wait_turn().await;
            let res = match self.request(u, accept).send().await {
                Ok(r) => r,
                Err(e) if attempt < 2 && (e.is_timeout() || e.is_connect()) => {
                    tokio::time::sleep(Duration::from_secs(2 << attempt)).await;
                    continue;
                }
                Err(e) => {
                    return Err(anyhow!(
                        "Could not reach {}: {}",
                        short(u),
                        plain_reqwest(&e)
                    ));
                }
            };
            let status = res.status();
            // Busy: wait as long as the site asks (up to a minute), then try again.
            if (status.as_u16() == 429 || status.as_u16() == 503) && attempt < 3 {
                let wait = res
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .unwrap_or(5)
                    .min(60);
                tokio::time::sleep(Duration::from_secs(wait)).await;
                continue;
            }
            return Ok(res);
        }
        Err(anyhow!("{} kept answering that it is busy", short(u)))
    }

    /// GET a JSON:API document.
    pub async fn get(&self, u: &Url) -> anyhow::Result<Value> {
        let res = self.send(u, "application/vnd.api+json").await?;
        let status = res.status();
        if !status.is_success() {
            bail!("{}", status_words(status.as_u16(), u));
        }
        let text = crate::net::body_up_to(res, MAX_DOCUMENT)
            .await
            .map_err(|e| anyhow!("Reading {} failed: {e}", short(u)))?;
        serde_json::from_slice(&text).map_err(|_| {
            anyhow!(
                "{} did not answer with JSON:API. Is the JSON:API module turned on?",
                short(u)
            )
        })
    }

    /// GET a file, refusing anything bigger than `max` bytes.
    pub async fn download(&self, u: &Url, max: i64) -> anyhow::Result<Bytes> {
        let res = self.send(u, "*/*").await?;
        let status = res.status();
        if !status.is_success() {
            bail!("{}", status_words(status.as_u16(), u));
        }
        if let Some(len) = res.content_length()
            && len as i64 > max
        {
            bail!(
                "{} is {}, over the {} limit",
                short(u),
                crate::media::human_size(len as i64),
                crate::media::human_size(max)
            );
        }
        // Stops reading at the limit, whatever length the source claimed (or did not).
        let bytes = crate::net::body_up_to(res, max.max(0) as usize)
            .await
            .map_err(|e| {
                anyhow!(
                    "Downloading {} failed: {e} (the limit is {})",
                    short(u),
                    crate::media::human_size(max)
                )
            })?;
        Ok(Bytes::from(bytes))
    }
}

/// `/jsonapi/node/article?page[offset]=50` for messages.
fn short(u: &Url) -> String {
    let mut s = u.path().to_string();
    if let Some(q) = u.query() {
        s.push('?');
        s.push_str(&url_decode(q));
    }
    s
}

fn url_decode(s: &str) -> String {
    s.replace("%5B", "[")
        .replace("%5D", "]")
        .replace("%2C", ",")
}

fn plain_reqwest(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "it took too long to answer".into()
    } else if e.is_connect() {
        "the connection was refused or the name did not resolve".into()
    } else {
        e.to_string()
    }
}

fn status_words(code: u16, u: &Url) -> String {
    let what = short(u);
    match code {
        401 => format!(
            "Drupal asked for a sign-in at {what}. Check the username and password, or the token."
        ),
        403 => format!("Drupal refused to show {what}. The account needs permission to see it."),
        404 if u.path().ends_with("/jsonapi") => {
            format!("{what} was not found. Turn on Drupal's JSON:API module (core) and try again.")
        }
        404 => format!("{what} was not found on the Drupal site."),
        500..=599 => format!("The Drupal site had an error ({code}) at {what}. Try again later."),
        _ => format!("Drupal answered {code} at {what}."),
    }
}

/// `links.next` of a collection, as a URL on the source.
pub fn next_link(doc: &Value) -> Option<String> {
    let n = doc.get("links")?.get("next")?;
    n.get("href")
        .and_then(Value::as_str)
        .or_else(|| n.as_str())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bases() {
        assert_eq!(
            normalise_base("https://old.portalder.gov/jsonapi/").unwrap(),
            "https://old.portalder.gov"
        );
        assert_eq!(
            normalise_base(" https://example.org/drupal/?x=1 ").unwrap(),
            "https://example.org/drupal"
        );
        assert!(normalise_base("old.portalder.gov").is_err());
        assert!(normalise_base("ftp://x.org").is_err());
    }

    #[test]
    fn next() {
        let d = serde_json::json!({"links": {"next": {"href": "http://x/jsonapi/node/page?page%5Boffset%5D=50"}}});
        assert_eq!(
            next_link(&d).as_deref(),
            Some("http://x/jsonapi/node/page?page%5Boffset%5D=50")
        );
        assert_eq!(next_link(&serde_json::json!({"links": {}})), None);
    }
}
