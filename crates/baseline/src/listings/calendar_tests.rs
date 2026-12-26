//! Listings as calendars, against a real Postgres: which items are on which day, that nothing of
//! a draft is, what redraws the page, and the turn of a day and of a month.
use super::calendar::NOW;
use crate::AppState;
use crate::content::seed;
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

pub(crate) struct App {
    router: Router,
    pub(crate) db: PgPool,
    editor: Uuid,
}

pub(crate) struct Res {
    pub(crate) status: StatusCode,
    pub(crate) headers: HeaderMap,
    pub(crate) body: String,
}

/// A town in New York's time zone with a `meeting` type (date, time and place), a listing of
/// them and a page that shows it as a calendar.
pub(crate) async fn town() -> App {
    let db = crate::db::test_database().await;
    seed::ensure_site(&db).await.unwrap();
    sqlx::query("UPDATE site SET time_zone = 'America/New_York', origin = 'https://town.example'")
        .execute(&db)
        .await
        .unwrap();
    let state = AppState {
        db: db.clone(),
        config: std::sync::Arc::new(crate::Config {
            bind: "127.0.0.1:0".into(),
            database_url: String::new(),
            origin: "http://localhost".into(),
            allow_unsigned_extensions: false,
        }),
        auth: crate::auth::AuthState::for_tests("http://localhost"),
    };
    let a = App {
        router: crate::routes::router(state),
        db,
        editor: Uuid::now_v7(),
    };
    a.ok(
        "POST",
        "/api/v1/content-types",
        json!({
        "machine_name": "meeting", "label": "Meeting", "url_pattern": "/meetings/{title}",
        "fields": [
            {"name": "title", "label": "Title", "kind": "text", "required": true, "max_length": 80},
            {"name": "summary", "label": "Summary", "kind": "formatted_text"},
            {"name": "meeting_date", "label": "Meeting date", "kind": "date"},
            {"name": "time", "label": "Time", "kind": "text"},
            {"name": "place", "label": "Place", "kind": "text"}]}),
    )
    .await;
    a.ok(
        "POST",
        "/api/v1/listings",
        json!({"label": "Meetings", "content_type": "meeting", "fields": ["title", "f:meeting_date"]}),
    )
    .await;
    a
}

impl App {
    async fn send(&self, req: Request<Body>) -> Res {
        let res = self.router.clone().oneshot(req).await.unwrap();
        let (status, headers) = (res.status(), res.headers().clone());
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        Res {
            status,
            headers,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    pub(crate) async fn call(&self, method: &str, uri: &str, body: Value) -> Res {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(
                crate::content::actor::PRINCIPAL_HEADER,
                self.editor.to_string(),
            )
            .header("content-type", "application/json")
            .body(if body.is_null() {
                Body::empty()
            } else {
                Body::from(body.to_string())
            })
            .unwrap();
        self.send(req).await
    }

    pub(crate) async fn ok(&self, method: &str, uri: &str, body: Value) -> Value {
        let r = self.call(method, uri, body).await;
        assert!(
            r.status.is_success(),
            "{method} {uri}: {} {}",
            r.status,
            r.body
        );
        serde_json::from_str(&r.body).unwrap_or(Value::Null)
    }

    /// An admin screen.
    pub(crate) async fn screen(&self, uri: &str) -> String {
        let r = self.call("GET", uri, Value::Null).await;
        assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.body);
        r.body
    }

    /// A public page, as a visitor.
    pub(crate) async fn page(&self, path: &str) -> Res {
        self.send(Request::get(path).body(Body::empty()).unwrap())
            .await
    }

    /// [`Self::page`], with these headers.
    pub(crate) async fn page_with(&self, headers: &[(&str, &str)], path: &str) -> Res {
        let mut req = Request::get(path);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        self.send(req.body(Body::empty()).unwrap()).await
    }

    /// A public page when it is `now`.
    pub(crate) async fn page_at(&self, now: &str, path: &str) -> Res {
        let now: DateTime<Utc> = now.parse().unwrap();
        NOW.scope(now, self.page(path)).await
    }

    pub(crate) async fn draft(
        &self,
        ty: &str,
        path: &str,
        values: Value,
        sections: Value,
    ) -> String {
        self.ok(
            "POST",
            "/api/v1/content",
            json!({"type": ty, "path": path, "values": values, "sections": sections}),
        )
        .await["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    pub(crate) async fn act(&self, id: &str, action: &str) {
        self.ok(
            "POST",
            &format!("/api/v1/content/{id}/transitions"),
            json!({"action": action}),
        )
        .await;
    }

    pub(crate) async fn publish(
        &self,
        ty: &str,
        path: &str,
        values: Value,
        sections: Value,
    ) -> String {
        let id = self.draft(ty, path, values, sections).await;
        self.act(&id, "publish").await;
        id
    }

    pub(crate) async fn meeting(&self, title: &str, date: &str, time: &str) -> String {
        let path = format!("/meetings/{}", crate::content::path::slug(title));
        self.publish(
            "meeting",
            &path,
            json!({"title": title, "meeting_date": date, "time": time, "place": "Town Hall"}),
            json!([]),
        )
        .await
    }

    /// A page that shows `listing` as a calendar.
    pub(crate) async fn calendar(&self, path: &str, listing: &str) -> String {
        self.publish(
            "page",
            path,
            json!({"title": "Meetings calendar"}),
            json!([{"type": "listing", "values": {"listing": listing, "display": "calendar"}}]),
        )
        .await
    }

    /// Saves a draft over an item's latest revision.
    pub(crate) async fn save(&self, id: &str, values: Value) {
        let item = self
            .ok("GET", &format!("/api/v1/content/{id}"), Value::Null)
            .await;
        self.ok(
            "PUT",
            &format!("/api/v1/content/{id}/draft"),
            json!({"values": values, "sections": item["latest_revision"]["sections"],
                   "base_revision_id": item["latest_revision"]["id"]}),
        )
        .await;
    }

    pub(crate) async fn stored(&self, path: &str) -> bool {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM rendered_page WHERE path = $1)")
            .bind(path)
            .fetch_one(&self.db)
            .await
            .unwrap()
    }
}

/// What the grid has on a day: the titles in its cell.
fn on(html: &str, day: &str) -> Vec<String> {
    let table = html.split("<table class=\"cal\">").nth(1).unwrap_or("");
    let cell = table
        .split(&format!("<time datetime=\"{day}\">"))
        .nth(1)
        .and_then(|c| c.split("</td>").next())
        .unwrap_or("");
    cell.split("<li><a href=\"")
        .skip(1)
        .filter_map(|l| Some(l.split_once('>')?.1.split_once('<')?.0.to_owned()))
        .collect()
}

const JAN_4: &str = "2027-01-04T17:00:00Z";

#[tokio::test]
async fn a_month_shows_its_live_items_on_their_days() {
    let a = town().await;
    for (title, date, time) in [
        ("Select Board", "2027-01-11", "6 p.m."),
        ("Harbor Committee", "2027-01-11", "5:30 p.m."),
        ("Site walk", "2027-01-11", "9 a.m."),
        ("Zoning lunch", "2027-01-11", "After the site walk"),
        ("Budget day", "2027-01-11", ""),
        ("Planning Board", "2027-02-01", "6:30 p.m."),
        ("Old meeting", "2026-12-31", "6 p.m."),
    ] {
        a.meeting(title, date, time).await;
    }
    // Never live: a draft. Not any more: one in the trash, one taken off the site.
    a.draft(
        "meeting",
        "/meetings/secret",
        json!({"title": "Secret session", "meeting_date": "2027-01-12"}),
        json!([]),
    )
    .await;
    let gone = a.meeting("Cancelled meeting", "2027-01-13", "").await;
    a.ok(
        "POST",
        &format!("/api/v1/content/{gone}/trash"),
        Value::Null,
    )
    .await;
    let off = a.meeting("Withdrawn meeting", "2027-01-14", "").await;
    a.act(&off, "unpublish").await;
    // Live, with a newer draft over it: the draft's day, name, time and place are nobody's yet.
    let moved = a.meeting("School Committee", "2027-01-13", "6 p.m.").await;
    a.save(
        &moved,
        json!({"title": "School Committee (moved)", "meeting_date": "2027-01-20",
               "time": "7 p.m.", "place": "Secret place"}),
    )
    .await;
    // No date: on no day.
    a.publish(
        "meeting",
        "/meetings/undated",
        json!({"title": "Undated"}),
        json!([]),
    )
    .await;
    a.calendar("/calendar", "meetings").await;

    let r = a.page_at(JAN_4, "/calendar").await;
    assert_eq!(r.status, StatusCode::OK);
    // By time; the ones with no time to read first, by title.
    assert_eq!(
        on(&r.body, "2027-01-11"),
        [
            "Budget day",
            "Zoning lunch",
            "Site walk",
            "Harbor Committee",
            "Select Board"
        ]
    );
    assert_eq!(on(&r.body, "2027-01-13"), ["School Committee"]);
    for secret in [
        "Secret",
        "Cancelled",
        "Withdrawn",
        "(moved)",
        "7\u{a0}p.m.",
        "Undated",
        "Planning",
        "Old meeting",
    ] {
        assert!(!r.body.contains(secret), "{secret}\n{}", r.body);
    }
    assert!(on(&r.body, "2027-01-20").is_empty());
    assert!(
        r.body
            .contains("<span class=\"cal-time\">After the site walk</span>"),
        "as written"
    );
    assert!(
        r.body
            .contains("<section class=\"listing listing-meeting listing-calendar\"")
    );
    assert!(
        r.body.contains(
            "<td class=\"cal-today\" aria-current=\"date\"><time datetime=\"2027-01-04\">"
        )
    );
    assert!(
        r.body
            .contains("href=\"https://town.example/calendar/calendar.ics\""),
        "{}",
        r.body
    );

    // Another month: its own address for search engines, its items, never stored.
    let feb = a.page_at(JAN_4, "/calendar?month=2027-02").await;
    assert_eq!(on(&feb.body, "2027-02-01"), ["Planning Board"]);
    assert!(
        feb.body.contains(
            "<link rel=\"canonical\" href=\"https://town.example/calendar?month=2027-02\">"
        )
    );
    assert!(!feb.body.contains("noindex") && !feb.body.contains("cal-today"));
    assert!(a.stored("/calendar").await && !a.stored("/calendar?month=2027-02").await);
    // This month by name is the page itself.
    let jan = a.page_at(JAN_4, "/calendar?month=2027-01").await;
    assert!(
        jan.body
            .contains("<link rel=\"canonical\" href=\"https://town.example/calendar\">")
    );
    // Out of reach: it answers, leads back, and is not for search engines.
    let far = a.page_at(JAN_4, "/calendar?month=2031-05").await;
    assert_eq!(far.status, StatusCode::OK);
    assert!(
        far.body
            .contains("<meta name=\"robots\" content=\"noindex\">")
    );
    assert!(far.body.contains("?month=2031-04") && !far.body.contains("?month=2031-06"));
    // Not a month: the page as it is.
    let odd = a.page_at(JAN_4, "/calendar?month=soon").await;
    assert!(odd.body.contains(">January 2027</h2>"));
    // A page with no calendar has one address, whatever is asked.
    a.publish("page", "/plain", json!({"title": "Plain"}), json!([]))
        .await;
    let plain = a.page_at(JAN_4, "/plain?month=2031-05").await;
    assert!(
        plain.body.contains("href=\"https://town.example/plain\">")
            && !plain.body.contains("noindex")
    );
}

#[tokio::test]
async fn the_page_turns_over_at_midnight_and_at_the_end_of_the_month() {
    let a = town().await;
    a.meeting("New Year", "2027-01-01", "noon").await;
    a.meeting("Last of January", "2027-01-31", "").await;
    a.meeting("First of February", "2027-02-01", "").await;
    a.calendar("/calendar", "meetings").await;
    sqlx::query("DELETE FROM rendered_page")
        .execute(&a.db)
        .await
        .unwrap();
    let shows = |body: &str| {
        (
            body.split("<h2")
                .nth(1)
                .and_then(|h| h.split_once('>'))
                .unwrap()
                .1
                .split('<')
                .next()
                .unwrap()
                .to_owned(),
            body.split("cal-today\" aria-current=\"date\"><time datetime=\"")
                .nth(1)
                .unwrap_or("")[..10]
                .to_owned(),
        )
    };
    let want = |m: &str, d: &str| (m.to_owned(), d.to_owned());
    // Midnight in New York is 5 a.m. UTC in winter: at 11:59 p.m. it is still the 30th there.
    assert_eq!(
        shows(&a.page_at("2027-01-31T04:59:00Z", "/calendar").await.body),
        want("January 2027", "2027-01-30")
    );
    assert!(a.stored("/calendar").await);
    // The stored page is right for a minute more, and a cache may not keep it longer.
    let site: Uuid = sqlx::query_scalar("SELECT id FROM site")
        .fetch_one(&a.db)
        .await
        .unwrap();
    crate::sites::scope(site, async {
        crate::settings::runtime::apply_cache(&Default::default(), true);
    })
    .await;
    let r = a.page_at("2027-01-31T04:59:10Z", "/calendar").await;
    let control = r.headers["cache-control"].to_str().unwrap().to_owned();
    assert_eq!(control, "public, max-age=0, s-maxage=50, must-revalidate");
    // A day later, with no job run: drawn again, and stored again.
    assert_eq!(
        shows(&a.page_at("2027-01-31T05:00:00Z", "/calendar").await.body),
        want("January 2027", "2027-01-31")
    );
    assert_eq!(
        shows(&a.page_at("2027-02-01T04:59:59Z", "/calendar").await.body),
        want("January 2027", "2027-01-31")
    );
    // The month's end.
    let feb = a.page_at("2027-02-01T05:00:00Z", "/calendar").await.body;
    assert_eq!(shows(&feb), want("February 2027", "2027-02-01"));
    assert_eq!(on(&feb, "2027-02-01"), ["First of February"]);
    assert!(feb.contains("rel=\"prev\" href=\"?month=2027-01\""));
    // The nightly job drops it too, so the edge hears of it.
    assert!(a.stored("/calendar").await);
    assert_eq!(super::new_day(&a.db).await.unwrap(), 1);
    assert!(!a.stored("/calendar").await);
    // The night the clocks go forward is an hour shorter: midnight is 4 a.m. UTC from then on.
    assert_eq!(
        shows(&a.page_at("2027-03-15T03:59:00Z", "/calendar").await.body),
        want("March 2027", "2027-03-14")
    );
    assert_eq!(
        shows(&a.page_at("2027-03-15T04:00:00Z", "/calendar").await.body),
        want("March 2027", "2027-03-15")
    );
}

#[tokio::test]
async fn any_change_to_an_item_redraws_the_calendars_that_show_its_type() {
    let a = town().await;
    let id = a.meeting("Select Board", "2027-01-11", "6 p.m.").await;
    a.calendar("/calendar", "meetings").await;
    a.publish("page", "/other", json!({"title": "Other"}), json!([]))
        .await;
    let titles = async |day: &str| {
        let r = a.page_at(JAN_4, "/calendar").await;
        a.page_at(JAN_4, "/other").await;
        assert!(a.stored("/calendar").await && a.stored("/other").await);
        on(&r.body, day)
    };
    assert_eq!(titles("2027-01-11").await, ["Select Board"]);
    // Added.
    let new = a.meeting("Harbor Committee", "2027-01-11", "5 p.m.").await;
    assert!(
        !a.stored("/calendar").await && a.stored("/other").await,
        "and only the calendar"
    );
    assert_eq!(
        titles("2027-01-11").await,
        ["Harbor Committee", "Select Board"]
    );
    // Changed: a draft changes nothing, publishing it does.
    a.save(
        &id,
        json!({"title": "Select Board", "meeting_date": "2027-01-12", "time": "6 p.m."}),
    )
    .await;
    assert!(a.stored("/calendar").await, "a draft leaves the page alone");
    a.act(&id, "publish").await;
    assert!(!a.stored("/calendar").await);
    assert_eq!(titles("2027-01-11").await, ["Harbor Committee"]);
    assert_eq!(titles("2027-01-12").await, ["Select Board"]);
    // Removed.
    a.ok("POST", &format!("/api/v1/content/{new}/trash"), Value::Null)
        .await;
    assert!(!a.stored("/calendar").await);
    assert!(titles("2027-01-11").await.is_empty());
    // The site moves to another time zone: "today" is another day.
    let r = a.page_at("2027-01-05T03:00:00Z", "/calendar").await;
    assert!(
        r.body
            .contains("aria-current=\"date\"><time datetime=\"2027-01-04\">")
    );
}

#[tokio::test]
async fn only_a_listing_of_one_type_with_a_date_is_a_calendar() {
    let a = town().await;
    a.meeting("Select Board", "2027-01-11", "6 p.m.").await;
    for (label, ty) in [("Everything", Value::Null), ("News", json!("news"))] {
        a.ok(
            "POST",
            "/api/v1/listings",
            json!({"label": label, "content_type": ty, "fields": ["title"]}),
        )
        .await;
    }
    let section = |values: Value| json!([{"type": "listing", "values": values}]);
    let shown = async |path: &str, values: Value| {
        let id = a
            .publish("page", path, json!({"title": "A page"}), section(values))
            .await;
        let calendar = a
            .page_at(JAN_4, path)
            .await
            .body
            .contains("listing-calendar");
        // Both editors offer the choice exactly when it can be made.
        let form = a.screen(&format!("/admin/content/{id}")).await;
        let offered = form.contains("value=\"calendar\"");
        let inline = a.screen(&format!("/admin/content/{id}/edit")).await;
        assert!(
            inline.contains("\"meeting\":{\"calendar\":true,\"filters\":[]}"),
            "{inline}"
        );
        (calendar, offered)
    };
    assert_eq!(
        shown("/a", json!({"listing": "meetings", "display": "calendar"})).await,
        (true, true)
    );
    assert_eq!(
        shown("/b", json!({"listing": "meetings", "display": "list"})).await,
        (false, true)
    );
    assert_eq!(
        shown("/c", json!({"listing": "meetings"})).await,
        (false, true)
    );
    assert_eq!(
        shown(
            "/d",
            json!({"listing": "everything", "display": "calendar"})
        )
        .await,
        (false, false)
    );
    assert_eq!(
        shown("/e", json!({"listing": "news", "display": "calendar"})).await,
        (false, false)
    );
    // Without a saved listing, a content type alone.
    assert_eq!(
        shown(
            "/f",
            json!({"content_type": "meeting", "display": "calendar"})
        )
        .await,
        (true, true)
    );
    assert_eq!(
        shown("/g", json!({"content_type": "news", "display": "calendar"})).await,
        (false, false)
    );
    // No such choice.
    let r = a
        .call(
            "POST",
            "/api/v1/content",
            json!({"type": "page", "path": "/h", "values": {"title": "H"},
        "sections": section(json!({"listing": "meetings", "display": "grid"}))}),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);

    // The listing's own rules hold: only what is still to come.
    a.meeting("Yesterday", "2026-01-01", "").await;
    a.ok(
        "PUT",
        "/api/v1/listings/meetings",
        json!({"label": "Meetings", "content_type": "meeting", "fields": ["title"],
               "filters": {"rules": [{"kind": "date_field", "field": "meeting_date", "when": "before_today"}]}}),
    )
    .await;
    assert_eq!(
        on(
            &a.page_at(JAN_4, "/a?month=2026-01").await.body,
            "2026-01-01"
        ),
        ["Yesterday"]
    );
}

/// `content_item.calendar_date` is what `content::dates` reads, whichever way it is written.
#[tokio::test]
async fn the_date_on_the_item_follows_the_type_and_the_published_revision() {
    let a = town().await;
    let id = a.meeting("Select Board", "2027-01-11", "6 p.m.").await;
    let date = async || -> Option<String> {
        sqlx::query_scalar("SELECT calendar_date FROM content_item WHERE id = $1::text::uuid")
            .bind(&id)
            .fetch_one(&a.db)
            .await
            .unwrap()
    };
    assert_eq!(date().await.as_deref(), Some("2027-01-11"));
    a.save(
        &id,
        json!({"title": "Select Board", "meeting_date": "2027-02-02"}),
    )
    .await;
    assert_eq!(
        date().await.as_deref(),
        Some("2027-01-11"),
        "a draft's date is not"
    );
    a.act(&id, "unpublish").await;
    assert_eq!(date().await, None);
    a.act(&id, "publish").await;
    assert_eq!(date().await.as_deref(), Some("2027-02-02"));
    // Another field becomes the type's first date.
    a.calendar("/calendar", "meetings").await;
    assert!(a.stored("/calendar").await);
    let mut ty = a
        .ok("GET", "/api/v1/content-types/meeting", Value::Null)
        .await;
    let set = async |ty: &Value| {
        a.ok("PUT", "/api/v1/content-types/meeting", ty.clone())
            .await;
    };
    ty["fields"].as_array_mut().unwrap().insert(
        1,
        json!({"name": "posted", "label": "Posted", "kind": "date"}),
    );
    set(&ty).await;
    assert_eq!(date().await, None, "nothing posted yet");
    assert!(
        !a.stored("/calendar").await,
        "and the calendar is drawn again"
    );
    ty["fields"].as_array_mut().unwrap().remove(1);
    set(&ty).await;
    assert_eq!(date().await.as_deref(), Some("2027-02-02"));

    // The two ways of finding the field agree.
    for fields in [
        json!([]),
        json!([{"name": "title", "label": "T", "kind": "text"}]),
        json!([{"name": "a", "label": "A", "kind": "date", "cardinality": 0}, {"name": "b", "label": "B", "kind": "date"}]),
        json!([{"name": "a", "label": "A", "kind": "date", "cardinality": 3}]),
        json!([{"name": "x__on", "label": "A", "kind": "date", "group": {"field": "x", "label": "X", "field_type": "a.b"}},
               {"name": "c", "label": "C", "kind": "date", "with_time": true, "cardinality": 1, "group": null}]),
    ] {
        let sql: Option<String> = sqlx::query_scalar("SELECT content_date_field($1)")
            .bind(&fields)
            .fetch_one(&a.db)
            .await
            .unwrap();
        let defs: Vec<crate::content::schema::FieldDef> =
            serde_json::from_value(fields.clone()).unwrap();
        let rust = crate::content::dates::of(&defs).map(|d| d.date.name.clone());
        assert_eq!(sql, rust, "{fields}");
    }
}

/// A date with a time is on the day it falls on by the site's clock, and says its time.
#[tokio::test]
async fn a_date_with_a_time_lands_on_the_sites_day() {
    let a = town().await;
    a.ok(
        "POST",
        "/api/v1/content-types",
        json!({
        "machine_name": "event", "label": "Event", "url_pattern": "/events/{title}",
        "fields": [
            {"name": "title", "label": "Title", "kind": "text", "required": true},
            {"name": "starts", "label": "Starts", "kind": "date", "with_time": true},
            {"name": "location", "label": "Location", "kind": "text"}]}),
    )
    .await;
    a.ok(
        "POST",
        "/api/v1/listings",
        json!({"label": "Events", "content_type": "event"}),
    )
    .await;
    for (title, starts) in [
        ("Fireworks", "2027-02-01T02:00:00+00:00"),
        ("Breakfast", "2027-01-31T08:30:00-05:00"),
        ("Late January", "2027-01-31T23:59:00-05:00"),
        ("New month", "2027-02-01T05:00:00Z"),
    ] {
        a.publish(
            "event",
            &format!("/events/{}", crate::content::path::slug(title)),
            json!({"title": title, "starts": starts, "location": "Harbor Green"}),
            json!([]),
        )
        .await;
    }
    a.calendar("/events", "events").await;
    let jan = a.page_at(JAN_4, "/events").await.body;
    assert_eq!(
        on(&jan, "2027-01-31"),
        ["Breakfast", "Fireworks", "Late January"]
    );
    assert!(
        jan.contains("<span class=\"cal-time\">9\u{a0}p.m.</span>"),
        "{jan}"
    );
    assert!(jan.contains("<span class=\"cal-time\">8:30\u{a0}a.m.</span>"));
    assert!(jan.contains("<p class=\"cal-where\">Harbor Green</p>"));
    let feb = a.page_at(JAN_4, "/events?month=2027-02").await.body;
    assert_eq!(on(&feb, "2027-02-01"), ["New month"]);
}

/// In another language: its month and day names, its own address for each month.
#[tokio::test]
async fn a_translated_calendar_is_in_its_language() {
    let a = town().await;
    let r = a
        .call(
            "POST",
            "/api/v1/languages",
            json!({"code": "es", "live": true}),
        )
        .await;
    assert!(r.status.is_success(), "{}", r.body);
    a.meeting("Select Board", "2027-01-11", "6 p.m.").await;
    let id = a.publish(
        "page", "/calendar", json!({"title": "Calendar"}),
        json!([{"type": "listing", "values": {"heading": "Meetings", "listing": "meetings", "display": "calendar"}}]),
    ).await;
    // Not translated yet: the original's words, marked as such.
    let r = a.page_at(JAN_4, "/es/calendar").await;
    assert!(r.body.contains("Meetings: January 2027</h2>"), "{}", r.body);
    let item = a
        .ok("GET", &format!("/api/v1/content/{id}"), Value::Null)
        .await;
    let sid = item["latest_revision"]["sections"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    a.ok(
        "PUT",
        &format!("/api/v1/content/{id}/translations/es"),
        json!({"values": {"title": "Calendario"}, "sections": {sid: {"heading": "Reuniones"}}}),
    )
    .await;
    a.ok(
        "POST",
        &format!("/api/v1/content/{id}/translations/es/transitions"),
        json!({"action": "publish"}),
    )
    .await;
    let r = a.page_at(JAN_4, "/es/calendar?month=2027-02").await;
    assert!(
        r.body.contains("Reuniones: febrero de 2027</h2>"),
        "{}",
        r.body
    );
    assert!(
        r.body
            .contains("No hay nada en el calendario en febrero de 2027.")
    );
    assert!(
        r.body
            .contains("href=\"https://town.example/es/calendar?month=2027-02\"")
    );
    assert!(
        r.body
            .contains("Anterior<span class=\"sr-only\">: enero de 2027</span>")
    );
    let r = a.page_at(JAN_4, "/es/calendar").await;
    assert!(r.body.contains(">Lunes, 11 de enero</time>") && a.stored("/es/calendar").await);
}

/// A date field in a plain listing: its month, day and year in elements of their own, in the
/// order of the page's language, and still one date to read.
#[tokio::test]
async fn a_date_in_a_list_is_in_parts_and_reads_as_one() {
    let a = town().await;
    let r = a
        .call(
            "POST",
            "/api/v1/languages",
            json!({"code": "es", "live": true}),
        )
        .await;
    assert!(r.status.is_success(), "{}", r.body);
    a.meeting("Harbor Committee", "2027-01-07", "5:30 p.m.")
        .await;
    a.ok(
        "PUT",
        "/api/v1/listings/meetings",
        json!({"label": "Meetings", "content_type": "meeting",
               "fields": ["title", "published", "f:meeting_date", "f:time", "f:place"]}),
    )
    .await;
    let id = a
        .publish(
            "page",
            "/list",
            json!({"title": "List"}),
            json!([{"type": "listing", "values": {"heading": "Meetings", "listing": "meetings"}}]),
        )
        .await;
    let body = a.page("/list").await.body;
    assert!(
        body.contains(
            "<dl class=\"listing-fields\"><dt>Meeting date</dt><dd class=\"listing-date\"><time datetime=\"2027-01-07\"><span class=\"mon\">Jan</span> <span class=\"day\">7</span><span class=\"yr\">, 2027</span></time></dd><dt>Time</dt><dd>5:30 p.m.</dd><dt>Place</dt><dd>Town Hall</dd></dl>"
        ),
        "{body}"
    );
    let item = a
        .ok("GET", &format!("/api/v1/content/{id}"), Value::Null)
        .await;
    let sid = item["latest_revision"]["sections"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    a.ok(
        "PUT",
        &format!("/api/v1/content/{id}/translations/es"),
        json!({"values": {"title": "Lista"}, "sections": {sid: {"heading": "Reuniones"}}}),
    )
    .await;
    a.ok(
        "POST",
        &format!("/api/v1/content/{id}/translations/es/transitions"),
        json!({"action": "publish"}),
    )
    .await;
    let body = a.page("/es/list").await.body;
    assert!(
        body.contains(
            "<time datetime=\"2027-01-07\"><span class=\"day\">7</span> <span class=\"mon\">ene</span><span class=\"yr\"> 2027</span></time>"
        ),
        "{body}"
    );
    // Agents and the admin's preview read plain words.
    let r = a
        .ok("GET", "/api/v1/listings/meetings/results", Value::Null)
        .await;
    assert_eq!(r["items"][0]["cells"][2]["text"], "Jan 7, 2027");
}

/// A board's meetings all have the board's name: no two links on a page say the same words and
/// go to different places. Baseline's own checker reads the pages, as the editors' checks do.
#[tokio::test]
async fn no_two_links_say_the_same_and_go_to_different_places() {
    let a = town().await;
    for (n, (date, time)) in [
        ("2027-01-11", "9 a.m."),
        ("2027-01-11", "6 p.m."),
        ("2027-01-25", "6 p.m."),
        ("2026-01-11", "6 p.m."),
    ]
    .into_iter()
    .enumerate()
    {
        a.publish(
            "meeting",
            &format!("/meetings/{n}"),
            json!({"title": "Select Board", "meeting_date": date, "time": time}),
            json!([]),
        )
        .await;
    }
    a.publish(
        "meeting",
        "/meetings/harbor",
        json!({"title": "Harbor Committee", "meeting_date": "2027-01-07", "time": "5 p.m."}),
        json!([]),
    )
    .await;
    let calendar =
        json!({"type": "listing", "values": {"listing": "meetings", "display": "calendar"}});
    let list = json!({"type": "listing", "values": {"heading": "All", "listing": "meetings"}});
    for (path, sections) in [
        ("/list", json!([list])),
        ("/calendar", json!([calendar])),
        ("/both", json!([list, calendar])),
    ] {
        a.publish("page", path, json!({"title": "Meetings"}), sections)
            .await;
        let body = a.page_at(JAN_4, path).await.body;
        assert_eq!(same_words(&body), Vec::<String>::new(), "{path}\n{body}");
        // Seen, every link still says the board's name alone.
        assert!(!body.contains(">Select Board, January"));
        if path != "/calendar" {
            assert!(body.contains("<a href=\"/meetings/1\">Select Board<span class=\"sr-only\">, January 11, 2027, 6\u{a0}p.m.</span></a>"), "{body}");
            assert!(
                body.contains("<a href=\"/meetings/harbor\">Harbor Committee</a>"),
                "its name is enough"
            );
        }
        if path != "/list" {
            assert!(body.contains("<a href=\"/meetings/2\">Select Board<span class=\"sr-only\">, January 25</span></a>"));
            assert!(body.contains("Add to calendar<span class=\"sr-only\">: Select Board, January 11, 9\u{a0}a.m.</span>"));
        }
    }
    // A listing that shows no date has none to say.
    a.ok(
        "PUT",
        "/api/v1/listings/meetings",
        json!({"label": "Meetings", "content_type": "meeting", "fields": ["title"]}),
    )
    .await;
    let body = a.page_at(JAN_4, "/list").await.body;
    assert!(
        body.contains("<a href=\"/meetings/2\">Select Board</a>"),
        "{body}"
    );
}

/// What the checker says of links with the same words and different addresses.
pub(crate) fn same_words(html: &str) -> Vec<String> {
    use baseline_a11y::{Context, Mode};
    let cx = Context {
        mode: Mode::Document,
        ..Default::default()
    };
    baseline_a11y::check(html, &cx)
        .issues
        .iter()
        .filter(|i| i.rule == "link-same-text-different-url")
        .map(|i| i.message.clone())
        .collect()
}

/// "Show only the first items": the listing's first page, whatever page an address asks for,
/// and no links to more. Another listing on the page keeps its pager.
#[tokio::test]
async fn a_list_can_show_its_first_items_alone() {
    let a = town().await;
    for n in 1..=5 {
        a.meeting(&format!("Meeting {n}"), &format!("2027-01-0{n}"), "")
            .await;
    }
    a.ok(
        "PUT",
        "/api/v1/listings/meetings",
        json!({"label": "Meetings", "content_type": "meeting", "sort": "f:meeting_date",
               "per_page": 2, "fields": ["title", "f:meeting_date"]}),
    )
    .await;
    let list = |values: Value| json!({"type": "listing", "values": values});
    let first = list(json!({"heading": "Next", "listing": "meetings", "first_only": true}));
    let whole = list(json!({"heading": "All", "listing": "meetings", "first_only": false}));
    a.publish("page", "/home", json!({"title": "Home"}), json!([first]))
        .await;
    a.publish(
        "page",
        "/both",
        json!({"title": "Both"}),
        json!([first, whole]),
    )
    .await;
    for path in ["/home", "/home?page=2"] {
        let body = a.page(path).await.body;
        assert!(
            body.contains(">Meeting 1</a>") && body.contains(">Meeting 2</a>"),
            "{body}"
        );
        assert!(
            !body.contains(">Meeting 3</a>") && !body.contains("class=\"pager\""),
            "{path}"
        );
    }
    let body = a.page("/both?page=2").await.body;
    assert_eq!(body.matches("class=\"pager\"").count(), 1);
    assert!(body.contains(">Meeting 1</a>") && body.contains(">Meeting 3</a>"));
}

/// A list that shows a day by the site's clock is drawn again when the clock changes; one that
/// shows no day is not.
#[tokio::test]
async fn a_list_with_a_day_on_it_follows_the_sites_clock() {
    let a = town().await;
    a.ok(
        "POST",
        "/api/v1/content-types",
        json!({"machine_name": "event", "label": "Event", "url_pattern": "/events/{title}", "fields": [
            {"name": "title", "label": "Title", "kind": "text", "required": true},
            {"name": "starts", "label": "Starts", "kind": "date", "with_time": true}]}),
    )
    .await;
    a.publish(
        "event",
        "/events/fair",
        json!({"title": "Fair", "starts": "2027-01-11T23:30:00-05:00"}),
        json!([]),
    )
    .await;
    for (name, fields) in [
        ("Starts", json!(["title", "f:starts"])),
        ("Posted", json!(["title", "published"])),
        ("Titles", json!(["title"])),
    ] {
        // Meetings have a day and no time by the clock.
        let ty = if name == "Titles" { "meeting" } else { "event" };
        a.ok(
            "POST",
            "/api/v1/listings",
            json!({"label": name, "content_type": ty, "fields": fields}),
        )
        .await;
        let name = name.to_lowercase();
        a.publish(
            "page",
            &format!("/{name}"),
            json!({"title": "Events"}),
            json!([{"type": "listing", "values": {"listing": name}}]),
        )
        .await;
        a.page(&format!("/{name}")).await;
    }
    let depends = async |path: &str| -> bool {
        sqlx::query_scalar(
            "SELECT dependencies @> ARRAY['site:basics'] FROM rendered_page WHERE path = $1",
        )
        .bind(path)
        .fetch_one(&a.db)
        .await
        .unwrap()
    };
    assert_eq!(
        (
            depends("/starts").await,
            depends("/posted").await,
            depends("/titles").await
        ),
        (true, true, false)
    );
}
