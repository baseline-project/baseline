//! The security layer every request passes through (registered in `routes::router`).
//!
//! **Cross-site requests.** A request that changes something (anything but GET, HEAD and
//! OPTIONS) and carries the session cookie must come from one of our own pages. The browser
//! says where it came from in `Sec-Fetch-Site` and `Origin`; a request those say came from
//! somewhere else is refused with 403 before any handler runs. This holds for every route
//! at once: forms, multipart uploads, the editor's `fetch` calls and the JSON API, whether
//! or not the handler remembers to check. The cookie is `SameSite=Lax` as well, which keeps
//! it off cross-site posts in the first place; this check also covers a neighbouring
//! subdomain, which `SameSite` counts as the same site. Requests without the cookie
//! (agent, SCIM and OAuth tokens, public forms) carry no one's browser session and are left
//! to their own checks.
//!
//! **Response headers.** Every response gets the headers in [`Headers`], unless the handler
//! set its own (media files send a stricter Content-Security-Policy). Nothing here touches
//! the database.
#[cfg(feature = "manage")]
use crate::AppState;
use axum::{
    extract::{Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use base64::Engine;
use futures_util::FutureExt;
use sha2::{Digest, Sha256};
use std::panic::AssertUnwindSafe;
use std::sync::LazyLock;
use std::time::Duration;

/// Templates with a `<script>` written into the page. Each one's hash goes in the
/// Content-Security-Policy, so they run and nothing else written into a page does.
/// A test fails when a template gains an inline script that is not listed here.
#[cfg(feature = "manage")]
const INLINE_SCRIPT_TEMPLATES: &[&str] = &[
    include_str!("../../templates/forms/form.html"),
    include_str!("../../templates/admin/forms/answers.html"),
    include_str!("../../templates/admin/editor/preview.html"),
    include_str!("../../../baseline-ui/templates/kit/head.html"),
];
/// The public edition's pages have no inline script (no forms, no admin, no timing beacon).
#[cfg(not(feature = "manage"))]
const INLINE_SCRIPT_TEMPLATES: &[&str] = &[];

/// The body of every plain `<script>` (no `src`, no `type`) in `html`.
fn inline_scripts(html: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(at) = rest.find("<script>") {
        let body = &rest[at + "<script>".len()..];
        let Some(end) = body.find("</script>") else {
            break;
        };
        out.push(&body[..end]);
        rest = &body[end..];
    }
    out
}

fn csp_hash(script: &str) -> String {
    format!(
        "'sha256-{}'",
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(script.as_bytes()))
    )
}

/// The Content-Security-Policy for pages and API answers.
///
/// - Script: our own files, and the few inline scripts by hash. No `unsafe-inline`, no
///   `eval`: markup that slips into a page cannot run.
/// - Style: our own files and inline styles (the kit and public theme use `style=""`).
/// - Images and media: ours, `data:`/`blob:` (previews, QR codes) and any https host
///   (a media CDN, images in imported content).
/// - Frames: only our own pages may frame us, and we frame only ourselves (the editor's
///   canvas and the live preview).
/// - `<base>` cannot be repointed; no plugins.
///
/// There is no `form-action`. Chrome applies it to the redirects that follow a form too, and
/// three of our forms end on another origin by design: sign-in by email (on to the identity
/// provider), switching site (on to the other site's address) and the agent consent page (on
/// to the agent's own address). `form-action 'self'` stops all three.
fn content_security_policy() -> String {
    let mut hashes: Vec<String> = INLINE_SCRIPT_TEMPLATES
        .iter()
        .flat_map(|t| inline_scripts(t))
        .chain(BEACON.iter().flat_map(|b| inline_scripts(b)))
        .map(csp_hash)
        .collect();
    hashes.sort();
    hashes.dedup();
    let script_src = if hashes.is_empty() {
        "'self'".to_owned()
    } else {
        format!("'self' {}", hashes.join(" "))
    };
    format!(
        "default-src 'self'; script-src {script_src}; style-src 'self' 'unsafe-inline'; \
         img-src 'self' data: blob: https:; media-src 'self' blob: https:; font-src 'self' data:; \
         connect-src 'self'; frame-src 'self'; frame-ancestors 'self'; base-uri 'self'; \
         object-src 'none'"
    )
}

/// The timing beacon added to public pages (`checks::traffic`). Not in the public edition.
#[cfg(feature = "manage")]
const BEACON: &[&str] = &[crate::checks::traffic::BEACON_JS];
#[cfg(not(feature = "manage"))]
const BEACON: &[&str] = &[];

/// The headers on every response.
pub struct Headers(Vec<(HeaderName, HeaderValue)>);

static CSP: LazyLock<HeaderValue> = LazyLock::new(|| {
    HeaderValue::from_str(&content_security_policy()).expect("the policy is ASCII")
});

impl Headers {
    /// `https`: whether the site is served over https (`BASELINE_ORIGIN`), which adds
    /// `Strict-Transport-Security`. Plain-http development sends everything else.
    pub fn new(https: bool) -> Self {
        let mut h = vec![
            (header::CONTENT_SECURITY_POLICY, CSP.clone()),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
            // For browsers without `frame-ancestors`.
            (
                header::X_FRAME_OPTIONS,
                HeaderValue::from_static("SAMEORIGIN"),
            ),
            // Other sites learn our address, never the page (reset and invitation links
            // carry their token in the path). Not `no-referrer`: that makes browsers send
            // `Origin: null` on our own forms.
            (
                header::REFERRER_POLICY,
                HeaderValue::from_static("strict-origin-when-cross-origin"),
            ),
            (
                HeaderName::from_static("permissions-policy"),
                HeaderValue::from_static(
                    "accelerometer=(), camera=(), geolocation=(), gyroscope=(), magnetometer=(), \
                     microphone=(), payment=(), usb=()",
                ),
            ),
            (
                HeaderName::from_static("cross-origin-opener-policy"),
                HeaderValue::from_static("same-origin"),
            ),
        ];
        if https {
            // One year. Subdomains are left alone: they may be someone else's.
            h.push((
                header::STRICT_TRANSPORT_SECURITY,
                HeaderValue::from_static("max-age=31536000"),
            ));
        }
        Self(h)
    }

    fn apply(&self, res: &mut Response) {
        let headers = res.headers_mut();
        for (name, value) in &self.0 {
            if !headers.contains_key(name) {
                headers.insert(name.clone(), value.clone());
            }
        }
    }
}

/// Why a request counts as coming from another site, or `None` when it is ours (or the
/// browser did not say).
///
/// `Sec-Fetch-Site` is the browser's own word: `same-origin` and `none` (typed, bookmarked)
/// are ours, `cross-site` is not. For `same-site` (a neighbouring subdomain) and browsers
/// that do not send it, `Origin` decides: it must be `ours` or the host this request came to
/// (each site answers at its own address).
pub fn cross_site(headers: &HeaderMap, ours: &str) -> Option<&'static str> {
    let fetch_site = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok());
    match fetch_site {
        Some("same-origin" | "none") => return None,
        Some("cross-site") => return Some("sec-fetch-site"),
        _ => {}
    }
    let origin = headers.get(header::ORIGIN)?.to_str().ok()?;
    if origin == ours {
        return None;
    }
    let here = crate::sites::host_of(headers);
    let same_host = url::Url::parse(origin).ok().is_some_and(|u| {
        let h = match (u.host_str(), u.port()) {
            (Some(h), Some(p)) => format!("{h}:{p}"),
            (Some(h), None) => h.to_owned(),
            _ => return false,
        };
        here.as_deref() == Some(h.as_str())
    });
    (!same_host).then_some("origin")
}

#[cfg(feature = "manage")]
fn refused(path: &str) -> Response {
    const MESSAGE: &str = "Baseline only accepts changes sent from its own pages. Go back, reload the page and try again.";
    let api = ["/api/", "/mcp", "/scim/", "/oauth/"]
        .iter()
        .any(|p| path.starts_with(p));
    if api {
        crate::auth::ApiError::forbidden("cross_site", MESSAGE).into_response()
    } else {
        crate::admin::gate::problem(
            StatusCode::FORBIDDEN,
            crate::admin::gate::Problem {
                icon: "lock",
                title: "This request came from another site".into(),
                body: MESSAGE.into(),
                code: "Error 403".into(),
                ..Default::default()
            },
        )
    }
}

/// How long a request may take: a minute, or fifteen for an upload (multipart, or a body
/// over 2 MB, which only the upload routes accept). Past that the client gets 503 and the
/// work is dropped, so a stalled client or a stuck handler cannot hold memory and a
/// database connection for ever.
fn time_limit(headers: &HeaderMap) -> Duration {
    let multipart = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim_start().starts_with("multipart/"));
    let big = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .is_some_and(|n| n > 2 << 20);
    if multipart || big {
        Duration::from_secs(15 * 60)
    } else {
        Duration::from_secs(60)
    }
}

fn plain(status: StatusCode, text: &'static str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        text,
    )
        .into_response()
}

/// The middleware. See the module docs.
#[cfg(feature = "manage")]
pub async fn guard(State(app): State<AppState>, req: Request, next: Next) -> Response {
    let cfg = &app.auth.config;
    let changes = !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    let mut res = if changes
        && crate::auth::session::read_cookie(req.headers(), crate::auth::session::cookie_name(cfg))
            .is_some()
        && let Some(reason) = cross_site(req.headers(), &cfg.origin.origin().ascii_serialization())
    {
        tracing::info!(
            reason,
            path = req.uri().path(),
            "cross-site request refused"
        );
        refused(req.uri().path())
    } else {
        limited(req, next).await
    };
    app.auth.headers.apply(&mut res);
    res
}

/// The public edition's middleware: the time limit, panics as 500s and the headers. There is
/// no session to carry from another site, so no cross-site check.
#[cfg(not(feature = "manage"))]
pub async fn public_guard(
    State(headers): State<std::sync::Arc<Headers>>,
    req: Request,
    next: Next,
) -> Response {
    let mut res = limited(req, next).await;
    // A 503 (busy, or not ready) says when to come back, and is not kept by a cache.
    if res.status() == StatusCode::SERVICE_UNAVAILABLE
        && !res.headers().contains_key(header::RETRY_AFTER)
    {
        res.headers_mut().insert(
            header::RETRY_AFTER,
            axum::http::HeaderValue::from(crate::public::limits::RETRY_AFTER),
        );
        res.headers_mut().insert(
            header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
    }
    headers.apply(&mut res);
    res
}

/// Runs the request within its time limit, a panic in a handler answering 500 like any other
/// error rather than dropping the connection.
async fn limited(req: Request, next: Next) -> Response {
    let limit = time_limit(req.headers());
    let path = req.uri().path().to_owned();
    match tokio::time::timeout(limit, AssertUnwindSafe(next.run(req)).catch_unwind()).await {
        Ok(Ok(res)) => res,
        Ok(Err(_)) => {
            tracing::error!(path, "a request handler panicked");
            plain(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Something went wrong on our side. Try again.",
            )
        }
        Err(_) => {
            tracing::warn!(path, secs = limit.as_secs(), "request timed out");
            plain(
                StatusCode::SERVICE_UNAVAILABLE,
                "That took too long. Try again.",
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in pairs {
            m.insert(*k, HeaderValue::from_static(v));
        }
        m
    }

    const OURS: &str = "https://cms.example.gov";

    #[test]
    fn our_own_pages_pass() {
        for ok in [
            h(&[]),
            h(&[("sec-fetch-site", "same-origin")]),
            h(&[("sec-fetch-site", "none")]),
            // No-referrer pages post with `Origin: null`; the browser still vouches for them.
            h(&[("sec-fetch-site", "same-origin"), ("origin", "null")]),
            h(&[("origin", OURS)]),
            h(&[("sec-fetch-site", "same-site"), ("origin", OURS)]),
            // A second site's own address.
            h(&[
                ("host", "parks.example.gov"),
                ("origin", "https://parks.example.gov"),
            ]),
        ] {
            assert_eq!(cross_site(&ok, OURS), None, "{ok:?}");
        }
    }

    #[test]
    fn other_sites_are_refused() {
        for bad in [
            h(&[("sec-fetch-site", "cross-site")]),
            h(&[("sec-fetch-site", "cross-site"), ("origin", OURS)]),
            h(&[("origin", "https://evil.example")]),
            // A neighbouring subdomain: SameSite cookies still go, so Origin must stop it.
            h(&[
                ("sec-fetch-site", "same-site"),
                ("origin", "https://blog.example.gov"),
            ]),
            h(&[("origin", "null")]),
            h(&[("sec-fetch-site", "same-site"), ("origin", "null")]),
            h(&[
                ("host", "cms.example.gov"),
                ("origin", "https://cms.example.gov.evil.example"),
            ]),
        ] {
            assert!(cross_site(&bad, OURS).is_some(), "{bad:?}");
        }
    }

    #[test]
    fn https_sites_send_hsts() {
        let has = |h: &Headers| {
            h.0.iter()
                .any(|(n, _)| n == header::STRICT_TRANSPORT_SECURITY)
        };
        assert!(has(&Headers::new(true)));
        assert!(!has(&Headers::new(false)));
    }

    #[test]
    fn uploads_get_longer() {
        assert_eq!(time_limit(&h(&[])), Duration::from_secs(60));
        assert_eq!(
            time_limit(&h(&[("content-type", "multipart/form-data; boundary=x")])),
            Duration::from_secs(900)
        );
        assert_eq!(
            time_limit(&h(&[("content-length", "9000000")])),
            Duration::from_secs(900)
        );
    }

    #[cfg(not(feature = "manage"))]
    #[test]
    fn the_public_policy_allows_no_inline_script() {
        let csp = content_security_policy();
        assert!(csp.contains("script-src 'self';"), "{csp}");
        assert!(!csp.contains("'sha256-"), "{csp}");
        assert!(
            !csp.contains("unsafe-inline';") || csp.contains("style-src 'self' 'unsafe-inline'")
        );
        assert!(csp.contains("frame-ancestors 'self'"));
    }

    #[cfg(feature = "manage")]
    #[test]
    fn policy_allows_our_inline_scripts_and_no_others() {
        let csp = content_security_policy();
        assert!(!csp.contains("script-src 'self' 'unsafe-inline'"));
        assert!(!csp.contains("unsafe-eval"));
        assert!(csp.contains("frame-ancestors 'self'"));
        assert!(csp.contains("object-src 'none'"));
        // Sign-in by email, switching site and agent consent post a form and are then sent to
        // another origin; Chrome applies form-action to those redirects and would stop them.
        assert!(!csp.contains("form-action"));
        // The beacon and each listed template's scripts are there by hash.
        assert!(csp.contains(&csp_hash(
            inline_scripts(crate::checks::traffic::BEACON_JS)[0]
        )));
        assert!(csp.matches("'sha256-").count() >= 5, "{csp}");
    }

    /// An inline script in a template must be constant (its hash is in the policy) and its
    /// template listed in `INLINE_SCRIPT_TEMPLATES`; otherwise the browser refuses to run it.
    #[cfg(feature = "manage")]
    #[test]
    fn every_inline_script_is_in_the_policy() {
        let csp = content_security_policy();
        let src = std::env::var_os("CARGO_MANIFEST_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::current_dir().unwrap());
        let mut roots = Vec::new();
        for cand in [
            src.join("templates"),
            src.join("../baseline-ui/templates"),
            src.join("crates/baseline/templates"),
            src.join("crates/baseline-ui/templates"),
        ] {
            if cand.is_dir() {
                roots.push(cand);
            }
        }
        assert!(!roots.is_empty(), "can't find the templates");
        let mut seen = 0;
        let mut stack = roots;
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                for script in inline_scripts(&text) {
                    seen += 1;
                    assert!(
                        !script.contains("{{") && !script.contains("{%"),
                        "{}: an inline script must not change from page to page",
                        path.display()
                    );
                    assert!(
                        csp.contains(&csp_hash(script)),
                        "{}: add this template to INLINE_SCRIPT_TEMPLATES in routes/guard.rs",
                        path.display()
                    );
                }
                // `onclick=""` and friends never run under the policy.
                for attr in [
                    " onclick=",
                    " onchange=",
                    " onsubmit=",
                    " onload=",
                    " oninput=",
                ] {
                    assert!(
                        !text.contains(attr),
                        "{}: {attr} is blocked by the policy; use a script file",
                        path.display()
                    );
                }
            }
        }
        assert!(seen >= 4, "found only {seen} inline scripts");
    }
}
