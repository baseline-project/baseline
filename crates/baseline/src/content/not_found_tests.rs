//! The page for an address with nothing at it, against a real Postgres through the router: the
//! site's frame, its stylesheet, its languages, one kept copy per site and language, and the
//! plain page when there is no site to draw it for.

use crate::sites::tests::{Two, two};
use crate::theme::stylesheet::tests::{A, api, link, publish, visit};
use axum::http::StatusCode;
use serde_json::json;
use uuid::Uuid;

async fn kept(t: &Two) -> Vec<(Uuid, String)> {
    sqlx::query_as("SELECT site_id, lang FROM not_found_page ORDER BY site_id, lang")
        .fetch_all(&t.db)
        .await
        .unwrap()
}

async fn stored_pages(t: &Two) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM rendered_page")
        .fetch_one(&t.db)
        .await
        .unwrap()
}

async fn menu_link(t: &Two, menu: &str, body: serde_json::Value) {
    let (s, b) = t
        .send(
            "POST",
            A,
            &format!("/api/v1/menus/{menu}/links"),
            Some(body),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
}

#[tokio::test]
async fn an_address_with_nothing_at_it_gets_the_sites_frame() {
    let t = two().await;
    let harbor = publish(&t, A, "Harbor office", "/harbor").await;
    menu_link(
        &t,
        "main",
        json!({"label": "Harbor office", "item_id": harbor}),
    )
    .await;
    menu_link(
        &t,
        "footer",
        json!({"label": "Contact us", "url": "/contact"}),
    )
    .await;
    visit(&t, A, "/harbor").await;
    let pages = stored_pages(&t).await;

    let got = visit(&t, A, "/no-such-page").await;
    assert_eq!(got.status, StatusCode::NOT_FOUND);
    assert_eq!(got.header("content-type"), "text/html; charset=utf-8");
    let html = got.text();
    // The theme's frame: the head a page has, the header and its menu, the footer.
    assert!(
        html.starts_with("<!doctype html>\n<html lang=\"en\">"),
        "{html}"
    );
    assert!(
        html.contains("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">")
    );
    assert!(
        html.contains("<title>Page not found | Port Alder</title>"),
        "{html}"
    );
    assert!(html.contains("<meta name=\"robots\" content=\"noindex\">"));
    assert!(html.contains("<a class=\"skip\" href=\"#main\">Skip to main content</a>"));
    assert!(html.contains("<header class=\"site-head\">"));
    assert!(
        html.contains("<a class=\"site-name\" href=\"/\">Port Alder</a>"),
        "{html}"
    );
    assert!(
        html.contains("<a href=\"/harbor\">Harbor office</a>"),
        "{html}"
    );
    assert!(html.contains("<footer class=\"site-foot\">"));
    assert!(html.contains("<a href=\"/contact\">Contact us</a>"));
    assert!(html.contains("<main id=\"main\" tabindex=\"-1\">"));
    assert!(html.contains("<h1>Page not found</h1>"));
    assert!(html.contains(
        "<p>There is no page at this address. <a href=\"/\">Go to the home page</a>.</p>"
    ));
    // Not a page of the site: no address of its own, nothing marked as the one being read,
    // no breadcrumbs, no script, and (with no stylesheet) no CSS.
    for absent in [
        "rel=\"canonical\"",
        "og:url",
        "aria-current",
        "class=\"crumbs\"",
        "<script",
        "stylesheet",
    ] {
        assert!(!html.contains(absent), "{absent}: {html}");
    }
    assert!(crate::theme::browser_sized_targets(&html));

    // Every address that leads nowhere gets the same page, kept once: after the first, a miss
    // reads it in one query rather than drawing the frame again.
    for path in [
        "/wp-login.php",
        "/a/b/c",
        "/harbor/old",
        "/no-such-page?x=1",
    ] {
        let again = visit(&t, A, path).await;
        assert_eq!(again.status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(again.text(), html, "{path}");
        assert!(again.queries() < got.queries(), "{path}");
    }
    assert_eq!(kept(&t).await, [(t.a, String::new())]);
    assert_eq!(stored_pages(&t).await, pages, "nothing stored per address");
    // A later page of a page that is not there.
    let listing = visit(&t, A, "/no-such-page?page=2").await;
    assert_eq!(listing.status, StatusCode::NOT_FOUND);
    assert_eq!(listing.text(), html);
}

#[tokio::test]
async fn it_follows_the_stylesheet_and_the_menus() {
    let t = two().await;
    let first = visit(&t, A, "/nothing-here").await.text();
    assert!(!first.contains("stylesheet"));

    let set = api(&t, "PUT", A, Some(json!({"css": "body { margin: 0 }"}))).await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.text());
    let href = set.json()["stylesheet"]["url"].as_str().unwrap().to_owned();
    let styled = visit(&t, A, "/nothing-here").await;
    assert_eq!(styled.status, StatusCode::NOT_FOUND);
    let head_end = styled.text().find("</head>").unwrap();
    assert!(
        styled.text()[..head_end].contains(&link(&href)),
        "{}",
        styled.text()
    );
    assert!(!crate::theme::browser_sized_targets(&styled.text()));

    // A new link in the main menu shows on it at once.
    let harbor = publish(&t, A, "Harbor office", "/harbor").await;
    menu_link(
        &t,
        "main",
        json!({"label": "Harbor office", "item_id": harbor}),
    )
    .await;
    assert!(
        visit(&t, A, "/nothing-here")
            .await
            .text()
            .contains("<a href=\"/harbor\">Harbor office</a>")
    );

    // Removed: plain again.
    assert_eq!(
        api(&t, "DELETE", A, None).await.status,
        StatusCode::NO_CONTENT
    );
    let plain = visit(&t, A, "/nothing-here").await.text();
    assert!(!plain.contains("stylesheet") && !plain.contains("site-theme"));
    assert_eq!(kept(&t).await.len(), 1);
}

#[tokio::test]
async fn it_is_in_the_language_of_the_address() {
    let t = two().await;
    for body in [
        json!({"code": "es", "live": true}),
        json!({"code": "vi", "name": "Vietnamese", "native_name": "Tiếng Việt", "live": true}),
    ] {
        let (s, b) = t.send("POST", A, "/api/v1/languages", Some(body)).await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
    }
    let es = visit(&t, A, "/es/no-hay-nada").await;
    assert_eq!(es.status, StatusCode::NOT_FOUND);
    let html = es.text();
    assert!(html.contains("<html lang=\"es\">"), "{html}");
    assert!(html.contains("<title>Página no encontrada | Port Alder</title>"));
    assert!(html.contains("<h1>Página no encontrada</h1>"), "{html}");
    assert!(html.contains(
        "<p>No hay ninguna página en esta dirección. <a href=\"/es\">Ir a la página de inicio</a>.</p>"
    ));
    assert!(html.contains("<a class=\"skip\" href=\"#main\">Ir al contenido principal</a>"));
    assert!(!html.contains("aria-current") && !html.contains("rel=\"canonical\""));
    visit(&t, A, "/es/otra/cosa").await;
    // A language Baseline has no words in: English words, marked as English.
    let vi = visit(&t, A, "/vi/khong-co").await.text();
    assert!(vi.contains("<html lang=\"vi\">"), "{vi}");
    assert!(vi.contains("<header class=\"page-head\" lang=\"en\">\n<h1>Page not found</h1>"));
    assert!(vi.contains("<a href=\"/vi\">Go to the home page</a>"));
    // An address in no language of the site's is in the default one.
    assert!(
        visit(&t, A, "/fr/rien")
            .await
            .text()
            .contains("<h1>Page not found</h1>")
    );
    // One kept page per language, whatever the addresses.
    assert_eq!(
        kept(&t).await,
        [
            (t.a, String::new()),
            (t.a, "es".to_owned()),
            (t.a, "vi".to_owned())
        ]
    );
    // Its words and menus follow the site's languages: a change drops it.
    let (s, b) = t.send("DELETE", A, "/api/v1/languages/vi", None).await;
    assert!(s.is_success(), "{b}");
    assert!(!kept(&t).await.iter().any(|(_, l)| l == "vi"));
}

#[tokio::test]
async fn without_its_frame_the_plain_page() {
    let t = two().await;
    // A host that is no site's, on an install with two: there is no frame to draw.
    let got = visit(&t, "nobody.example", "/no-such-page").await;
    assert_eq!(got.status, StatusCode::NOT_FOUND);
    let html = got.text();
    assert!(html.contains("<h1>Page not found</h1>") && !html.contains("site-head"));
    // Trouble drawing it (here, its table is gone): the plain page all the same.
    sqlx::query("DROP TABLE not_found_page")
        .execute(&t.db)
        .await
        .unwrap();
    let got = visit(&t, A, "/no-such-page").await;
    assert_eq!(got.status, StatusCode::NOT_FOUND);
    assert_eq!(got.text(), html);
}

/// A search box, and the links of the menu called `popular`, in the page's language and on the
/// one kept copy.
#[tokio::test]
async fn it_offers_a_search_and_the_popular_links() {
    let t = two().await;
    let html = visit(&t, A, "/nothing-here").await.text();
    let search = "</header>\n<form class=\"search-box\" role=\"search\" action=\"/search\" method=\"get\">\n\
                  <label for=\"q-not-found\">Search this site</label>\n\
                  <div class=\"search-row\"><input id=\"q-not-found\" name=\"q\" type=\"search\" maxlength=\"200\">\
                  <button type=\"submit\">Search</button></div>\n</form>\n";
    assert!(
        html.contains(&format!(
            "<header class=\"page-head\">\n<h1>Page not found</h1>\n<div class=\"summary\"><p>There is no page at this address. \
             <a href=\"/\">Go to the home page</a>.</p></div>\n{search}"
        )),
        "{html}"
    );
    assert!(!html.contains("popular"));

    // The menu is made, then gets links: a page visitors can't see is not one of them.
    let (s, b) = t
        .send(
            "POST",
            A,
            "/api/v1/menus",
            Some(json!({"machine_name": "popular", "label": "Most asked for"})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert!(
        !visit(&t, A, "/nothing-here")
            .await
            .text()
            .contains("popular")
    );
    let bills = publish(&t, A, "Pay a bill", "/bills").await;
    menu_link(
        &t,
        "popular",
        json!({"label": "Pay a bill", "item_id": bills}),
    )
    .await;
    menu_link(
        &t,
        "popular",
        json!({"label": "State & county", "url": "https://maine.gov"}),
    )
    .await;
    let (s, b) = t
        .send(
            "POST",
            A,
            "/api/v1/content",
            Some(json!({"type": "page", "path": "/draft", "values": {"title": "Draft"}})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED);
    let draft = serde_json::from_str::<serde_json::Value>(&b).unwrap()["id"].clone();
    menu_link(&t, "popular", json!({"label": "Draft", "item_id": draft})).await;
    let popular = "</form>\n<nav class=\"related-links popular\" aria-labelledby=\"popular-h\">\n\
                   <h2 id=\"popular-h\">Most asked for</h2>\n<ul>\n\
                   <li><a href=\"/bills\">Pay a bill</a></li>\n\
                   <li><a href=\"https://maine.gov\">State &amp; county</a></li>\n</ul>\n</nav>\n";
    let first = visit(&t, A, "/nothing-here").await;
    assert_eq!(first.status, StatusCode::NOT_FOUND);
    assert!(first.text().contains(popular), "{}", first.text());
    assert!(
        first
            .text()
            .contains("<meta name=\"robots\" content=\"noindex\">")
    );
    // Still one kept page, read back in one query.
    let again = visit(&t, A, "/or-here").await;
    assert_eq!(again.text(), first.text());
    assert!(again.queries() < first.queries());
    assert_eq!(kept(&t).await.len(), 1);

    // In Spanish: the theme's words are, the site's own say what language they are in.
    let (s, b) = t
        .send(
            "POST",
            A,
            "/api/v1/languages",
            Some(json!({"code": "es", "live": true})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let es = visit(&t, A, "/es/nada").await.text();
    assert!(es.contains("<label for=\"q-not-found\">Buscar en este sitio</label>"));
    assert!(
        es.contains("<h2 id=\"popular-h\" lang=\"en\">Most asked for</h2>"),
        "{es}"
    );
    assert!(
        es.contains("<li><a href=\"/es/bills\" lang=\"en\">Pay a bill</a></li>"),
        "{es}"
    );

    // The page is taken off the site: its link goes.
    let (s, b) = t
        .send(
            "POST",
            A,
            &format!("/api/v1/content/{bills}/transitions"),
            Some(json!({"action": "unpublish"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(
        !visit(&t, A, "/nothing-here")
            .await
            .text()
            .contains("Pay a bill")
    );
    // And the menu.
    let (s, b) = t.send("DELETE", A, "/api/v1/menus/popular", None).await;
    assert!(s.is_success(), "{b}");
    assert!(
        !visit(&t, A, "/nothing-here")
            .await
            .text()
            .contains("popular")
    );
}
