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

/// [`load`] on a given day (the demo's dates follow it), with no stylesheet to give.
async fn load_on(
    db: &PgPool,
    site: Uuid,
    opts: Options,
    today: NaiveDate,
) -> anyhow::Result<Report> {
    sites::scope(site, load_scoped(db, site, opts, today, None)).await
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
        "search_published",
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
    // The agenda the Meeting page links to.
    assert_eq!(made("documents"), 1);
    assert_eq!(made("forms"), 1);
    assert_eq!(made("listings"), 7);
    assert_eq!(made("menu links"), 28);
    assert_eq!(made("footer notices"), 1);
    // For the review queue: three changes and a new page, and the agent that sends three.
    assert_eq!(made("review samples"), 4);
    assert_eq!(made("agents"), 1);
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
    // The 36 pages, and the new page sent for review.
    assert_eq!(after["content_item"], 37);
    // One revision each: created with its words, then published. Three have a change waiting
    // on top.
    assert_eq!(after["content_revision"], 36 + 1 + 3);
    assert_eq!(after["content_publication"], 36);
    assert_eq!(after["rendered_page"], 36);
    assert_eq!(after["a11y_page_check"], 36);
    // The admin's search finds the page in review too. Visitors' search has the 36 live pages,
    // each by its published revision: the three with a change in review included.
    assert_eq!(after["search_doc"], 37);
    assert_eq!(after["search_published"], 36);
    let current: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM search_published p JOIN content_item i ON i.id = p.item_id
          WHERE p.revision_id = i.published_revision_id AND i.latest_revision_id <> p.revision_id",
    )
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(current, 3);
    assert_eq!(after["media"], 5);
    // No one is made: the administrator is the installer's.
    assert_eq!(after["person"], people_before);
    assert_eq!(after["person"], 1);
    // What visitors see: every page of the demo, the three with a change in review included.
    let by_type: Vec<(String, i64)> = sqlx::query_as(
        "SELECT type, count(*) FROM content_item WHERE published_revision_id IS NOT NULL
          GROUP BY type ORDER BY type",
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
    // On the site's own clock today: every event and the meeting are still to come (the
    // first in 3 to 9 days), and no story is dated in the future.
    let today: NaiveDate =
        sqlx::query_scalar("SELECT (now() AT TIME ZONE time_zone)::date FROM site WHERE id = $1")
            .bind(t.id)
            .fetch_one(&t.db)
            .await
            .unwrap();
    let events = dates_of(&t.db, "event", "event_date").await;
    assert_eq!(events.len(), 5);
    assert!(
        (3..=9).contains(&(day(&events[0]) - today).num_days()),
        "{events:?}"
    );
    assert_eq!(
        dates_of(&t.db, "meeting", "meeting_date").await,
        [events[1].clone()]
    );
    let news = dates_of(&t.db, "news", "date").await;
    assert!(news.iter().all(|d| day(d) <= today), "{news:?}");
    assert!(
        (0..=6).contains(&(today - day(&news[2])).num_days()),
        "{news:?}"
    );

    // The alert bar is off until someone sets one.
    let alerts: i64 = sqlx::query_scalar("SELECT count(*) FROM site_alert")
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(alerts, 0);

    // The review queue, as the administrator finds it: the agent's two requests wait on them,
    // their own waits on others, and one was sent back.
    let admin = Actor::system(owner(&t.db).await.unwrap());
    let queue = |show| {
        let (db, admin) = (t.db.clone(), admin.clone());
        sites::scope(t.id, async move {
            crate::content::review::queue(&db, &admin, show, 1)
                .await
                .unwrap()
        })
    };
    use crate::content::review::Show;
    let q = queue(Show::You).await;
    assert_eq!((q.you, q.others), (2, 1));
    let mut waiting: Vec<(&str, &str)> = q
        .waiting
        .iter()
        .map(|w| (w.title.as_str(), w.changed.as_str()))
        .collect();
    waiting.sort();
    assert_eq!(
        waiting,
        [
            ("Permits & applications", "15 words changed in 2 sections"),
            ("Snow & ice: who clears what", "New page"),
        ]
    );
    let agent: Uuid = sqlx::query_scalar("SELECT id FROM agent WHERE name = 'Permit desk agent'")
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert!(
        q.waiting
            .iter()
            .all(|w| w.asked_by.id == agent && w.asked_by.agent)
    );
    let q = queue(Show::Others).await;
    assert_eq!(q.waiting.len(), 1);
    assert_eq!(q.waiting[0].title, "Trash & recycling");
    assert_eq!(q.waiting[0].asked_by.id, admin.id);
    assert_eq!(q.waiting[0].asked_by.name, "Ada Admin");
    assert_eq!(q.waiting[0].changed, "15 words changed in 1 section");
    let q = queue(Show::Decided).await;
    assert_eq!(q.decided.len(), 1);
    assert_eq!(q.decided[0].title, "Bills & payments");
    assert_eq!(q.decided[0].decision, "Request changes");
    assert_eq!(q.decided[0].by.id, admin.id);
    // The agent is nobody's way in: no token, no role.
    let ways_in: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM agent_token WHERE agent_id = $1)
              + (SELECT count(*) FROM principal_role WHERE principal_id = $1)",
    )
    .bind(agent)
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(ways_in, 0);
    // Visitors still see the pages as shipped.
    let (_, permits, _) = send(&t.router, "GET", "/permits", None, "").await;
    assert!(permits.contains("Sample review time: 10 business days."));
    assert!(!permits.contains("A photo of the site helps."));
    let (s, _, _) = send(&t.router, "GET", "/snow-and-ice", None, "").await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Again: every count is the same, the audit log and the job queue included.
    let second = load(&t.db, t.id, QUICK).await.unwrap();
    assert!(!second.changed(), "{second}");
    assert!(second.problems.is_empty());
    assert_eq!(second.kept["pages"], 36);
    assert_eq!(second.kept["menu links"], 28);
    assert_eq!(second.kept["review samples"], 4);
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
    assert!(home.contains("<a href=\"/events/market\">Harbor Market</a>"));
    // The footer says what this is, and nothing else.
    assert!(home.contains(
        "<p>Cabot Cove is a fictional town. This is a demonstration of Baseline.</p><p>Not an official municipal site.</p>"
    ));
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

/// The Meeting page links to its agenda, a file in a file field: by the file's name, with its
/// type and size, to a PDF the product's own PDF check passes.
#[tokio::test]
async fn the_meeting_links_to_its_agenda_as_a_file() {
    let t = installed().await;
    load(&t.db, t.id, QUICK).await.unwrap();
    let (name, title, size, sha): (String, String, i64, String) =
        sqlx::query_as("SELECT filename, title, size, sha256 FROM media WHERE kind = 'document'")
            .fetch_one(&t.db)
            .await
            .unwrap();
    // Its file keeps its own name; the link reads its title.
    assert_eq!(name, "select-board-agenda.pdf");
    assert_eq!(title, "Select Board meeting agenda");
    let (_, bytes) = FILES
        .iter()
        .find(|(n, _)| *n == "select-board-agenda.pdf")
        .unwrap();
    assert_eq!(size, bytes.len() as i64);
    // Small, and as accessible as a PDF's structure can show: real text, tags, a title, a
    // language, nothing to describe or label.
    assert!(bytes.len() < 100_000);
    let found = crate::checks::pdf::inspect(bytes).unwrap();
    assert_eq!(found.verdict(), ("ok", Vec::new()), "{found:?}");
    assert_eq!(found.pages, 1);

    let (s, html, _) = send(&t.router, "GET", "/meetings/select-board", None, "").await;
    assert_eq!(s, StatusCode::OK);
    let url = media::keys::url(&media::keys::original(&sha, "pdf"));
    assert_eq!(media::human_size(size), "57 KB");
    let words = ">Select Board meeting agenda (PDF, 57\u{a0}KB)</a>";
    let link = html
        .split("<dt>Agenda</dt><dd>")
        .nth(1)
        .and_then(|rest| rest.split("</dd>").next())
        .unwrap_or_else(|| panic!("no agenda on the page: {html}"));
    assert!(
        link.starts_with(&format!(
            "<a class=\"file\" href=\"{url}\" data-media-id=\""
        )) && link.ends_with(words),
        "{link}"
    );
    // The file itself, as the link's words say.
    let res = t
        .router
        .clone()
        .oneshot(Request::get(&url).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()[header::CONTENT_TYPE], "application/pdf");
    let body = axum::body::to_bytes(res.into_body(), 1 << 24)
        .await
        .unwrap();
    assert_eq!(&body[..], *bytes);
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
    // Only the page that differs is written; the other 35 are as shipped already.
    assert_eq!(report.put_back, 1);
    assert_eq!(report.kept["pages"], 35);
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

    // Again, the same day: there is nothing to put back, and nothing is written.
    let before = counts(&t.db).await;
    let again = load(
        &t.db,
        t.id,
        Options {
            reset: true,
            ..QUICK
        },
    )
    .await
    .unwrap();
    assert!(!again.changed(), "{again}");
    assert_eq!(again.kept["pages"], 36);
    assert_eq!(counts(&t.db).await, before);
}

fn day(s: &str) -> NaiveDate {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
}

#[test]
fn dates_keep_their_weekday_and_follow_the_day_of_loading() {
    use chrono::{Datelike, Weekday};
    // The sample's own week: nothing moves.
    let home = Dates::on(day("2026-09-21")).unwrap();
    assert_eq!((home.events.num_days(), home.news.num_days()), (0, 0));
    assert_eq!(
        home.fill(
            "{{date:2026-09-26}} {{day:2026-10-05}} {{weekday:2026-10-10}} {{news:2026-09-21}}"
        )
        .unwrap(),
        "2026-09-26 October 5 Saturday, October 10 2026-09-21"
    );

    // Any day for more than two years: the first event (a Saturday) is 3 to 9 days ahead,
    // the newest story (a Monday) is today or up to 6 days back, both by whole weeks.
    let (first_event, newest_story) = (day("2026-09-26"), day("2026-09-21"));
    let mut today = day("2026-01-01");
    for _ in 0..800 {
        let d = Dates::on(today).unwrap();
        let event = first_event + d.events;
        assert_eq!(event.weekday(), Weekday::Sat, "{today}");
        assert!((3..=9).contains(&(event - today).num_days()), "{today}");
        let story = newest_story + d.news;
        assert_eq!(story.weekday(), Weekday::Mon, "{today}");
        assert!((0..=6).contains(&(today - story).num_days()), "{today}");
        assert_eq!(d.events.num_days() % 7, 0);
        assert_eq!(d.news.num_days() % 7, 0);
        today = today.succ_opt().unwrap();
    }

    // A Monday in December: the market is that Saturday, the cleanup two weeks after it.
    let d = Dates::on(day("2026-12-14")).unwrap();
    assert_eq!(
        d.fill("<p>{{date:2026-09-26}}, then {{weekday:2026-10-10}}; news {{news:2026-09-21}}</p>")
            .unwrap(),
        "<p>2026-12-19, then Saturday, January 2; news 2026-12-14</p>"
    );
    assert!(d.fill("{{week:2026-09-26}}").is_err());
    assert!(d.fill("{{date:2026-09-26").is_err());
    assert!(d.fill("{{date:tomorrow}}").is_err());
}

/// A content type's published values of one date field, in order.
async fn dates_of(db: &PgPool, type_name: &str, field: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT r.field_values ->> $2 FROM content_item i
           JOIN content_revision r ON r.id = i.published_revision_id
          WHERE i.type = $1 ORDER BY 1",
    )
    .bind(type_name)
    .bind(field)
    .fetch_all(db)
    .await
    .unwrap()
}

#[tokio::test]
async fn dates_are_set_at_loading_and_moved_only_by_reset() {
    use chrono::Datelike;
    let t = installed().await;
    let reset = Options {
        reset: true,
        ..QUICK
    };

    // Loaded in the sample's own week: its dates, and the checker passes with them.
    let first = load_on(&t.db, t.id, QUICK, day("2026-09-21"))
        .await
        .unwrap();
    assert!(first.problems.is_empty(), "{}", first.problems.join("\n"));
    let sample_events = [
        "2026-09-26",
        "2026-09-29",
        "2026-10-02",
        "2026-10-10",
        "2026-10-17",
    ];
    assert_eq!(dates_of(&t.db, "event", "event_date").await, sample_events);
    assert_eq!(
        dates_of(&t.db, "meeting", "meeting_date").await,
        ["2026-09-29"]
    );
    assert_eq!(
        dates_of(&t.db, "news", "date").await,
        ["2026-09-15", "2026-09-18", "2026-09-21"]
    );
    let (_, home, _) = send(&t.router, "GET", "/", None, "").await;
    assert!(
        home.contains("Harbor cleanup · Saturday, October 10 ·"),
        "{home}"
    );

    // Months later, loading again leaves every page as it is, dates included.
    let later = day("2027-03-03");
    let before = counts(&t.db).await;
    let again = load_on(&t.db, t.id, QUICK, later).await.unwrap();
    assert!(!again.changed(), "{again}");
    assert_eq!(counts(&t.db).await, before);
    assert_eq!(dates_of(&t.db, "event", "event_date").await, sample_events);

    // Reset moves them: the 5 events, the meeting, the 3 stories and the 4 pages with a date
    // in a sentence get a new revision; the other 23 pages are not written.
    let moved = load_on(&t.db, t.id, reset, later).await.unwrap();
    assert_eq!(moved.put_back, 13);
    assert_eq!(moved.kept["pages"], 23);
    assert!(moved.problems.is_empty(), "{}", moved.problems.join("\n"));
    let events = dates_of(&t.db, "event", "event_date").await;
    assert_eq!(
        events,
        [
            "2027-03-06",
            "2027-03-09",
            "2027-03-12",
            "2027-03-20",
            "2027-03-27"
        ]
    );
    // Each on its weekday, as far apart as before, and all still to come.
    for (was, is) in sample_events.iter().zip(&events) {
        assert_eq!(day(was).weekday(), day(is).weekday());
        assert_eq!(day(is) - day(&events[0]), day(was) - day(sample_events[0]));
        assert!(day(is) > later);
    }
    assert_eq!(
        dates_of(&t.db, "meeting", "meeting_date").await,
        ["2027-03-09"]
    );
    let news = dates_of(&t.db, "news", "date").await;
    assert_eq!(news, ["2027-02-23", "2027-02-26", "2027-03-01"]);
    assert!(news.iter().all(|d| day(d) <= later));
    let (_, home, _) = send(&t.router, "GET", "/", None, "").await;
    assert!(
        home.contains("Harbor cleanup · Saturday, March 20 ·"),
        "{home}"
    );
    assert!(
        home.contains(
            "<time datetime=\"2027-03-06\"><span class=\"mon\">Mar</span> <span class=\"day\">6</span>"
        ),
        "{home}"
    );

    // Reset again the same day: the dates are the same, so nothing is written.
    let before = counts(&t.db).await;
    let same = load_on(&t.db, t.id, reset, later).await.unwrap();
    assert!(!same.changed(), "{same}");
    assert_eq!(same.kept["pages"], 36);
    assert_eq!(counts(&t.db).await, before);

    // The next day the first event would be only 2 days off, so the calendar moves a week on:
    // the 5 events, the meeting, and the 6 pages that name one of their dates in a sentence.
    // The stories keep their dates until the next Monday.
    let next = load_on(&t.db, t.id, reset, day("2027-03-04"))
        .await
        .unwrap();
    assert_eq!(next.put_back, 12);
    assert!(next.problems.is_empty(), "{}", next.problems.join("\n"));
    assert_eq!(
        dates_of(&t.db, "event", "event_date").await[0],
        "2027-03-13"
    );
    assert_eq!(dates_of(&t.db, "news", "date").await, news);
}

/// A site as an earlier version of the demo left it: two pages at the addresses they had
/// then, other words in the footer notice and on a page.
async fn make_earlier(t: &Site) {
    let admin: Uuid = owner(&t.db).await.unwrap();
    for (now, before) in [
        ("/news/outside", "/news/autumn"),
        ("/events/market", "/events/harvest"),
    ] {
        let id: Uuid = sqlx::query_scalar("SELECT id FROM content_item WHERE path = $1")
            .bind(now)
            .fetch_one(&t.db)
            .await
            .unwrap();
        sqlx::query("UPDATE content_item SET path = $2 WHERE id = $1")
            .bind(id)
            .bind(before)
            .execute(&t.db)
            .await
            .unwrap();
        sqlx::query("DELETE FROM rendered_page WHERE item_id = $1")
            .bind(id)
            .execute(&t.db)
            .await
            .unwrap();
    }
    let library: Uuid = sqlx::query_scalar("SELECT id FROM content_item WHERE path = '/library'")
        .fetch_one(&t.db)
        .await
        .unwrap();
    let notice: Uuid = sqlx::query_scalar("SELECT id FROM frame_block WHERE kind = 'text'")
        .fetch_one(&t.db)
        .await
        .unwrap();
    sites::scope(t.id, async {
        let actor = Actor::system(admin);
        items::save_draft(
            &t.db,
            &actor,
            library,
            SaveInput {
                values: serde_json::from_value(serde_json::json!({"title": "The library, as it was"}))
                    .unwrap(),
                sections: Vec::new(),
                message: String::new(),
                base_revision_id: None,
            },
        )
        .await
        .unwrap();
        let (_, purge) = items::transition(
            &t.db,
            &actor,
            library,
            TransitionInput::action(Action::Publish),
        )
        .await
        .unwrap();
        purge.send();
        let mut conn = t.db.acquire().await.unwrap();
        frame::update_block(
            &mut conn,
            t.id,
            &actor,
            notice,
            frame::BlockInput {
                kind: "text".into(),
                body: "<p>Cabot Cove is a fictional town. This is a demonstration of Baseline.</p><p>An earlier line.</p>".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .send();
    })
    .await;
}

#[tokio::test]
async fn reset_brings_a_site_loaded_by_an_earlier_version_up_to_date() {
    let t = installed().await;
    load(&t.db, t.id, QUICK).await.unwrap();
    make_earlier(&t).await;
    let (s, home, _) = send(&t.router, "GET", "/", None, "").await;
    assert_eq!(s, StatusCode::OK);
    assert!(home.contains("<p>An earlier line.</p>"), "{home}");
    let (s, _, _) = send(&t.router, "GET", "/news/autumn", None, "").await;
    assert_eq!(s, StatusCode::OK);

    // Loading again moves the two pages to where they are now, and leaves the words alone.
    let plain = load(&t.db, t.id, QUICK).await.unwrap();
    assert_eq!(plain.made["pages moved"], 2);
    assert_eq!(plain.put_back, 0);
    assert_eq!(plain.kept["pages"], 36);
    assert!(
        plain.notes.iter().any(|n| n.contains("footer notice")),
        "{:?}",
        plain.notes
    );
    let (_, home, _) = send(&t.router, "GET", "/", None, "").await;
    assert!(home.contains("<p>An earlier line.</p>"));
    let (_, library, _) = send(&t.router, "GET", "/library", None, "").await;
    assert!(library.contains("<h1>The library, as it was</h1>"));

    // Reset: the page with other words and the footer notice are put back.
    let reset = Options {
        reset: true,
        ..QUICK
    };
    let report = load(&t.db, t.id, reset).await.unwrap();
    assert_eq!(report.put_back, 1);
    assert_eq!(report.made["footer notices put back"], 1);
    assert!(report.problems.is_empty(), "{}", report.problems.join("\n"));
    let (_, home, _) = send(&t.router, "GET", "/", None, "").await;
    assert!(!home.contains("An earlier line."), "{home}");
    assert!(home.contains("<p>Not an official municipal site.</p>"));
    let (_, library, _) = send(&t.router, "GET", "/library", None, "").await;
    assert!(
        library.contains("<h1>A good story starts here.</h1>"),
        "{library}"
    );
    assert!(library.contains("Our imagined Ada Wendlow reading corner"));
    // One notice, not two.
    let notices: i64 = sqlx::query_scalar("SELECT count(*) FROM frame_block WHERE kind = 'text'")
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(notices, 1);
    // The addresses the pages had send visitors on; every page and link still answers.
    for (before, now) in [
        ("/news/autumn", "/news/outside"),
        ("/events/harvest", "/events/market"),
    ] {
        let (s, _, _) = send(&t.router, "GET", before, None, "").await;
        assert_eq!(s, StatusCode::MOVED_PERMANENTLY, "{before}");
        let (s, _, _) = send(&t.router, "GET", now, None, "").await;
        assert_eq!(s, StatusCode::OK, "{now}");
    }
    for path in &report.pages {
        let (s, html, _) = send(&t.router, "GET", path, None, "").await;
        assert_eq!(s, StatusCode::OK, "{path}");
        for h in hrefs(&html).filter(|h| h.starts_with('/')) {
            let (s, _, _) = send(&t.router, "GET", h, None, "").await;
            assert_eq!(s, StatusCode::OK, "{h} on {path}");
        }
    }

    // And again: nothing is left to do.
    let before = counts(&t.db).await;
    let again = load(&t.db, t.id, reset).await.unwrap();
    assert!(!again.changed(), "{again}");
    assert!(again.notes.is_empty(), "{:?}", again.notes);
    assert_eq!(counts(&t.db).await, before);
}

#[tokio::test]
async fn a_page_at_an_address_the_demo_used_before_is_moved() {
    let t = installed().await;
    load(&t.db, t.id, QUICK).await.unwrap();
    // As an earlier version of the demo left it: the meeting at an address with its date.
    let old = "/meetings/select-board-2026-09-29";
    let admin: Uuid = owner(&t.db).await.unwrap();
    let id: Uuid =
        sqlx::query_scalar("SELECT id FROM content_item WHERE path = '/meetings/select-board'")
            .fetch_one(&t.db)
            .await
            .unwrap();
    sqlx::query("UPDATE content_item SET path = $2 WHERE id = $1")
        .bind(id)
        .bind(old)
        .execute(&t.db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM rendered_page WHERE item_id = $1")
        .bind(id)
        .execute(&t.db)
        .await
        .unwrap();

    let report = load(&t.db, t.id, QUICK).await.unwrap();
    assert_eq!(report.made["pages moved"], 1);
    assert_eq!(report.kept["pages"], 36, "moved, not made again");
    assert!(report.problems.is_empty(), "{}", report.problems.join("\n"));
    let (s, _, _) = send(&t.router, "GET", "/meetings/select-board", None, "").await;
    assert_eq!(s, StatusCode::OK);
    // The old address sends visitors on, as for any page whose address an editor changes.
    let (s, _, _) = send(&t.router, "GET", old, None, "").await;
    assert_eq!(s, StatusCode::MOVED_PERMANENTLY);
    let by: Uuid = sqlx::query_scalar("SELECT created_by FROM redirect WHERE from_path = $1")
        .bind(old)
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(by, admin);
    // And once moved, there is nothing left to move.
    let again = load(&t.db, t.id, QUICK).await.unwrap();
    assert!(!again.changed(), "{again}");
}

/// A stylesheet for the demo with one font: what `demo/cabot/theme/` or `--theme` gives.
fn theme() -> Theme {
    let mut font = b"wOF2".to_vec();
    font.resize(2_000, 7);
    Theme::new(
        "/* preload: fonts/Cabot.woff2 */\n@font-face { font-family: Cabot; src: url(\"fonts/Cabot.woff2\") format(\"woff2\"); }\nbody { font-family: Cabot, system-ui, sans-serif; }\n.site-head a { padding: 12px; }\n",
        vec![("Cabot.woff2".into(), font)],
    )
}

async fn stylesheet_hash(db: &PgPool) -> Option<String> {
    sqlx::query_scalar("SELECT hash FROM site_stylesheet")
        .fetch_optional(db)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_demos_stylesheet_is_installed_kept_and_put_back() {
    use crate::theme::stylesheet;
    let t = installed().await;
    let theme = theme();
    let first = load_with(&t.db, t.id, QUICK, Some(&theme)).await.unwrap();
    assert_eq!(first.made.get("stylesheets"), Some(&1), "{first}");
    assert_eq!(first.made["pages"], 36);
    assert!(first.notes.is_empty(), "{:?}", first.notes);
    assert!(first.problems.is_empty(), "{}", first.problems.join("\n"));
    assert_eq!(stylesheet_hash(&t.db).await, Some(theme.hash()));

    // Every page was drawn with it, and the files it links answer.
    let href = format!("/site-theme/{}/site.css", theme.hash());
    let unlinked: i64 =
        sqlx::query_scalar("SELECT count(*) FROM rendered_page WHERE position($1 IN html) = 0")
            .bind(format!("<link rel=\"stylesheet\" href=\"{href}\">"))
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert_eq!(unlinked, 0);
    let (s, home, _) = send(&t.router, "GET", "/", None, "").await;
    assert_eq!(s, StatusCode::OK);
    let linked: Vec<&str> = hrefs(&home)
        .filter(|h| h.starts_with("/site-theme/"))
        .collect();
    assert_eq!(
        linked,
        [
            format!("/site-theme/{}/fonts/Cabot.woff2", theme.hash()).as_str(),
            href.as_str()
        ]
    );
    for h in linked {
        let (s, _, _) = send(&t.router, "GET", h, None, "").await;
        assert_eq!(s, StatusCode::OK, "{h}");
    }
    // Set by the administrator, as on Settings › Stylesheet.
    let by: Uuid =
        sqlx::query_scalar("SELECT actor_id FROM audit_event WHERE action = 'stylesheet.create'")
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert_eq!(by, owner(&t.db).await.unwrap());

    // Again: nothing changes, the audit log included.
    let before = counts(&t.db).await;
    let second = load_with(&t.db, t.id, QUICK, Some(&theme)).await.unwrap();
    assert!(!second.changed(), "{second}");
    assert_eq!(second.kept["stylesheets"], 1);
    assert_eq!(counts(&t.db).await, before);

    // Someone gives the site another look: it is theirs to keep, and the command says so.
    let admin = Actor::system(owner(&t.db).await.unwrap());
    let other = sites::scope(t.id, async {
        let mut tx = t.db.begin().await.unwrap();
        let (b, purge) = stylesheet::set(
            &mut tx,
            t.id,
            &admin,
            stylesheet::Input {
                css: Some("body { margin: 0 }".into()),
                fonts: Some(Vec::new()),
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        purge.send();
        b.hash
    })
    .await;
    let third = load_with(&t.db, t.id, QUICK, Some(&theme)).await.unwrap();
    assert_eq!(third.kept["stylesheets"], 1);
    assert!(
        third
            .notes
            .iter()
            .any(|n| n.contains("`baseline demo theme` replaces it")),
        "{:?}",
        third.notes
    );
    assert_eq!(stylesheet_hash(&t.db).await, Some(other));
    // Reset puts the demo's back, once.
    let reset = Options {
        reset: true,
        ..QUICK
    };
    let fourth = load_with(&t.db, t.id, reset, Some(&theme)).await.unwrap();
    assert_eq!(
        fourth.made.get("stylesheets put back"),
        Some(&1),
        "{fourth}"
    );
    assert_eq!(stylesheet_hash(&t.db).await, Some(theme.hash()));
    let (_, home, _) = send(&t.router, "GET", "/", None, "").await;
    assert!(home.contains(&href));
    let fifth = load_with(&t.db, t.id, reset, Some(&theme)).await.unwrap();
    assert!(!fifth.made.contains_key("stylesheets put back"), "{fifth}");

    // A load with no stylesheet to give leaves the site's alone.
    let plain = load_with(&t.db, t.id, reset, None).await.unwrap();
    assert!(!plain.kept.contains_key("stylesheets") && !plain.made.contains_key("stylesheets"));
    assert_eq!(stylesheet_hash(&t.db).await, Some(theme.hash()));
}

/// `baseline demo theme`: a site with pages of its own gets the stylesheet, and nothing else
/// changes: no page is made, loaded or put back.
#[tokio::test]
async fn a_stylesheet_alone_changes_nothing_else() {
    let t = installed().await;
    load(&t.db, t.id, QUICK).await.unwrap();
    let admin = Actor::system(owner(&t.db).await.unwrap());
    // Someone's own page beside the demo's.
    let mine = sites::scope(t.id, async {
        items::create(
            &t.db,
            &admin,
            CreateInput {
                type_name: "page".into(),
                values: serde_json::json!({"title": "Our own page"})
                    .as_object()
                    .cloned()
                    .unwrap(),
                sections: None,
                path: Some("/our-own".into()),
                message: String::new(),
            },
        )
        .await
        .unwrap()
        .id
    })
    .await;
    let before = counts(&t.db).await;

    let theme = theme();
    assert!(set_theme(&t.db, t.id, &theme).await.unwrap());
    assert_eq!(stylesheet_hash(&t.db).await, Some(theme.hash()));
    let after = counts(&t.db).await;
    for (table, n) in &before {
        // The stored pages are dropped to be drawn again, and the change is in the audit log.
        if !matches!(*table, "rendered_page" | "audit_event") {
            assert_eq!(after[table], *n, "{table}");
        }
    }
    assert_eq!(after["audit_event"], before["audit_event"] + 1);
    let still: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM content_item WHERE id = $1 AND path = '/our-own' AND trashed_at IS NULL",
    )
    .bind(mine)
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(still, 1);
    let (_, home, _) = send(&t.router, "GET", "/", None, "").await;
    assert!(home.contains(&format!(
        "<link rel=\"stylesheet\" href=\"/site-theme/{}/site.css\">",
        theme.hash()
    )));
    // Again: nothing to do. Another stylesheet: it takes the place of the one there.
    assert!(!set_theme(&t.db, t.id, &theme).await.unwrap());
    let other = Theme::new("body { margin: 0 }", Vec::new());
    assert!(set_theme(&t.db, t.id, &other).await.unwrap());
    assert_eq!(stylesheet_hash(&t.db).await, Some(other.hash()));
    let fonts: i64 = sqlx::query_scalar("SELECT count(*) FROM site_stylesheet_font")
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(fonts, 0, "exactly the folder's fonts");
}

#[tokio::test]
async fn a_demo_with_no_stylesheet_to_give_stays_plain() {
    let t = installed().await;
    let report = load_with(&t.db, t.id, QUICK, None).await.unwrap();
    assert_eq!(report.made["pages"], 36);
    assert!(!report.made.contains_key("stylesheets"));
    assert_eq!(stylesheet_hash(&t.db).await, None);
    let (_, home, _) = send(&t.router, "GET", "/", None, "").await;
    assert!(!home.contains("stylesheet") && !home.contains("site-theme"));
}

#[tokio::test]
async fn a_stylesheet_that_would_be_refused_stops_the_load_before_it_starts() {
    let t = installed().await;
    let bad = Theme::new(
        "@font-face { font-family: Cabot; src: url(\"fonts/Missing.woff2\") }\nbody { background: url(https://tracker.example/p.gif) }",
        Vec::new(),
    );
    let err = load_with(&t.db, t.id, QUICK, Some(&bad))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.starts_with("the demo's stylesheet: "), "{err}");
    assert!(
        err.contains("names a font that is not uploaded") && err.contains("is not accepted"),
        "{err}"
    );
    let made: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM content_item), (SELECT count(*) FROM site_stylesheet)",
    )
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(made, (0, 0), "nothing was made");
}

#[test]
fn a_theme_folder_is_a_stylesheet_and_its_fonts() {
    let dir = std::env::temp_dir().join(format!("bl-demo-theme-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(dir.join("fonts")).unwrap();
    // Not a theme yet: it says what a theme folder holds.
    let err = format!("{:#}", Theme::from_dir(&dir).unwrap_err());
    assert!(err.contains("site.css") && err.contains("fonts/"), "{err}");
    // A byte-order mark is not part of the stylesheet; a licence beside the fonts is not one.
    std::fs::write(dir.join("site.css"), "\u{feff}body { margin: 0 }").unwrap();
    std::fs::write(dir.join("fonts/B.woff2"), b"wOF2b").unwrap();
    std::fs::write(dir.join("fonts/A.woff2"), b"wOF2a").unwrap();
    std::fs::write(dir.join("fonts/OFL.txt"), b"licence").unwrap();
    let read = Theme::from_dir(&dir).unwrap();
    assert_eq!(
        read,
        Theme::new(
            "body { margin: 0 }",
            vec![
                ("A.woff2".into(), b"wOF2a".to_vec()),
                ("B.woff2".into(), b"wOF2b".to_vec())
            ]
        )
    );
    assert_eq!(
        read.hash(),
        crate::theme::stylesheet::hash_of(
            "body { margin: 0 }",
            &[
                ("A.woff2".into(), Bytes::from_static(b"wOF2a")),
                ("B.woff2".into(), Bytes::from_static(b"wOF2b"))
            ]
        )
    );
    // A stylesheet alone is a theme too.
    std::fs::remove_dir_all(dir.join("fonts")).unwrap();
    assert!(Theme::from_dir(&dir).unwrap().fonts.is_empty());
    let _ = std::fs::remove_dir_all(&dir);

    // What this build carries is what demo/cabot/theme/ held when it was built: nothing,
    // unless the folder was there. (Found at run time: the build's own paths are not kept.)
    let mut root = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap());
    while !root.join("demo/cabot/pages.json").is_file() {
        assert!(root.pop(), "can't find demo/cabot");
    }
    assert_eq!(
        Theme::built_in().is_some(),
        root.join("demo/cabot/theme/site.css").is_file()
    );
}
