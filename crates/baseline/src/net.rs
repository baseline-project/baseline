//! Outbound requests to addresses someone else chose, guarded against server-side request
//! forgery (SSRF).
//!
//! Baseline fetches addresses it did not choose: the links in published pages (the link
//! checker), the files an import source points at, an identity provider's endpoints. Left
//! alone, any of them can be aimed at the server's own network: the cloud metadata service at
//! 169.254.169.254, an admin panel on 10.0.0.5, a database on localhost. A [`Guard`] decides
//! where a client may go, and [`Guard::client`] builds a `reqwest` client that cannot be
//! talked out of it:
//!
//! 1. **Names are resolved here, then checked.** The client's resolver refuses a name when
//!    *any* of its addresses is not allowed, and hands the checked addresses to the
//!    connection, so a second, different DNS answer (rebinding) is never used.
//! 2. **Address literals** (`http://10.0.0.5/`, `http://[::1]/`) never reach a resolver, so
//!    [`Guard::check`] refuses them: call it on every address before sending (the helpers
//!    here do).
//! 3. **Redirects** are checked hop by hop, by the same rules, and capped.
//! 4. **No proxy** for public-only clients. A proxy would do the resolving, out of our sight.
//!
//! Which addresses are refused is [`crate::extensions::net::blocked`], the list extension
//! requests already use: private, loopback, link-local, carrier-grade NAT, multicast,
//! reserved and documentation space, in IPv4 and IPv6, with the IPv4-in-IPv6 forms unwrapped.
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use url::{Host, Url};

/// How far a client may go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reach {
    /// Public addresses only.
    Public,
    /// Private networks and this computer too (an identity provider is often inside), but
    /// never link-local (the metadata service), unspecified, multicast or reserved space.
    Inside,
}

/// Where a client may go. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Guard {
    reach: Reach,
    /// Hosts let through as they are: the one an administrator entered as the source.
    trusted: Arc<Vec<String>>,
}

fn link_local_or_worse(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.octets()[0] == 0
                || v4.octets()[0] >= 240
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return link_local_or_worse(IpAddr::V4(v4));
            }
            let seg = v6.segments();
            v6.is_unspecified()
                || v6.is_multicast()
                || (seg[0] & 0xffc0) == 0xfe80
                // The metadata service's IPv6 address on AWS.
                || (seg[0] == 0xfd00 && seg[1] == 0x0ec2)
        }
    }
}

fn host_key(host: &str) -> String {
    host.trim_end_matches('.').to_ascii_lowercase()
}

impl Guard {
    /// Public addresses only: for addresses that come from content or from another site.
    pub fn public_only() -> Self {
        Guard {
            reach: Reach::Public,
            trusted: Arc::new(Vec::new()),
        }
    }

    /// Public addresses, and the host of `source` wherever it is: the address an
    /// administrator entered (an old site being imported may be on the inside). Everything
    /// that site points at is held to [`Guard::public_only`].
    pub fn trusting(source: &Url) -> Self {
        Guard {
            reach: Reach::Public,
            trusted: Arc::new(
                source
                    .host_str()
                    .map(|h| vec![host_key(h.trim_matches(['[', ']']))])
                    .unwrap_or_default(),
            ),
        }
    }

    /// Anywhere but link-local (the cloud metadata service), unspecified, multicast and
    /// reserved addresses: for endpoints an administrator configures that are often on a
    /// private network, such as an identity provider.
    pub fn inside() -> Self {
        Guard {
            reach: Reach::Inside,
            trusted: Arc::new(Vec::new()),
        }
    }

    fn trusts(&self, host: &str) -> bool {
        let key = host_key(host);
        self.trusted.contains(&key)
    }

    fn refuses(&self, ip: IpAddr) -> bool {
        match self.reach {
            Reach::Public => crate::extensions::net::blocked(ip),
            Reach::Inside => link_local_or_worse(ip),
        }
    }

    /// `Err(why)` when `url` may not be fetched: not http(s), or an address literal this
    /// guard refuses. A host *name* passes here and is checked when it is resolved.
    pub fn check(&self, url: &Url) -> Result<(), String> {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(format!("{url} is not a web address"));
        }
        let ip = match url.host() {
            None => return Err(format!("{url} has no host")),
            Some(Host::Domain(_)) => return Ok(()),
            Some(Host::Ipv4(ip)) => IpAddr::V4(ip),
            Some(Host::Ipv6(ip)) => IpAddr::V6(ip),
        };
        if self.trusts(&ip.to_string()) || !self.refuses(ip) {
            Ok(())
        } else {
            Err(not_allowed(&ip.to_string()))
        }
    }

    /// [`check`](Self::check) for an address in text.
    pub fn check_str(&self, url: &str) -> Result<Url, String> {
        let u = Url::parse(url.trim()).map_err(|_| format!("{url} is not a web address"))?;
        self.check(&u)?;
        Ok(u)
    }

    /// A proxy would do the resolving, out of our sight, so a public-only client uses none.
    /// An [`inside`](Self::inside) client keeps the system's proxy settings: reaching an
    /// identity provider through the organisation's own proxy is how some networks work.
    fn without_proxy(&self, builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        match self.reach {
            Reach::Public => builder.no_proxy(),
            Reach::Inside => builder,
        }
    }

    /// A client held to this guard: its names are resolved and checked here, its redirects
    /// (at most `max_redirects`) are checked hop by hop, and it uses no proxy. Callers still
    /// [`check`](Self::check) the first address, which the client never sees as a name when
    /// it is an address literal.
    pub fn client(
        &self,
        builder: reqwest::ClientBuilder,
        max_redirects: usize,
    ) -> reqwest::Result<reqwest::Client> {
        let hop = self.clone();
        self.without_proxy(builder)
            .dns_resolver(Arc::new(GuardedDns(self.clone())))
            .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                if attempt.previous().len() > max_redirects {
                    attempt.error("too many redirects")
                } else if let Err(why) = hop.check(attempt.url()) {
                    attempt.error(why)
                } else {
                    attempt.follow()
                }
            }))
            .build()
    }

    /// [`client`](Self::client) that follows no redirect at all: a `3xx` answer is handed
    /// back as it is.
    pub fn client_without_redirects(
        &self,
        builder: reqwest::ClientBuilder,
    ) -> reqwest::Result<reqwest::Client> {
        self.without_proxy(builder)
            .dns_resolver(Arc::new(GuardedDns(self.clone())))
            .redirect(reqwest::redirect::Policy::none())
            .build()
    }
}

fn not_allowed(host: &str) -> String {
    format!("{host} is not an address Baseline will fetch: it is on a private or local network")
}

/// The resolver behind [`Guard::client`].
struct GuardedDns(Guard);

impl GuardedDns {
    async fn lookup(guard: Guard, host: String) -> std::io::Result<Vec<SocketAddr>> {
        let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
        if addrs.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{host} has no address"),
            ));
        }
        if !guard.trusts(&host) && addrs.iter().any(|a| guard.refuses(a.ip())) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                not_allowed(&host),
            ));
        }
        Ok(addrs)
    }
}

impl Resolve for GuardedDns {
    fn resolve(&self, name: Name) -> Resolving {
        let guard = self.0.clone();
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs = Self::lookup(guard, host).await?;
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

/// Reads a response body, refusing anything over `max` bytes without holding it.
pub async fn body_up_to(mut res: reqwest::Response, max: usize) -> Result<Vec<u8>, String> {
    if res.content_length().is_some_and(|n| n > max as u64) {
        return Err("the answer is too large".into());
    }
    let mut out = Vec::new();
    loop {
        match res.chunk().await {
            Ok(Some(chunk)) => {
                if out.len() + chunk.len() > max {
                    return Err("the answer is too large".into());
                }
                out.extend_from_slice(&chunk);
            }
            Ok(None) => return Ok(out),
            Err(e) => return Err(e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn address_literals_on_the_inside_are_refused() {
        let g = Guard::public_only();
        for bad in [
            "http://127.0.0.1/",
            "http://127.0.0.1:5432/",
            "http://10.0.0.5/internal/report.pdf",
            "http://192.168.1.1/",
            "http://172.16.0.9/",
            "http://169.254.169.254/latest/meta-data/",
            "http://100.64.0.1/",
            "http://0.0.0.0/",
            "http://[::1]/",
            "http://[::ffff:10.0.0.5]/",
            "http://[fd00:ec2::254]/",
            "http://[fe80::1]/",
            "http://[64:ff9b::a00:5]/",
            // Decimal, octal and hex spellings are the same addresses to a URL parser.
            "http://2130706433/",
            "http://0177.0.0.1/",
            "http://0x7f.1/",
            "ftp://example.org/",
            "file:///etc/passwd",
            "gopher://example.org/",
        ] {
            assert!(g.check(&u(bad)).is_err(), "{bad}");
        }
        for ok in [
            "https://example.org/",
            "http://example.org:8080/x",
            "https://93.184.216.34/",
            "https://[2606:2800:220:1:248:1893:25c8:1946]/",
        ] {
            assert!(g.check(&u(ok)).is_ok(), "{ok}");
        }
    }

    #[test]
    fn the_source_an_administrator_entered_is_let_through_and_nothing_else() {
        let g = Guard::trusting(&u("http://127.0.0.1:8080/drupal"));
        assert!(g.check(&u("http://127.0.0.1:9000/files/a.png")).is_ok());
        assert!(g.check(&u("http://127.0.0.2/")).is_err());
        assert!(g.check(&u("http://10.0.0.5/")).is_err());
        let g = Guard::trusting(&u("https://old.example.gov/"));
        assert!(g.trusts("OLD.example.gov."));
        assert!(!g.trusts("evil.example"));
    }

    #[test]
    fn an_inside_guard_still_refuses_the_metadata_service() {
        let g = Guard::inside();
        assert!(g.check(&u("https://10.0.0.5/realms/town")).is_ok());
        assert!(g.check(&u("http://127.0.0.1:8081/")).is_ok());
        for bad in [
            "http://169.254.169.254/latest/meta-data/iam/security-credentials/",
            "http://[fd00:ec2::254]/",
            "http://[fe80::1]/",
            "http://0.0.0.0/",
            "http://[::ffff:169.254.169.254]/",
        ] {
            assert!(g.check(&u(bad)).is_err(), "{bad}");
        }
    }

    /// A name that resolves to this computer is refused when it is resolved, before any
    /// connection: the listener never hears from us.
    #[tokio::test]
    async fn names_that_resolve_to_the_inside_are_refused() {
        assert!(
            GuardedDns::lookup(Guard::public_only(), "localhost".into())
                .await
                .is_err()
        );
        assert!(
            GuardedDns::lookup(Guard::inside(), "localhost".into())
                .await
                .is_ok()
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = hits.clone();
        tokio::spawn(async move {
            while listener.accept().await.is_ok() {
                seen.fetch_add(1, Ordering::SeqCst);
            }
        });
        let client = Guard::public_only()
            .client(reqwest::Client::builder(), 5)
            .unwrap();
        let err = client
            .get(format!("http://localhost:{port}/"))
            .send()
            .await
            .unwrap_err();
        assert!(err.is_connect() || err.is_request(), "{err:?}");
        assert_eq!(hits.load(Ordering::SeqCst), 0, "nothing was sent");
    }

    /// A public-looking first hop cannot send the client inside with a redirect.
    #[tokio::test]
    async fn redirects_to_the_inside_are_refused() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // The "inside" service the redirect points at.
        let inside = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let inside_port = inside.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = hits.clone();
        tokio::spawn(async move {
            while inside.accept().await.is_ok() {
                seen.fetch_add(1, Ordering::SeqCst);
            }
        });
        // The first hop: a source the guard trusts, answering with a redirect.
        let front = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let front_port = front.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = front.accept().await {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(
                        format!(
                            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.2:{inside_port}/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });
        let source = u(&format!("http://127.0.0.1:{front_port}/"));
        let guard = Guard::trusting(&source);
        let client = guard.client(reqwest::Client::builder(), 5).unwrap();
        assert!(guard.check(&source).is_ok());
        let err = client.get(source).send().await.unwrap_err();
        assert!(err.is_redirect(), "{err:?}");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "the redirect was not followed"
        );
    }
}
