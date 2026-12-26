//! Calendar files, against a real Postgres and read back by a parser: what each address answers,
//! that nothing of a draft is in one, and what draws it again.
use crate::listings::calendar::NOW;
use crate::listings::calendar_tests::{App, Res, town};
use axum::http::StatusCode;
use icalendar::parser::{Component, read_calendar, unfold};
use serde_json::{Value, json};

/// The events of a file, each as `NAME[;PARAMS]` → value, after checking the file's form.
fn events(body: &str) -> Vec<Vec<(String, String)>> {
    assert!(
        body.starts_with("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n")
            && body.ends_with("END:VCALENDAR\r\n")
    );
    assert_eq!(
        body.matches('\n').count(),
        body.matches("\r\n").count(),
        "every line ends in CRLF"
    );
    assert!(
        body.split("\r\n").all(|l| l.len() <= 75),
        "no line is over 75 octets:\n{body}"
    );
    let whole = unfold(body);
    let cal = read_calendar(&whole).unwrap_or_else(|e| panic!("{e}\n{body}"));
    assert!(!cal.components.is_empty(), "a calendar holds something");
    cal.components
        .iter()
        .filter(|c| c.name == "VEVENT")
        .map(|c: &Component<'_>| {
            c.properties
                .iter()
                .map(|p| {
                    let params: String = p
                        .params
                        .iter()
                        .map(|x| {
                            format!(";{}={}", x.key, x.val.as_ref().map_or("", |v| v.as_ref()))
                        })
                        .collect();
                    (format!("{}{params}", p.name), p.val.to_string())
                })
                .collect()
        })
        .collect()
}

fn of<'a>(e: &'a [(String, String)], name: &str) -> &'a str {
    e.iter().find(|(n, _)| n == name).map_or("", |(_, v)| v)
}

impl App {
    /// A calendar file's events.
    async fn file(&self, path: &str) -> Vec<Vec<(String, String)>> {
        let r = self.page(path).await;
        assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.body);
        assert_eq!(r.headers["content-type"], "text/calendar; charset=utf-8");
        events(&r.body)
    }

    async fn file_at(&self, now: &str, path: &str) -> Vec<Vec<(String, String)>> {
        let r: Res = NOW.scope(now.parse().unwrap(), self.page(path)).await;
        assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.body);
        events(&r.body)
    }

    async fn missing(&self, path: &str) {
        let r = self.page(path).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{path}: {}", r.body);
    }

    async fn kept(&self, path: &str) -> bool {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM calendar_file WHERE path = $1)")
            .bind(path)
            .fetch_one(&self.db)
            .await
            .unwrap()
    }
}

fn titles(events: &[Vec<(String, String)>]) -> Vec<&str> {
    events.iter().map(|e| of(e, "SUMMARY")).collect()
}

const JAN_4: &str = "2027-01-04T17:00:00Z";

#[tokio::test]
async fn an_items_file_says_when_and_where() {
    let a = town().await;
    a.publish(
        "meeting",
        "/meetings/board",
        json!({"title": "Select Board; budget, part 2", "meeting_date": "2027-01-11",
               "time": "6:30–8:00 pm Eastern", "place": "Town Hall, 12 Harbor Street",
               "summary": "<p>Bring questions.</p><p>All are welcome\\here.</p>"}),
        json!([]),
    )
    .await;
    let e = a.file("/meetings/board.ics").await;
    assert_eq!(e.len(), 1);
    let e = &e[0];
    // Winter: five hours behind UTC.
    assert_eq!(of(e, "DTSTART"), "20270111T233000Z");
    assert_eq!(of(e, "DTEND"), "20270112T010000Z");
    assert_eq!(of(e, "SUMMARY"), "Select Board; budget, part 2");
    assert_eq!(of(e, "LOCATION"), "Town Hall, 12 Harbor Street");
    assert_eq!(
        of(e, "DESCRIPTION"),
        "Bring questions.\nAll are welcome\\here."
    );
    assert_eq!(of(e, "URL"), "https://town.example/meetings/board");
    assert!(of(e, "UID").ends_with("@baseline") && of(e, "DTSTAMP").ends_with('Z'));

    // Over the changes of the clocks: 6 p.m. is 11 p.m. UTC in winter and 10 p.m. in summer.
    for (n, (date, utc)) in [
        ("2027-03-13", "20270313T230000Z"),
        ("2027-03-14", "20270314T220000Z"),
        ("2027-11-06", "20271106T220000Z"),
        ("2027-11-07", "20271107T230000Z"),
    ]
    .into_iter()
    .enumerate()
    {
        a.meeting(&format!("Clock {n}"), date, "6 p.m.").await;
        let e = a.file(&format!("/meetings/clock-{n}.ics")).await;
        assert_eq!(of(&e[0], "DTSTART"), utc, "{date}");
        assert_eq!(of(&e[0], "DTEND"), "", "no end is said, and none made up");
    }

    // No time, or one that cannot be read: the whole day, with the words kept.
    a.meeting("Budget day", "2027-01-12", "").await;
    a.meeting("Workshop", "2027-01-12", "After the regular meeting")
        .await;
    for (path, words) in [
        ("/meetings/budget-day.ics", ""),
        ("/meetings/workshop.ics", "After the regular meeting"),
    ] {
        let e = a.file(path).await;
        assert_eq!(of(&e[0], "DTSTART;VALUE=DATE"), "20270112", "{path}");
        assert_eq!(of(&e[0], "DTEND;VALUE=DATE"), "20270113");
        assert_eq!(
            (of(&e[0], "DTSTART"), of(&e[0], "DESCRIPTION")),
            ("", words)
        );
    }
}

#[tokio::test]
async fn only_a_live_item_with_a_date_has_a_file() {
    let a = town().await;
    a.draft(
        "meeting",
        "/meetings/draft",
        json!({"title": "Draft", "meeting_date": "2027-01-11"}),
        json!([]),
    )
    .await;
    a.publish(
        "meeting",
        "/meetings/undated",
        json!({"title": "Undated"}),
        json!([]),
    )
    .await;
    a.publish("page", "/about", json!({"title": "About"}), json!([]))
        .await;
    a.publish(
        "page",
        "/list",
        json!({"title": "List"}),
        json!([{"type": "listing", "values": {"listing": "meetings"}}]),
    )
    .await;
    let id = a.meeting("Select Board", "2027-01-11", "6 p.m.").await;
    for path in [
        "/meetings/draft.ics",
        "/meetings/undated.ics",
        "/about.ics",
        "/list.ics",
        "/list/calendar.ics",
        "/about/calendar.ics",
        "/calendar.ics",
        "/nothing.ics",
        "/.ics",
        "/meetings/select-board/calendar.ics",
        "/es/meetings/select-board.ics",
    ] {
        a.missing(path).await;
        assert!(!a.kept(path).await);
    }
    // A 404 in the site's own frame, as for any address.
    assert!(a.page("/about.ics").await.body.contains("type-not-found"));

    // A draft over it changes nothing; publishing it does, and so does taking it off the site.
    let was = a.file("/meetings/select-board.ics").await;
    assert!(a.kept("/meetings/select-board.ics").await);
    a.save(
        &id,
        json!({"title": "Secret name", "meeting_date": "2027-02-02", "time": "7 p.m."}),
    )
    .await;
    assert_eq!(a.file("/meetings/select-board.ics").await, was);
    sqlx::query("DELETE FROM calendar_file")
        .execute(&a.db)
        .await
        .unwrap();
    assert_eq!(
        a.file("/meetings/select-board.ics").await,
        was,
        "drawn again: the published revision still"
    );
    a.act(&id, "publish").await;
    assert!(
        !a.kept("/meetings/select-board.ics").await,
        "dropped with its page"
    );
    let now = a.file("/meetings/select-board.ics").await;
    assert_eq!(
        (of(&now[0], "SUMMARY"), of(&now[0], "DTSTART")),
        ("Secret name", "20270203T000000Z")
    );
    assert_eq!(of(&now[0], "UID"), of(&was[0], "UID"), "the same event");
    assert!(of(&now[0], "DTSTAMP") >= of(&was[0], "DTSTAMP"));
    a.act(&id, "unpublish").await;
    a.missing("/meetings/select-board.ics").await;
    a.act(&id, "publish").await;
    a.file("/meetings/select-board.ics").await;
    a.ok("POST", &format!("/api/v1/content/{id}/trash"), Value::Null)
        .await;
    a.missing("/meetings/select-board.ics").await;
}

#[tokio::test]
async fn a_feed_is_the_pages_calendar_and_stays_up_to_date() {
    let a = town().await;
    let board = a.meeting("Select Board", "2027-01-11", "6 p.m.").await;
    a.meeting("Harbor Committee", "2027-01-11", "5 p.m.").await;
    a.meeting("Long ago", "2024-12-31", "").await;
    a.meeting("Two years back", "2025-01-01", "").await;
    a.meeting("Two years on", "2029-01-31", "").await;
    a.meeting("Far off", "2029-02-01", "").await;
    a.draft(
        "meeting",
        "/meetings/draft",
        json!({"title": "Draft", "meeting_date": "2027-01-11"}),
        json!([]),
    )
    .await;
    a.calendar("/meetings", "meetings").await;
    let html = a.page_at(JAN_4, "/meetings").await.body;
    assert!(
        html.contains("href=\"webcal://town.example/meetings/calendar.ics\"")
            && html.contains("href=\"https://town.example/meetings/calendar.ics\"")
    );

    let feed = a.file_at(JAN_4, "/meetings/calendar.ics").await;
    assert_eq!(
        titles(&feed),
        [
            "Two years back",
            "Harbor Committee",
            "Select Board",
            "Two years on"
        ]
    );
    let r = a.page_at(JAN_4, "/meetings/calendar.ics").await;
    assert!(
        r.body.contains("X-WR-CALNAME:Meetings calendar | "),
        "{}",
        r.body
    );
    let own = a.file("/meetings/select-board.ics").await;
    assert_eq!(own[0], feed[2], "the same event as in its own file");

    // Kept, sent like the page, and not sent again to who has it.
    assert!(a.kept("/meetings/calendar.ics").await);
    let page = a.page_at(JAN_4, "/meetings").await;
    assert_eq!(r.headers["cache-control"], page.headers["cache-control"]);
    let etag = r.headers["etag"].to_str().unwrap().to_owned();
    let again = NOW
        .scope(
            JAN_4.parse().unwrap(),
            a.page_with(&[("if-none-match", &etag)], "/meetings/calendar.ics"),
        )
        .await;
    assert_eq!(again.status, StatusCode::NOT_MODIFIED);

    // Any change to an item is in it at once, and the edge is told of the file's address.
    a.save(
        &board,
        json!({"title": "Select Board", "meeting_date": "2027-01-12"}),
    )
    .await;
    assert!(a.kept("/meetings/calendar.ics").await);
    a.act(&board, "publish").await;
    assert!(!a.kept("/meetings/calendar.ics").await);
    a.file_at(JAN_4, "/meetings/calendar.ics").await;
    let mut c = a.db.acquire().await.unwrap();
    let purge = super::render::invalidate(&mut c, None, &["listing:meeting".to_owned()])
        .await
        .unwrap();
    assert!(purge.0.iter().any(|t| t.path == "/meetings/calendar.ics"));
    drop(c);

    // A month later it reaches a month further, with no job run.
    a.file_at("2027-02-01T04:00:00Z", "/meetings/calendar.ics")
        .await;
    let feed = a
        .file_at("2027-02-01T05:00:00Z", "/meetings/calendar.ics")
        .await;
    assert_eq!(
        titles(&feed),
        [
            "Harbor Committee",
            "Select Board",
            "Two years on",
            "Far off"
        ]
    );

    // The listing's rules hold, and an empty feed is still a calendar.
    a.ok("PUT", "/api/v1/listings/meetings", json!({"label": "Meetings", "content_type": "meeting",
        "filters": {"rules": [{"kind": "published_before", "date": "2020-01-01"}]}, "fields": ["title"]})).await;
    assert!(a.file_at(JAN_4, "/meetings/calendar.ics").await.is_empty());
}

#[tokio::test]
async fn each_calendar_on_a_page_has_a_feed_of_its_own() {
    let a = town().await;
    a.ok(
        "POST",
        "/api/v1/content-types",
        json!({
        "machine_name": "event", "label": "Event", "url_pattern": "/events/{title}",
        "fields": [{"name": "title", "label": "Title", "kind": "text", "required": true},
                   {"name": "event_date", "label": "Date", "kind": "date"}]}),
    )
    .await;
    a.ok(
        "POST",
        "/api/v1/listings",
        json!({"label": "Town events", "content_type": "event", "fields": ["title"]}),
    )
    .await;
    a.meeting("Select Board", "2027-01-11", "6 p.m.").await;
    a.publish(
        "event",
        "/events/fair",
        json!({"title": "Winter fair", "event_date": "2027-01-16"}),
        json!([]),
    )
    .await;
    let calendar = |name: &str| json!({"type": "listing", "values": {"heading": name, "listing": name, "display": "calendar"}});
    a.publish(
        "page",
        "/",
        json!({"title": "Home"}),
        json!([calendar("meetings"), calendar("town_events")]),
    )
    .await;
    let html = a.page_at(JAN_4, "/").await.body;
    for href in [
        "https://town.example/calendar.ics",
        "https://town.example/calendar-town-events.ics",
    ] {
        assert!(html.contains(&format!("href=\"{href}\"")), "{html}");
    }
    assert_eq!(
        titles(&a.file_at(JAN_4, "/calendar.ics").await),
        ["Select Board"]
    );
    assert_eq!(
        titles(&a.file_at(JAN_4, "/calendar-town-events.ics").await),
        ["Winter fair"]
    );
    assert_eq!(
        titles(&a.file_at(JAN_4, "/calendar-meetings.ics").await),
        ["Select Board"]
    );
    a.missing("/calendar-nothing.ics").await;
    a.missing("/calendars.ics").await;
}

/// "Add to calendar" on the item's own page, for a type that keeps a time.
#[tokio::test]
async fn a_meetings_page_links_to_its_file_and_a_notices_does_not() {
    let a = town().await;
    a.meeting("Select Board", "2027-01-11", "6 p.m.").await;
    let html = a.page("/meetings/select-board").await.body;
    let details = html.split("<section class=\"details\"").nth(1).unwrap();
    let details = details.split("</section>").next().unwrap();
    assert!(details.contains("<a class=\"cal-add\" href=\"/meetings/select-board.ics\">Add to calendar<span class=\"sr-only\">: Select Board, January 11</span></a>"), "{html}");
    a.ok(
        "POST",
        "/api/v1/content-types",
        json!({
        "machine_name": "notice", "label": "Notice", "url_pattern": "/notices/{title}",
        "fields": [{"name": "title", "label": "Title", "kind": "text", "required": true},
                   {"name": "posted", "label": "Posted", "kind": "date"}]}),
    )
    .await;
    a.publish(
        "notice",
        "/notices/a",
        json!({"title": "Moorings", "posted": "2027-01-02"}),
        json!([]),
    )
    .await;
    let html = a.page("/notices/a").await.body;
    assert!(
        html.contains("<section class=\"details\"") && !html.contains("cal-add"),
        "{html}"
    );
    // It has a file all the same.
    assert_eq!(
        of(&a.file("/notices/a.ics").await[0], "DTSTART;VALUE=DATE"),
        "20270102"
    );
    // A meeting with no date yet has nothing to add.
    a.publish(
        "meeting",
        "/meetings/tba",
        json!({"title": "To be set", "time": "6 p.m."}),
        json!([]),
    )
    .await;
    assert!(!a.page("/meetings/tba").await.body.contains("cal-add"));
}

/// The same link where a Details section has the list, in its place and once.
#[tokio::test]
async fn it_is_in_the_details_wherever_the_page_has_them() {
    let a = town().await;
    a.publish(
        "meeting",
        "/meetings/board",
        json!({"title": "Select Board", "meeting_date": "2027-01-11", "time": "6 p.m."}),
        json!([{"type": "details", "values": {"heading": "Attend the meeting"}},
               {"type": "text", "values": {"body": "<p>Bring questions.</p>"}}]),
    )
    .await;
    let html = a.page("/meetings/board").await.body;
    assert_eq!(html.matches("class=\"cal-add\"").count(), 1, "{html}");
    let details = html.split(">Attend the meeting</h2>").nth(1).unwrap();
    let details = details.split("</section>").next().unwrap();
    assert!(
        details.contains("</dl>\n<p><a class=\"cal-add\" href=\"/meetings/board.ics\">Add to calendar<span class=\"sr-only\">: Select Board, January 11</span></a></p>\n"),
        "{html}"
    );
    assert!(!details.contains("Bring questions"));
}

/// A translated page has a file in its language; without a translation, the original's.
#[tokio::test]
async fn a_translated_page_has_its_own_file() {
    let a = town().await;
    let r = a
        .call(
            "POST",
            "/api/v1/languages",
            json!({"code": "es", "live": true}),
        )
        .await;
    assert!(r.status.is_success(), "{}", r.body);
    let id = a.meeting("Select Board", "2027-01-11", "6 p.m.").await;
    let r = a.page("/es/meetings/select-board.ics").await;
    assert_eq!(
        (r.status, r.headers["location"].to_str().unwrap()),
        (StatusCode::FOUND, "/meetings/select-board.ics")
    );
    a.ok(
        "PUT",
        &format!("/api/v1/content/{id}/translations/es"),
        json!({"values": {"title": "Junta Municipal"}, "sections": {}}),
    )
    .await;
    a.missing("/es/nada.ics").await;
    assert_eq!(
        a.page("/es/meetings/select-board.ics").await.status,
        StatusCode::FOUND,
        "a draft translation is not one"
    );
    a.ok(
        "POST",
        &format!("/api/v1/content/{id}/translations/es/transitions"),
        json!({"action": "publish"}),
    )
    .await;
    let e = a.file("/es/meetings/select-board.ics").await;
    assert_eq!(
        (of(&e[0], "SUMMARY"), of(&e[0], "URL")),
        (
            "Junta Municipal",
            "https://town.example/es/meetings/select-board"
        )
    );
    assert_eq!(
        of(&e[0], "UID"),
        of(&a.file("/meetings/select-board.ics").await[0], "UID")
    );
    let html = a.page("/es/meetings/select-board").await.body;
    assert!(html.contains("href=\"/es/meetings/select-board.ics\">Añadir al calendario<span class=\"sr-only\">: Junta Municipal, 11 de enero</span>"), "{html}");
}

/// Somebody subscribed to a calendar keeps it when its page moves.
#[tokio::test]
async fn an_old_address_leads_to_the_new_one() {
    let a = town().await;
    let board = a.meeting("Select Board", "2027-01-11", "6 p.m.").await;
    let page = a.calendar("/calendar", "meetings").await;
    for (id, to) in [(&board, "/meetings/board"), (&page, "/town/meetings")] {
        a.ok(
            "PUT",
            &format!("/api/v1/content/{id}/path"),
            json!({"path": to}),
        )
        .await;
    }
    for (from, to) in [
        ("/meetings/select-board.ics", "/meetings/board.ics"),
        ("/calendar/calendar.ics", "/town/meetings/calendar.ics"),
        (
            "/calendar/calendar-meetings.ics",
            "/town/meetings/calendar-meetings.ics",
        ),
    ] {
        let r = a.page(from).await;
        assert!(r.status.is_redirection(), "{from}: {}", r.status);
        assert_eq!(r.headers["location"], to);
        a.file_at(JAN_4, to).await;
    }
}

#[tokio::test]
async fn a_time_and_words_with_characters_nobody_sees() {
    let a = town().await;
    a.publish(
        "meeting",
        "/meetings/fair",
        json!({"title": "Har\u{ad}bor\u{a0}fair", "meeting_date": "2027-01-11",
               "time": "9\u{a0}a.m.–\u{2060}1\u{a0}p.m.", "place": "Town\u{a0}Hall\u{200b}",
               "summary": "<p>Boats from 9\u{a0}a.m.–\u{2060}1\u{a0}p.m.</p>"}),
        json!([]),
    )
    .await;
    let e = &a.file("/meetings/fair.ics").await[0];
    assert_eq!(of(e, "DTSTART"), "20270111T140000Z");
    assert_eq!(of(e, "DTEND"), "20270111T180000Z");
    assert_eq!(of(e, "SUMMARY"), "Harbor fair");
    assert_eq!(of(e, "LOCATION"), "Town Hall");
    assert_eq!(of(e, "DESCRIPTION"), "Boats from 9 a.m.–1 p.m.");
}

/// A start of the server empties the kept files: a release that does not know them may have
/// run in between, and have unpublished what one shows.
#[tokio::test]
async fn no_file_is_kept_over_a_start() {
    let a = town().await;
    a.meeting("Select Board", "2027-01-11", "6 p.m.").await;
    a.calendar("/calendar", "meetings").await;
    for path in ["/meetings/select-board.ics", "/calendar/calendar.ics"] {
        assert_eq!(a.file_at(JAN_4, path).await.len(), 1);
        assert!(a.kept(path).await);
    }
    // As a release without calendar files unpublishes: the item, and nothing about a file.
    sqlx::query("UPDATE content_item SET published_revision_id = NULL, status = 'draft' WHERE type = 'meeting'")
        .execute(&a.db)
        .await
        .unwrap();
    crate::theme::forget_stale_pages(&a.db).await.unwrap();
    a.missing("/meetings/select-board.ics").await;
    assert!(!a.kept("/calendar/calendar.ics").await);
}
