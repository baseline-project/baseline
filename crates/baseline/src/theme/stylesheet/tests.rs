//! A site's stylesheet against a real Postgres (`db::test_database`), through the router: the
//! JSON API, the files, the public page, the tools, a backup, and an install with two sites.
//! (The Settings screen's tests are beside it: `admin::settings::stylesheet_tests`.)

use super::*;
use crate::sites::tests::{Two, two};
use axum::body::Body;
use axum::http::{HeaderMap, Request};
use serde_json::Value;
use tower::ServiceExt;

pub(crate) const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";

pub(crate) const CSS: &str = "/* preload: fonts/Body.woff2 */\n@font-face { font-family: Body; src: url(\"fonts/Body.woff2\") format(\"woff2\"); }\nbody { font-family: Body, system-ui, sans-serif; }\n.site-head a { padding: 12px; }\n";

/// A file that starts the way woff2 files do.
pub(crate) fn woff2(fill: u8, len: usize) -> Vec<u8> {
    let mut f = b"wOF2".to_vec();
    f.resize(len.max(4), fill);
    f
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

pub(crate) struct Got {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl Got {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
    pub fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    }
    /// How many queries the request made (`Server-Timing`).
    pub fn queries(&self) -> u32 {
        self.header("server-timing")
            .split("desc=\"")
            .nth(1)
            .and_then(|s| s.split(' ').next())
            .and_then(|n| n.parse().ok())
            .expect("a query count in Server-Timing")
    }
}

pub(crate) async fn send(t: &Two, req: axum::http::request::Builder, body: Body) -> Got {
    let res = t
        .router
        .clone()
        .oneshot(req.body(body).unwrap())
        .await
        .unwrap();
    let (parts, body) = res.into_parts();
    Got {
        status: parts.status,
        headers: parts.headers,
        body: axum::body::to_bytes(body, 1 << 24).await.unwrap(),
    }
}

/// A visitor's request: no session.
pub(crate) async fn visit(t: &Two, host: &str, path: &str) -> Got {
    send(
        t,
        Request::get(path).header(header::HOST, host),
        Body::empty(),
    )
    .await
}

/// The administrator's request to the JSON API.
pub(crate) async fn api(t: &Two, method: &str, host: &str, body: Option<Value>) -> Got {
    let mut req = Request::builder()
        .method(method)
        .uri(API_PATH)
        .header(header::HOST, host)
        .header(header::COOKIE, &t.cookie);
    if body.is_some() {
        req = req.header(header::CONTENT_TYPE, "application/json");
    }
    send(
        t,
        req,
        body.map(|b| Body::from(b.to_string())).unwrap_or_default(),
    )
    .await
}

/// Sets the bundle on `host` and returns it as the API answers.
async fn put(t: &Two, host: &str, body: Value) -> Value {
    let got = api(t, "PUT", host, Some(body)).await;
    assert_eq!(got.status, StatusCode::OK, "{}", got.text());
    got.json()["stylesheet"].clone()
}

/// The messages a refused `PUT` answers with.
async fn refused(t: &Two, body: Value) -> Vec<String> {
    let got = api(t, "PUT", A, Some(body)).await;
    assert_eq!(
        got.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        got.text()
    );
    assert_eq!(got.header("content-type"), "application/problem+json");
    got.json()["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["message"].as_str().unwrap().to_owned())
        .collect()
}

/// A published page on `host`.
pub(crate) async fn publish(t: &Two, host: &str, title: &str, path: &str) -> Uuid {
    let (s, body) = t
        .send(
            "POST",
            host,
            "/api/v1/content",
            Some(json!({"type": "page", "path": path, "values": {"title": title},
                        "sections": [{"type": "text", "values": {"body": "<p>Open on weekdays.</p>"}}]})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (s, body) = t
        .send(
            "POST",
            host,
            &format!("/api/v1/content/{id}/transitions"),
            Some(json!({"action": "publish"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    id.parse().unwrap()
}

async fn stored_pages(t: &Two, site: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM rendered_page WHERE site_id = $1")
        .bind(site)
        .fetch_one(&t.db)
        .await
        .unwrap()
}

/// How many stylesheets and fonts are kept, on every site.
pub(crate) async fn rows(t: &Two) -> (i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM site_stylesheet), (SELECT count(*) FROM site_stylesheet_font)",
    )
    .fetch_one(&t.db)
    .await
    .unwrap()
}

pub(crate) fn link(href: &str) -> String {
    format!("<link rel=\"stylesheet\" href=\"{href}\">")
}

#[test]
fn the_hash_covers_the_stylesheet_and_every_font() {
    let font = |name: &str, bytes: &[u8]| (name.to_owned(), Bytes::copy_from_slice(bytes));
    let base = hash_of("a{}", &[font("a.woff2", b"wOF2x")]);
    assert_eq!(base.len(), 32);
    assert!(hash_ok(&base));
    assert_eq!(base, hash_of("a{}", &[font("a.woff2", b"wOF2x")]));
    for other in [
        hash_of("a{ }", &[font("a.woff2", b"wOF2x")]),
        hash_of("a{}", &[font("a.woff2", b"wOF2y")]),
        hash_of("a{}", &[font("b.woff2", b"wOF2x")]),
        hash_of("a{}", &[]),
        hash_of(
            "a{}",
            &[font("a.woff2", b"wOF2x"), font("b.woff2", b"wOF2x")],
        ),
        // Where one part ends and the next begins is part of it.
        hash_of("a{}a.woff2", &[font("", b"wOF2x")]),
    ] {
        assert_ne!(base, other);
    }
    assert!(!hash_ok("../../etc/passwd"));
    assert!(!hash_ok(&base.to_uppercase()));
    assert_eq!(
        Link::new(&base, &["a.woff2".into()]),
        Link {
            href: format!("/site-theme/{base}/site.css"),
            preload: vec![format!("/site-theme/{base}/fonts/a.woff2")],
        }
    );
}

#[tokio::test]
async fn a_site_without_a_stylesheet_has_plain_pages() {
    let t = two().await;
    publish(&t, A, "Harbor office", "/harbor").await;
    let page = visit(&t, A, "/harbor").await;
    assert_eq!(page.status, StatusCode::OK);
    let html = page.text();
    assert!(!html.contains("stylesheet"), "{html}");
    assert!(!html.contains("rel=\"preload\""), "{html}");
    assert!(crate::theme::browser_sized_targets(&html));
    let got = api(&t, "GET", A, None).await;
    assert_eq!(got.status, StatusCode::OK);
    assert_eq!(got.json(), json!({"stylesheet": null}));
    // Removing what is not there is not an error, and writes nothing.
    assert_eq!(
        api(&t, "DELETE", A, None).await.status,
        StatusCode::NO_CONTENT
    );
    let audited: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_event WHERE action LIKE 'stylesheet.%'")
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert_eq!(audited, 0);
}

/// What a stylesheet can hang its rules on in `<body>`: `home` on the home page, and the
/// page's type on every page, pages that are no content item's included.
#[tokio::test]
async fn the_body_says_which_page_it_is() {
    let t = two().await;
    publish(&t, A, "Welcome to Port Alder", "/").await;
    publish(&t, A, "Harbor office", "/harbor").await;
    let (s, body) = t
        .send(
            "POST",
            A,
            "/api/v1/content",
            Some(json!({"type": "news", "path": "/news/ferry",
                        "values": {"title": "The ferry runs late", "summary": "<p>An hour late today.</p>"},
                        "sections": [{"type": "text", "values": {"body": "<p>The noon ferry leaves at one.</p>"}}]})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let news = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (s, body) = t
        .send(
            "POST",
            A,
            &format!("/api/v1/content/{news}/transitions"),
            Some(json!({"action": "publish"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    for (path, class) in [
        ("/", "home type-page"),
        ("/harbor", "type-page"),
        ("/news/ferry", "type-news"),
        ("/search?q=harbor", "type-search"),
        ("/no-such-page", "type-not-found"),
    ] {
        let html = visit(&t, A, path).await.text();
        assert_eq!(
            html.matches("<body").count(),
            1,
            "{path}: one body, with its classes"
        );
        assert!(
            html.contains(&format!("<body class=\"{class}\">\n<a class=\"skip\"")),
            "{path}: {html}"
        );
    }
    // The editor's canvas draws the same page.
    let (s, edit) = t.get(A, &format!("/admin/content/{news}/edit")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        edit.contains("&#60;body class=&#34;type-news&#34;&#62;"),
        "{edit}"
    );
}

#[tokio::test]
async fn every_page_links_it_and_is_drawn_again_when_it_changes() {
    let t = two().await;
    t.admin_of(t.b).await;
    let item = publish(&t, A, "Harbor office", "/harbor").await;
    publish(&t, A, "Parking", "/parking").await;
    publish(&t, B, "Trails", "/trails").await;
    assert_eq!(stored_pages(&t, t.a).await, 2);
    // What a browser found on the page with its old look.
    crate::checks::axe::record(
        &t.db,
        item,
        Uuid::now_v7(),
        &[json!({"id": "link-name", "impact": "serious", "help": "x", "tags": [], "nodes": 1})],
        "",
    )
    .await
    .unwrap();

    // Set: every stored page of the site is dropped, and drawn again with the link.
    let font = woff2(7, 900);
    let set = put(
        &t,
        A,
        json!({"css": CSS, "fonts": [{"name": "Body.woff2", "data": b64(&font)}]}),
    )
    .await;
    let hash = set["hash"].as_str().unwrap().to_owned();
    let href = set["url"].as_str().unwrap().to_owned();
    assert_eq!(href, format!("/site-theme/{hash}/site.css"));
    assert_eq!(set["size"], CSS.len());
    assert_eq!(
        set["fonts"],
        json!([{"name": "Body.woff2", "size": 900, "preload": true,
                "url": format!("/site-theme/{hash}/fonts/Body.woff2")}])
    );
    assert_eq!(stored_pages(&t, t.a).await, 0, "every page dropped");
    assert_eq!(stored_pages(&t, t.b).await, 1, "the other site's are not");
    let scans: i64 = sqlx::query_scalar("SELECT count(*) FROM axe_scan WHERE item_id = $1")
        .bind(item)
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(scans, 0, "the page is due for a scan with its new look");

    let page = visit(&t, A, "/harbor").await;
    let html = page.text();
    let head = &html[..html.find("</head>").unwrap()];
    assert!(head.contains(&link(&href)), "{head}");
    assert!(
        head.contains(&format!(
            "<link rel=\"preload\" href=\"/site-theme/{hash}/fonts/Body.woff2\" as=\"font\" type=\"font/woff2\" crossorigin>"
        )),
        "{head}"
    );
    assert_eq!(html.matches("rel=\"stylesheet\"").count(), 1);
    // Still no script file and no inline style: the beacon is the page's only script.
    assert!(!html.contains("<style") && !html.contains(" style="));
    assert_eq!(html.matches("<script").count(), 1);
    assert!(!html.contains("<script src"));
    // The page's own policy lets a stylesheet and fonts from this site load, and no others.
    let csp = page.header("content-security-policy");
    assert!(csp.contains("style-src 'self'"), "{csp}");
    assert!(csp.contains("font-src 'self' data:"), "{csp}");
    assert!(csp.contains("default-src 'self'"), "{csp}");
    // Stored again, and carrying the key that drops it next time.
    let deps: Vec<String> = sqlx::query_scalar(
        "SELECT dependencies FROM rendered_page WHERE site_id = $1 AND path = '/harbor'",
    )
    .bind(t.a)
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert!(deps.contains(&KEY.to_owned()), "{deps:?}");
    // The other site's pages do not link it.
    assert!(!visit(&t, B, "/trails").await.text().contains("stylesheet"));

    // The same files again: nothing changes, nothing is dropped.
    let again = put(
        &t,
        A,
        json!({"css": CSS, "fonts": [{"name": "Body.woff2", "data": b64(&font)}]}),
    )
    .await;
    assert_eq!(again["hash"], hash.as_str());
    assert_eq!(stored_pages(&t, t.a).await, 1);

    // Replace: a new address, the page linking it, the old address gone.
    let replaced = put(&t, A, json!({"css": format!("{CSS}a {{ color: #00c }}\n")})).await;
    let new_href = replaced["url"].as_str().unwrap().to_owned();
    assert_ne!(new_href, href);
    assert_eq!(replaced["fonts"][0]["name"], "Body.woff2", "fonts kept");
    assert_eq!(stored_pages(&t, t.a).await, 0);
    let html = visit(&t, A, "/harbor").await.text();
    assert!(html.contains(&link(&new_href)) && !html.contains(&href));
    assert_eq!(visit(&t, A, &href).await.status, StatusCode::NOT_FOUND);
    assert_eq!(visit(&t, A, &new_href).await.status, StatusCode::OK);

    // Remove: plain pages again, and nothing answers at the old addresses.
    assert_eq!(
        api(&t, "DELETE", A, None).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(stored_pages(&t, t.a).await, 0);
    let html = visit(&t, A, "/parking").await.text();
    assert!(!html.contains("stylesheet") && !html.contains("site-theme"));
    assert!(crate::theme::browser_sized_targets(&html));
    assert_eq!(visit(&t, A, &new_href).await.status, StatusCode::NOT_FOUND);
    assert_eq!(rows(&t).await, (0, 0));
    assert_eq!(
        api(&t, "GET", A, None).await.json(),
        json!({"stylesheet": null})
    );

    // Each change is in the audit log, by the person who made it, without the files.
    let log: Vec<(String, Uuid, String, Option<Value>)> = sqlx::query_as(
        "SELECT action, actor_id, target_type, after FROM audit_event
          WHERE action LIKE 'stylesheet.%' ORDER BY id",
    )
    .fetch_all(&t.db)
    .await
    .unwrap();
    assert_eq!(
        log.iter().map(|l| l.0.as_str()).collect::<Vec<_>>(),
        [
            "stylesheet.create",
            "stylesheet.update",
            "stylesheet.delete"
        ]
    );
    assert!(
        log.iter()
            .all(|l| l.1 == crate::auth::dev::LOADTEST_ADMIN_ID && l.2 == "site_stylesheet")
    );
    assert_eq!(log[0].3.as_ref().unwrap()["hash"], hash.as_str());
    assert_eq!(
        log[0].3.as_ref().unwrap()["fonts"],
        json!([{"name": "Body.woff2", "size": 900}])
    );
    assert!(
        !log[0]
            .3
            .as_ref()
            .unwrap()
            .to_string()
            .contains("font-family")
    );
    assert_eq!(
        crate::admin::people::audit::words("stylesheet.update", None),
        "Changed the stylesheet"
    );
}

#[tokio::test]
async fn drawing_a_page_costs_no_more_queries_with_a_stylesheet() {
    let t = two().await;
    publish(&t, A, "Harbor office", "/harbor").await;
    let stored_without = visit(&t, A, "/harbor").await.queries();
    let drop_page = || async {
        sqlx::query("DELETE FROM rendered_page WHERE site_id = $1")
            .bind(t.a)
            .execute(&t.db)
            .await
            .unwrap();
    };
    // Twice without: the first draw warms what the server keeps in memory.
    drop_page().await;
    visit(&t, A, "/harbor").await;
    drop_page().await;
    let without = visit(&t, A, "/harbor").await;
    assert!(!without.text().contains("stylesheet"));
    put(&t, A, json!({"css": "body { margin: 0 }"})).await;
    let with = visit(&t, A, "/harbor").await;
    assert!(with.text().contains("rel=\"stylesheet\""));
    assert_eq!(with.queries(), without.queries());
    // And a stored page is the same lookups as ever.
    assert_eq!(visit(&t, A, "/harbor").await.queries(), stored_without);
    assert!(stored_without < without.queries());
}

#[tokio::test]
async fn files_are_served_by_their_hash_to_be_kept_for_good() {
    let t = two().await;
    let (body_font, mono) = (woff2(1, 4000), woff2(2, 2500));
    let set = put(
        &t,
        A,
        json!({"css_base64": b64(CSS.as_bytes()),
               "fonts": [{"name": "Body.woff2", "data": b64(&body_font)},
                         {"name": "Mono-Regular.woff2", "data": format!("data:font/woff2;base64,{}", b64(&mono))}]}),
    )
    .await;
    let hash = set["hash"].as_str().unwrap();
    let css = visit(&t, A, set["url"].as_str().unwrap()).await;
    assert_eq!(css.status, StatusCode::OK);
    assert_eq!(css.text(), CSS);
    assert_eq!(css.header("content-type"), "text/css; charset=utf-8");
    for got in [
        &css,
        &visit(&t, A, &format!("/site-theme/{hash}/fonts/Body.woff2")).await,
    ] {
        assert_eq!(
            got.header("cache-control"),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(got.header("x-content-type-options"), "nosniff");
        assert_eq!(got.header("content-security-policy"), "default-src 'none'");
        assert!(got.headers.get("set-cookie").is_none());
    }
    let font = visit(
        &t,
        A,
        &format!("/site-theme/{hash}/fonts/Mono-Regular.woff2"),
    )
    .await;
    assert_eq!(font.status, StatusCode::OK);
    assert_eq!(font.header("content-type"), "font/woff2");
    assert_eq!(font.body.as_ref(), mono.as_slice());
    // The stylesheet is sent compressed to a browser that takes it; a font is not.
    let br = |path: String| {
        send(
            &t,
            Request::get(path)
                .header(header::HOST, A)
                .header(header::ACCEPT_ENCODING, "br"),
            Body::empty(),
        )
    };
    assert_eq!(
        br(set["url"].as_str().unwrap().to_owned())
            .await
            .header("content-encoding"),
        "br"
    );
    assert_eq!(
        br(format!("/site-theme/{hash}/fonts/Body.woff2"))
            .await
            .header("content-encoding"),
        ""
    );
    // HEAD answers too.
    let head = send(
        &t,
        Request::head(set["url"].as_str().unwrap()).header(header::HOST, A),
        Body::empty(),
    )
    .await;
    assert_eq!(head.status, StatusCode::OK);
    // Found by hash alone: on the install's other site, and on a host that is no site's.
    for host in [B, "127.0.0.1:8090"] {
        assert_eq!(
            visit(&t, host, set["url"].as_str().unwrap()).await.status,
            StatusCode::OK,
            "{host}"
        );
    }
    // Nothing else answers.
    for path in [
        format!("/site-theme/{}/site.css", "0".repeat(32)),
        format!("/site-theme/{hash}/other.css"),
        format!("/site-theme/{hash}/fonts/Missing.woff2"),
        format!("/site-theme/{hash}/fonts/Body.woff2/x"),
        format!("/site-theme/{hash}/fonts/..%2Fsite.css"),
        format!("/site-theme/{}/site.css", hash.to_uppercase()),
        format!("/site-theme/{hash}"),
        "/site-theme/".to_owned(),
    ] {
        assert_eq!(
            visit(&t, A, &path).await.status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    // The API gives the stylesheet's text back, and never a font's bytes.
    let got = api(&t, "GET", A, None).await.json();
    assert_eq!(got["stylesheet"]["css"], CSS);
    assert_eq!(got["stylesheet"]["fonts"].as_array().unwrap().len(), 2);
    assert!(got["stylesheet"]["fonts"][0].get("data").is_none());
}

#[tokio::test]
async fn what_is_refused_says_why_and_keeps_nothing() {
    let t = two().await;
    let font = b64(&woff2(3, 64));
    // Nothing sent, and nothing there to keep.
    assert_eq!(
        refused(&t, json!({})).await,
        ["Choose the stylesheet: a .css file."]
    );
    assert_eq!(
        refused(&t, json!({"css": " \n"})).await,
        ["The stylesheet is empty."]
    );
    // It may not fetch anything from outside its bundle.
    assert_eq!(
        refused(&t, json!({"css": "@import url(\"https://fonts.example/css2?family=Inter\");\nbody { background: url(https://tracker.example/p.gif) }"})).await,
        [
            "Line 1: @import is not accepted. Put every rule in this one stylesheet.",
            "Line 2: url(https://tracker.example/p.gif) is not accepted. Use a font uploaded with the stylesheet, like url(\"fonts/Name.woff2\"), or a data: URI.",
        ]
    );
    assert_eq!(
        refused(
            &t,
            json!({"css": "@font-face { font-family: X; src: url(fonts/X.woff2) }"})
        )
        .await,
        [
            "Line 1: url(fonts/X.woff2) names a font that is not uploaded. Upload X.woff2 with the stylesheet."
        ]
    );
    // Fonts: woff2 by their first bytes, whatever they are called.
    assert_eq!(
        refused(&t, json!({"css": "a{}", "fonts": [{"name": "X.woff2", "data": b64(b"wOFF\0\x01\0\0 an older format")}]})).await,
        ["X.woff2 is not a woff2 font: it does not start the way woff2 files do. Save the font as woff2 and send it again."]
    );
    assert_eq!(
        refused(&t, json!({"css": "a{}", "fonts": [{"name": "X.ttf", "data": font}, {"name": "../X.woff2", "data": font}]})).await,
        [
            "\u{201c}X.ttf\u{201d} cannot be a font's name. Use letters, numbers, hyphens, underscores and dots, ending in .woff2, like Name-Bold.woff2.",
            "\u{201c}../X.woff2\u{201d} cannot be a font's name. Use letters, numbers, hyphens, underscores and dots, ending in .woff2, like Name-Bold.woff2.",
        ]
    );
    assert_eq!(
        refused(&t, json!({"css": "a{}", "fonts": [{"name": "X.woff2", "data": font}, {"name": "X.woff2", "data": font}]})).await,
        ["Two fonts are called X.woff2. Give each its own name."]
    );
    assert_eq!(
        refused(&t, json!({"css": "a{}", "fonts": [{"name": "X.woff2"}]})).await,
        ["The site has no font called X.woff2 to keep. Send the file."]
    );
    // Sizes: 512 KB of stylesheet, 400 KB a font, six fonts.
    assert_eq!(
        refused(&t, json!({"css": format!("a{{}}{}", " ".repeat(CSS_MAX))})).await,
        ["The stylesheet is just over 512 KB. It can be 512 KB at most."]
    );
    assert_eq!(
        refused(
            &t,
            json!({"css": format!("a{{}}{}", " ".repeat(CSS_MAX * 2))})
        )
        .await,
        ["The stylesheet is 1.0 MB. It can be 512 KB at most."]
    );
    assert_eq!(
        refused(&t, json!({"css": "a{}", "fonts": [{"name": "Big.woff2", "data": b64(&woff2(0, FONT_MAX + 1))}]})).await,
        ["Big.woff2 is just over 400 KB. A font can be 400 KB at most."]
    );
    let seven: Vec<Value> = (0..7)
        .map(|i| json!({"name": format!("F{i}.woff2"), "data": font}))
        .collect();
    assert_eq!(
        refused(&t, json!({"css": "a{}", "fonts": seven})).await,
        ["That is 7 fonts. A site can have 6 at most."]
    );
    // Every problem at once: the files and the rules.
    assert_eq!(
        refused(
            &t,
            json!({"css": "@import 'x.css'; @font-face { src: url(fonts/Bad.woff2) }",
                           "fonts": [{"name": "Bad.woff2", "data": b64(b"not a font")}]})
        )
        .await
        .len(),
        2
    );
    // How it is sent.
    assert_eq!(
        refused(&t, json!({"css": "a{}", "css_base64": "YXt9"})).await,
        ["Send the stylesheet once: css (its text) or css_base64, not both."]
    );
    assert_eq!(
        refused(
            &t,
            json!({"css_base64": "not base64!", "fonts": [{"name": "X.woff2", "data": "***"}]})
        )
        .await,
        [
            "This must be the file in base64.",
            "This must be the file in base64."
        ]
    );
    assert_eq!(
        refused(&t, json!({"css_base64": b64(&[0xff, 0xfe, 0x00])})).await,
        ["The stylesheet is not UTF-8 text. Save it as UTF-8 and send it again."]
    );
    let got = api(&t, "PUT", A, Some(json!({"stylesheet": "a{}"}))).await;
    assert_eq!(got.status, StatusCode::BAD_REQUEST, "{}", got.text());
    // Exactly at the limits is fine.
    let most = format!("a{{}}{}", " ".repeat(CSS_MAX - 3));
    assert_eq!(rows(&t).await, (0, 0), "nothing kept so far");
    assert_eq!(stored_pages(&t, t.a).await, 0);
    let six: Vec<Value> = (0..6)
        .map(|i| json!({"name": format!("F{i}.woff2"), "data": b64(&woff2(i, 300))}))
        .collect();
    let set = put(&t, A, json!({"css": most, "fonts": six})).await;
    assert_eq!(set["size"], CSS_MAX);
    assert_eq!(rows(&t).await, (1, 6));
    let big = put(
        &t,
        A,
        json!({"fonts": [{"name": "Most.woff2", "data": b64(&woff2(9, FONT_MAX))}]}),
    )
    .await;
    assert_eq!(
        big["fonts"],
        json!([{"name": "Most.woff2", "size": FONT_MAX, "preload": false,
        "url": format!("/site-theme/{}/fonts/Most.woff2", big["hash"].as_str().unwrap())}])
    );
    // A refused change leaves what is there as it was.
    assert_eq!(
        refused(&t, json!({"css": "@import 'x.css';"})).await.len(),
        1
    );
    assert_eq!(
        api(&t, "GET", A, None).await.json()["stylesheet"]["hash"],
        big["hash"]
    );
}

#[tokio::test]
async fn what_is_left_out_stays_as_it_is() {
    let t = two().await;
    let (a, b) = (woff2(1, 100), woff2(2, 200));
    let css = "@font-face { font-family: A; src: url(fonts/A.woff2) }";
    let first = put(
        &t,
        A,
        json!({"css": css, "fonts": [{"name": "A.woff2", "data": b64(&a)}, {"name": "B.woff2", "data": b64(&b)}]}),
    )
    .await;
    // The stylesheet alone: the fonts stay.
    let second = put(&t, A, json!({"css": format!("{css} body {{ margin: 0 }}")})).await;
    assert_ne!(second["hash"], first["hash"]);
    assert_eq!(second["fonts"].as_array().unwrap().len(), 2);
    // The fonts alone, one kept by name and one replaced: the stylesheet stays.
    let b2 = woff2(3, 300);
    let third = put(
        &t,
        A,
        json!({"fonts": [{"name": "A.woff2"}, {"name": "B.woff2", "data": b64(&b2)}]}),
    )
    .await;
    assert_eq!(third["size"], second["size"]);
    assert_eq!(third["fonts"][1]["size"], 300);
    let hash = third["hash"].as_str().unwrap();
    assert_eq!(
        visit(&t, A, &format!("/site-theme/{hash}/fonts/A.woff2"))
            .await
            .body
            .as_ref(),
        a.as_slice()
    );
    assert_eq!(
        visit(&t, A, &format!("/site-theme/{hash}/fonts/B.woff2"))
            .await
            .body
            .as_ref(),
        b2.as_slice()
    );
    // A font the list leaves out goes, unless the stylesheet still names it.
    assert_eq!(
        refused(&t, json!({"fonts": [{"name": "B.woff2"}]})).await,
        [
            "Line 1: url(fonts/A.woff2) names a font that is not uploaded. Upload A.woff2 with the stylesheet."
        ]
    );
    let fourth = put(&t, A, json!({"fonts": [{"name": "A.woff2"}]})).await;
    assert_eq!(fourth["fonts"].as_array().unwrap().len(), 1);
    assert_eq!(rows(&t).await, (1, 1));
    // No fonts at all.
    let fifth = put(&t, A, json!({"css": "body { margin: 0 }", "fonts": []})).await;
    assert_eq!(fifth["fonts"], json!([]));
    assert_eq!(rows(&t).await, (1, 0));
    // A byte-order mark is not part of the stylesheet.
    let bom = put(&t, A, json!({"css": "\u{feff}body { margin: 0 }"})).await;
    assert_eq!(bom["hash"], fifth["hash"]);
}

#[tokio::test]
async fn only_those_who_may_change_settings() {
    let t = two().await;
    // Signed out.
    for method in ["GET", "PUT", "DELETE"] {
        let got = send(
            &t,
            Request::builder()
                .method(method)
                .uri(API_PATH)
                .header(header::HOST, A)
                .header(header::CONTENT_TYPE, "application/json"),
            Body::from("{}"),
        )
        .await;
        assert_eq!(got.status, StatusCode::UNAUTHORIZED, "{method}");
    }
    // Signed in with a role that cannot change settings: everything else is not enough.
    let editor = Uuid::now_v7();
    for method in ["GET", "PUT", "DELETE"] {
        let got = send(
            &t,
            Request::builder()
                .method(method)
                .uri(API_PATH)
                .header(header::HOST, A)
                .header(crate::content::actor::PRINCIPAL_HEADER, editor.to_string())
                .header(
                    crate::content::actor::PERMISSIONS_HEADER,
                    "content.*,media.*,structure.change,people.manage",
                )
                .header(header::CONTENT_TYPE, "application/json"),
            Body::from(json!({"css": "a{}"}).to_string()),
        )
        .await;
        assert_eq!(
            got.status,
            StatusCode::FORBIDDEN,
            "{method}: {}",
            got.text()
        );
        assert!(got.text().contains("settings.change"), "{}", got.text());
    }
    // With it, and nothing else.
    let got = send(
        &t,
        Request::put(API_PATH)
            .header(header::HOST, A)
            .header(crate::content::actor::PRINCIPAL_HEADER, editor.to_string())
            .header(crate::content::actor::PERMISSIONS_HEADER, "settings.change")
            .header(header::CONTENT_TYPE, "application/json"),
        Body::from(json!({"css": "a{}"}).to_string()),
    )
    .await;
    assert_eq!(got.status, StatusCode::OK, "{}", got.text());
    // An administrator of one site is nobody on the other.
    let got = api(&t, "PUT", B, Some(json!({"css": "a{}"}))).await;
    assert_eq!(got.status, StatusCode::FORBIDDEN, "{}", got.text());
    assert_eq!(rows(&t).await, (1, 0), "only the one that was allowed");
}

#[tokio::test]
async fn each_site_has_its_own() {
    let t = two().await;
    t.admin_of(t.b).await;
    publish(&t, A, "Harbor office", "/harbor").await;
    publish(&t, B, "Trails", "/trails").await;
    let a = put(&t, A, json!({"css": "body { color: #012 }"})).await;
    let b = put(&t, B, json!({"css": "body { color: #210 }"})).await;
    assert_ne!(a["hash"], b["hash"]);
    let (a_href, b_href) = (a["url"].as_str().unwrap(), b["url"].as_str().unwrap());
    let (on_a, on_b) = (
        visit(&t, A, "/harbor").await.text(),
        visit(&t, B, "/trails").await.text(),
    );
    assert!(on_a.contains(&link(a_href)) && !on_a.contains(b_href));
    assert!(on_b.contains(&link(b_href)) && !on_b.contains(a_href));
    assert_eq!(
        api(&t, "GET", B, None).await.json()["stylesheet"]["css"],
        "body { color: #210 }"
    );
    // Removing one site's leaves the other's.
    assert_eq!(
        api(&t, "DELETE", A, None).await.status,
        StatusCode::NO_CONTENT
    );
    assert!(!visit(&t, A, "/harbor").await.text().contains("stylesheet"));
    assert!(visit(&t, B, "/trails").await.text().contains(&link(b_href)));
    assert_eq!(visit(&t, B, b_href).await.status, StatusCode::OK);
    // Two sites with the same files share the address, and each keeps its own copy.
    let a2 = put(&t, A, json!({"css": "body { color: #210 }"})).await;
    assert_eq!(a2["hash"], b["hash"]);
    assert_eq!(
        api(&t, "DELETE", B, None).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(visit(&t, A, b_href).await.status, StatusCode::OK);
}

#[tokio::test]
async fn agents_have_the_tools_under_their_role_and_policy() {
    use crate::agents::site_tests::{agent, tool};
    let reg = crate::mcp::registry::registry();
    for (name, method, effect) in [
        ("stylesheet.get", Method::Get, Effect::Read),
        ("stylesheet.set", Method::Put, Effect::Admin),
        ("stylesheet.remove", Method::Delete, Effect::Delete),
    ] {
        let op = reg.get(name).unwrap_or_else(|| panic!("{name} is a tool"));
        assert_eq!((op.method, op.path, op.effect), (method, API_PATH, effect));
        assert_eq!(op.permission, Some("settings.change"));
        assert!(!op.people_only, "{name}");
        assert!(reg.tools_json().contains(&format!("\"name\":\"{name}\"")));
    }

    let t = two().await;
    publish(&t, A, "Harbor office", "/harbor").await;
    let result = |body: &str| -> Value {
        let v: Value = serde_json::from_str(body).unwrap();
        v["result"].clone()
    };
    // An agent that may act alone, with a role that may change settings.
    let (_, alone) = agent(&t, A, "Theme bot", "act_alone").await;
    let (s, body) = tool(
        &t,
        A,
        &alone,
        "stylesheet.set",
        json!({"css": "body { margin: 0 }"}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let r = result(&body);
    assert_eq!(r["isError"], false, "{body}");
    let href = r["structuredContent"]["stylesheet"]["url"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(visit(&t, A, "/harbor").await.text().contains(&link(&href)));
    let (_, body) = tool(&t, A, &alone, "stylesheet.get", json!({})).await;
    assert_eq!(
        result(&body)["structuredContent"]["stylesheet"]["css"],
        "body { margin: 0 }"
    );
    // A refusal reaches the agent in words it can act on.
    let (_, body) = tool(
        &t,
        A,
        &alone,
        "stylesheet.set",
        json!({"css": "@import 'x.css';"}),
    )
    .await;
    let r = result(&body);
    assert_eq!(r["isError"], true, "{body}");
    assert!(
        r["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("@import is not accepted"),
        "{body}"
    );

    // An agent that drafts: its change waits for a person, and nothing changes meanwhile.
    let (_, drafts) = agent(&t, A, "Draft bot", "draft").await;
    let (_, body) = tool(
        &t,
        A,
        &drafts,
        "stylesheet.set",
        json!({"css": "body { margin: 1px }"}),
    )
    .await;
    assert!(body.contains("waiting_for_approval"), "{body}");
    let (_, body) = tool(&t, A, &drafts, "stylesheet.remove", json!({})).await;
    assert!(body.contains("waiting_for_approval"), "{body}");
    // A read-only agent reads, and is refused a change.
    let (_, reader) = agent(&t, A, "Reader bot", "read_only").await;
    let (_, body) = tool(&t, A, &reader, "stylesheet.get", json!({})).await;
    assert_eq!(result(&body)["isError"], false, "{body}");
    let (_, body) = tool(&t, A, &reader, "stylesheet.remove", json!({})).await;
    assert_eq!(result(&body)["isError"], true, "{body}");
    assert!(body.contains("read only"), "{body}");
    // An agent whose role cannot change settings cannot even read it.
    let token = crate::sites::scope(t.a, crate::agents::dev::loadtest_token(&t.db))
        .await
        .unwrap();
    let (_, body) = tool(&t, A, &token, "stylesheet.get", json!({})).await;
    assert_eq!(result(&body)["isError"], true, "{body}");
    assert!(body.contains("settings.change"), "{body}");
    // After all that, the first change is the only one made.
    assert_eq!(
        api(&t, "GET", A, None).await.json()["stylesheet"]["url"],
        href.as_str()
    );
    // The agent's change is in the audit log under its own name.
    let by: Vec<String> = sqlx::query_scalar(
        "SELECT a.name FROM audit_event e JOIN agent a ON a.id = e.actor_id
          WHERE e.action = 'stylesheet.create'",
    )
    .fetch_all(&t.db)
    .await
    .unwrap();
    assert_eq!(by, ["Theme bot"]);
}

#[tokio::test]
async fn a_page_with_the_stylesheet_is_scanned_for_target_size() {
    let t = two().await;
    publish(&t, A, "Harbor office", "/harbor").await;
    let stored = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT html FROM rendered_page WHERE site_id = $1 AND path = '/harbor'",
        )
        .bind(t.a)
        .fetch_one(&t.db)
        .await
        .unwrap()
    };
    // Raw HTML: the browser sizes links and buttons, so the rule is left out.
    let plain = stored().await;
    assert_eq!(crate::theme::scan_exemptions(&plain), ["target-size"]);
    assert!(
        crate::checks::axe::harness(&plain, "http://127.0.0.1:8090/", "/*axe*/")
            .contains("window.baselineAxeOff=[\"target-size\"]")
    );
    // With the site's stylesheet the sizes are the site's own: the rule is on.
    let set = put(&t, A, json!({"css": ".site-head a { padding: 2px }"})).await;
    visit(&t, A, "/harbor").await;
    let styled = stored().await;
    assert!(styled.contains(&link(set["url"].as_str().unwrap())));
    assert!(!crate::theme::browser_sized_targets(&styled));
    assert!(crate::theme::scan_exemptions(&styled).is_empty());
    let harness = crate::checks::axe::harness(&styled, "http://127.0.0.1:8090/", "/*axe*/");
    assert!(harness.contains("window.baselineAxeOff=[]"), "{harness}");
    // The scan's page loads the stylesheet from this server, whatever host it is called by.
    assert!(harness.contains("<head><base href=\"http://127.0.0.1:8090/\">"));
    assert_eq!(
        visit(&t, "127.0.0.1:8090", set["url"].as_str().unwrap())
            .await
            .status,
        StatusCode::OK
    );
    // Removed: exempt again.
    api(&t, "DELETE", A, None).await;
    visit(&t, A, "/harbor").await;
    assert_eq!(
        crate::theme::scan_exemptions(&stored().await),
        ["target-size"]
    );
}

#[tokio::test]
async fn a_backup_holds_it_and_a_restore_puts_it_back() {
    use crate::sites::scope;
    crate::backups::site_tests::backup_dir();
    let t = two().await;
    t.admin_of(t.b).await;
    publish(&t, B, "Trails", "/trails").await;
    let font = woff2(0xd1, 50_000);
    let kept = put(
        &t,
        B,
        json!({"css": CSS, "fonts": [{"name": "Body.woff2", "data": b64(&font)}]}),
    )
    .await;
    let other = put(&t, A, json!({"css": "body { color: #012 }"})).await;
    visit(&t, B, "/trails").await;

    let (s, body) = t.send("POST", B, "/api/v1/backups", Some(json!({}))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let id: Uuid = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    scope(t.b, crate::backups::run(&t.db, id)).await.unwrap();
    {
        let mut c = t.db.acquire().await.unwrap();
        let plans = crate::backups::tables(&mut c, t.b).await.unwrap();
        let at = |name: &str| plans.iter().position(|p| p.table == name);
        assert!(at("site_stylesheet").is_some() && at("site_stylesheet_font").is_some());
        assert!(
            at("site_stylesheet") < at("site_stylesheet_font"),
            "parents first"
        );
    }

    // After the backup, B's stylesheet is replaced and A's is changed.
    let changed = put(&t, B, json!({"css": "body { margin: 0 }", "fonts": []})).await;
    assert_ne!(changed["hash"], kept["hash"]);
    let other_now = put(&t, A, json!({"css": "body { color: #345 }"})).await;
    assert_ne!(other_now["hash"], other["hash"]);

    scope(t.b, crate::backups::restore(&t.db, id, Uuid::nil()))
        .await
        .unwrap();
    let back = api(&t, "GET", B, None).await.json();
    assert_eq!(back["stylesheet"]["hash"], kept["hash"]);
    assert_eq!(back["stylesheet"]["css"], CSS);
    let hash = kept["hash"].as_str().unwrap();
    assert_eq!(
        visit(&t, B, &format!("/site-theme/{hash}/fonts/Body.woff2"))
            .await
            .body
            .as_ref(),
        font.as_slice()
    );
    assert!(
        visit(&t, B, "/trails")
            .await
            .text()
            .contains(&link(kept["url"].as_str().unwrap()))
    );
    // The other site's is as it was left.
    assert_eq!(
        api(&t, "GET", A, None).await.json()["stylesheet"]["hash"],
        other_now["hash"]
    );
}
