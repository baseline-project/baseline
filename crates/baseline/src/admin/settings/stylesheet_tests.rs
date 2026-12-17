//! Settings › Stylesheet against a real Postgres, through the router, as a browser posts its
//! form: nothing chosen, files refused, an upload, fonts kept and dropped, too much at once,
//! and Remove with its question first. No script is involved.

use crate::sites::tests::{Two, two};
use crate::theme::stylesheet::tests::{A, CSS, Got, api, link, publish, rows, send, visit, woff2};
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use uuid::Uuid;

fn multipart(parts: &[(&str, Option<&str>, &[u8])]) -> (String, Vec<u8>) {
    let boundary = "baseline-test-boundary-7MA4YWxk";
    let mut body = Vec::new();
    for (name, file, bytes) in parts {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        let head = match file {
            Some(f) => format!(
                "Content-Disposition: form-data; name=\"{name}\"; filename=\"{f}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
            ),
            None => format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n"),
        };
        body.extend_from_slice(head.as_bytes());
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// The Settings › Stylesheet form, posted as a browser posts it.
async fn upload(t: &Two, parts: &[(&str, Option<&str>, &[u8])]) -> Got {
    let (content_type, body) = multipart(parts);
    send(
        t,
        Request::post("/admin/settings/stylesheet")
            .header(header::HOST, A)
            .header(header::COOKIE, &t.cookie)
            .header(header::ORIGIN, "https://portalder.gov")
            .header(header::CONTENT_TYPE, content_type),
        Body::from(body),
    )
    .await
}

async fn screen(t: &Two, uri: &str) -> String {
    let got = send(
        t,
        Request::get(uri)
            .header(header::HOST, A)
            .header(header::COOKIE, &t.cookie),
        Body::empty(),
    )
    .await;
    assert_eq!(got.status, StatusCode::OK, "{uri}");
    got.text()
}

#[tokio::test]
async fn the_settings_screen_uploads_replaces_and_removes() {
    let t = two().await;
    publish(&t, A, "Harbor office", "/harbor").await;
    let page = screen(&t, "/admin/settings/stylesheet").await;
    assert!(
        page.contains("This site has no stylesheet of its own."),
        "{page}"
    );
    assert!(page.contains("<h2 class=\"ts-title\">Stylesheet</h2>"));
    // In Settings' own list and the main menu.
    assert!(
        page.contains(
            "<a href=\"/admin/settings/stylesheet\" aria-current=\"page\">Stylesheet</a>"
        )
    );
    assert!(page.contains("enctype=\"multipart/form-data\""));
    assert!(
        page.contains("name=\"css\" type=\"file\"")
            && page.contains("name=\"fonts\" type=\"file\"")
    );
    assert!(!page.contains("Remove stylesheet"), "nothing to remove yet");
    // The shell's one line (kit/head.html) aside.
    let own = page.replace(
        "<script>document.documentElement.classList.add(\"js\")</script>",
        "",
    );
    assert!(!own.contains("<script>"), "no script of its own");

    // Nothing chosen.
    let got = upload(&t, &[("css", Some(""), b""), ("fonts", Some(""), b"")]).await;
    assert_eq!(got.status, StatusCode::UNPROCESSABLE_ENTITY);
    let page = got.text();
    assert!(
        page.contains("The stylesheet was not saved. Fix these:"),
        "{page}"
    );
    assert!(page.contains("<a href=\"#css\">Choose the stylesheet: a .css file.</a>"));
    assert!(page.contains("id=\"css-error\"") && page.contains("aria-invalid=\"true\""));

    // A stylesheet that would call out, and a file that is not a font: both said at once.
    let got = upload(
        &t,
        &[
            (
                "css",
                Some("site.css"),
                b"@import 'https://fonts.example/x.css';",
            ),
            ("fonts", Some("Body.woff2"), b"OTTO not woff2"),
        ],
    )
    .await;
    assert_eq!(got.status, StatusCode::UNPROCESSABLE_ENTITY);
    let page = got.text();
    assert!(
        page.contains("<a href=\"#fonts\">Body.woff2 is not a woff2 font"),
        "{page}"
    );
    assert!(
        page.contains("<a href=\"#css\">Line 1: @import is not accepted."),
        "{page}"
    );
    assert_eq!(rows(&t).await, (0, 0));

    // Upload: the stylesheet and two fonts (a browser may send a path with the name).
    let (body_font, mono) = (woff2(5, 68_000), woff2(6, 22_000));
    let got = upload(
        &t,
        &[
            ("css", Some("theme/cabot.css"), CSS.as_bytes()),
            ("fonts", Some("Body.woff2"), &body_font),
            ("fonts", Some("fonts/Mono.woff2"), &mono),
        ],
    )
    .await;
    assert_eq!(got.status, StatusCode::SEE_OTHER, "{}", got.text());
    assert_eq!(
        got.header("location"),
        "/admin/settings/stylesheet?done=saved"
    );
    let page = screen(&t, "/admin/settings/stylesheet?done=saved").await;
    assert!(page.contains("Saved. Every page of the site uses it now."));
    let hash: String = sqlx::query_scalar("SELECT hash FROM site_stylesheet WHERE site_id = $1")
        .bind(t.a)
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert!(
        page.contains(&format!(
            "<a href=\"/site-theme/{hash}/site.css\">site.css</a>"
        )),
        "{page}"
    );
    assert!(page.contains("Body.woff2 · 68 KB, loads early"), "{page}");
    assert!(page.contains("Mono.woff2 · 22 KB"));
    assert!(page.contains("by Load test"), "{page}");
    assert!(
        page.contains("Fonts to keep")
            && page.contains("name=\"keep\" value=\"Body.woff2\" checked")
    );
    assert!(
        visit(&t, A, "/harbor")
            .await
            .text()
            .contains(&link(&format!("/site-theme/{hash}/site.css")))
    );

    // Nothing chosen, everything still ticked: nothing to save.
    let got = upload(
        &t,
        &[
            ("css", Some(""), b""),
            ("listed", None, b"1"),
            ("keep", None, b"Body.woff2"),
            ("keep", None, b"Mono.woff2"),
            ("fonts", Some(""), b""),
        ],
    )
    .await;
    assert_eq!(got.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        got.text()
            .contains("Choose a file first: a stylesheet, a font, or both.")
    );

    // Untick a font the stylesheet still names: refused, and the tick boxes stay as sent.
    let got = upload(&t, &[("listed", None, b"1"), ("keep", None, b"Mono.woff2")]).await;
    assert_eq!(got.status, StatusCode::UNPROCESSABLE_ENTITY);
    let page = got.text();
    assert!(
        page.contains("url(fonts/Body.woff2) names a font that is not uploaded."),
        "{page}"
    );
    assert!(page.contains("name=\"keep\" value=\"Mono.woff2\" checked"));
    assert!(
        page.contains("name=\"keep\" value=\"Body.woff2\">"),
        "{page}"
    );

    // Untick Mono and send a new Body: one font left, with the new bytes.
    let body2 = woff2(8, 70_000);
    let got = upload(
        &t,
        &[
            ("listed", None, b"1"),
            ("keep", None, b"Body.woff2"),
            ("fonts", Some("Body.woff2"), &body2),
        ],
    )
    .await;
    assert_eq!(got.status, StatusCode::SEE_OTHER, "{}", got.text());
    let now = api(&t, "GET", A, None).await.json();
    assert_eq!(now["stylesheet"]["css"], CSS);
    assert_eq!(
        now["stylesheet"]["fonts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| (f["name"].as_str().unwrap(), f["size"].as_i64().unwrap()))
            .collect::<Vec<_>>(),
        [("Body.woff2", 70_000)]
    );

    // Too much at once: turned away whole, in words.
    let huge = vec![b'a'; super::stylesheet::UPLOAD_MAX + 4096];
    let got = upload(&t, &[("css", Some("site.css"), &huge)]).await;
    assert_eq!(got.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(
        got.text()
            .contains("That is more than a stylesheet and its fonts can be."),
        "{}",
        got.text()
    );

    // Remove asks first, on a page of its own address, then removes.
    let page = screen(&t, "/admin/settings/stylesheet?remove=ask").await;
    assert!(page.contains("role=\"dialog\"") && page.contains("Remove the stylesheet?"));
    assert!(page.contains("<form method=\"post\" action=\"/admin/settings/stylesheet/remove\">"));
    assert!(page.contains("Keep the stylesheet"));
    assert_eq!(rows(&t).await, (1, 1), "asking removes nothing");
    let got = send(
        &t,
        Request::post("/admin/settings/stylesheet/remove")
            .header(header::HOST, A)
            .header(header::COOKIE, &t.cookie)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded"),
        Body::empty(),
    )
    .await;
    assert_eq!(got.status, StatusCode::SEE_OTHER);
    assert_eq!(
        got.header("location"),
        "/admin/settings/stylesheet?done=removed"
    );
    let page = screen(&t, "/admin/settings/stylesheet?done=removed").await;
    assert!(page.contains("Removed. Every page of the site is plain HTML again."));
    assert!(page.contains("This site has no stylesheet of its own."));
    assert!(!visit(&t, A, "/harbor").await.text().contains("stylesheet"));
    assert_eq!(rows(&t).await, (0, 0));
    // The admin's search finds the screen by what people call it.
    let found = crate::search::places(
        "css",
        &crate::auth::CurrentPrincipal {
            id: Uuid::nil(),
            kind: crate::auth::PrincipalKind::Person,
            name: String::new(),
            email: None,
            session_id: Uuid::nil(),
            permissions: vec!["settings.change".into()],
        },
    );
    assert_eq!(found[0].href, "/admin/settings/stylesheet");
}

#[tokio::test]
async fn the_screen_is_for_those_who_may_change_settings() {
    let t = two().await;
    // Signed out: sign in first.
    let page = visit(&t, A, "/admin/settings/stylesheet").await;
    assert_eq!(page.status, StatusCode::SEE_OTHER);
    assert!(page.header("location").starts_with("/sign-in"));
    // An administrator of one site is nobody on the other: the screen and its forms refuse.
    for (method, uri) in [
        ("GET", "/admin/settings/stylesheet"),
        ("POST", "/admin/settings/stylesheet"),
        ("POST", "/admin/settings/stylesheet/remove"),
    ] {
        let got = send(
            &t,
            Request::builder()
                .method(method)
                .uri(uri)
                .header(header::HOST, "parks.portalder.gov")
                .header(header::COOKIE, &t.cookie),
            Body::empty(),
        )
        .await;
        assert_eq!(got.status, StatusCode::FORBIDDEN, "{method} {uri}");
    }
    // A form from another site's page is refused before anything is read.
    let set = api(&t, "PUT", A, Some(serde_json::json!({"css": "a{}"}))).await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.text());
    let got = send(
        &t,
        Request::post("/admin/settings/stylesheet/remove")
            .header(header::HOST, A)
            .header(header::COOKIE, &t.cookie)
            .header(header::ORIGIN, "https://elsewhere.example"),
        Body::empty(),
    )
    .await;
    assert_eq!(got.status, StatusCode::FORBIDDEN);
    assert_eq!(rows(&t).await, (1, 0), "still there");
}
