//! Outbound requests for extensions (API 1.2, `baseline:ext/http`), guarded against SSRF.
//!
//! For every request, and again for every redirect hop:
//!
//! 1. **Declared hosts only.** The URL's host must be one the manifest names (`http = [...]`),
//!    exactly. IP-address URLs never match (a manifest can't name an address).
//! 2. **Resolve, then check.** Baseline resolves the host itself and refuses it if *any*
//!    address is private, loopback, link-local (169.254.169.254, the cloud metadata service,
//!    included), carrier-grade NAT, multicast, reserved or documentation space, in IPv4 or IPv6
//!    (IPv4-mapped and NAT64 forms are unwrapped first). See [`blocked`].
//! 3. **Pin.** The connection goes to the address that was checked: the client is told that
//!    address for the host, so a second, different DNS answer (rebinding) can't be used.
//! 4. **Redirects** are followed by hand, at most [`Net::max_redirects`], each hop checked from
//!    step 1. `303` (and `301`/`302` after a POST) turns into a GET without a body.
//! 5. **Limits.** One deadline for the whole request ([`Net::timeout`]), a response body cap
//!    ([`Net::max_body`]), `https` only, no proxy, no cookies kept.
//!
//! Only tools, hooks and jobs reach this; drawing a section never does.
use baseline_ext::{HttpRequest, HttpResponse};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Name resolution, so tests can answer like a hostile DNS server.
pub trait Resolve: Send + Sync {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> BoxFuture<'a, std::io::Result<Vec<SocketAddr>>>;
}

/// The system's resolver.
pub struct SystemDns;

impl Resolve for SystemDns {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> BoxFuture<'a, std::io::Result<Vec<SocketAddr>>> {
        Box::pin(async move { Ok(tokio::net::lookup_host((host, port)).await?.collect()) })
    }
}

/// How extension requests go out.
#[derive(Clone)]
pub struct Net {
    pub resolver: Arc<dyn Resolve>,
    /// Exact addresses let through although private (tests' own servers). Empty in production.
    pub allow: Vec<SocketAddr>,
    /// Plain `http://` is refused unless this is off (tests' own servers).
    pub https_only: bool,
    pub timeout: Duration,
    pub max_body: usize,
    pub max_redirects: u8,
}

impl Default for Net {
    fn default() -> Self {
        Net {
            resolver: Arc::new(SystemDns),
            allow: Vec::new(),
            https_only: true,
            timeout: Duration::from_secs(10),
            max_body: 1 << 20,
            max_redirects: 5,
        }
    }
}

tokio::task_local! {
    static NET: Net;
}

/// Runs `f` with requests going out through `net` (tests).
pub async fn with<F: Future>(net: Net, f: F) -> F::Output {
    NET.scope(net, f).await
}

/// The rules for this task: [`with`]'s, or the defaults.
pub fn current() -> Net {
    NET.try_with(Net::clone).unwrap_or_default()
}

fn v4_blocked(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local() // 169.254/16: the metadata service lives here
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || a == 0
        || (a == 100 && (64..128).contains(&b)) // carrier-grade NAT
        || (a == 192 && b == 0 && c == 0) // IETF protocol assignments
        || (a == 198 && (b == 18 || b == 19)) // benchmarking
        || a >= 240 // reserved
}

/// An address an extension may never reach.
pub fn blocked(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4_blocked(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return v4_blocked(v4);
            }
            let seg = v6.segments();
            // NAT64 (64:ff9b::/96) carries an IPv4 address in its last 32 bits.
            if seg[0] == 0x64 && seg[1] == 0xff9b && seg[2..6] == [0, 0, 0, 0] {
                let o = v6.octets();
                return v4_blocked(Ipv4Addr::new(o[12], o[13], o[14], o[15]));
            }
            v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_multicast()
                || (seg[0] & 0xfe00) == 0xfc00 // unique local (fd00:ec2::254 too)
                || (seg[0] & 0xffc0) == 0xfe80 // link local
                || (seg[0] & 0xffc0) == 0xfec0 // site local
                || (seg[0] == 0x2001 && seg[1] == 0x0db8) // documentation
                || (seg[0] == 0 && seg[1..6] == [0, 0, 0, 0, 0]) // IPv4-compatible, ::/96
                || (seg[0] == 0x64 && seg[1] == 0xff9b && seg[2] == 1) // local-use NAT64
                || seg[0] == 0x2002 // 6to4: carries an IPv4 address, which may be private
                || (seg[0] == 0x2001 && seg[1] == 0) // Teredo: carries an obscured IPv4 address
        }
    }
}

const METHODS: &[&str] = &["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"];
/// Request headers an extension can't set.
const DROP_REQUEST: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "upgrade",
    "proxy-authorization",
    "te",
    "trailer",
];

/// Sends `req` for extension `ext`, which may reach `hosts`.
pub async fn fetch(
    net: &Net,
    hosts: &[String],
    ext: &str,
    req: HttpRequest,
) -> Result<HttpResponse, String> {
    let started = Instant::now();
    let mut method = req.method.trim().to_ascii_uppercase();
    if !METHODS.contains(&method.as_str()) {
        return Err(format!("{method} is not a method extensions may use."));
    }
    if req.headers.len() > 30 {
        return Err("A request may carry at most 30 headers.".into());
    }
    if req.body.len() > net.max_body {
        return Err(format!(
            "A request body may be at most {} KB.",
            net.max_body >> 10
        ));
    }
    let mut body = req.body;
    let mut url =
        url::Url::parse(req.url.trim()).map_err(|_| format!("{} is not an address.", req.url))?;
    for hop in 0..=net.max_redirects {
        let left = net
            .timeout
            .checked_sub(started.elapsed())
            .ok_or("The request took too long.")?;
        let scheme_ok = url.scheme() == "https" || (!net.https_only && url.scheme() == "http");
        if !scheme_ok {
            return Err(format!("{url} is not an https:// address."));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err("Addresses with a user name or password are refused.".into());
        }
        let host = match url.host() {
            Some(url::Host::Domain(d)) => d.to_ascii_lowercase(),
            Some(h) => {
                return Err(format!(
                    "{h} is an address, not one of this extension's hosts."
                ));
            }
            None => return Err(format!("{url} has no host.")),
        };
        if !hosts.iter().any(|h| h.eq_ignore_ascii_case(&host)) {
            return Err(format!(
                "{host} is not one of this extension's hosts (http = [...] in its manifest)."
            ));
        }
        let port = url.port_or_known_default().unwrap_or(443);
        let addrs = tokio::time::timeout(left, net.resolver.resolve(&host, port))
            .await
            .map_err(|_| "The request took too long.".to_owned())?
            .map_err(|e| format!("{host} could not be found ({e})."))?;
        let Some(first) = addrs.first().copied() else {
            return Err(format!("{host} could not be found."));
        };
        if let Some(bad) = addrs
            .iter()
            .find(|a| blocked(a.ip()) && !net.allow.contains(a))
        {
            return Err(format!(
                "{host} resolves to {}, a private or reserved address; Baseline won't connect to it.",
                bad.ip()
            ));
        }
        // Pinned: this client knows only the address just checked for this host.
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .resolve(&host, first)
            .connect_timeout(left.min(Duration::from_secs(5)))
            .timeout(left)
            .user_agent(format!("Baseline extension ({ext})"))
            .build()
            .map_err(|e| e.to_string())?;
        let m = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
        let mut rb = client.request(m, url.clone());
        for (k, v) in &req.headers {
            if !DROP_REQUEST.contains(&k.to_ascii_lowercase().as_str()) {
                rb = rb.header(k.as_str(), v.as_str());
            }
        }
        if !body.is_empty() {
            rb = rb.body(body.clone());
        }
        // In words for the extension's page; the technical reason goes to the log.
        let mut res = rb.send().await.map_err(|e| {
            tracing::info!(host, error = %without_url(&e), "extensions: request failed");
            if e.is_connect() {
                // Nothing came back at all, refused or timed out connecting.
                format!("{host} did not answer")
            } else if e.is_timeout() {
                format!("{host} did not answer in time")
            } else {
                format!("{host} did not answer properly")
            }
        })?;
        let status = res.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let Some(loc) = res
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            else {
                return Err(format!("{host} redirected without saying where."));
            };
            if hop == net.max_redirects {
                break;
            }
            url = url
                .join(loc)
                .map_err(|_| format!("{host} redirected to {loc}, which is not an address."))?;
            if status == 303 || (matches!(status, 301 | 302) && method == "POST") {
                method = "GET".into();
                body.clear();
            }
            continue;
        }
        let headers = res
            .headers()
            .iter()
            .filter(|(k, _)| *k != reqwest::header::SET_COOKIE)
            .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
            .collect();
        let mut out = Vec::new();
        loop {
            let chunk = tokio::time::timeout(
                net.timeout.saturating_sub(started.elapsed()),
                res.chunk(),
            )
            .await
            .map_err(|_| format!("{host} did not answer in time"))?
            .map_err(|e| {
                tracing::info!(host, error = %without_url(&e), "extensions: reading failed");
                format!("{host} stopped answering part way through")
            })?;
            let Some(chunk) = chunk else { break };
            if out.len() + chunk.len() > net.max_body {
                return Err(format!(
                    "{host} answered with more than {} KB.",
                    net.max_body >> 10
                ));
            }
            out.extend_from_slice(&chunk);
        }
        return Ok(HttpResponse {
            status,
            headers,
            body: out,
        });
    }
    Err(format!(
        "More than {} redirects; stopped.",
        net.max_redirects
    ))
}

fn without_url(e: &reqwest::Error) -> String {
    let mut s = e.to_string();
    if let Some(u) = e.url() {
        s = s.replace(u.as_str(), "the address");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, response::IntoResponse, routing::get};
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[test]
    fn private_and_reserved_addresses_are_blocked() {
        for ip in ["2002:7f00:1::1", "2002:a9fe:a9fe::1", "2001:0:4136:e378::1"] {
            assert!(blocked(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "198.18.0.1",
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "fd00:ec2::254",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "64:ff9b::7f00:1",
            "64:ff9b::a9fe:a9fe",
            "2001:db8::1",
            "::127.0.0.1",
        ] {
            assert!(blocked(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "93.184.216.34",
            "1.1.1.1",
            "2606:4700:4700::1111",
            "64:ff9b::5db8:d822",
        ] {
            assert!(!blocked(ip.parse().unwrap()), "{ip}");
        }
    }

    /// Answers from a table, counting how often each name was asked.
    struct Fake {
        answers: HashMap<&'static str, Vec<Vec<SocketAddr>>>,
        asked: Mutex<HashMap<String, usize>>,
    }

    impl Resolve for Fake {
        fn resolve<'a>(
            &'a self,
            host: &'a str,
            _port: u16,
        ) -> BoxFuture<'a, std::io::Result<Vec<SocketAddr>>> {
            Box::pin(async move {
                let n = {
                    let mut a = self.asked.lock().unwrap();
                    let n = a.entry(host.to_owned()).or_default();
                    *n += 1;
                    *n
                };
                let list = self.answers.get(host).ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::NotFound, "no such host")
                })?;
                // Later answers repeat the last.
                Ok(list[(n - 1).min(list.len() - 1)].clone())
            })
        }
    }

    fn sa(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    fn req(url: &str) -> HttpRequest {
        HttpRequest {
            method: "GET".into(),
            url: url.into(),
            ..HttpRequest::default()
        }
    }

    async fn server() -> SocketAddr {
        let app = Router::new()
            .route("/ok", get(|| async { "hello" }))
            .route(
                "/to-metadata",
                get(|| async {
                    (
                        axum::http::StatusCode::FOUND,
                        [("location", "http://meta.example.org/latest/meta-data/")],
                    )
                        .into_response()
                }),
            )
            .route(
                "/to-elsewhere",
                get(|| async {
                    (
                        axum::http::StatusCode::FOUND,
                        [("location", "http://undeclared.example.net/")],
                    )
                        .into_response()
                }),
            )
            .route(
                "/to-ok",
                get(|| async {
                    (
                        axum::http::StatusCode::MOVED_PERMANENTLY,
                        [("location", "/ok")],
                    )
                        .into_response()
                }),
            )
            .route(
                "/loop",
                get(|| async {
                    (axum::http::StatusCode::FOUND, [("location", "/loop")]).into_response()
                }),
            )
            .route("/big", get(|| async { "x".repeat(2 << 20) }))
            .route(
                "/slow",
                get(|| async {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    "late"
                }),
            )
            .route(
                "/cookie",
                get(|| async { ([("set-cookie", "s=1")], "c").into_response() }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr
    }

    fn net(
        addr: SocketAddr,
        answers: HashMap<&'static str, Vec<Vec<SocketAddr>>>,
    ) -> (Net, Arc<Fake>) {
        let fake = Arc::new(Fake {
            answers,
            asked: Mutex::new(HashMap::new()),
        });
        (
            Net {
                resolver: fake.clone(),
                allow: vec![addr],
                https_only: false,
                timeout: Duration::from_millis(1500),
                ..Net::default()
            },
            fake,
        )
    }

    fn hosts() -> Vec<String> {
        vec![
            "api.example.org".into(),
            "meta.example.org".into(),
            "rebind.example.org".into(),
            "loopback.example.org".into(),
            "rebind-meta.example.org".into(),
        ]
    }

    #[tokio::test]
    async fn the_ssrf_guard_holds() {
        let addr = server().await;
        let port = addr.port();
        let (n, fake) = net(
            addr,
            HashMap::from([
                ("api.example.org", vec![vec![addr]]),
                // The cloud metadata service, by name.
                (
                    "meta.example.org",
                    vec![vec![sa(&format!("169.254.169.254:{port}"))]],
                ),
                // DNS rebinding: a harmless answer first, then loopback. Pinned, so the second
                // answer is never used for the connection that was checked.
                (
                    "rebind.example.org",
                    vec![vec![addr], vec![sa(&format!("127.0.0.1:{}", port + 1))]],
                ),
                // Rebinding to the metadata service.
                (
                    "rebind-meta.example.org",
                    vec![vec![addr], vec![sa(&format!("169.254.169.254:{port}"))]],
                ),
                // Loopback on another port (not the test server's), and a mixed answer.
                (
                    "loopback.example.org",
                    vec![vec![addr, sa(&format!("127.0.0.2:{port}"))]],
                ),
            ]),
        );
        let get = |url: String| {
            let n = n.clone();
            async move { fetch(&n, &hosts(), "lab", req(&url)).await }
        };

        let ok = get(format!("http://api.example.org:{port}/ok"))
            .await
            .unwrap();
        assert_eq!((ok.status, ok.body.as_slice()), (200, b"hello".as_slice()));
        // Undeclared hosts and raw addresses.
        let e = get(format!("http://undeclared.example.net:{port}/ok"))
            .await
            .unwrap_err();
        assert!(e.contains("not one of this extension's hosts"), "{e}");
        let e = get(format!("http://127.0.0.1:{port}/ok"))
            .await
            .unwrap_err();
        assert!(e.contains("is an address"), "{e}");
        let e = get("http://[::1]/ok".into()).await.unwrap_err();
        assert!(e.contains("is an address"), "{e}");
        // Names that resolve to the metadata service or to loopback.
        let e = get(format!("http://meta.example.org:{port}/"))
            .await
            .unwrap_err();
        assert!(
            e.contains("169.254.169.254") && e.contains("private or reserved"),
            "{e}"
        );
        let e = get(format!("http://loopback.example.org:{port}/ok"))
            .await
            .unwrap_err();
        assert!(e.contains("127.0.0.2"), "any bad answer refuses: {e}");
        // Rebinding: the first lookup is checked and pinned; the request succeeds against it.
        let ok = get(format!("http://rebind.example.org:{port}/ok"))
            .await
            .unwrap();
        assert_eq!(ok.status, 200);
        assert_eq!(fake.asked.lock().unwrap()["rebind.example.org"], 1);
        // A second request resolves again, gets loopback, and is refused.
        let e = get(format!("http://rebind.example.org:{port}/ok"))
            .await
            .unwrap_err();
        assert!(e.contains("127.0.0.1"), "{e}");
        // The same against the metadata service.
        let ok = get(format!("http://rebind-meta.example.org:{port}/ok"))
            .await
            .unwrap();
        assert_eq!(ok.status, 200);
        let e = get(format!("http://rebind-meta.example.org:{port}/ok"))
            .await
            .unwrap_err();
        assert!(e.contains("169.254.169.254"), "{e}");
        assert_eq!(fake.asked.lock().unwrap()["rebind-meta.example.org"], 2);
        // Redirects are checked hop by hop.
        let e = get(format!("http://api.example.org:{port}/to-metadata"))
            .await
            .unwrap_err();
        assert!(e.contains("169.254.169.254"), "{e}");
        let e = get(format!("http://api.example.org:{port}/to-elsewhere"))
            .await
            .unwrap_err();
        assert!(e.contains("undeclared.example.net"), "{e}");
        let ok = get(format!("http://api.example.org:{port}/to-ok"))
            .await
            .unwrap();
        assert_eq!(ok.body, b"hello");
        let e = get(format!("http://api.example.org:{port}/loop"))
            .await
            .unwrap_err();
        assert!(e.contains("redirects"), "{e}");
        // Size and time.
        let e = get(format!("http://api.example.org:{port}/big"))
            .await
            .unwrap_err();
        assert!(e.contains("more than 1024 KB"), "{e}");
        let e = get(format!("http://api.example.org:{port}/slow"))
            .await
            .unwrap_err();
        assert!(e.contains("did not answer in time"), "{e}");
        // No cookies come back to the extension.
        let ok = get(format!("http://api.example.org:{port}/cookie"))
            .await
            .unwrap();
        assert!(ok.headers.iter().all(|(k, _)| k != "set-cookie"));
        // Production rules: https only.
        let strict = Net {
            resolver: n.resolver.clone(),
            ..Net::default()
        };
        let e = fetch(
            &strict,
            &hosts(),
            "lab",
            req(&format!("http://api.example.org:{port}/ok")),
        )
        .await
        .unwrap_err();
        assert!(e.contains("https"), "{e}");
        // Even our test server is private under production rules.
        let e = fetch(
            &strict,
            &hosts(),
            "lab",
            req(&format!("https://api.example.org:{port}/ok")),
        )
        .await
        .unwrap_err();
        assert!(e.contains("private or reserved"), "{e}");
    }
}
