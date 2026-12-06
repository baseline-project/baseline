//! Site building on an install with two sites: one site's taxonomies, menus, listings, page
//! frame and alert bar are invisible and unchangeable from the other, over the JSON API, the
//! admin screens and the public pages.

use crate::sites::tests::{Two, two};
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";

async fn ok(t: &Two, method: &str, host: &str, uri: &str, body: Option<Value>) -> Value {
    let (s, b) = t.send(method, host, uri, body).await;
    assert!(s.is_success(), "{method} {host}{uri}: {s} {b}");
    serde_json::from_str(&b).unwrap_or(Value::Null)
}

/// A form post from an admin screen.
async fn form(t: &Two, host: &str, uri: &str, body: &str) -> (StatusCode, String) {
    let req = Request::post(uri)
        .header(header::HOST, host)
        .header(header::COOKIE, &t.cookie)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let res = t.router.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 24)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// A page, published on the site at `host`.
async fn publish(t: &Two, host: &str, title: &str, path: &str) -> String {
    let item = ok(
        t,
        "POST",
        host,
        "/api/v1/content",
        Some(json!({"type": "page", "path": path, "values": {"title": title}, "sections": []})),
    )
    .await;
    let id = item["id"].as_str().unwrap().to_owned();
    ok(
        t,
        "POST",
        host,
        &format!("/api/v1/content/{id}/transitions"),
        Some(json!({"action": "publish"})),
    )
    .await;
    id
}

async fn visit(t: &Two, host: &str, path: &str) -> String {
    let req = Request::get(path)
        .header(header::HOST, host)
        .body(Body::empty())
        .unwrap();
    let res = t.router.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK, "{host}{path}");
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 24)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// What one site made: its own taxonomy, term, menu and link, listing, frame block and alert.
struct Made {
    vocab: String,
    term: String,
    menu: String,
    link: String,
    listing: String,
    block: Uuid,
    item: String,
    alert: String,
}

async fn make(t: &Two, host: &str, tag: &str) -> Made {
    let vocab = format!("{tag}_topics");
    ok(
        t,
        "POST",
        host,
        "/api/v1/vocabularies",
        Some(json!({"label": format!("{tag} topics"), "machine_name": vocab})),
    )
    .await;
    let term = ok(
        t,
        "POST",
        host,
        &format!("/api/v1/vocabularies/{vocab}/terms"),
        Some(json!({"name": format!("{tag} term")})),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let menu = format!("{tag}_menu");
    ok(
        t,
        "POST",
        host,
        "/api/v1/menus",
        Some(json!({"label": format!("{tag} menu"), "machine_name": menu})),
    )
    .await;
    let item = publish(t, host, &format!("{tag} page"), &format!("/{tag}-page")).await;
    let link = ok(
        t,
        "POST",
        host,
        "/api/v1/menus/main/links",
        Some(json!({"label": format!("{tag} main link"), "item_id": item})),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let listing = format!("{tag}_list");
    ok(
        t,
        "POST",
        host,
        "/api/v1/listings",
        Some(
            json!({"label": format!("{tag} list"), "machine_name": listing,
                    "content_type": "page", "filters": {"status": "published", "rules": []},
                    "sort": "title", "per_page": 10, "fields": ["title"]}),
        ),
    )
    .await;
    ok(
        t,
        "PUT",
        host,
        "/api/v1/page-frames/default",
        Some(
            json!({"regions": {"side": [{"kind": "text", "heading": format!("{tag} block"),
                                           "body": "<p>Opening hours</p>"}]}}),
        ),
    )
    .await;
    let site = crate::sites::resolve(&t.db, Some(host)).await.unwrap();
    let crate::sites::Resolved::Site(site) = site else {
        panic!("{host} has no site")
    };
    let block: Uuid = sqlx::query_scalar(
        "SELECT b.id FROM frame_block b JOIN page_frame f ON f.id = b.frame_id
          WHERE f.site_id = $1 AND b.region = 'side'",
    )
    .bind(site)
    .fetch_one(&t.db)
    .await
    .unwrap();
    let alert = format!("{tag} alert: the pool is closed.");
    ok(
        t,
        "PUT",
        host,
        "/api/v1/alert",
        Some(json!({"message": alert})),
    )
    .await;
    Made {
        vocab,
        term,
        menu,
        link,
        listing,
        block,
        item,
        alert,
    }
}

/// From `host`, the other site's rows (`o`) are not listed, answer 404 by name or id, and stay
/// as they were.
async fn cannot_reach(t: &Two, host: &str, o: &Made) {
    // Lists.
    for uri in [
        "/api/v1/vocabularies",
        "/api/v1/menus",
        "/api/v1/listings",
        "/api/v1/page-frames",
        "/api/v1/page-frames/default",
        "/api/v1/alert",
        "/api/v1/menus/main",
    ] {
        let (s, b) = t.get(host, uri).await;
        assert_eq!(s, StatusCode::OK, "{uri}: {b}");
        for word in [
            &o.vocab,
            &o.menu,
            &o.listing,
            &o.alert,
            &o.link,
            &o.block.to_string(),
        ] {
            assert!(!b.contains(word.as_str()), "{host}{uri} shows {word}: {b}");
        }
    }
    // By name and by id: 404, like a missing row.
    let missing = [
        ("GET", format!("/api/v1/vocabularies/{}", o.vocab), None),
        (
            "PUT",
            format!("/api/v1/vocabularies/{}", o.vocab),
            Some(json!({"label": "Taken"})),
        ),
        ("DELETE", format!("/api/v1/vocabularies/{}", o.vocab), None),
        (
            "POST",
            format!("/api/v1/vocabularies/{}/terms", o.vocab),
            Some(json!({"name": "Taken"})),
        ),
        (
            "PUT",
            format!("/api/v1/terms/{}", o.term),
            Some(json!({"name": "Taken"})),
        ),
        ("DELETE", format!("/api/v1/terms/{}", o.term), None),
        ("GET", format!("/api/v1/menus/{}", o.menu), None),
        (
            "PUT",
            format!("/api/v1/menus/{}", o.menu),
            Some(json!({"label": "Taken"})),
        ),
        ("DELETE", format!("/api/v1/menus/{}", o.menu), None),
        (
            "POST",
            format!("/api/v1/menus/{}/links", o.menu),
            Some(json!({"label": "Taken", "url": "/taken"})),
        ),
        (
            "PUT",
            format!("/api/v1/menu-links/{}", o.link),
            Some(json!({"label": "Taken", "url": "/taken"})),
        ),
        ("DELETE", format!("/api/v1/menu-links/{}", o.link), None),
        ("GET", format!("/api/v1/listings/{}", o.listing), None),
        (
            "GET",
            format!("/api/v1/listings/{}/results", o.listing),
            None,
        ),
        ("DELETE", format!("/api/v1/listings/{}", o.listing), None),
    ];
    for (method, uri, body) in missing {
        let (s, b) = t.send(method, host, &uri, body).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{method} {host}{uri}: {b}");
    }
    // Moving this site's term under the other's, or linking to the other's page: refused.
    let own = ok(
        t,
        "POST",
        host,
        "/api/v1/vocabularies",
        Some(json!({"label": "Mine", "machine_name": "mine_here"})),
    )
    .await["machine_name"]
        .as_str()
        .unwrap()
        .to_owned();
    let mine = ok(
        t,
        "POST",
        host,
        &format!("/api/v1/vocabularies/{own}/terms"),
        Some(json!({"name": "Mine"})),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (s, b) = t
        .send(
            "PUT",
            host,
            &format!("/api/v1/terms/{mine}"),
            Some(json!({"parent": o.term})),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    let (s, b) = t
        .send(
            "POST",
            host,
            "/api/v1/menus/main/links",
            Some(json!({"label": "Theirs", "item_id": o.item})),
        )
        .await;
    assert!(s.is_client_error(), "{s} {b}");
    let (s, b) = t
        .send(
            "PUT",
            host,
            &format!("/api/v1/content/{}/menu-link", o.item),
            Some(json!({"menu": "main"})),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
    // A frame block naming the other site's menu or listing: refused.
    for block in [
        json!({"kind": "menu", "menu": o.menu}),
        json!({"kind": "listing", "listing": o.listing}),
    ] {
        let (s, b) = t
            .send(
                "PUT",
                host,
                "/api/v1/page-frames/default",
                Some(json!({"regions": {"footer": [block]}})),
            )
            .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    }
    // Clearing this site's alert leaves the other's.
    let (s, _) = t.send("DELETE", host, "/api/v1/alert", None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);

    // Admin screens.
    for uri in [
        "/admin/structure/taxonomies",
        "/admin/structure/menus",
        "/admin/structure/listings",
        "/admin/structure/page-frame?region=side",
        "/admin/structure/alert-bar",
    ] {
        let (s, b) = t.get(host, uri).await;
        assert_eq!(s, StatusCode::OK, "{uri}: {b}");
        for word in [&o.vocab, &o.menu, &o.listing, &o.alert, &o.link] {
            assert!(!b.contains(word.as_str()), "{host}{uri} shows {word}");
        }
    }
    for uri in [
        format!("/admin/structure/taxonomies/{}", o.vocab),
        format!("/admin/structure/taxonomies/{}/settings", o.vocab),
        format!("/admin/structure/taxonomies/{own}/terms/{}/delete", o.term),
        format!("/admin/structure/menus/{}", o.menu),
        format!("/admin/structure/menus/{}/delete", o.menu),
        format!("/admin/structure/listings/{}", o.listing),
        format!("/admin/structure/listings/{}/delete", o.listing),
    ] {
        let (s, _) = t.get(host, &uri).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "GET {host}{uri}");
    }
    for (uri, body) in [
        (
            format!("/admin/structure/taxonomies/{}/delete", o.vocab),
            "",
        ),
        (
            format!("/admin/structure/taxonomies/{own}/terms/{}/delete", o.term),
            "",
        ),
        (
            format!("/admin/structure/taxonomies/{own}/terms/{}", o.term),
            "name=Taken",
        ),
        (format!("/admin/structure/menus/{}/delete", o.menu), ""),
        (
            format!("/admin/structure/listings/{}/delete", o.listing),
            "",
        ),
        (
            format!("/admin/structure/page-frame/blocks/{}", o.block),
            "heading=Taken",
        ),
        (
            format!("/admin/structure/page-frame/blocks/{}/delete", o.block),
            "",
        ),
    ] {
        let (s, _) = form(t, host, &uri, body).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "POST {host}{uri}");
    }
}

/// The other site's rows are all still there, unchanged.
async fn intact(t: &Two, o: &Made, tag: &str) {
    let (vocab, term, menu, link, listing, block, alert): (
        String,
        String,
        String,
        String,
        String,
        String,
        String,
    ) = sqlx::query_as(
        "SELECT (SELECT label FROM vocabulary WHERE machine_name = $1),
                (SELECT name FROM term WHERE id = $2::uuid),
                (SELECT label FROM menu WHERE machine_name = $3),
                (SELECT label FROM menu_link WHERE id = $4::uuid),
                (SELECT label FROM listing WHERE machine_name = $5),
                (SELECT heading FROM frame_block WHERE id = $6),
                (SELECT message FROM site_alert a JOIN site_domain d ON d.site_id = a.site_id
                  WHERE d.host = $7)",
    )
    .bind(&o.vocab)
    .bind(&o.term)
    .bind(&o.menu)
    .bind(&o.link)
    .bind(&o.listing)
    .bind(o.block)
    .bind(if tag == "parks" { B } else { A })
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(vocab, format!("{tag} topics"));
    assert_eq!(term, format!("{tag} term"));
    assert_eq!(menu, format!("{tag} menu"));
    assert_eq!(link, format!("{tag} main link"));
    assert_eq!(listing, format!("{tag} list"));
    assert_eq!(block, format!("{tag} block"));
    assert_eq!(alert, o.alert);
}

#[tokio::test]
async fn site_building_stays_on_its_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    let a = make(&t, A, "alder").await;
    let b = make(&t, B, "parks").await;

    // Each public page shows its own site's menu, frame block and alert, never the other's.
    let page = visit(&t, A, "/alder-page").await;
    assert!(page.contains("alder main link") && page.contains("alder block"));
    assert!(page.contains(&a.alert), "{page}");
    for word in ["parks main link", "parks block", &b.alert] {
        assert!(!page.contains(word), "Port Alder shows {word}");
    }
    let page = visit(&t, B, "/parks-page").await;
    assert!(page.contains("parks main link") && page.contains(&b.alert));
    for word in ["alder main link", "alder block", &a.alert] {
        assert!(!page.contains(word), "Parks shows {word}");
    }

    cannot_reach(&t, A, &b).await;
    intact(&t, &b, "parks").await;
    cannot_reach(&t, B, &a).await;
    // Port Alder cleared its own alert just now (and Parks then cleared its own).
    let (s, b_alert) = t.get(B, "/api/v1/alert").await;
    assert_eq!(s, StatusCode::OK);
    assert!(!b_alert.contains(&a.alert));
}

/// The same machine names on both sites are two different things.
#[tokio::test]
async fn the_same_names_on_two_sites_are_separate() {
    let t = two().await;
    t.admin_of(t.b).await;
    for host in [A, B] {
        ok(
            &t,
            "POST",
            host,
            "/api/v1/vocabularies",
            Some(json!({"label": format!("Topics {host}"), "machine_name": "topics"})),
        )
        .await;
    }
    ok(
        &t,
        "PUT",
        B,
        "/api/v1/vocabularies/topics",
        Some(json!({"label": "Parks topics"})),
    )
    .await;
    let v = ok(&t, "GET", A, "/api/v1/vocabularies/topics", None).await;
    assert_eq!(v["label"], format!("Topics {A}"));
    let (s, _) = t
        .send("DELETE", A, "/api/v1/vocabularies/topics", None)
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let v = ok(&t, "GET", B, "/api/v1/vocabularies/topics", None).await;
    assert_eq!(v["label"], "Parks topics");
}
