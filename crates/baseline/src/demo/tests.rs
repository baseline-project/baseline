//! The demo against a scratch database: installed through the installer, loaded, loaded
//! again, and read as a visitor.

use super::*;
use crate::sites::tests::state;
use axum::body::Body;
use axum::http::{Request, header};
use std::collections::BTreeSet;
use tower::ServiceExt;

struct Site {
    router: axum::Router,
    db: PgPool,
    id: Uuid,
}

async fn send(
    router: &axum::Router,
    method: &str,
    uri: &str,
    form: Option<&str>,
    cookie: &str,
) -> (StatusCode, String, String) {
    let mut req = Request::builder().method(method).uri(uri);
    if !cookie.is_empty() {
        req = req.header(header::COOKIE, cookie);
    }
    if form.is_some() {
        req = req.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    }
    let body = form.map(|f| Body::from(f.to_owned())).unwrap_or_default();
    let res = router
        .clone()
        .oneshot(req.body(body).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let cookie = res
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .unwrap_or_default()
        .to_owned();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 24)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned(), cookie)
}

/// A new install, made the way a person makes one: the installer's first step (the site and
/// its first administrator), then "Blank site".
async fn installed() -> Site {
    let db = crate::db::test_database().await;
    let router = crate::routes::router(state(db.clone()));
    let (s, body, cookie) = send(
        &router,
        "POST",
        "/install",
        Some("site_name=Cabot+Cove&site_address=http%3A%2F%2Flocalhost&name=Ada+Admin&email=ada%40example.org"),
        "",
    )
    .await;
    assert_eq!(s, StatusCode::SEE_OTHER, "{body}");
    let (s, body, _) = send(
        &router,
        "POST",
        "/install/start",
        Some("start=blank"),
        &cookie,
    )
    .await;
    assert_eq!(s, StatusCode::SEE_OTHER, "{body}");
    let id = sites::id(&db).await.unwrap();
    Site { router, db, id }
}

/// Fast: picture sizes are left on the job queue.
const QUICK: Options = Options {
    force: false,
    reset: false,
    derivatives: false,
};

/// How many rows each table the demo writes to has.
async fn counts(db: &PgPool) -> BTreeMap<&'static str, i64> {
    let mut out = BTreeMap::new();
    for table in [
        "content_type",
        "vocabulary",
        "term",
        "media",
        "form",
        "listing",
        "content_item",
        "content_revision",
        "content_publication",
        "menu_link",
        "frame_block",
        "rendered_page",
        "a11y_page_check",
        "search_doc",
        "audit_event",
        "job",
        "person",
        "site",
    ] {
        let n: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(db)
            .await
            .unwrap();
        out.insert(table, n);
    }
    out
}

fn hrefs(html: &str) -> impl Iterator<Item = &str> {
    html.split("href=\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
}

#[test]
fn the_route_manifest_lists_every_page_and_a_search() {
    let routes = routes().unwrap();
    let routes = routes.as_array().unwrap();
    assert_eq!(routes.len(), 37);
    let samples: BTreeSet<&str> = routes
        .iter()
        .map(|r| r["sample_path"].as_str().unwrap())
        .collect();
    assert_eq!(samples.len(), 37, "each address once");
    for path in ["/", "/contact", "/news/wharf", "/search?q=harbor"] {
        assert!(samples.contains(path), "{path}");
    }
    assert!(routes.iter().all(|r| r["kind"] == "html"
        && r["method"] == "GET"
        && r["auth"] == "public"
        && r["expect_status"] == 200));
}

#[tokio::test]
async fn loads_once_and_then_changes_nothing() {
    let t = installed().await;
    let people_before = counts(&t.db).await["person"];

    let first = load(&t.db, t.id, QUICK).await.unwrap();
    assert!(first.changed());
    let made = |k: &str| first.made.get(k).copied().unwrap_or(0);
    assert_eq!(made("pages"), 36);
    assert_eq!(made("taxonomies"), 3);
    assert_eq!(made("terms"), 10);
    // Event, Meeting and Department are new; Page and News come with the site.
    assert_eq!(made("content types"), 3);
    assert_eq!(made("content types given fields"), 2);
    assert_eq!(made("pictures"), 4);
    assert_eq!(made("forms"), 1);
    assert_eq!(made("listings"), 7);
    assert_eq!(made("menu links"), 28);
    assert_eq!(made("footer notices"), 1);
    assert!(first.kept.is_empty(), "{:?}", first.kept);
    assert!(first.notes.is_empty(), "{:?}", first.notes);
    assert_eq!(first.pages.len(), 36);
    // The route manifest names exactly these addresses (and a search).
    let manifest = routes().unwrap();
    let listed: BTreeSet<&str> = manifest
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["path"].as_str().unwrap())
        .filter(|p| *p != "/search")
        .collect();
    assert_eq!(
        listed,
        first
            .pages
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>()
    );
    // The product's own accessibility checker, on every published page as visitors get it.
    assert!(first.problems.is_empty(), "{}", first.problems.join("\n"));

    let after = counts(&t.db).await;
    assert_eq!(after["content_item"], 36);
    // One revision each: created with its words, then published.
    assert_eq!(after["content_revision"], 36);
    assert_eq!(after["content_publication"], 36);
    assert_eq!(after["rendered_page"], 36);
    assert_eq!(after["a11y_page_check"], 36);
    assert_eq!(after["search_doc"], 36);
    assert_eq!(after["media"], 4);
    // No one is made: the administrator is the installer's.
    assert_eq!(after["person"], people_before);
    assert_eq!(after["person"], 1);
    let by_type: Vec<(String, i64)> = sqlx::query_as(
        "SELECT type, count(*) FROM content_item WHERE status = 'published' GROUP BY type ORDER BY type",
    )
    .fetch_all(&t.db)
    .await
    .unwrap();
    let by_type: Vec<(&str, i64)> = by_type.iter().map(|(t, n)| (t.as_str(), *n)).collect();
    assert_eq!(
        by_type,
        [
            ("department", 8),
            ("event", 5),
            ("meeting", 1),
            ("news", 3),
            ("page", 19)
        ]
    );
    let unclean: i64 =
        sqlx::query_scalar("SELECT count(*) FROM a11y_page_check WHERE problems > 0")
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert_eq!(unclean, 0);
    // The alert bar is off until someone sets one.
    let alerts: i64 = sqlx::query_scalar("SELECT count(*) FROM site_alert")
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(alerts, 0);

    // Again: every count is the same, the audit log and the job queue included.
    let second = load(&t.db, t.id, QUICK).await.unwrap();
    assert!(!second.changed(), "{second}");
    assert!(second.problems.is_empty());
    assert_eq!(second.kept["pages"], 36);
    assert_eq!(second.kept["menu links"], 28);
    assert_eq!(counts(&t.db).await, after);
}

#[tokio::test]
async fn visitors_get_every_page_and_every_link_goes_somewhere() {
    let t = installed().await;
    let report = load(&t.db, t.id, QUICK).await.unwrap();

    let (s, home, _) = send(&t.router, "GET", "/", None, "").await;
    assert_eq!(s, StatusCode::OK);
    assert!(home.contains("<h1>Welcome to Cabot Cove</h1>"), "{home}");
    assert!(home.contains("Cabot Cove is a fictional town. This is a demonstration of Baseline."));
    // The news and events listings are filled, the main menu is there, no alert bar.
    assert!(home.contains("A little care for our working waterfront"));
    assert!(home.contains("Harbor Harvest Market"));
    assert!(home.contains("<a href=\"/government\">Government</a>"));
    assert!(!home.contains("site-alert"));
    // The picture keeps the source's description.
    assert!(home.contains(
        "alt=\"Sailboats beside weathered waterfront buildings in a quiet Maine harbor\""
    ));

    let (s, contact, _) = send(&t.router, "GET", "/contact", None, "").await;
    assert_eq!(s, StatusCode::OK);
    assert!(contact.contains("<form"), "{contact}");
    assert!(contact.contains("Who can help?"));

    // Every page answers, and so does every address on this site that any of them links to.
    let mut links: BTreeSet<String> = BTreeSet::new();
    for path in &report.pages {
        let (s, html, _) = send(&t.router, "GET", path, None, "").await;
        assert_eq!(s, StatusCode::OK, "{path}");
        for h in hrefs(&html) {
            if h.starts_with('/') && !h.starts_with("//") {
                links.insert(h.split('#').next().unwrap_or(h).to_owned());
            }
        }
    }
    assert!(links.contains("/search"));
    assert!(links.len() > 36, "{links:?}");
    for link in &links {
        let (s, _, _) = send(&t.router, "GET", link, None, "").await;
        assert_eq!(s, StatusCode::OK, "{link}");
    }
    let (s, found, _) = send(&t.router, "GET", "/search?q=wharf", None, "").await;
    assert_eq!(s, StatusCode::OK);
    assert!(found.contains("/news/wharf"), "{found}");
}

#[tokio::test]
async fn refuses_without_an_administrator_and_beside_other_pages() {
    // A site nobody has installed: no administrator to write as.
    let db = crate::db::test_database().await;
    let site = crate::content::seed::ensure_site(&db).await.unwrap();
    let err = load(&db, site, QUICK).await.unwrap_err().to_string();
    assert!(err.contains("no administrator"), "{err}");
    let people: i64 = sqlx::query_scalar("SELECT count(*) FROM person")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(people, 0);

    // A site with a page of its own, at an address the demo wants.
    let t = installed().await;
    let admin: Uuid = owner(&t.db).await.unwrap();
    let theirs = sites::scope(t.id, async {
        items::create(
            &t.db,
            &Actor::system(admin),
            CreateInput {
                type_name: "page".into(),
                values: serde_json::from_value(serde_json::json!({"title": "Our services"}))
                    .unwrap(),
                sections: None,
                path: Some("/services".into()),
                message: String::new(),
            },
        )
        .await
        .unwrap()
    })
    .await;
    let err = load(&t.db, t.id, QUICK).await.unwrap_err().to_string();
    assert!(err.contains("1 pages the demo did not make"), "{err}");
    let items: i64 = sqlx::query_scalar("SELECT count(*) FROM content_item")
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(items, 1, "a refused load makes nothing");

    // Forced: the demo goes in beside it, and their page is not touched.
    let forced = load(
        &t.db,
        t.id,
        Options {
            force: true,
            ..QUICK
        },
    )
    .await
    .unwrap();
    assert_eq!(forced.made["pages"], 35);
    assert!(
        forced.notes.iter().any(|n| n.starts_with("/services ")),
        "{:?}",
        forced.notes
    );
    let (revisions, status): (i32, String) =
        sqlx::query_as("SELECT revision_count, status FROM content_item WHERE id = $1")
            .bind(theirs.id)
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert_eq!((revisions, status.as_str()), (1, "draft"));
}

#[tokio::test]
async fn reset_puts_an_edited_page_back_as_a_new_revision() {
    let t = installed().await;
    load(&t.db, t.id, QUICK).await.unwrap();
    let admin: Uuid = owner(&t.db).await.unwrap();
    let id: Uuid = sqlx::query_scalar("SELECT id FROM content_item WHERE path = '/parks'")
        .fetch_one(&t.db)
        .await
        .unwrap();
    sites::scope(t.id, async {
        let actor = Actor::system(admin);
        items::save_draft(
            &t.db,
            &actor,
            id,
            SaveInput {
                values: serde_json::from_value(serde_json::json!({"title": "Parks, edited"}))
                    .unwrap(),
                sections: Vec::new(),
                message: String::new(),
                base_revision_id: None,
            },
        )
        .await
        .unwrap();
        let (_, purge) =
            items::transition(&t.db, &actor, id, TransitionInput::action(Action::Publish))
                .await
                .unwrap();
        purge.send();
    })
    .await;
    let (s, html, _) = send(&t.router, "GET", "/parks", None, "").await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains("<h1>Parks, edited</h1>"));

    let report = load(
        &t.db,
        t.id,
        Options {
            reset: true,
            ..QUICK
        },
    )
    .await
    .unwrap();
    assert_eq!(report.put_back, 36);
    assert!(report.problems.is_empty(), "{}", report.problems.join("\n"));
    let (s, html, _) = send(&t.router, "GET", "/parks", None, "").await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains("<h1>A little room to wander.</h1>"), "{html}");
    // History is kept: the first words, the edit, and the words put back.
    let revisions: i32 =
        sqlx::query_scalar("SELECT revision_count FROM content_item WHERE id = $1")
            .bind(id)
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert_eq!(revisions, 3);
}
