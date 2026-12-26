//! The demo against a scratch database: installed through the installer, loaded, loaded
//! again, and read as a visitor.

use super::*;
use crate::sites::tests::state;
use axum::body::Body;
use axum::http::{Request, header};
use chrono::Duration;
use std::collections::BTreeSet;
use tower::ServiceExt;

/// How many pages the demo has: an entry with `slots` is several.
fn total() -> usize {
    pages().unwrap().len()
}

/// `demo/cabot/structure.json`, as the loader reads it.
fn structure() -> Structure {
    serde_json::from_str(STRUCTURE).unwrap()
}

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
        "section_type",
        "vocabulary",
        "term",
        "media",
        "form",
        "listing",
        "content_item",
        "content_revision",
        "content_publication",
        "menu",
        "menu_link",
        "redirect",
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
    assert_eq!(routes.len(), total() + 1);
    let samples: BTreeSet<&str> = routes
        .iter()
        .map(|r| r["sample_path"].as_str().unwrap())
        .collect();
    assert_eq!(samples.len(), total() + 1, "each address once");
    for path in [
        "/",
        "/contact",
        "/notices/ferry-east-landing",
        "/meetings/select-board",
        "/meetings/select-board-earlier-4",
        "/meetings/select-board-later-5",
        "/search?q=harbor",
    ] {
        assert!(samples.contains(path), "{path}");
    }
    assert!(routes.iter().all(|r| r["kind"] == "html"
        && r["method"] == "GET"
        && r["auth"] == "public"
        && r["expect_status"] == 200));
}

/// The data as a loaded page would hold it, on one day: every date written out.
fn filled(d: &Dates, v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(d.fill(s).unwrap()),
        Value::Array(a) => a.iter().map(|x| filled(d, x)).collect(),
        Value::Object(o) => {
            Value::Object(o.iter().map(|(k, x)| (k.clone(), filled(d, x))).collect())
        }
        x => x.clone(),
    }
}

/// The ferry's period is the same, whatever day the demo is loaded, everywhere it is given: on
/// the home page, on Harbor & Waterfront, on the ferry's own page and in what the list of
/// notices says of it.
#[test]
fn every_page_gives_the_ferry_the_same_period() {
    let pages = pages().unwrap();
    let find = |path: &str| pages.iter().find(|p| p.path == path).unwrap();
    let sections = |path: &str| {
        serde_json::json!(
            find(path)
                .sections
                .iter()
                .map(|s| s.section.values.clone())
                .collect::<Vec<_>>()
        )
    };
    let ferry = "/notices/ferry-east-landing";
    let (home, harbor, story) = (sections("/"), sections("/harbor"), sections(ferry));
    let listed = find(ferry).values["summary"].clone();
    let mut today = day("2026-01-01");
    for _ in 0..800 {
        let d = Dates::on(today);
        let token = |t: &str| d.fill(t).unwrap();
        let (start, end) = (token("{{day:ferry}}"), token("{{day:ferry_end}}"));
        let plain = |v: &Value| filled(&d, v).to_string().replace("&nbsp;", " ");
        let crossings = format!("Daily crossings · {start}–{end}");
        for (what, words) in [("home", plain(&home)), ("the story", plain(&story))] {
            assert!(words.contains(&crossings), "{today}: {what}: {words}");
        }
        let (harbor, listed) = (plain(&harbor), plain(&listed));
        assert!(
            harbor.contains(&format!("This schedule runs {start}–{end}, ")),
            "{today}: {harbor}"
        );
        assert!(
            listed.contains(&format!("from {start} through {end}, ")),
            "{today}: {listed}"
        );
        today = today.succ_opt().unwrap();
    }
}

/// A page has one card at most (an office, or what to do next), and it comes after some words of
/// the page's own: a stylesheet can put it beside them, and without one it reads in its place.
#[test]
fn a_page_has_one_card_after_its_first_words() {
    for p in pages().unwrap() {
        let kinds: Vec<&str> = p
            .sections
            .iter()
            .map(|s| s.section.section_type.as_str())
            .collect();
        let cards = kinds
            .iter()
            .filter(|k| ["contact", "card"].contains(k))
            .count();
        assert!(cards <= 1, "{}: {kinds:?}", p.path);
        if let Some(at) = kinds.iter().position(|k| ["contact", "card"].contains(k)) {
            let words = ["text", "steps", "table"];
            assert!(
                kinds[..at].iter().any(|k| words.contains(k)),
                "{}: {kinds:?}",
                p.path
            );
        }
    }
}

/// Every string in `v`, with the name of the field that holds it.
fn strings<'a>(key: &'a str, v: &'a Value, out: &mut Vec<(&'a str, &'a str)>) {
    match v {
        Value::String(s) => out.push((key, s)),
        Value::Array(a) => a.iter().for_each(|x| strings(key, x, out)),
        Value::Object(o) => o.iter().for_each(|(k, x)| strings(k, x, out)),
        _ => {}
    }
}

/// The text of `s` between each `from` and the next `to`.
fn between<'a>(s: &'a str, from: &'a str, to: &'a str) -> impl Iterator<Item = &'a str> {
    s.split(from)
        .skip(1)
        .filter_map(move |r| r.split(to).next())
}

struct Office {
    name: String,
    head: String,
    phone: String,
    email: String,
    address: String,
    hours: String,
}

/// The offices, as the directory has them.
fn offices(pages: &[PageIn]) -> Vec<Office> {
    let text = |p: &PageIn, field: &str| p.values[field].as_str().unwrap().to_owned();
    pages
        .iter()
        .filter(|p| p.type_name == "department")
        .map(|p| Office {
            name: text(p, "title"),
            head: text(p, "head"),
            phone: text(p, "phone"),
            email: text(p, "email"),
            address: text(p, "location"),
            hours: text(p, "hours"),
        })
        .collect()
}

/// An office's phone, email, address, hours and head are the same wherever they are written.
#[test]
fn an_offices_facts_agree_on_every_page() {
    let pages = pages().unwrap();
    let offices = offices(&pages);
    assert_eq!(offices.len(), 12);
    let phones: BTreeSet<&str> = offices.iter().map(|o| o.phone.as_str()).collect();
    assert_eq!(phones.len(), 12, "one number each");
    let data: Vec<Value> = [STRUCTURE, PAGES, REVIEW]
        .iter()
        .map(|d| serde_json::from_str(d).unwrap())
        .collect();
    let mut words = Vec::new();
    data.iter().for_each(|v| strings("", v, &mut words));
    for (key, s) in words {
        // A number is an office's, and the link dials what it says.
        for (at, _) in s.match_indices("207-555-") {
            let n = &s[at..at + 12];
            assert!(phones.contains(n), "{key}: {n} is no office's: {s}");
        }
        for link in between(s, "<a href=\"tel:", "</a>") {
            let (dials, says) = link.split_once("\">").unwrap();
            assert!(says.replace('-', "").contains(dials), "{link}");
        }
        for o in &offices {
            // "Harbor Office at 207-555-0146": that office's own number.
            for dials in between(s, &format!("{} at <a href=\"tel:", o.name), "\"") {
                assert_eq!(dials, o.phone.replace('-', ""), "{}: {s}", o.name);
            }
            // A row of a table: "Property tax | Tax Collector | 207-555-0122".
            if let Some((_, phone)) = s.split_once(&format!("| {} | ", o.name)) {
                assert_eq!(phone, o.phone, "{s}");
            }
        }
        for email in s
            .split(|c: char| !(c.is_ascii_alphanumeric() || "@.".contains(c)))
            .filter(|w| w.contains("@cabotcove.example"))
        {
            // The Planning Board has a box of its own, which the Town Clerk reads.
            assert!(
                email == "planning@cabotcove.example" || offices.iter().any(|o| o.email == email),
                "{email}"
            );
        }
    }
    for p in &pages {
        for s in p.sections.iter().map(|s| &s.section) {
            if s.section_type != "contact" {
                continue;
            }
            let v = &s.values;
            let o = offices.iter().find(|o| v["heading"] == *o.name).unwrap();
            let what = format!("{}: {}", p.path, o.name);
            assert_eq!(v["name"], *o.head, "{what}");
            assert_eq!(v["phone"], *o.phone, "{what}");
            assert_eq!(v["email"], *o.email, "{what}");
            let address = format!("{}\nCabot Cove, Maine", o.address);
            assert_eq!(v["address"], address, "{what}");
            assert_eq!(v["hours"], *o.hours, "{what}");
        }
    }
}

/// Each board's meetings are at the time and place its row on /government gives, by the rule
/// its dates follow.
#[test]
fn a_boards_meetings_agree_with_its_rule() {
    use chrono::Weekday;
    let pages = pages().unwrap();
    let government = pages.iter().find(|p| p.path == "/government").unwrap();
    let rows = government
        .sections
        .iter()
        .find_map(|s| s.section.values.get("rows")?.as_array())
        .unwrap();
    assert_eq!(rows.len(), 1 + dates::BOARDS.len());
    for row in &rows[1..] {
        let cells: Vec<&str> = row.as_str().unwrap().split(" | ").collect();
        let (day, time) = cells[1].split_once(", ").unwrap();
        let rule: (&str, Weekday, &[u8]) = match day {
            "Second and fourth Monday" => ("select_board", Weekday::Mon, &[2, 4]),
            "Second Thursday" => ("planning_board", Weekday::Thu, &[2]),
            "First Thursday" => ("harbor_committee", Weekday::Thu, &[1]),
            "Second Wednesday" => ("school_committee", Weekday::Wed, &[2]),
            other => panic!("{other}"),
        };
        assert!(dates::BOARDS.contains(&rule), "{row}");
        // A meeting is called for its board, and cannot be taken for the board's own page.
        let title = format!("{} meeting", cells[0]);
        let meetings: Vec<&PageIn> = pages
            .iter()
            .filter(|p| p.type_name == "meeting" && p.values["title"] == *title)
            .collect();
        assert!(meetings.len() >= 5, "{row}");
        for m in meetings {
            assert_eq!(m.values["time"], time, "{}", m.path);
            assert_eq!(m.values["place"], cells[2], "{}", m.path);
            let date = m.values["meeting_date"].as_str().unwrap();
            assert!(date.contains(rule.0), "{}: {date}", m.path);
        }
    }
}

/// What a thing costs is the same on every page that says: its words and its price are in one
/// sentence or one row.
#[test]
fn a_thing_has_one_price() {
    let data: Value = serde_json::from_str(PAGES).unwrap();
    let mut words = Vec::new();
    strings("", &data, &mut words);
    for (thing, price) in [
        ("annual vehicle sticker", "$20"),
        ("vehicle sticker, which costs", "$20"),
        ("A sticker costs", "$20"),
        ("roll of five 30-gallon bags", "$10"),
        ("Late renewals add", "$25"),
        ("Under 20 ft", "$50"),
        ("20–30 ft", "$75"),
        ("Over 30 to 40 ft", "$100"),
        ("preliminary estimate", "$185,000"),
        ("harbor reserve", "$48,000"),
        ("First copy", "$15"),
        ("Spayed or neutered |", "$6"),
    ] {
        let mut found = 0;
        for part in words.iter().flat_map(|(_, s)| s.split(". ")) {
            if let Some(at) = part.find('$').filter(|_| part.contains(thing)) {
                let price_here: String = part[at..]
                    .chars()
                    .take_while(|c| *c == '$' || *c == ',' || c.is_ascii_digit())
                    .collect();
                assert_eq!(price_here.trim_end_matches(','), price, "{thing}: {part}");
                found += 1;
            }
        }
        assert!(found > 0, "{thing}");
    }
}

/// The ferry's story is told all year, so no page, file name, title or description names a
/// season; and every date in the data is one the loader works out.
#[test]
fn no_words_name_a_season_or_a_fixed_date() {
    for data in [STRUCTURE, PAGES, REVIEW] {
        let words = data.to_lowercase();
        for season in ["winter", "springtime", "summer", "autumn"] {
            assert!(
                !words.replace("/news/autumn", "").contains(season),
                "{season}"
            );
        }
        // The years a member joined the board are history, and the addresses the demo used
        // before are kept as they were.
        for year in ["2026-", "2027", "2028"] {
            assert!(
                !words
                    .replace("/meetings/select-board-2026-09-29", "")
                    .contains(year),
                "{year}"
            );
        }
    }
}

#[tokio::test]
async fn loads_once_and_then_changes_nothing() {
    let t = installed().await;
    let people_before = counts(&t.db).await["person"];

    let first = load(&t.db, t.id, QUICK).await.unwrap();
    assert!(first.changed());
    let made = |k: &str| first.made.get(k).copied().unwrap_or(0);
    assert_eq!(made("pages"), total());
    let st = structure();
    assert_eq!(made("taxonomies"), st.vocabularies.len());
    assert_eq!(
        made("terms"),
        st.vocabularies.iter().map(|v| v.terms.len()).sum::<usize>()
    );
    // Page and News come with the site.
    assert_eq!(made("content types"), st.content_types.len() - 2);
    assert_eq!(made("content types given fields"), 2);
    assert_eq!(made("section types"), st.section_types.len());
    let pdfs = st.media.iter().filter(|m| m.file.ends_with(".pdf")).count();
    assert_eq!(made("pictures"), st.media.len() - pdfs);
    assert_eq!(made("documents"), pdfs);
    assert_eq!(made("forms"), st.forms.len());
    assert_eq!(made("listings"), st.listings.len());
    // The main and footer menus come with the site.
    let links = st.menus.iter().map(|m| m.links.len()).sum::<usize>();
    assert_eq!(made("menus"), st.menus.len() - 2);
    assert_eq!(made("menu links"), links);
    assert_eq!(made("page frames"), 1);
    // For the review queue: three changes and a new page, and the agent that sends three.
    assert_eq!(made("review samples"), 4);
    assert_eq!(made("agents"), 1);
    assert!(first.kept.is_empty(), "{:?}", first.kept);
    assert!(first.notes.is_empty(), "{:?}", first.notes);
    assert_eq!(first.pages.len(), total());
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
    let live = i64::try_from(total()).unwrap();
    // The demo's pages, and the new page sent for review.
    assert_eq!(after["content_item"], live + 1);
    // One revision each: created with its words, then published. Three have a change waiting
    // on top.
    assert_eq!(after["content_revision"], live + 1 + 3);
    assert_eq!(after["content_publication"], live);
    assert_eq!(after["rendered_page"], live);
    assert_eq!(after["a11y_page_check"], live);
    // The admin's search finds the page in review too. Visitors' search has the live pages,
    // each by its published revision: the three with a change in review included.
    assert_eq!(after["search_doc"], live + 1);
    assert_eq!(after["search_published"], live);
    let current: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM search_published p JOIN content_item i ON i.id = p.item_id
          WHERE p.revision_id = i.published_revision_id AND i.latest_revision_id <> p.revision_id",
    )
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(current, 3);
    assert_eq!(after["media"], i64::try_from(st.media.len()).unwrap());
    // No one is made: the administrator is the installer's.
    assert_eq!(after["person"], people_before);
    assert_eq!(after["person"], 1);
    let unclean: i64 =
        sqlx::query_scalar("SELECT count(*) FROM a11y_page_check WHERE problems > 0")
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert_eq!(unclean, 0);
    // On the site's own clock today: every event is still to come, there are meetings both
    // behind and ahead, and no notice or story is dated in the future.
    let today: NaiveDate =
        sqlx::query_scalar("SELECT (now() AT TIME ZONE time_zone)::date FROM site WHERE id = $1")
            .bind(t.id)
            .fetch_one(&t.db)
            .await
            .unwrap();
    let events = dates_of(&t.db, "event", "event_date").await;
    assert_eq!(events.len(), 5);
    assert!(events.iter().all(|d| day(d) >= today), "{events:?}");
    let meetings = dates_of(&t.db, "meeting", "meeting_date").await;
    assert!(day(&meetings[0]) < today - Duration::days(31));
    assert!(day(meetings.last().unwrap()) > today + Duration::days(61));
    for (kind, field) in [("news", "date"), ("notice", "notice_date")] {
        let dated = dates_of(&t.db, kind, field).await;
        assert!(dated.iter().all(|d| day(d) <= today), "{dated:?}");
    }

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
            (
                "Apply for a building permit",
                "18 words changed in 1 section"
            ),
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
    assert_eq!(q.waiting[0].changed, "8 words changed in 1 section");
    let q = queue(Show::Decided).await;
    assert_eq!(q.decided.len(), 1);
    assert_eq!(q.decided[0].title, "Pay a bill");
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
    let (_, permits, _) = send(&t.router, "GET", "/services/building-permit", None, "").await;
    assert!(permits.contains("Most permits take 10 business days."));
    assert!(!permits.contains("larger ones take 15"));
    let (s, _, _) = send(&t.router, "GET", "/snow-and-ice", None, "").await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Again: every count is the same, the audit log and the job queue included.
    let second = load(&t.db, t.id, QUICK).await.unwrap();
    assert!(!second.changed(), "{second}");
    assert!(second.problems.is_empty());
    assert!(second.notes.is_empty(), "{:?}", second.notes);
    assert_eq!(second.kept["pages"], total());
    assert_eq!(second.kept["menu links"], links);
    assert_eq!(second.kept["review samples"], 4);
    assert_eq!(counts(&t.db).await, after);
}

#[tokio::test]
async fn visitors_get_every_page_and_every_link_goes_somewhere() {
    let t = installed().await;
    let report = load(&t.db, t.id, QUICK).await.unwrap();

    let (s, home, _) = send(&t.router, "GET", "/", None, "").await;
    assert_eq!(s, StatusCode::OK);
    assert!(home.contains("<h1>Cabot Cove</h1>"), "{home}");
    // The header says once what this is, and so does the footer.
    assert_eq!(home.matches("Fictional town · Baseline demo").count(), 1);
    assert_eq!(
        home.matches("Cabot Cove is a fictional town running on Baseline by Rudder.")
            .count(),
        1
    );
    // The four links of the main menu, the ferry's times, and no alert bar.
    for link in [
        "<a href=\"/services\">Services</a>",
        "<a href=\"/harbor\">Harbor &#38; Waterfront</a>",
        "<a href=\"/meetings\">Meetings</a>",
        "<a href=\"/notices\">Public notices</a>",
    ] {
        assert!(home.contains(link), "{link}: {home}");
    }
    assert!(home.contains("Daily crossings · "));
    assert!(!home.contains("site-alert"));
    assert!(home.contains("alt=\"Cabot Cove at first light"));

    let (s, contact, _) = send(&t.router, "GET", "/contact", None, "").await;
    assert_eq!(s, StatusCode::OK);
    assert!(contact.contains("<form"), "{contact}");
    assert!(contact.contains("Who can help?"));

    // Every page answers, and so does every address on this site that any of them links to.
    let mut links: BTreeSet<String> = BTreeSet::new();
    for path in &report.pages {
        let (s, html, _) = send(&t.router, "GET", path, None, "").await;
        assert_eq!(s, StatusCode::OK, "{path}");
        let mut pages = vec![html.clone()];
        // The rest of a list that goes on: the second page of notices.
        for next in hrefs(&html).filter(|h| h.starts_with("?page=")) {
            let (s, more, _) = send(&t.router, "GET", &format!("{path}{next}"), None, "").await;
            assert_eq!(s, StatusCode::OK, "{path}{next}");
            pages.push(more);
        }
        for h in pages.iter().flat_map(|html| hrefs(html)) {
            if h.starts_with('/') && !h.starts_with("//") {
                links.insert(h.split('#').next().unwrap_or(h).to_owned());
            }
        }
    }
    // And every page is linked from another, but for the meetings of other months, which are a
    // click away on the calendar.
    for path in &report.pages {
        assert!(
            links.contains(path) || path.starts_with("/meetings/"),
            "no page links to {path}"
        );
    }
    for link in &links {
        let (s, _, _) = send(&t.router, "GET", link, None, "").await;
        assert_eq!(s, StatusCode::OK, "{link}");
    }
    // The Planning Board's chair is first, then the vice chair, as the pages were made.
    let (_, board, _) = send(&t.router, "GET", "/meetings/planning-board", None, "").await;
    let at = |name: &str| board.find(&format!(">{name}</a>")).unwrap();
    assert!(at("Maren Ledge") < at("Ellis Bracken"));
    assert!(at("Ellis Bracken") < at("Tessa Wrenlow"));
    assert!(at("Tessa Wrenlow") < at("Owen Saltmarsh"));
    // Public notices can be narrowed to one kind.
    assert!(links.contains("/notices?type=road-work"));
    let (s, roads, _) = send(&t.router, "GET", "/notices?type=road-work", None, "").await;
    assert_eq!(s, StatusCode::OK);
    assert!(roads.contains("Quarry Road weight posting"), "{roads}");
    assert!(!roads.contains("Special Town Meeting warrant"), "{roads}");
    let (s, found, _) = send(&t.router, "GET", "/search?q=mooring", None, "").await;
    assert_eq!(s, StatusCode::OK);
    for page in [
        "/services/mooring-permit",
        "/notices/mooring-applications",
        "/meetings/harbor-committee",
    ] {
        assert!(found.contains(page), "{page}: {found}");
    }
}

/// A time and its "p.m.", and the two ends of a range, stay on one line on every page; and the
/// search reads them as they were typed.
#[tokio::test]
async fn times_stay_on_one_line_and_are_still_read() {
    let t = installed().await;
    load_on(&t.db, t.id, QUICK, day("2027-01-04"))
        .await
        .unwrap();
    let pages: Vec<(String, String)> = sqlx::query_as("SELECT path, html FROM rendered_page")
        .fetch_all(&t.db)
        .await
        .unwrap();
    assert_eq!(pages.len(), total());
    let mut ranges = 0;
    for (path, html) in &pages {
        // What visitors see: the description for search engines is plain words.
        let html = &html[html.find("<body").unwrap()..];
        for time in [" a.m.", " p.m."] {
            for (at, _) in html.match_indices(time) {
                let before: String = html[..at].chars().rev().take(12).collect();
                assert!(
                    !before.starts_with(|c: char| c.is_ascii_digit()),
                    "{path}: {before}"
                );
            }
        }
        for (at, dash) in html.match_indices(".m.–") {
            let after: String = html[at + dash.len()..].chars().take(8).collect();
            assert!(after.starts_with('\u{2060}'), "{path}: {after}");
            ranges += 1;
        }
    }
    assert!(ranges > 40, "hours on many pages: {ranges}");
    let get = async |uri: &str| {
        let (s, body, _) = send(&t.router, "GET", uri, None, "").await;
        assert_eq!(s, StatusCode::OK, "{uri}");
        body
    };
    // The index is the same as for the words as typed.
    let typed = "Tuesday and Saturday, 8 a.m.–3 p.m.";
    let same: bool =
        sqlx::query_scalar("SELECT to_tsvector('english', $1) = to_tsvector('english', $2)")
            .bind(typed)
            .bind(dates::keep_times(typed))
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert!(same);
    for (words, page) in [
        ("livestream+5:50", "/meetings/select-board"),
        ("Tuesdays+8", "/notices/transfer-station-hours"),
        ("Quarry+3", "/services/transfer-station-hours"),
    ] {
        let found = get(&format!("/search?q={words}")).await;
        assert!(
            found.contains(&format!("href=\"{page}\"")),
            "{words}: {found}"
        );
    }
    // And the calendar's files have the times the pages show. This site's clock is UTC.
    for (path, line, at) in [
        ("/meetings/select-board", "DTSTART", "20270111T180000Z"),
        (
            "/meetings/planning-board-next",
            "DTSTART",
            "20270114T183000Z",
        ),
        ("/meetings/harbor-committee", "DTSTART", "20270107T173000Z"),
        (
            "/meetings/special-town-meeting",
            "DTSTART",
            "20270119T190000Z",
        ),
        ("/events/market", "DTSTART", "20270109T090000Z"),
        // The end of a range is the end of the event.
        ("/events/market", "DTEND", "20270109T130000Z"),
    ] {
        let ics = get(&format!("{path}.ics")).await;
        assert!(
            ics.lines()
                .any(|l| l.starts_with(line) && l.trim_end().ends_with(at)),
            "{path}: {ics}"
        );
    }
}

/// Every document is short, small, and as accessible as a PDF's structure can show; and its
/// link says what it is, with the day of the meeting it belongs to.
#[tokio::test]
async fn pages_link_to_documents_by_their_titles() {
    let t = installed().await;
    load_on(&t.db, t.id, QUICK, day("2027-01-04"))
        .await
        .unwrap();
    let files: Vec<(String, String, i64, String)> = sqlx::query_as(
        "SELECT filename, title, size, sha256 FROM media WHERE kind = 'document' ORDER BY filename",
    )
    .fetch_all(&t.db)
    .await
    .unwrap();
    let d = Dates::on(day("2027-01-04"));
    let mut wanted: Vec<(String, String)> = structure()
        .media
        .iter()
        .filter(|m| m.file.ends_with(".pdf"))
        .map(|m| (m.file.clone(), d.fill(&m.title).unwrap()))
        .collect();
    wanted.sort();
    let titles: Vec<(String, String)> = files.iter().map(|f| (f.0.clone(), f.1.clone())).collect();
    assert_eq!(titles, wanted);
    let pages: Vec<(String, String)> = sqlx::query_as("SELECT path, html FROM rendered_page")
        .fetch_all(&t.db)
        .await
        .unwrap();
    for (name, title, size, sha) in &files {
        let (_, bytes) = FILES.iter().find(|(n, _)| n == name).unwrap();
        assert_eq!(*size, bytes.len() as i64);
        assert!(bytes.len() < 200_000, "{name}");
        let found = crate::checks::pdf::inspect(bytes).unwrap();
        assert_eq!(found.verdict(), ("ok", Vec::new()), "{name}: {found:?}");
        assert!((1..=4).contains(&found.pages), "{name}");

        let url = media::keys::url(&media::keys::original(sha, "pdf"));
        let link = format!(
            ">{title} (PDF, {})</a>",
            media::human_size(*size).replace(' ', "\u{a0}")
        );
        assert!(
            pages
                .iter()
                .any(|(_, html)| html.contains(&url) && html.contains(&link)),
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
        assert_eq!(&body[..], *bytes, "{name}");
    }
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
    assert_eq!(forced.made["pages"], total() - 1);
    for note in [
        "/services ",
        "the main menu's link \"Services\"",
        "the site has pages",
    ] {
        assert!(
            forced.notes.iter().any(|n| n.starts_with(note)),
            "{note}: {:?}",
            forced.notes
        );
    }
    // Their header stays theirs. The line that says the town is fictional goes in the footer.
    assert_eq!(forced.made["footer notices"], 1);
    assert!(!forced.made.contains_key("page frames"));
    let (_, page, _) = send(&t.router, "GET", "/notices", None, "").await;
    assert!(page.contains("Cabot Cove is a fictional town running on Baseline by Rudder."));
    assert!(!page.contains("Fictional town · Baseline demo"));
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
    // Only the page that differs is written; the others are as shipped already.
    assert_eq!(report.put_back, 1);
    assert!(report.made.is_empty(), "{report}");
    assert_eq!(report.kept["pages"], total() - 1);
    assert!(report.problems.is_empty(), "{}", report.problems.join("\n"));
    let (s, html, _) = send(&t.router, "GET", "/parks", None, "").await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains("<h1>Parks &amp; trails</h1>"), "{html}");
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
    assert_eq!(again.kept["pages"], total());
    assert_eq!(counts(&t.db).await, before);
}

fn day(s: &str) -> NaiveDate {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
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
    let t = installed().await;
    let reset = Options {
        reset: true,
        ..QUICK
    };

    // Loaded on the design's own day: its dates, and the checker passes with them.
    let first = load_on(&t.db, t.id, QUICK, day("2027-01-04"))
        .await
        .unwrap();
    assert!(first.problems.is_empty(), "{}", first.problems.join("\n"));
    let notices = dates_of(&t.db, "notice", "notice_date").await;
    assert_eq!(
        notices[8..],
        ["2026-12-22", "2026-12-28", "2026-12-30", "2027-01-04"]
    );
    let january: Vec<String> = dates_of(&t.db, "meeting", "meeting_date")
        .await
        .into_iter()
        .filter(|d| d.starts_with("2027-01"))
        .collect();
    assert_eq!(
        january,
        [
            "2027-01-07",
            "2027-01-11",
            "2027-01-13",
            "2027-01-14",
            "2027-01-19",
            "2027-01-25"
        ]
    );
    let words = async |path: &str| {
        let (s, html, _) = send(&t.router, "GET", path, None, "").await;
        assert_eq!(s, StatusCode::OK, "{path}");
        html.replace("&nbsp;", " ")
    };
    let home = words("/").await;
    assert!(
        home.contains("Daily crossings · January 4–March 28"),
        "{home}"
    );
    let board = words("/meetings/select-board").await;
    assert!(board.contains("Mon, Jan 11, 2027 · Regular"));
    assert!(board.contains("<title>Select Board meeting, January 11, 2027 | Cabot Cove</title>"));
    assert!(board.contains("December 28 Select Board draft minutes"));
    let trash = words("/services/trash-recycling").await;
    assert!(trash.contains("Holiday hours") && trash.contains("Sat Jun 19"));
    let mooring = words("/services/mooring-permit").await;
    assert!(mooring.contains("Applications due Monday, March 15, 2027"));

    // A week on, loading again leaves every page as it is, dates included.
    let later = day("2027-01-11");
    let before = counts(&t.db).await;
    let again = load_on(&t.db, t.id, QUICK, later).await.unwrap();
    assert!(!again.changed(), "{again}");
    assert_eq!(counts(&t.db).await, before);
    assert_eq!(dates_of(&t.db, "notice", "notice_date").await, notices);

    // Reset moves them. The Select Board meets that evening, so the hearing is at the meeting
    // after it, and that evening's own page says what is to come, not what was decided.
    let moved = load_on(&t.db, t.id, reset, later).await.unwrap();
    let must = pages_that_differ(day("2027-01-04"), later);
    assert_eq!(
        put_back(&t.db).await,
        must,
        "every page whose dates moved, and no other"
    );
    assert_eq!(moved.put_back, must.len());
    for path in [
        "/",
        "/harbor",
        "/notices/ferry-east-landing",
        "/meetings/select-board",
        "/meetings/special-town-meeting",
        "/news/wharf",
    ] {
        assert!(must.contains(path), "{path}");
    }
    let titles = |on: NaiveDate| -> Vec<String> {
        let d = Dates::on(on);
        structure()
            .media
            .iter()
            .map(|m| d.fill(&m.title).unwrap())
            .collect()
    };
    let retitled = titles(day("2027-01-04"))
        .iter()
        .zip(titles(later))
        .filter(|(was, is)| *was != is)
        .count();
    assert!(retitled > 0);
    assert_eq!(moved.made["files' words put back"], retitled);
    assert!(moved.problems.is_empty(), "{}", moved.problems.join("\n"));
    let board = words("/meetings/select-board").await;
    assert!(board.contains("Mon, Jan 25, 2027 · Regular"));
    assert!(board.contains("December 28 Select Board draft minutes"));
    let tonight = words("/meetings/select-board-earlier-1").await;
    assert!(tonight.contains("Mon, Jan 11, 2027 · Regular"));
    assert!(tonight.contains("Minutes will be posted after approval"));
    assert!(!tonight.contains("draft"), "{tonight}");
    assert!(
        words("/")
            .await
            .contains("Daily crossings · January 11–April 4")
    );

    // Reset again the same day: the dates are the same, so nothing is written.
    let before = counts(&t.db).await;
    let same = load_on(&t.db, t.id, reset, later).await.unwrap();
    assert!(!same.changed(), "{same}");
    assert_eq!(same.kept["pages"], total());
    assert_eq!(counts(&t.db).await, before);

    // The next day that meeting has been held, and its minutes are in draft.
    let next = load_on(&t.db, t.id, reset, day("2027-01-12"))
        .await
        .unwrap();
    assert!(next.problems.is_empty(), "{}", next.problems.join("\n"));
    let held = words("/meetings/select-board-earlier-1").await;
    assert!(
        held.contains("January 11 Select Board draft minutes"),
        "{held}"
    );
    assert!(!held.contains("Minutes will be posted"));
}

/// The demo's pages by address, as they would be stored when loaded on a day.
fn stored_on(today: NaiveDate) -> BTreeMap<String, Value> {
    let refs = Refs {
        dates: Dates::on(today),
        media: HashMap::new(),
        terms: HashMap::new(),
        items: HashMap::new(),
        left_out: HashSet::new(),
    };
    fn words(refs: &Refs, v: &Value) -> Value {
        match v {
            Value::String(s) => Value::String(refs.words(s).unwrap()),
            Value::Array(a) => a.iter().map(|x| words(refs, x)).collect(),
            Value::Object(o) => o
                .iter()
                .map(|(k, x)| (k.clone(), words(refs, x)))
                .collect::<Map<_, _>>()
                .into(),
            x => x.clone(),
        }
    }
    pages()
        .unwrap()
        .into_iter()
        .map(|p| {
            let values = words(&refs, &Value::Object(p.values));
            let of_day = values.as_object().unwrap();
            let sections: Vec<Value> = p
                .sections
                .into_iter()
                .filter(|s| {
                    s.when
                        .is_none_or(|w| w == refs.held_or_to_come(of_day).unwrap())
                })
                .map(|s| {
                    let v = words(&refs, &Value::Object(s.section.values));
                    serde_json::json!([s.section.section_type, v])
                })
                .collect();
            (p.path, serde_json::json!([values, sections]))
        })
        .collect()
}

/// The pages that are not the same when loaded on these two days.
fn pages_that_differ(a: NaiveDate, b: NaiveDate) -> BTreeSet<String> {
    let (a, b) = (stored_on(a), stored_on(b));
    assert_eq!(a.len(), b.len());
    a.into_iter()
        .filter(|(path, was)| b[path] != *was)
        .map(|(path, _)| path)
        .collect()
}

/// The pages whose live revision is one `--reset` wrote.
async fn put_back(db: &PgPool) -> BTreeSet<String> {
    sqlx::query_scalar(
        "SELECT i.path FROM content_item i JOIN content_revision r ON r.id = i.published_revision_id
          WHERE r.message = $1",
    )
    .bind(RESET_MARK)
    .fetch_all(db)
    .await
    .unwrap()
    .into_iter()
    .collect()
}

/// Whatever people did to the demo's pages, every one is back as shipped after `--reset`.
#[tokio::test]
async fn reset_puts_back_every_page_whatever_was_done_to_it() {
    let t = installed().await;
    let today = day("2027-01-04");
    load_on(&t.db, t.id, QUICK, today).await.unwrap();
    let shipped = live_words(&t.db).await;
    assert_eq!(shipped.len(), total());
    let actor = Actor::system(owner(&t.db).await.unwrap());
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM content_item WHERE published_revision_id IS NOT NULL ORDER BY path",
    )
    .fetch_all(&t.db)
    .await
    .unwrap();
    // Each page gets another title, and every other one loses its sections too.
    sites::scope(t.id, async {
        for (n, id) in ids.iter().enumerate() {
            let mut conn = t.db.acquire().await.unwrap();
            let item = items::view(&mut conn, *id).await.unwrap();
            drop(conn);
            let r = item.published_revision.unwrap();
            let mut conn = t.db.acquire().await.unwrap();
            let live = items::revision_by_number(&mut conn, *id, r.number)
                .await
                .unwrap();
            drop(conn);
            let mut values: Map<String, Value> = serde_json::from_value(live.values).unwrap();
            values.insert("title".into(), "Changed".into());
            let sections = if n % 2 == 0 {
                Vec::new()
            } else {
                serde_json::from_value(live.sections).unwrap()
            };
            let input = SaveInput {
                values,
                sections,
                message: "A visitor's change".into(),
                base_revision_id: None,
            };
            items::save_draft(&t.db, &actor, *id, input).await.unwrap();
            items::transition(&t.db, &actor, *id, TransitionInput::action(Action::Publish))
                .await
                .unwrap()
                .1
                .send();
        }
    })
    .await;
    assert!(
        live_words(&t.db)
            .await
            .iter()
            .all(|(_, w)| w["title"] == "Changed")
    );

    let reset = Options {
        reset: true,
        ..QUICK
    };
    let report = load_on(&t.db, t.id, reset, today).await.unwrap();
    assert_eq!(report.put_back, total());
    assert_eq!(live_words(&t.db).await, shipped);
}

/// What visitors see of each page, by address: its values, and its sections without their ids.
async fn live_words(db: &PgPool) -> BTreeMap<String, Value> {
    let rows: Vec<(String, Value, Value)> = sqlx::query_as(
        "SELECT i.path, r.field_values, r.sections FROM content_item i
           JOIN content_revision r ON r.id = i.published_revision_id",
    )
    .fetch_all(db)
    .await
    .unwrap();
    rows.into_iter()
        .map(|(path, mut values, sections)| {
            let sections: Vec<Value> = sections
                .as_array()
                .unwrap()
                .iter()
                .map(|s| serde_json::json!([s["type"], s["values"]]))
                .collect();
            values["sections"] = sections.into();
            (path, values)
        })
        .collect()
}

/// A site as an earlier version of the demo left it: pages at the addresses they had then, one
/// the demo has no longer, another menu, header, footer, listing and form.
async fn make_earlier(t: &Site) {
    let actor = Actor::system(owner(&t.db).await.unwrap());
    for (now, before) in [
        ("/events/reading-circle", "/events/mystery"),
        ("/departments/fire-rescue", "/departments/sheriffs-office"),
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
    sites::scope(t.id, async {
        let title = |t: &str| {
            serde_json::from_value::<Map<String, Value>>(serde_json::json!({ "title": t })).unwrap()
        };
        let publish = async |id: Uuid| {
            items::transition(&t.db, &actor, id, TransitionInput::action(Action::Publish))
                .await
                .unwrap()
                .1
                .send();
        };
        items::save_draft(
            &t.db,
            &actor,
            library,
            SaveInput {
                values: title("The library, as it was"),
                sections: Vec::new(),
                message: String::new(),
                base_revision_id: None,
            },
        )
        .await
        .unwrap();
        publish(library).await;
        // The meeting had an event's page too.
        let event = items::create(
            &t.db,
            &actor,
            CreateInput {
                type_name: "page".into(),
                values: title("Select Board meeting"),
                sections: Some(Vec::new()),
                path: Some("/events/select-board".into()),
                message: MARK.into(),
            },
        )
        .await
        .unwrap();
        publish(event.id).await;

        let mut conn = t.db.acquire().await.unwrap();
        let conn = &mut *conn;
        let menu = |name: &str| frame::BlockInput {
            kind: "menu".into(),
            menu: Some(name.into()),
            ..Default::default()
        };
        let text = frame::BlockInput {
            kind: "text".into(),
            body: "<p>Cabot Cove is a fictional town. This is a demonstration of Baseline.</p><p>An earlier line.</p>".into(),
            ..Default::default()
        };
        let blocks = BTreeMap::from([
            ("header".to_owned(), vec![menu("main")]),
            ("footer".to_owned(), vec![menu("footer"), text]),
        ]);
        frame::replace(conn, t.id, &actor, "default", &blocks)
            .await
            .unwrap()
            .send();
        let links = menus::get(conn, t.id, "main").await.unwrap();
        let first = &menus::links(conn, links.id).await.unwrap()[0].link;
        let input = menus::LinkInput {
            label: "Community".into(),
            url: Some("/community".into()),
            ..Default::default()
        };
        menus::update_link(conn, t.id, &actor, first.id, input)
            .await
            .unwrap()
            .send();
        let mut listing = listings::get(conn, t.id, "departments").await.unwrap();
        listing.fields = vec!["title".into()];
        listings::save(conn, t.id, &actor, listing, true)
            .await
            .unwrap()
            .1
            .send();
        let mut form = forms::get(conn, t.id, "contact_town").await.unwrap().form();
        form.submit_label = "Go".into();
        forms::save(conn, t.id, &actor, form, true)
            .await
            .unwrap()
            .1
            .send();
    })
    .await;
}

#[tokio::test]
async fn reset_brings_a_site_loaded_by_an_earlier_version_up_to_date() {
    let t = installed().await;
    load(&t.db, t.id, QUICK).await.unwrap();
    make_earlier(&t).await;
    for (path, words) in [
        ("/", "<p>An earlier line.</p>"),
        ("/", "<a href=\"/community\">Community</a>"),
        ("/events/mystery", "Evening reading circle"),
        ("/events/select-board", "Select Board meeting"),
    ] {
        let (s, html, _) = send(&t.router, "GET", path, None, "").await;
        assert_eq!(s, StatusCode::OK, "{path}");
        assert!(html.contains(words), "{words}: {html}");
    }

    // Loading again moves the pages to where they are now, and leaves the rest alone.
    let plain = load(&t.db, t.id, QUICK).await.unwrap();
    assert_eq!(plain.made, BTreeMap::from([("pages moved", 2)]));
    assert_eq!(plain.put_back, 0);
    assert_eq!(plain.kept["pages"], total());
    for note in ["the main menu is not", "the header and footer are not"] {
        assert!(
            plain.notes.iter().any(|n| n.starts_with(note)),
            "{:?}",
            plain.notes
        );
    }
    let (_, home, _) = send(&t.router, "GET", "/", None, "").await;
    assert!(home.contains("<p>An earlier line.</p>"));
    let (_, library, _) = send(&t.router, "GET", "/library", None, "").await;
    assert!(library.contains("<h1>The library, as it was</h1>"));

    // Reset: what differs is put back, and the page the demo has no longer is gone.
    let reset = Options {
        reset: true,
        ..QUICK
    };
    let report = load(&t.db, t.id, reset).await.unwrap();
    assert_eq!(report.put_back, 1);
    assert_eq!(
        report.made,
        BTreeMap::from([
            ("forms put back", 1),
            ("listings put back", 1),
            ("menu links put back", 4),
            ("page frames put back", 1),
            ("pages retired", 1),
        ])
    );
    assert!(report.problems.is_empty(), "{}", report.problems.join("\n"));
    let (_, home, _) = send(&t.router, "GET", "/", None, "").await;
    assert!(!home.contains("An earlier line."), "{home}");
    assert!(home.contains("Fictional town · Baseline demo"));
    let (_, library, _) = send(&t.router, "GET", "/library", None, "").await;
    assert!(library.contains("<h1>Public library</h1>"), "{library}");
    // The addresses the pages had send visitors on; every page and link still answers.
    for (before, now) in [
        ("/events/mystery", "/events/reading-circle"),
        ("/departments/sheriffs-office", "/departments/fire-rescue"),
        ("/events/select-board", "/meetings/select-board"),
    ] {
        let res = t
            .router
            .clone()
            .oneshot(Request::get(before).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::MOVED_PERMANENTLY, "{before}");
        assert_eq!(res.headers()[header::LOCATION], now);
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
    assert_eq!(report.kept["pages"], total(), "moved, not made again");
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
    assert_eq!(first.made["pages"], total());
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
    assert_eq!(report.made["pages"], total());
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
