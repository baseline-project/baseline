//! Site building against a real Postgres: taxonomies, menus, listings and the page frame, their
//! screens without script, their JSON API, the public theme and exact invalidation.

use crate::AppState;
use crate::content::seed;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

struct App {
    router: Router,
    db: PgPool,
    editor: Uuid,
}

struct Res {
    status: StatusCode,
    location: String,
    body: String,
}

impl Res {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
}

async fn app(db: PgPool) -> App {
    seed::ensure_site(&db).await.unwrap();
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
    App {
        router: crate::routes::router(state),
        db,
        editor: Uuid::now_v7(),
    }
}

impl App {
    async fn send(&self, req: Request<Body>) -> Res {
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let location = res
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        Res {
            status,
            location,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    fn req(&self, method: &str, uri: &str) -> axum::http::request::Builder {
        Request::builder().method(method).uri(uri).header(
            crate::content::actor::PRINCIPAL_HEADER,
            self.editor.to_string(),
        )
    }

    async fn api(&self, method: &str, uri: &str, body: Option<Value>) -> Res {
        let mut r = self.req(method, uri);
        let body = match body {
            Some(b) => {
                r = r.header("content-type", "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        self.send(r.body(body).unwrap()).await
    }

    async fn ok(&self, method: &str, uri: &str, body: Option<Value>) -> Value {
        let r = self.api(method, uri, body).await;
        assert!(
            r.status.is_success(),
            "{method} {uri}: {} {}",
            r.status,
            r.body
        );
        r.json()
    }

    async fn get(&self, uri: &str) -> Res {
        self.send(self.req("GET", uri).body(Body::empty()).unwrap())
            .await
    }

    async fn post(&self, uri: &str, form: &str) -> Res {
        self.send(
            self.req("POST", uri)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(form.to_owned()))
                .unwrap(),
        )
        .await
    }

    /// A public page, as a visitor.
    async fn page(&self, path: &str) -> Res {
        self.send(Request::get(path).body(Body::empty()).unwrap())
            .await
    }

    async fn publish(
        &self,
        ty: &str,
        title: &str,
        path: &str,
        values: Value,
        sections: Value,
    ) -> String {
        let mut v = values;
        v["title"] = json!(title);
        let item = self
            .ok(
                "POST",
                "/api/v1/content",
                Some(json!({"type": ty, "path": path, "values": v, "sections": sections})),
            )
            .await;
        let id = item["id"].as_str().unwrap().to_owned();
        self.ok(
            "POST",
            &format!("/api/v1/content/{id}/transitions"),
            Some(json!({"action": "publish"})),
        )
        .await;
        id
    }

    async fn stored(&self, path: &str) -> bool {
        sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM rendered_page WHERE path = $1)")
            .bind(path)
            .fetch_one(&self.db)
            .await
            .unwrap()
    }
}

/// Topics with two terms, and a `topics` field on Page.
async fn topics(a: &App) -> (String, String) {
    a.ok(
        "POST",
        "/api/v1/vocabularies",
        Some(json!({"label": "Topics", "description": "What a page is about"})),
    )
    .await;
    let permits = a
        .ok(
            "POST",
            "/api/v1/vocabularies/topics/terms",
            Some(json!({"name": "Permits"})),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let building = a
        .ok(
            "POST",
            "/api/v1/vocabularies/topics/terms",
            Some(json!({"name": "Building", "parent_id": permits})),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    a.ok(
        "POST",
        "/api/v1/content-types/page/fields",
        Some(
            json!({"name": "topics", "label": "Topics", "kind": "reference", "target": "term",
                    "vocabularies": ["topics"], "cardinality": 3}),
        ),
    )
    .await;
    (permits, building)
}

#[tokio::test]
async fn terms_nest_reorder_and_count_items() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    let (permits, building) = topics(&a).await;
    let pets = a
        .ok(
            "POST",
            "/api/v1/vocabularies/topics/terms",
            Some(json!({"name": "Pets"})),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let v = a.ok("GET", "/api/v1/vocabularies/topics", None).await;
    let names: Vec<(&str, u64)> = v["terms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["name"].as_str().unwrap(), t["depth"].as_u64().unwrap()))
        .collect();
    assert_eq!(names, [("Permits", 0), ("Building", 1), ("Pets", 0)]);

    // Pets under Permits, first; then a cycle is refused.
    a.ok(
        "PUT",
        "/api/v1/vocabularies/topics/term-order",
        Some(json!({"placements": [{"id": pets, "parent_id": permits, "position": 1}]})),
    )
    .await;
    let v = a.ok("GET", "/api/v1/vocabularies/topics", None).await;
    let names: Vec<&str> = v["terms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Permits", "Pets", "Building"]);
    let r = a
        .api(
            "PUT",
            &format!("/api/v1/terms/{permits}"),
            Some(json!({"parent": building})),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);

    // A live item tagged Building counts for Building.
    a.publish(
        "page",
        "Decks",
        "/decks",
        json!({"topics": [building]}),
        json!([]),
    )
    .await;
    let v = a.ok("GET", "/api/v1/vocabularies/topics", None).await;
    let b = v["terms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "Building")
        .unwrap();
    assert_eq!(b["items"], 1);
    let list = a.ok("GET", "/api/v1/vocabularies", None).await;
    assert_eq!(list["items"][0]["used_by"], json!(["Page"]));

    // Pages don't list an item's own terms (there are no term pages to link to)…
    let p = a.page("/decks").await;
    assert!(!p.body.contains("<dt>Topics</dt>"), "{}", p.body);
    // …but a listing can show them, and renaming a term rebuilds exactly the pages showing it.
    a.ok(
        "POST",
        "/api/v1/listings",
        Some(json!({"label": "Tagged", "content_type": "page", "fields": ["title", "f:topics"]})),
    )
    .await;
    a.publish(
        "page",
        "Tagged",
        "/tagged",
        json!({}),
        json!([{"type": "listing", "values": {"listing": "tagged"}}]),
    )
    .await;
    a.publish("page", "Other", "/other", json!({}), json!([]))
        .await;
    assert!(a.page("/tagged").await.body.contains("<dd>Building</dd>"));
    a.page("/other").await;
    a.ok(
        "PUT",
        &format!("/api/v1/terms/{building}"),
        Some(json!({"name": "Construction"})),
    )
    .await;
    assert!(
        !a.stored("/tagged").await,
        "a renamed term drops the pages that show it"
    );
    assert!(a.stored("/other").await, "and only those");
    assert!(
        a.page("/tagged")
            .await
            .body
            .contains("<dd>Construction</dd>")
    );
}

#[tokio::test]
async fn taxonomy_screens_work_without_script() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    let r = a
        .post(
            "/admin/structure/taxonomies",
            "label=Topics&description=About",
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(r.location, "/admin/structure/taxonomies/topics");
    let r = a.post("/admin/structure/taxonomies", "label=").await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("Give it a name."));

    let r = a
        .post(
            "/admin/structure/taxonomies/topics/terms",
            "new-name=Permits&new-parent=",
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    a.post(
        "/admin/structure/taxonomies/topics/terms",
        "new-name=Taxes&new-parent=",
    )
    .await;
    let list = a.get("/admin/structure/taxonomies").await;
    assert_eq!(list.status, StatusCode::OK);
    assert!(list.body.contains("Topics") && list.body.contains("1 taxonomy"));

    let v = a.ok("GET", "/api/v1/vocabularies/topics", None).await;
    let taxes = v["terms"][1]["id"].as_str().unwrap().to_owned();
    let permits = v["terms"][0]["id"].as_str().unwrap().to_owned();
    let page = a
        .get(&format!("/admin/structure/taxonomies/topics?edit={taxes}"))
        .await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("name=\"position\""));
    // Rename Taxes and put it under Permits.
    let r = a
        .post(
            &format!("/admin/structure/taxonomies/topics/terms/{taxes}"),
            &format!("name=Property+tax&parent={permits}&position=1"),
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let v = a.ok("GET", "/api/v1/vocabularies/topics", None).await;
    assert_eq!(v["terms"][1]["name"], "Property tax");
    assert_eq!(v["terms"][1]["depth"], 1);
    // Delete Permits: Property tax moves up.
    let r = a
        .post(
            &format!("/admin/structure/taxonomies/topics/terms/{permits}/delete"),
            "",
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let v = a.ok("GET", "/api/v1/vocabularies/topics", None).await;
    assert_eq!(v["terms"].as_array().unwrap().len(), 1);
    assert_eq!(v["terms"][0]["depth"], 0);
    for path in [
        "/admin/structure/taxonomies/new",
        "/admin/structure/taxonomies/topics?add=1",
        "/admin/structure/taxonomies/topics/settings",
        "/admin/structure/taxonomies/topics/delete",
    ] {
        assert_eq!(a.get(path).await.status, StatusCode::OK, "{path}");
    }
    let r = a
        .post("/admin/structure/taxonomies/topics/delete", "")
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(
        a.get("/admin/structure/taxonomies/topics").await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn menus_render_and_invalidate_exactly() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    let about = a
        .publish("page", "About us", "/about", json!({}), json!([]))
        .await;
    a.publish("page", "Elsewhere", "/elsewhere", json!({}), json!([]))
        .await;
    // The default frame puts the main menu in the header.
    let link = a
        .ok(
            "POST",
            "/api/v1/menus/main/links",
            Some(json!({"label": "About", "item_id": about})),
        )
        .await;
    a.ok(
        "POST",
        "/api/v1/menus/main/links",
        Some(json!({"label": "Team", "url": "/team", "parent_id": link["id"]})),
    )
    .await;
    let p = a.page("/about").await;
    assert!(p.body.contains("aria-label=\"Main menu\""), "{}", p.body);
    assert!(
        p.body
            .contains("<a href=\"/about\" aria-current=\"page\">About</a>")
    );
    assert!(p.body.contains("aria-label=\"Breadcrumb\""));
    // Its children show as the section menu on its pages.
    assert!(p.body.contains("class=\"section-nav\""));

    // Changing the menu drops every page that shows it; the footer menu is empty, so a change
    // there touches none.
    a.page("/elsewhere").await;
    assert!(a.stored("/about").await && a.stored("/elsewhere").await);
    a.ok(
        "POST",
        "/api/v1/menus/footer/links",
        Some(json!({"label": "Mail", "url": "mailto:a@b.org"})),
    )
    .await;
    assert!(!a.stored("/about").await, "every page shows the footer");
    a.page("/about").await;
    a.page("/elsewhere").await;
    let m = a.ok("GET", "/api/v1/menus/main", None).await;
    assert_eq!(m["links"].as_array().unwrap().len(), 2);

    // A publish that keeps the address leaves pages alone; moving the page rebuilds the menu.
    a.ok(
        "POST",
        &format!("/api/v1/content/{about}/transitions"),
        Some(json!({"action": "unpublish"})),
    )
    .await;
    assert!(
        !a.stored("/elsewhere").await,
        "the menu link to /about disappears everywhere"
    );
    let p = a.page("/elsewhere").await;
    assert!(!p.body.contains(">About</a>"), "hidden while not live");

    // Nesting deeper than one level is refused.
    let team = m["links"][1]["id"].as_str().unwrap();
    let r = a
        .api(
            "POST",
            "/api/v1/menus/main/links",
            Some(json!({"label": "Deep", "url": "/d", "parent_id": team})),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);

    // Screens.
    assert_eq!(a.get("/admin/structure/menus").await.status, StatusCode::OK);
    let s10 = a.get("/admin/structure/menus/main").await;
    assert_eq!(s10.status, StatusCode::OK);
    assert!(s10.body.contains("Team") && s10.body.contains("How it looks"));
    // Add by searching for a page: one match is added at once.
    let r = a
        .post(
            "/admin/structure/menus/main/links",
            "add-q=elsewhere&add-url=&add-label=&add-parent=",
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let m = a.ok("GET", "/api/v1/menus/main", None).await;
    assert!(
        m["links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["label"] == "Elsewhere")
    );
    let r = a
        .post(
            "/admin/structure/menus/main/links",
            "add-q=zzz&add-url=&add-label=x",
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("No live page matches"));
    let r = a.post("/admin/structure/menus", "label=Quick+links").await;
    assert_eq!(r.location, "/admin/structure/menus/quick_links");
}

#[tokio::test]
async fn listings_filter_sort_and_invalidate() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    let (permits, building) = topics(&a).await;
    a.publish(
        "page",
        "Zebra crossings",
        "/zebra",
        json!({"topics": [building]}),
        json!([]),
    )
    .await;
    a.publish(
        "page",
        "Apple trees",
        "/apple",
        json!({"topics": [permits]}),
        json!([]),
    )
    .await;
    a.publish("page", "Untagged", "/untagged", json!({}), json!([]))
        .await;
    a.ok(
        "POST",
        "/api/v1/listings",
        Some(json!({"label": "Permit pages", "content_type": "page",
                    "filters": {"rules": [{"kind": "term", "term": permits}]},
                    "sort": "title", "per_page": 10, "fields": ["title", "published", "f:topics"]})),
    )
    .await;
    let r = a
        .ok("GET", "/api/v1/listings/permit_pages/results", None)
        .await;
    let titles: Vec<&str> = r["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["title"].as_str().unwrap())
        .collect();
    assert_eq!(
        titles,
        ["Apple trees", "Zebra crossings"],
        "a term includes the terms under it"
    );
    assert_eq!(r["total"], 2);
    assert_eq!(r["items"][1]["cells"][2]["text"], "Building");

    // On a page, through the Listing section.
    a.publish(
        "page",
        "Permits",
        "/permits",
        json!({}),
        json!([{"type": "listing", "values": {"heading": "All permit pages", "listing": "permit_pages"}}]),
    )
    .await;
    a.publish("page", "Plain", "/plain", json!({}), json!([]))
        .await;
    let p = a.page("/permits").await;
    assert!(
        p.body.contains("All permit pages") && p.body.contains("Apple trees"),
        "{}",
        p.body
    );
    assert!(!p.body.contains("Untagged"));
    a.page("/plain").await;

    // Publishing a page drops pages listing pages, not the others… (`/plain` lists nothing,
    // but every page shows the frame, which shows no listing.)
    a.publish(
        "page",
        "Another permit",
        "/another",
        json!({"topics": [permits]}),
        json!([]),
    )
    .await;
    assert!(!a.stored("/permits").await);
    assert!(a.stored("/plain").await, "a page without the listing stays");
    assert!(a.page("/permits").await.body.contains("Another permit"));
    // … and saving the listing drops exactly the pages showing it.
    a.page("/permits").await;
    a.ok(
        "PUT",
        "/api/v1/listings/permit_pages",
        Some(json!({"label": "Permit pages", "content_type": "page",
                    "filters": {"rules": [{"kind": "term", "term": building}]},
                    "sort": "newest", "per_page": 5, "fields": ["title"]})),
    )
    .await;
    assert!(!a.stored("/permits").await);
    assert!(a.stored("/plain").await);
    let p = a.page("/permits").await;
    assert!(p.body.contains("Zebra crossings") && !p.body.contains("Apple trees"));

    // Bad definitions are refused with paths.
    let r = a
        .api(
            "POST",
            "/api/v1/listing-preview",
            Some(json!({"label": "X", "fields": ["nope"], "per_page": 0})),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    let body = r.json();
    let paths: Vec<&str> = body["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap())
        .collect();
    assert!(
        paths.contains(&"per_page") && paths.contains(&"fields[0]"),
        "{paths:?}"
    );

    // The builder: a GET round trip adds a rule and previews; saving posts.
    let s11 = a.get("/admin/structure/listings").await;
    assert!(
        s11.body.contains("Permit pages") && s11.body.contains("Permits"),
        "used on /permits"
    );
    let r = a
        .get("/admin/structure/listings/permit_pages?draft=1&label=Permit+pages&type=page&status=published&sort=title&per_page=10&field=title&field_pos=1&then=add_rule&new_rule=published_after")
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.body.contains("type=\"date\""),
        "the new rule is on screen"
    );
    assert!(
        r.body.contains("<table class=\"sb-results\">"),
        "with a plain result table"
    );
    let r = a
        .post(
            "/admin/structure/listings/permit_pages",
            &format!("label=Permit+pages&type=page&status=published&rule_kind=term&rule_value={permits}&rule_kind=published_after&rule_value=2000-01-01&sort=title&per_page=3&field=title&field_pos=1&field=published&field_pos=1"),
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let l = a.ok("GET", "/api/v1/listings/permit_pages", None).await;
    assert_eq!(
        l["fields"],
        json!(["published", "title"]),
        "position 1 moved Published first"
    );
    assert_eq!(l["filters"]["rules"].as_array().unwrap().len(), 2);
    assert_eq!(l["per_page"], 3);
    let r = a
        .post(
            "/admin/structure/listings",
            "label=&type=page&sort=newest&per_page=10&field=title",
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        a.get("/admin/structure/listings/new").await.status,
        StatusCode::OK
    );

    // Listings page: three per page here, so page 2 exists, and it is drawn, not stored.
    a.publish(
        "page",
        "Fourth permit",
        "/fourth",
        json!({"topics": [permits]}),
        json!([]),
    )
    .await;
    let p = a.page("/permits").await;
    assert!(
        p.body.contains("Page 1 of") && p.body.contains("href=\"?page=2\""),
        "{}",
        p.body
    );
    let p2 = a.page("/permits?page=2").await;
    assert_eq!(p2.status, StatusCode::OK);
    assert!(p2.body.contains("Page 2 of") && p2.body.contains("rel=\"prev\""));
    assert!(
        p2.body.contains("/permits?page=2\">"),
        "canonical names the page"
    );
}

/// A page's details write its dates as its listings do, each in a `<time>` with the value.
#[tokio::test]
async fn details_write_dates_as_listings_do() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    sqlx::query(
        "INSERT INTO content_type (machine_name, label, fields) VALUES ('meeting', 'Meeting', $1)",
    )
    .bind(json!([
        {"kind": "text", "name": "title", "label": "Title", "required": true},
        {"kind": "date", "name": "meeting_date", "label": "Meeting date"},
        {"kind": "date", "name": "starts", "label": "Starts", "with_time": true}
    ]))
    .execute(&a.db)
    .await
    .unwrap();
    a.publish(
        "meeting",
        "Select Board",
        "/m/board",
        json!({"meeting_date": "2026-12-09", "starts": "2026-12-09T18:30:00-05:00"}),
        json!([]),
    )
    .await;
    let p = a.page("/m/board").await;
    assert!(
        p.body.contains(
            "<dt>Meeting date</dt><dd><time datetime=\"2026-12-09\">Dec 9, 2026</time></dd>"
        ),
        "{}",
        p.body
    );
    assert!(
        p.body.contains(
            "<dt>Starts</dt><dd><time datetime=\"2026-12-09T18:30:00-05:00\">Dec 9, 2026, 6:30 pm</time></dd>"
        ),
        "{}",
        p.body
    );
}

/// "Upcoming meetings": a rule on a date field of the type against today on the site's clock,
/// a sort on that field, the builder, and pages rebuilt at the site's midnight.
#[tokio::test]
async fn listings_compare_date_fields_with_today() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    // A zone far from UTC, so "today" is the site's and not the server's.
    sqlx::query("UPDATE site SET time_zone = 'Pacific/Kiritimati'")
        .execute(&a.db)
        .await
        .unwrap();
    async fn day_in(db: &PgPool, offset: i32) -> String {
        sqlx::query_scalar::<_, String>(
            "SELECT to_char((now() AT TIME ZONE 'Pacific/Kiritimati')::date + $1, 'YYYY-MM-DD')",
        )
        .bind(offset)
        .fetch_one(db)
        .await
        .unwrap()
    }
    sqlx::query(
        "INSERT INTO content_type (machine_name, label, fields) VALUES ('meeting', 'Meeting', $1)",
    )
    .bind(json!([
        {"kind": "text", "name": "title", "label": "Title", "required": true},
        {"kind": "date", "name": "meeting_date", "label": "Meeting date"},
        {"kind": "date", "name": "starts", "label": "Starts", "with_time": true},
        {"kind": "text", "name": "place", "label": "Place"}
    ]))
    .execute(&a.db)
    .await
    .unwrap();
    for (title, offset) in [
        ("Next week", 7),
        ("Yesterday", -1),
        ("Today", 0),
        ("Tomorrow", 1),
        ("Last month", -30),
    ] {
        let slug = title.to_lowercase().replace(' ', "-");
        a.publish(
            "meeting",
            title,
            &format!("/m/{slug}"),
            json!({"meeting_date": day_in(&a.db, offset).await, "place": "Hall"}),
            json!([]),
        )
        .await;
    }
    // Late last night on the site's clock is still before today, though it is today in UTC.
    let late = format!("{}T23:30:00+14:00", day_in(&a.db, -1).await);
    a.publish(
        "meeting",
        "Late last night",
        "/m/late",
        json!({"starts": late}),
        json!([]),
    )
    .await;
    a.publish("meeting", "No date", "/m/none", json!({}), json!([]))
        .await;

    let titles = |r: &Value| -> Vec<String> {
        r["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["title"].as_str().unwrap().to_owned())
            .collect()
    };
    a.ok(
        "POST",
        "/api/v1/listings",
        Some(json!({"label": "Upcoming meetings", "content_type": "meeting",
                    "filters": {"rules": [{"kind": "date_field", "field": "meeting_date", "when": "today_or_later"}]},
                    "sort": "f:meeting_date", "fields": ["title", "f:meeting_date"]})),
    )
    .await;
    let r = a
        .ok("GET", "/api/v1/listings/upcoming_meetings/results", None)
        .await;
    assert_eq!(
        titles(&r),
        ["Today", "Tomorrow", "Next week"],
        "soonest first; no date matches neither way"
    );
    assert_eq!(r["total"], 3);

    let r = a
        .ok(
            "POST",
            "/api/v1/listing-preview",
            Some(json!({"label": "Past", "content_type": "meeting",
                        "filters": {"rules": [{"kind": "date_field", "field": "meeting_date", "when": "before_today"}]},
                        "sort": "f:meeting_date:desc", "fields": ["title"]})),
        )
        .await;
    assert_eq!(titles(&r), ["Yesterday", "Last month"], "latest first");
    let r = a
        .ok(
            "POST",
            "/api/v1/listing-preview",
            Some(json!({"label": "Started", "content_type": "meeting",
                        "filters": {"rules": [{"kind": "date_field", "field": "starts", "when": "before_today"}]},
                        "fields": ["title"]})),
        )
        .await;
    assert_eq!(
        titles(&r),
        ["Late last night"],
        "a time counts on the site's clock"
    );

    // Refused: a field that is not a date, a date rule with no type, a sort on a text field.
    for (body, path) in [
        (
            json!({"label": "X", "content_type": "meeting", "filters": {"rules": [{"kind": "date_field", "field": "place", "when": "today_or_later"}]}}),
            "filters.rules[0]",
        ),
        (
            json!({"label": "X", "filters": {"rules": [{"kind": "date_field", "field": "meeting_date", "when": "today_or_later"}]}}),
            "filters.rules[0]",
        ),
        (
            json!({"label": "X", "content_type": "meeting", "sort": "f:place"}),
            "sort",
        ),
    ] {
        let r = a.api("POST", "/api/v1/listing-preview", Some(body)).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
        assert!(
            r.body.contains(&format!("\"path\":\"{path}\"")),
            "{}",
            r.body
        );
    }

    // A page showing it is rebuilt at the site's midnight, and only it.
    a.publish(
        "page",
        "Meetings",
        "/meetings",
        json!({}),
        json!([{"type": "listing", "values": {"heading": "Upcoming meetings", "listing": "upcoming_meetings"}}]),
    )
    .await;
    a.publish("page", "Plain", "/plain", json!({}), json!([]))
        .await;
    let p = a.page("/meetings").await;
    assert!(
        p.body.contains("Tomorrow") && !p.body.contains("Yesterday"),
        "{}",
        p.body
    );
    a.page("/plain").await;
    assert!(a.stored("/meetings").await && a.stored("/plain").await);
    assert_eq!(crate::listings::new_day(&a.db).await.unwrap(), 1);
    assert!(!a.stored("/meetings").await, "the new day drops it");
    assert!(a.stored("/plain").await);
    assert!(
        crate::checks::TASKS
            .iter()
            .any(|t| t.job == crate::listings::NEW_DAY_JOB),
        "scheduled"
    );

    // The builder offers the rule and the sort for the type's date fields and previews them.
    let r = a
        .get("/admin/structure/listings/upcoming_meetings?draft=1&label=Upcoming+meetings&type=meeting&status=published&sort=f:meeting_date&per_page=10&field=title&field_pos=1&then=add_rule&new_rule=date_field:meeting_date")
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.body.contains("value=\"date_field:meeting_date\""),
        "the rule's kind"
    );
    assert!(
        r.body.contains("<b>Meeting date</b> is"),
        "named by the field"
    );
    assert!(
        r.body.contains("value=\"today_or_later\" selected"),
        "today or later first"
    );
    assert!(r.body.contains("Meeting date, soonest first"), "the sort");
    assert!(
        r.body
            .contains("date (Kiritimati). The listing updates at midnight."),
        "whose today"
    );
    assert!(!r.body.contains("the status rule"), "no Remove on Status");
    assert!(
        r.body.contains("Tomorrow") && !r.body.contains(">Yesterday<"),
        "the preview"
    );
    let r = a
        .post(
            "/admin/structure/listings/upcoming_meetings",
            "label=Upcoming+meetings&type=meeting&status=published&rule_kind=date_field:meeting_date&rule_value=before_today&sort=f:meeting_date:desc&per_page=10&field=title&field_pos=1",
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let l = a
        .ok("GET", "/api/v1/listings/upcoming_meetings", None)
        .await;
    assert_eq!(
        l["filters"]["rules"],
        json!([{"kind": "date_field", "field": "meeting_date", "when": "before_today"}])
    );
    assert_eq!(l["sort"], "f:meeting_date:desc");

    // Status: removing its rule means any status; New rule › Status brings it back.
    let r = a
        .get("/admin/structure/listings/upcoming_meetings?draft=1&label=U&type=meeting&status=any&sort=newest&per_page=10&field=title&field_pos=1")
        .await;
    assert!(!r.body.contains("id=\"status\""), "no status row when any");
    assert!(r.body.contains("value=\"status\""), "offered as a new rule");
}

#[tokio::test]
async fn page_frame_regions_hold_blocks() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    a.publish("page", "Hello", "/hello", json!({}), json!([{"type": "text", "values": {"body": "<p>Hello there, this is a page about things.</p>"}}])).await;
    let p = a.page("/hello").await;
    assert!(
        !p.body.contains("class=\"side\""),
        "no side region until it holds something"
    );
    assert!(
        !p.body.contains("stylesheet"),
        "the default theme is raw HTML"
    );
    assert!(p.body.contains(
        "<meta name=\"description\" content=\"Hello there, this is a page about things.\">"
    ));
    assert!(!p.body.contains("noindex"));

    let r = a
        .post(
            "/admin/structure/page-frame/default/blocks",
            "region=side&kind=text&heading=Opening+hours&body=9+to+5%2C+**weekdays**",
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert!(!a.stored("/hello").await, "the frame changed");
    let p = a.page("/hello").await;
    assert!(
        p.body.contains("Opening hours")
            && p.body.contains("<p>9 to 5, <strong>weekdays</strong></p>")
    );
    // Text is typed plain (no tags); empty text is refused on the form.
    let r = a
        .post(
            "/admin/structure/page-frame/default/blocks",
            "region=side&kind=text&body=+",
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);

    let f = a.ok("GET", "/api/v1/page-frames/default", None).await;
    assert_eq!(f["regions"]["header"][0]["menu"], "main");
    assert_eq!(f["regions"]["side"][0]["heading"], "Opening hours");
    let s13 = a.get("/admin/structure/page-frame?region=side").await;
    assert_eq!(s13.status, StatusCode::OK);
    assert!(s13.body.contains("Opening hours") && s13.body.contains("Editing"));
    // Replace the side through the API with nothing.
    a.ok(
        "PUT",
        "/api/v1/page-frames/default",
        Some(json!({"regions": {"side": []}})),
    )
    .await;
    assert!(!a.page("/hello").await.body.contains("Opening hours"));
}

#[tokio::test]
async fn image_sections_use_the_media_library() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO media (id, site_id, kind, filename, mime, ext, size, sha256, width, height, alt_text, uploaded_by)
         VALUES ($1, (SELECT id FROM site LIMIT 1), 'image', 'ferry.jpg', 'image/jpeg', 'jpg', 1000, $2, 800, 600,
                 'The ferry at the dock', $3)",
    )
    .bind(id)
    .bind("ab".repeat(32))
    .bind(a.editor)
    .execute(&db)
    .await
    .unwrap();
    a.publish(
        "page",
        "Ferry",
        "/ferry",
        json!({}),
        json!([{"type": "image", "values": {"image": id.to_string(), "caption": "Morning crossing"}}]),
    )
    .await;
    let p = a.page("/ferry").await;
    assert!(
        p.body.contains("alt=\"The ferry at the dock\""),
        "{}",
        p.body
    );
    assert!(p.body.contains("width=\"800\" height=\"600\""));
    assert!(p.body.contains("<figcaption>Morning crossing</figcaption>"));
    let deps: Vec<String> =
        sqlx::query_scalar("SELECT unnest(dependencies) FROM rendered_page WHERE path = '/ferry'")
            .fetch_all(&db)
            .await
            .unwrap();
    assert!(deps.contains(&format!("media:{id}")));
    assert!(deps.contains(&"frame:default".to_owned()));
    // New derivatives or alt text rebuild the page.
    crate::theme::media_changed(&db, id).await.unwrap();
    assert!(!a.stored("/ferry").await);
    assert!(deps.contains(&crate::theme::fingerprint_key()));
}

/// The first image section's picture loads at once and every later one lazily; on the home
/// page that first picture is the hero, as wide as the window.
#[tokio::test]
async fn the_first_picture_loads_at_once() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    let mut ids = Vec::new();
    for (name, sha) in [
        ("ferry.jpg", "cd".repeat(32)),
        ("dock.jpg", "ce".repeat(32)),
    ] {
        let id = Uuid::now_v7();
        // Its sizes are made, so the picture has a srcset and sizes.
        let derivatives = json!([{"name": "medium", "format": "jpg", "width": 960, "height": 640,
            "key": format!("d/{0}/{0}medium0000000000000000.jpg", &sha[..2]), "bytes": 1, "sha": sha}]);
        sqlx::query(
            "INSERT INTO media (id, site_id, kind, filename, mime, ext, size, sha256, width, height,
                                alt_text, uploaded_by, derivatives)
             VALUES ($1, (SELECT id FROM site LIMIT 1), 'image', $2, 'image/jpeg', 'jpg', 1000, $3,
                     1920, 1280, 'The harbor', $4, $5)",
        )
        .bind(id)
        .bind(name)
        .bind(&sha)
        .bind(a.editor)
        .bind(&derivatives)
        .execute(&db)
        .await
        .unwrap();
        ids.push(id.to_string());
    }
    let sections = json!([
        {"type": "text", "values": {"body": "<p>Boats leave on the hour from the town dock.</p>"}},
        {"type": "image", "values": {"image": ids[0]}},
        {"type": "image", "values": {"image": ids[1]}},
    ]);
    a.publish("page", "Ferry", "/ferry", json!({}), sections.clone())
        .await;
    a.publish("page", "Cabot Cove", "/", json!({}), sections)
        .await;
    let imgs = |html: &str| -> Vec<String> {
        html.split("<img")
            .skip(1)
            .map(|rest| rest.split('>').next().unwrap_or("").to_owned())
            .collect()
    };
    let column = "sizes=\"(min-width: 48rem) 44rem, calc(100vw - 2rem)\"";
    let ferry = imgs(&a.page("/ferry").await.body);
    assert_eq!(ferry.len(), 2, "{ferry:?}");
    assert!(
        ferry[0].contains("fetchpriority=\"high\"") && !ferry[0].contains("loading="),
        "{}",
        ferry[0]
    );
    assert!(ferry[0].contains(column), "{}", ferry[0]);
    assert!(
        ferry[1].contains("loading=\"lazy\"") && !ferry[1].contains("fetchpriority"),
        "{}",
        ferry[1]
    );
    let home = imgs(&a.page("/").await.body);
    assert!(
        home[0].contains("sizes=\"100vw\"") && home[0].contains("fetchpriority=\"high\""),
        "{}",
        home[0]
    );
    assert!(
        home[1].contains(column) && home[1].contains("loading=\"lazy\""),
        "{}",
        home[1]
    );
}

/// A listing of one content type names it in its class, as `<body>` names a page's type; one
/// that shows every type is plain `listing`.
#[tokio::test]
async fn a_listing_of_one_type_says_which() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    a.ok(
        "POST",
        "/api/v1/listings",
        Some(json!({"label": "Latest pages", "content_type": "page"})),
    )
    .await;
    a.ok(
        "POST",
        "/api/v1/listings",
        Some(json!({"label": "Everything"})),
    )
    .await;
    a.publish(
        "page",
        "Lists",
        "/lists",
        json!({}),
        json!([
            {"type": "listing", "values": {"heading": "Pages", "listing": "latest_pages"}},
            {"type": "listing", "values": {"heading": "All of it", "listing": "everything"}},
            {"type": "listing", "values": {"heading": "News", "content_type": "news"}},
        ]),
    )
    .await;
    let p = a.page("/lists").await;
    let classes: Vec<&str> = p
        .body
        .split("<section class=\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .filter(|c| c.starts_with("listing"))
        .collect();
    assert_eq!(
        classes,
        ["listing listing-page", "listing", "listing listing-news"],
        "{}",
        p.body
    );
}

/// A public listing says when the page visitors see last changed, and orders by it. A draft
/// saved since changes neither (finding 2026-12-25-baseline-search-indexes-draft-revision: the
/// same kind of thing, in listings).
#[tokio::test]
async fn a_public_listing_is_dated_by_what_is_live_not_by_a_draft() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    a.ok(
        "POST",
        "/api/v1/listings",
        Some(
            json!({"label": "Changed", "content_type": "news", "sort": "updated",
                    "per_page": 1, "fields": ["title", "updated"]}),
        ),
    )
    .await;
    let summary = json!({"summary": "<p>A notice.</p>"});
    let older = a
        .publish("news", "Older notice", "/older", summary.clone(), json!([]))
        .await;
    let newer = a
        .publish("news", "Newer notice", "/newer", summary, json!([]))
        .await;
    for (id, day) in [(&older, "2026-03-02"), (&newer, "2026-06-09")] {
        sqlx::query(
            "UPDATE content_item SET published_at = $2::date + interval '12 hours',
                    updated_at = $2::date + interval '12 hours' WHERE id = $1::uuid",
        )
        .bind(id)
        .bind(day)
        .execute(&a.db)
        .await
        .unwrap();
    }
    a.publish(
        "page",
        "Lists",
        "/lists",
        json!({}),
        json!([{"type": "listing", "values": {"heading": "Changed", "listing": "changed"}}]),
    )
    .await;
    // The listing shows one item a page: its title and when it last changed.
    async fn row(a: &App, page: u32) -> (String, String) {
        let r = a
            .ok(
                "GET",
                &format!("/api/v1/listings/changed/results?page={page}"),
                None,
            )
            .await;
        let cells = &r["items"][0]["cells"];
        (
            cells[0]["text"].as_str().unwrap().to_owned(),
            cells[1]["text"].as_str().unwrap().to_owned(),
        )
    }
    let first = ("Newer notice".to_owned(), "Jun 9, 2026".to_owned());
    let second = ("Older notice".to_owned(), "Mar 2, 2026".to_owned());
    assert_eq!(row(&a, 1).await, first);
    assert_eq!(row(&a, 2).await, second);

    // A draft of the older page, saved now: `updated_at` moves, what is live does not.
    a.ok(
        "PUT",
        &format!("/api/v1/content/{older}/draft"),
        Some(json!({"values": {"title": "Older notice, rewritten",
                               "summary": "<p>A notice.</p>"},
                    "sections": []})),
    )
    .await;
    assert_eq!(row(&a, 1).await, first);
    assert_eq!(row(&a, 2).await, second);
    // The second page of the listing is drawn for each request: still the older page, dated
    // when it went live.
    let drawn = a.page("/lists?page=2").await;
    assert!(drawn.body.contains("Older notice"), "{}", drawn.body);
    assert!(
        drawn
            .body
            .contains("<time datetime=\"2026-03-02\">Mar 2, 2026</time>"),
        "{}",
        drawn.body
    );
    assert!(!drawn.body.contains("rewritten") && !drawn.body.contains("Newer notice"));
}

/// A public listing sorted by title follows the titles visitors read. A draft saved with a new
/// title moves nothing; publishing it does; a page taken off the site leaves the list. The
/// order comes from `content_item.published_title` (update 1080), which the database keeps
/// with the published revision.
#[tokio::test]
async fn a_public_listing_sorted_by_title_follows_what_is_live() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    for (label, sort) in [("By title", "title"), ("By title backwards", "title_desc")] {
        a.ok(
            "POST",
            "/api/v1/listings",
            Some(json!({"label": label, "content_type": "news", "sort": sort,
                        "per_page": 10, "fields": ["title"]})),
        )
        .await;
    }
    let summary = json!({"summary": "<p>A notice.</p>"});
    let apple = a
        .publish("news", "Apple notice", "/apple", summary.clone(), json!([]))
        .await;
    let mango = a
        .publish("news", "Mango notice", "/mango", summary.clone(), json!([]))
        .await;
    let zebra = a
        .publish("news", "Zebra notice", "/zebra", summary.clone(), json!([]))
        .await;
    a.publish(
        "page",
        "Lists",
        "/lists",
        json!({}),
        json!([{"type": "listing", "values": {"heading": "By title", "listing": "by_title"}}]),
    )
    .await;
    async fn titles(a: &App, listing: &str) -> Vec<String> {
        let r = a
            .ok("GET", &format!("/api/v1/listings/{listing}/results"), None)
            .await;
        r["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["title"].as_str().unwrap().to_owned())
            .collect()
    }
    /// The order the page shows the titles in.
    async fn drawn(a: &App) -> Vec<String> {
        let body = a.page("/lists").await.body;
        let mut found: Vec<(usize, &str)> = [
            "Apple notice",
            "Mango notice",
            "Zebra notice",
            "Zucchini notice",
        ]
        .into_iter()
        .filter_map(|t| body.find(&format!(">{t}</a>")).map(|at| (at, t)))
        .collect();
        found.sort();
        found.into_iter().map(|(_, t)| t.to_owned()).collect()
    }
    async fn stored(a: &App, id: &str) -> (String, Option<String>) {
        sqlx::query_as("SELECT title, published_title FROM content_item WHERE id = $1::uuid")
            .bind(id)
            .fetch_one(&a.db)
            .await
            .unwrap()
    }
    let az = ["Apple notice", "Mango notice", "Zebra notice"];
    assert_eq!(titles(&a, "by_title").await, az);
    assert_eq!(
        titles(&a, "by_title_backwards").await,
        ["Zebra notice", "Mango notice", "Apple notice"]
    );
    assert_eq!(drawn(&a).await, az);

    // A draft with a new title: the item's own title follows it, the list does not.
    a.ok(
        "PUT",
        &format!("/api/v1/content/{apple}/draft"),
        Some(
            json!({"values": {"title": "Zucchini notice", "summary": "<p>A notice.</p>"},
                    "sections": []}),
        ),
    )
    .await;
    assert_eq!(
        stored(&a, &apple).await,
        ("Zucchini notice".into(), Some("Apple notice".into()))
    );
    assert_eq!(titles(&a, "by_title").await, az);
    assert_eq!(
        titles(&a, "by_title_backwards").await,
        ["Zebra notice", "Mango notice", "Apple notice"]
    );
    assert_eq!(drawn(&a).await, az);

    // Published: it moves to where its new title belongs, in the list and on the page.
    a.ok(
        "POST",
        &format!("/api/v1/content/{apple}/transitions"),
        Some(json!({"action": "publish"})),
    )
    .await;
    let moved = ["Mango notice", "Zebra notice", "Zucchini notice"];
    assert_eq!(
        stored(&a, &apple).await,
        ("Zucchini notice".into(), Some("Zucchini notice".into()))
    );
    assert_eq!(titles(&a, "by_title").await, moved);
    assert_eq!(
        titles(&a, "by_title_backwards").await,
        ["Zucchini notice", "Zebra notice", "Mango notice"]
    );
    assert_eq!(drawn(&a).await, moved);

    // Unpublished, or in the trash: out of the list. An unpublished item has no published
    // title; one in the trash keeps its published revision, and its title with it.
    a.ok(
        "POST",
        &format!("/api/v1/content/{mango}/transitions"),
        Some(json!({"action": "unpublish"})),
    )
    .await;
    assert_eq!(stored(&a, &mango).await, ("Mango notice".into(), None));
    assert_eq!(
        titles(&a, "by_title").await,
        ["Zebra notice", "Zucchini notice"]
    );
    a.ok("POST", &format!("/api/v1/content/{zebra}/trash"), None)
        .await;
    assert_eq!(titles(&a, "by_title").await, ["Zucchini notice"]);
    assert_eq!(drawn(&a).await, ["Zucchini notice"]);
    assert_eq!(
        stored(&a, &zebra).await,
        ("Zebra notice".into(), Some("Zebra notice".into()))
    );
    a.ok("POST", &format!("/api/v1/content/{zebra}/untrash"), None)
        .await;
    assert_eq!(
        titles(&a, "by_title").await,
        ["Zebra notice", "Zucchini notice"]
    );

    // A preview of any status lists drafts too, each by the title the row shows: the live
    // title of a published page, the latest of one that is not.
    a.ok(
        "PUT",
        &format!("/api/v1/content/{zebra}/draft"),
        Some(
            json!({"values": {"title": "Aardvark notice", "summary": "<p>A notice.</p>"},
                    "sections": []}),
        ),
    )
    .await;
    let r = a
        .ok(
            "POST",
            "/api/v1/listing-preview",
            Some(
                json!({"label": "Any", "content_type": "news", "sort": "title",
                        "filters": {"status": "any"}, "fields": ["title"]}),
            ),
        )
        .await;
    let any: Vec<&str> = r["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["title"].as_str().unwrap())
        .collect();
    assert_eq!(
        any,
        ["Mango notice", "Zebra notice", "Zucchini notice"],
        "{r}"
    );

    // The database keeps the column whoever sets the published revision: here a statement of
    // its own, as an import or the scheduler would make.
    sqlx::query("UPDATE content_item SET published_revision_id = NULL, status = 'draft' WHERE id = $1::uuid")
        .bind(&zebra)
        .execute(&a.db)
        .await
        .unwrap();
    assert_eq!(stored(&a, &zebra).await.1, None);
    sqlx::query(
        "UPDATE content_item SET published_revision_id =
                (SELECT id FROM content_revision WHERE item_id = $1::uuid AND number = 1)
          WHERE id = $1::uuid",
    )
    .bind(&zebra)
    .execute(&a.db)
    .await
    .unwrap();
    assert_eq!(stored(&a, &zebra).await.1.as_deref(), Some("Zebra notice"));
    // And no live item is without one.
    let missing: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM content_item i JOIN content_revision r ON r.id = i.published_revision_id
          WHERE i.published_title IS DISTINCT FROM r.title",
    )
    .fetch_one(&a.db)
    .await
    .unwrap();
    assert_eq!(missing, 0);
}

/// Rows written before their revision (a seed, an import: the foreign key is deferred) have
/// the published revision's title once the transaction commits, and rows that are not
/// published have none.
#[tokio::test]
async fn published_title_is_kept_for_items_written_before_their_revision() {
    let db = crate::db::test_database().await;
    crate::content::seed::seed_items(&db, 60, &[Uuid::nil()], "pt")
        .await
        .unwrap();
    let (live, wrong, extra): (i64, i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE i.published_revision_id IS NOT NULL),
                count(*) FILTER (WHERE i.published_revision_id IS NOT NULL
                                   AND i.published_title IS DISTINCT FROM r.title),
                count(*) FILTER (WHERE i.published_revision_id IS NULL
                                   AND i.published_title IS NOT NULL)
           FROM content_item i LEFT JOIN content_revision r ON r.id = i.published_revision_id",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(live > 0, "the seed publishes some");
    assert_eq!((wrong, extra), (0, 0));

    // A page with a newer draft, written item first: the item's own title is the draft's, so
    // the row cannot say what is live. At commit the published revision does.
    let (item, live_rev, draft_rev) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let mut tx = db.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO content_item (id, site_id, type, status, title, path, latest_revision_id,
                                   published_revision_id, published_at, revision_count,
                                   created_by, updated_by)
         VALUES ($1, (SELECT id FROM site LIMIT 1), 'page', 'in_review', 'Winter parking ban',
                 '/winter-parking-ban', $3, $2, now(), 2, $4, $4)",
    )
    .bind(item)
    .bind(live_rev)
    .bind(draft_rev)
    .bind(Uuid::nil())
    .execute(&mut *tx)
    .await
    .unwrap();
    for (n, (rev, title)) in [
        (live_rev, "Winter parking"),
        (draft_rev, "Winter parking ban"),
    ]
    .into_iter()
    .enumerate()
    {
        sqlx::query(
            "INSERT INTO content_revision (id, item_id, number, title, field_values, sections, author_id)
             VALUES ($1, $2, $3, $4, jsonb_build_object('title', $4), '[]'::jsonb, $5)",
        )
        .bind(rev)
        .bind(item)
        .bind(n as i32 + 1)
        .bind(title)
        .bind(Uuid::nil())
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    let (title, published): (String, Option<String>) =
        sqlx::query_as("SELECT title, published_title FROM content_item WHERE id = $1")
            .bind(item)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(title, "Winter parking ban");
    assert_eq!(published.as_deref(), Some("Winter parking"));
}

/// Drag to reorder (sort.js): the lists say where a drop is saved, and the arrange APIs they
/// name do what a drop sends. Rows open for editing switch it off.
#[tokio::test]
async fn lists_offer_drag_and_the_api_keeps_a_drop() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    let one = a
        .ok(
            "POST",
            "/api/v1/menus/main/links",
            Some(json!({"label": "Services", "url": "/services"})),
        )
        .await;
    let two = a
        .ok(
            "POST",
            "/api/v1/menus/main/links",
            Some(json!({"label": "Permits", "url": "/permits"})),
        )
        .await;
    let page = a.get("/admin/structure/menus/main").await.body;
    assert!(
        page.contains(r#"data-sort="/api/v1/menus/main/link-order" data-sort-depth="1""#),
        "{page}"
    );
    assert!(page.contains(r#"data-sort-name="Permits" data-depth="0""#));
    assert!(page.contains(r#"class="grip" aria-hidden="true""#));
    assert!(page.contains("/assets/sort."));
    assert!(page.contains(r#"id="menu-preview" data-sort-also"#));
    // A drop of Permits to the right of Services: one placement, as the script sends it.
    a.ok(
        "PUT",
        "/api/v1/menus/main/link-order",
        Some(json!({"placements": [{"id": two["id"], "parent_id": one["id"], "position": 1}]})),
    )
    .await;
    let page = a.get("/admin/structure/menus/main").await.body;
    assert!(
        page.contains(r#"data-sort-name="Permits" data-depth="1""#),
        "{page}"
    );
    let editing = a
        .get(&format!(
            "/admin/structure/menus/main?edit={}",
            one["id"].as_str().unwrap()
        ))
        .await
        .body;
    assert!(
        !editing.contains("data-sort=\""),
        "no drag while a link is open"
    );

    // The keyboard path: Edit, Place to the top level, Save. The line under the list says it.
    let r = a
        .post(
            &format!(
                "/admin/structure/menus/main/links/{}",
                two["id"].as_str().unwrap()
            ),
            "link-label=Permits&link-url=&link-parent=&link-position=1",
        )
        .await;
    assert!(r.location.contains("&moved="), "{}", r.location);
    let page = a.get(&r.location).await.body;
    assert!(
        page.contains(r#"id="links-msg" role="status">Permits moved to 2 of 2."#),
        "{page}"
    );

    let (permits, building) = topics(&a).await;
    let terms = a.get("/admin/structure/taxonomies/topics").await.body;
    assert!(
        terms.contains(r#"data-sort="/api/v1/vocabularies/topics/term-order""#),
        "{terms}"
    );
    assert!(terms.contains(&format!(r#"data-sort-id="{building}""#)));
    a.ok(
        "PUT",
        "/api/v1/vocabularies/topics/term-order",
        Some(json!({"placements": [{"id": building, "parent_id": null, "position": 1}]})),
    )
    .await;
    let v = a.ok("GET", "/api/v1/vocabularies/topics", None).await;
    assert_eq!(v["terms"][0]["id"], json!(building));
    assert_eq!(v["terms"][1]["id"], json!(permits));
    assert!(
        !a.get("/admin/structure/taxonomies/topics?add=1")
            .await
            .body
            .contains("data-sort=\"")
    );

    // The page frame's blocks reorder in the page's own form.
    let frame = a
        .get("/admin/structure/page-frame?region=footer")
        .await
        .body;
    assert!(
        frame.contains(r#"id="blocks""#) && frame.contains(r#"data-sort="form""#),
        "{frame}"
    );
    assert!(frame.contains("data-sort-pos"));
}

/// S12 related content: a rule that keeps items sharing a term with the page the listing is on,
/// never that page; the API and the builder run it as on a page; pages are rebuilt when a
/// related item is published.
#[tokio::test]
async fn listings_show_related_content() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    let (permits, building) = topics(&a).await;
    let other = a
        .ok(
            "POST",
            "/api/v1/vocabularies/topics/terms",
            Some(json!({"name": "Parks"})),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    a.ok(
        "POST",
        "/api/v1/listings",
        Some(json!({"label": "Related", "content_type": "page",
                    "filters": {"rules": [{"kind": "related"}]},
                    "sort": "title", "fields": ["title"]})),
    )
    .await;
    let section =
        json!([{"type": "listing", "values": {"heading": "Related", "listing": "related"}}]);
    let fees = a
        .publish(
            "page",
            "Permit fees",
            "/permit-fees",
            json!({"topics": [permits]}),
            section.clone(),
        )
        .await;
    a.publish(
        "page",
        "Apply for a permit",
        "/apply",
        json!({"topics": [permits, building]}),
        json!([]),
    )
    .await;
    a.publish(
        "page",
        "Building inspections",
        "/inspections",
        json!({"topics": [building]}),
        json!([]),
    )
    .await;
    a.publish(
        "page",
        "Park hours",
        "/parks",
        json!({"topics": [other]}),
        section.clone(),
    )
    .await;
    a.publish("page", "No topics", "/none", json!({}), section.clone())
        .await;

    let p = a.page("/permit-fees").await;
    assert_eq!(p.status, StatusCode::OK);
    let related = p
        .body
        .split("aria-labelledby")
        .nth(1)
        .unwrap_or("")
        .to_owned();
    assert!(related.contains("Apply for a permit"), "{}", p.body);
    assert!(
        !related.contains(">Permit fees<"),
        "never the page itself: {}",
        p.body
    );
    assert!(!related.contains("Park hours") && !related.contains("Building inspections"));
    let p = a.page("/none").await;
    assert!(
        p.body.contains("Nothing here yet."),
        "no terms, nothing related"
    );
    let p = a.page("/parks").await;
    assert!(p.body.contains("Nothing here yet."), "{}", p.body);

    // A new page sharing the term rebuilds the pages that list related content of its type.
    assert!(a.stored("/permit-fees").await);
    a.publish(
        "page",
        "Permit appeals",
        "/appeals",
        json!({"topics": [permits]}),
        json!([]),
    )
    .await;
    assert!(!a.stored("/permit-fees").await, "invalidated");
    assert!(a.page("/permit-fees").await.body.contains("Permit appeals"));

    // The API runs it as on a given page, or the newest page with a term.
    let titles = |r: &Value| -> Vec<String> {
        r["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["title"].as_str().unwrap().to_owned())
            .collect()
    };
    let r = a
        .ok(
            "GET",
            &format!("/api/v1/listings/related/results?item={fees}"),
            None,
        )
        .await;
    assert_eq!(titles(&r), ["Apply for a permit", "Permit appeals"]);
    assert_eq!(r["as_on"]["title"], "Permit fees");
    let r = a
        .ok(
            "POST",
            "/api/v1/listing-preview",
            Some(json!({"label": "R", "filters": {"rules": [{"kind": "related"}]}, "fields": ["title"], "sort": "title"})),
        )
        .await;
    assert_eq!(
        r["as_on"]["title"], "Permit appeals",
        "the newest with a term"
    );
    assert_eq!(titles(&r), ["Apply for a permit", "Permit fees"]);
    let l = a.ok("GET", "/api/v1/listings", None).await;
    assert!(
        l["items"][0]["shows"]
            .as_str()
            .unwrap()
            .contains("sharing a term with the page"),
        "{l}"
    );

    // The builder offers it, shows it without a value, and previews as on an example.
    let r = a
        .get("/admin/structure/listings/related?draft=1&label=Related&type=page&status=published&sort=title&per_page=10&field=title&field_pos=1&rule_kind=term&rule_value=&then=add_rule&new_rule=related")
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(
        r.body
            .contains("<b>Shares a term</b> with the page it is on")
    );
    assert!(
        r.body
            .contains("Preview shows what appears on \u{201c}Permit appeals\u{201d}.")
    );
    assert!(!r.body.contains("value=\"related\">Shares"), "offered once");
    let r = a
        .post(
            "/admin/structure/listings/related",
            "label=Related&type=page&status=published&rule_kind=related&rule_value=&sort=title&per_page=10&field=title&field_pos=1",
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let l = a.ok("GET", "/api/v1/listings/related", None).await;
    assert_eq!(l["filters"]["rules"], json!([{"kind": "related"}]));
}

/// The alert bar: set over the API (and the screen), drawn at the top of every public page as
/// plain HTML, every stored page dropped when it changes, starts or ends; taken down again.
#[tokio::test]
async fn the_alert_bar_shows_on_every_page_on_time() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    a.publish("page", "Parking", "/parking", json!({}), json!([]))
        .await;
    a.publish("page", "Parks", "/parks", json!({}), json!([]))
        .await;
    assert!(!a.page("/parking").await.body.contains("site-alert"));
    assert!(a.stored("/parking").await && a.stored("/parks").await);

    // Refused: no words, a link with no words, an end in the past.
    for (body, path) in [
        (json!({"message": " "}), "message"),
        (
            json!({"message": "m", "link_url": "/winter-parking"}),
            "link_text",
        ),
        (
            json!({"message": "m", "ends_at": "2020-01-01T00:00:00Z"}),
            "ends_at",
        ),
    ] {
        let r = a.api("PUT", "/api/v1/alert", Some(body)).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
        assert!(
            r.body.contains(&format!("\"path\":\"{path}\"")),
            "{}",
            r.body
        );
    }

    let r = a
        .ok(
            "PUT",
            "/api/v1/alert",
            Some(json!({"message": "Snow emergency: no parking on Front Street.",
                        "link_url": "/parking", "link_text": "Parking rules", "severity": "urgent"})),
        )
        .await;
    assert_eq!(r["showing"], true);
    assert!(
        !a.stored("/parking").await && !a.stored("/parks").await,
        "every page dropped"
    );
    let p = a.page("/parks").await.body;
    assert!(
        p.contains("<section class=\"site-alert site-alert-urgent\" aria-label=\"Urgent notice\">"),
        "{p}"
    );
    assert!(p.contains(
        "<strong>Urgent: Snow emergency: no parking on Front Street.</strong> <a href=\"/parking\">Parking rules</a>"
    ));
    assert!(!p.contains("role=\"alert\""), "a static page");
    let at = |s: &str| p.find(s).unwrap();
    assert!(at("site-alert") < at("<header"), "first on the page");
    assert!(crate::theme::browser_sized_targets(&p), "still no CSS");

    // Starts tomorrow: pages lose it now, and a job is queued for the start and the end.
    let start = (chrono::Utc::now() + chrono::Duration::days(1)).to_rfc3339();
    let end = (chrono::Utc::now() + chrono::Duration::days(2)).to_rfc3339();
    let r = a
        .ok(
            "PUT",
            "/api/v1/alert",
            Some(json!({"message": "Offices close at noon.", "starts_at": start, "ends_at": end})),
        )
        .await;
    assert_eq!(r["showing"], false);
    assert!(!a.page("/parks").await.body.contains("site-alert"));
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM job WHERE kind = 'alert.edge'")
        .fetch_one(&a.db)
        .await
        .unwrap();
    assert_eq!(queued, 2, "one for the start, one for the end");
    // The start comes: the job drops the stored pages and they are drawn with it.
    sqlx::query("UPDATE site_alert SET starts_at = now() - interval '1 minute'")
        .execute(&a.db)
        .await
        .unwrap();
    sqlx::query("UPDATE job SET run_at = now() WHERE kind = 'alert.edge'")
        .execute(&a.db)
        .await
        .unwrap();
    assert!(a.stored("/parks").await);
    let h = crate::theme::alert::handlers(crate::jobs::Handlers::new());
    assert_eq!(crate::jobs::drain(&a.db, &h).await.unwrap(), 2);
    assert!(!a.stored("/parks").await);
    let p = a.page("/parks").await.body;
    assert!(
        p.contains(
            "aria-label=\"Notice\">\n  <p><strong>Notice:</strong> Offices close at noon. <span class=\"alert-time\">Posted "
        ),
        "{p}"
    );

    // The screen shows it and needs content.publish.
    let r = a.get("/admin/structure/alert-bar").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(
        r.body.contains("Offices close at noon.") && r.body.contains("Showing on every page until")
    );
    let r = a
        .post(
            "/admin/structure/alert-bar",
            "message=&severity=info&link_url=&link_text=&starts_on=&starts_at=08:00&ends_on=nope&ends_at=17:00",
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("The alert bar was not saved. Fix these:"));
    assert!(r.body.contains("href=\"#ends_on\""), "{}", r.body);
    // S19-error (alert bar): the summary names the field; the message beside it does not repeat it.
    assert!(
        r.body.contains(">Ends: Enter the day as year-month-day"),
        "{}",
        r.body
    );
    assert!(
        r.body.contains("</span>Enter the day as year-month-day"),
        "{}",
        r.body
    );
    let r = a
        .post(
            "/admin/structure/alert-bar",
            "message=&severity=info&link_url=&link_text=&starts_on=&starts_at=&ends_on=&ends_at=",
        )
        .await;
    assert!(
        r.body
            .contains(">Notice: Write the notice visitors will see."),
        "{}",
        r.body
    );
    assert!(
        r.body
            .contains("</span>Write the notice visitors will see."),
        "{}",
        r.body
    );
    // A day with no time is asked for, not mistaken for a bad day.
    let r = a
        .post(
            "/admin/structure/alert-bar",
            "message=Closed.&severity=info&link_url=&link_text=&starts_on=2030-01-01&starts_at=&ends_on=&ends_at=",
        )
        .await;
    assert!(
        r.body.contains("Choose a time as well as the day."),
        "{}",
        r.body
    );
    let r = a
        .post(
            "/admin/structure/alert-bar",
            "message=Library+closed+today.&severity=info&link_url=&link_text=&starts_on=&starts_at=08:00&ends_on=&ends_at=17:00",
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert!(
        a.page("/parks")
            .await
            .body
            .contains("Library closed today.")
    );
    let r = a.post("/admin/structure/alert-bar/clear", "").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(!a.page("/parks").await.body.contains("site-alert"));
    assert_eq!(
        a.ok("GET", "/api/v1/alert", None).await["alert"],
        Value::Null
    );
}

/// C10 over the API: "Unpublish on" takes the page down through the job queue; the title for
/// search and the sharing image reach the page's head; the site's default image fills in.
#[tokio::test]
async fn page_settings_unpublish_on_and_share() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    let id = a
        .publish("page", "Winter parking", "/winter", json!({}), json!([]))
        .await;
    let soon = (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339();
    let r = a
        .ok(
            "PATCH",
            &format!("/api/v1/content/{id}/settings"),
            Some(
                json!({"unpublish_at": soon, "search_title": "Winter parking rules | Port Alder"}),
            ),
        )
        .await;
    assert!(r["unpublish_at"].is_string());
    let p = a.page("/winter").await.body;
    assert!(
        p.contains("<title>Winter parking rules | Port Alder</title>"),
        "{p}"
    );
    assert!(p.contains("<meta property=\"og:title\" content=\"Winter parking\">"));
    assert!(!p.contains("og:image"), "no image anywhere yet");
    // Too long a title; a past time; something that is not an image.
    for (body, path) in [
        (json!({"search_title": "x".repeat(61)}), "search_title"),
        (
            json!({"unpublish_at": "2020-01-01T00:00:00Z"}),
            "unpublish_at",
        ),
        (json!({"share_image": Uuid::now_v7()}), "share_image"),
    ] {
        let r = a
            .api(
                "PATCH",
                &format!("/api/v1/content/{id}/settings"),
                Some(body),
            )
            .await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
        assert!(
            r.body.contains(&format!("\"path\":\"{path}\"")),
            "{}",
            r.body
        );
    }
    // The time comes: the job unpublishes it.
    let job: i64 = sqlx::query_scalar("SELECT count(*) FROM job WHERE kind = 'content.unpublish'")
        .fetch_one(&a.db)
        .await
        .unwrap();
    assert_eq!(job, 1);
    sqlx::query(
        "UPDATE content_item SET unpublish_at = now() - interval '1 second' WHERE path = '/winter'",
    )
    .execute(&a.db)
    .await
    .unwrap();
    sqlx::query("UPDATE job SET run_at = now() WHERE kind = 'content.unpublish'")
        .execute(&a.db)
        .await
        .unwrap();
    let h = crate::content::page::handlers(crate::jobs::Handlers::new());
    assert_eq!(crate::jobs::drain(&a.db, &h).await.unwrap(), 1);
    assert_eq!(a.page("/winter").await.status, StatusCode::NOT_FOUND);
    let v = a.ok("GET", &format!("/api/v1/content/{id}"), None).await;
    assert_eq!(v["status"], "draft");
    assert_eq!(v["unpublish_at"], Value::Null);

    // Unpublishing by hand clears a pending date; a job for an old time does nothing.
    let id2 = a
        .publish("page", "Fees", "/fees", json!({}), json!([]))
        .await;
    a.ok(
        "PATCH",
        &format!("/api/v1/content/{id2}/settings"),
        Some(json!({"unpublish_at": soon})),
    )
    .await;
    a.ok(
        "POST",
        &format!("/api/v1/content/{id2}/transitions"),
        Some(json!({"action": "unpublish"})),
    )
    .await;
    let v = a.ok("GET", &format!("/api/v1/content/{id2}"), None).await;
    assert_eq!(v["unpublish_at"], Value::Null);
    assert!(
        !crate::content::page::unpublish_due(&a.db, Uuid::parse_str(&id2).unwrap())
            .await
            .unwrap()
    );

    // Sharing images: the page's own, else the site's default (T01).
    let img: Uuid = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO media (id, site_id, kind, filename, mime, ext, size, sha256, width, height, alt_text, uploaded_by)
         VALUES ($1, (SELECT id FROM site LIMIT 1), 'image', 'harbour.jpg', 'image/jpeg', 'jpg', 10, $2, 1200, 630, 'The harbour', $3)",
    )
    .bind(img)
    .bind("ab".repeat(32))
    .bind(a.editor)
    .execute(&a.db)
    .await
    .unwrap();
    let other = a
        .publish("page", "Harbour", "/harbour", json!({}), json!([]))
        .await;
    a.ok(
        "PATCH",
        &format!("/api/v1/content/{other}/settings"),
        Some(json!({"share_image": img})),
    )
    .await;
    let p = a.page("/harbour").await.body;
    assert!(
        p.contains("<meta property=\"og:image\" content=\"http"),
        "{p}"
    );
    assert!(p.contains("<meta property=\"og:image:alt\" content=\"The harbour\">"));
    assert!(p.contains("summary_large_image"));
    a.publish("page", "Plain", "/plain", json!({}), json!([]))
        .await;
    assert!(!a.page("/plain").await.body.contains("og:image\""));
    let mut b: crate::settings::store::Basics = crate::settings::store::get(&a.db).await;
    b.share_image = Some(img);
    crate::settings::store::put(&a.db, &b, a.editor)
        .await
        .unwrap();
    let mut c = a.db.acquire().await.unwrap();
    crate::content::render::invalidate(&mut c, None, &[crate::theme::SITE_SHARE_KEY.to_owned()])
        .await
        .unwrap()
        .send();
    assert!(
        a.page("/plain").await.body.contains("og:image\" content="),
        "the site's default"
    );
}

/// C03 Move over the API: pages go under another address, keeping their last part, with a
/// redirect from the old address; a taken address is reported and the rest still move.
#[tokio::test]
async fn pages_move_under_another_address() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    let fees = a
        .publish(
            "page",
            "Permit fees",
            "/news/permit-fees",
            json!({}),
            json!([]),
        )
        .await;
    let hours = a
        .publish("page", "Hours", "/news/hours", json!({}), json!([]))
        .await;
    a.publish("page", "Old hours", "/services/hours", json!({}), json!([]))
        .await;
    let r = a
        .ok(
            "POST",
            "/api/v1/content/move",
            Some(json!({"ids": [fees, hours], "parent": "/services"})),
        )
        .await;
    assert_eq!(r["items"][0]["to"], "/services/permit-fees");
    assert_eq!(r["items"][0]["error"], "");
    assert!(
        r["items"][1]["error"]
            .as_str()
            .unwrap()
            .contains("already used"),
        "{r}"
    );
    assert_eq!(a.page("/services/permit-fees").await.status, StatusCode::OK);
    assert_eq!(
        a.page("/news/permit-fees").await.status,
        StatusCode::MOVED_PERMANENTLY
    );
    let r = a
        .api(
            "POST",
            "/api/v1/content/move",
            Some(json!({"ids": [fees], "parent": "/Not Valid"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    // The bulk bar's Move asks for the address in its dialog, then moves.
    // The picker: search for a page, or Top level; the typed address stays for no script.
    let r = a
        .get(&format!(
            "/admin/content?confirm=move&ids={fees}&under_q=old+hou"
        ))
        .await;
    assert!(
        r.body.contains("Move \u{201c}Permit fees\u{201d}?"),
        "{}",
        r.body
    );
    assert!(r.body.contains("Move it under") && r.body.contains("Top level"));
    assert!(
        r.body
            .contains("<b>Old hours</b><span class=\"mono\">/services/hours</span>"),
        "{}",
        r.body
    );
    assert!(r.body.contains("Or type an address"));
    assert!(r.body.contains("1 page matches."), "{}", r.body);
    let r = a
        .get(&format!(
            "/admin/content?confirm=move&ids={fees}&under_q=zzqq"
        ))
        .await;
    assert!(r.body.contains("No page is called that."), "{}", r.body);
    // Chosen: the place, Change, and the new address.
    let r = a
        .get(&format!(
            "/admin/content?confirm=move&ids={fees}&parent=%2Fpermits"
        ))
        .await;
    assert!(
        r.body.contains("New address") && r.body.contains("/permits/permit-fees"),
        "{}",
        r.body
    );
    assert!(r.body.contains("Was /services/permit-fees."), "{}", r.body);
    assert!(r.body.contains(">Move page<"));
    // A bad typed address: the picker again, the problem beside the field.
    let r = a
        .get(&format!(
            "/admin/content?confirm=move&ids={fees}&parent=%2FNot+Valid"
        ))
        .await;
    assert!(
        r.body.contains("aria-invalid=\"true\"") && r.body.contains("Use lower case"),
        "{}",
        r.body
    );
    let r = a
        .post(
            "/admin/content/bulk",
            &format!("op=move&ids={fees}&back=&parent=%2Fpermits"),
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(
        r.location.contains("done=move&ok=1&failed=0"),
        "{}",
        r.location
    );
    assert_eq!(a.page("/permits/permit-fees").await.status, StatusCode::OK);
}

/// T07 template editing over the API: placeholders checked, preview, save, reset; the
/// sender uses the edited words.
#[tokio::test]
async fn email_templates_edit_preview_and_reset() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    let r = a.ok("GET", "/api/v1/email-templates", None).await;
    assert_eq!(r["items"].as_array().unwrap().len(), 3);
    assert_eq!(r["items"][0]["edited"], false);
    let r = a
        .api(
            "PUT",
            "/api/v1/email-templates/invitation",
            Some(json!({"subject": "Join {site}", "body": "Hello {name}"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        r.body.contains("This email has no {name} placeholder"),
        "{}",
        r.body
    );
    assert!(r.body.contains("Keep {link} in the email"), "{}", r.body);
    let r = a
        .ok(
            "POST",
            "/api/v1/email-templates/reset/preview",
            Some(json!({"subject": "Reset for {site}", "body": "Go here: {link}"})),
        )
        .await;
    assert_eq!(r["subject"], "Reset for Port Alder");
    let r = a
        .ok(
            "PUT",
            "/api/v1/email-templates/reset",
            Some(json!({"subject": "Your {site} sign-in", "body": "New password: {link}\nWithin {minutes} minutes."})),
        )
        .await;
    assert_eq!(r["edited"], true);
    let (subject, body) = crate::auth::templates::render(
        &a.db,
        "reset",
        &[
            ("site", "Harbour"),
            ("link", "https://x/reset/1"),
            ("minutes", "30"),
        ],
    )
    .await;
    assert_eq!(subject, "Your Harbour sign-in");
    assert_eq!(
        body,
        "New password: https://x/reset/1\nWithin 30 minutes.\n"
    );
    let r = a.ok("DELETE", "/api/v1/email-templates/reset", None).await;
    assert_eq!(r["edited"], false);
    let (subject, _) = crate::auth::templates::render(&a.db, "reset", &[("site", "Harbour")]).await;
    assert_eq!(subject, "Reset your sign-in for Harbour");
    assert_eq!(
        a.api("GET", "/api/v1/email-templates/nope", None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    // Without settings.change: refused in the service.
    let r = a
        .send(
            Request::builder()
                .method("GET")
                .uri("/api/v1/email-templates")
                .header(
                    crate::content::actor::PRINCIPAL_HEADER,
                    a.editor.to_string(),
                )
                .header(crate::content::actor::PERMISSIONS_HEADER, "content.view")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

/// public-alert-page_375 (Bauhaus, owed-site check): "Related" on About Port Alder listed About
/// Port Alder. A page never lists itself, in a Related links section or a related listing.
#[tokio::test]
async fn a_page_never_lists_itself_as_related() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    let links = |extra: Value| {
        let mut l = vec![json!({"url": "/about", "title": "About Port Alder"})];
        if !extra.is_null() {
            l.push(extra);
        }
        json!([{"type": "related_links", "values": {"heading": "Related", "links": l}}])
    };
    a.publish(
        "page",
        "About Port Alder",
        "/about",
        json!({}),
        links(json!({"url": "/contact", "title": "Contact the town"})),
    )
    .await;
    a.publish("page", "Contact", "/contact", json!({}), links(Value::Null))
        .await;
    a.publish("page", "Fees", "/fees", json!({}), links(Value::Null))
        .await;
    let about = a.page("/about").await.body;
    let related = about
        .split("class=\"related-links\"")
        .nth(1)
        .expect("the section stays: it has another link");
    assert!(related.contains("Contact the town"), "{about}");
    assert!(
        !related.contains("About Port Alder"),
        "not the page itself: {about}"
    );
    let fees = a.page("/fees").await.body;
    assert!(
        fees.contains(">About Port Alder</a>"),
        "other pages keep it"
    );
    // Its only link is itself: no Related section at all.
    a.publish(
        "page",
        "Solo",
        "/solo",
        json!({}),
        json!([{"type": "related_links", "values": {"heading": "Related",
                 "links": [{"url": "/Solo/", "title": "Solo"}]}}]),
    )
    .await;
    assert!(!a.page("/solo").await.body.contains("related-links"));
}

impl App {
    /// A call as another principal, with only `permissions` (comma separated).
    async fn as_other(
        &self,
        who: Uuid,
        permissions: &str,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> Res {
        let mut r = Request::builder()
            .method(method)
            .uri(uri)
            .header(crate::content::actor::PRINCIPAL_HEADER, who.to_string())
            .header(crate::content::actor::PERMISSIONS_HEADER, permissions);
        let body = match body {
            Some(b) => {
                r = r.header("content-type", "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        self.send(r.body(body).unwrap()).await
    }

    async fn deps(&self, path: &str) -> Vec<String> {
        sqlx::query_scalar("SELECT unnest(dependencies) FROM rendered_page WHERE path = $1")
            .bind(path)
            .fetch_all(&self.db)
            .await
            .unwrap()
    }
}

/// A role and a person who holds it.
async fn person_in_role(db: &PgPool, slug: &str, name: &str) -> (Uuid, Uuid) {
    let role = Uuid::now_v7();
    let who = Uuid::now_v7();
    sqlx::query("INSERT INTO role (id, slug, name) VALUES ($1, $2, $3)")
        .bind(role)
        .bind(slug)
        .bind(name)
        .execute(db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'person')")
        .bind(who)
        .execute(db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO principal_role (principal_id, role_id) VALUES ($1, $2)")
        .bind(who)
        .bind(role)
        .execute(db)
        .await
        .unwrap();
    (role, who)
}

fn view_id(location: &str) -> String {
    location
        .split(['?', '&'])
        .find_map(|p| p.strip_prefix("view="))
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn saved_views_through_the_api() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    let (role, other) = person_in_role(&db, "editors", "Editors").await;

    let r = a
        .api(
            "POST",
            "/api/v1/content/views",
            Some(json!({"name": " ", "filters": {"status": "nope", "author": "you"}})),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    let problem = r.json();
    let paths: Vec<&str> = problem["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["name", "filters.status", "filters.author"]);

    let mine = a
        .ok(
            "POST",
            "/api/v1/content/views",
            Some(json!({"name": "My drafts", "filters": {"status": "draft", "author": "me"}})),
        )
        .await;
    assert_eq!(mine["filters"], json!({"status": "draft", "author": "me"}));
    assert_eq!(mine["mine"], true);
    let shared = a
        .ok(
            "POST",
            "/api/v1/content/views",
            Some(json!({"name": "Services, last 30 days", "role_id": role,
                        "filters": {"type": "page", "updated": "month"}})),
        )
        .await;
    assert_eq!(shared["role_name"], "Editors");
    let sid = shared["id"].as_str().unwrap();

    // Someone in the role sees the shared view only, and can't change it.
    let r = a
        .as_other(other, "content.view", "GET", "/api/v1/content/views", None)
        .await;
    let seen = r.json();
    let names: Vec<&str> = seen["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Services, last 30 days"]);
    assert_eq!(r.json()["items"][0]["mine"], false);
    let r = a
        .as_other(
            other,
            "content.view",
            "PUT",
            &format!("/api/v1/content/views/{sid}"),
            Some(json!({"name": "Mine now"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = a
        .as_other(
            other,
            "content.view",
            "DELETE",
            &format!("/api/v1/content/views/{sid}"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // The owner renames it and stops sharing it: gone for the role.
    let v = a
        .ok(
            "PUT",
            &format!("/api/v1/content/views/{sid}"),
            Some(json!({"name": "Recent pages", "role_id": null})),
        )
        .await;
    assert_eq!(v["name"], "Recent pages");
    assert_eq!(v["role_id"], Value::Null);
    assert_eq!(v["filters"], json!({"type": "page", "updated": "month"}));
    let r = a
        .as_other(other, "content.view", "GET", "/api/v1/content/views", None)
        .await;
    assert_eq!(r.json()["items"], json!([]));
    let r = a
        .as_other(
            other,
            "content.view",
            "GET",
            &format!("/api/v1/content/views/{sid}"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // Delete.
    let r = a
        .api("DELETE", &format!("/api/v1/content/views/{sid}"), None)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let all = a.ok("GET", "/api/v1/content/views", None).await;
    assert_eq!(all["items"].as_array().unwrap().len(), 1);

    // The tools are the routes.
    let reg = crate::mcp::registry::registry();
    for name in [
        "content.views.list",
        "content.views.create",
        "content.views.get",
        "content.views.update",
        "content.views.delete",
        "menus.page.get",
        "menus.page.set",
        "menus.page.remove",
    ] {
        assert!(reg.get(name).is_some(), "{name} is a tool");
    }
}

#[tokio::test]
async fn saved_views_on_the_content_list() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    let (role, other) = person_in_role(&db, "editors", "Editors").await;

    // The sheet's button carries the count when the status alone filters the list.
    let list = a.get("/admin/content?status=draft").await;
    assert!(list.body.contains("Show 0 items") && list.body.contains("data-sheet-result"));
    let list = a.get("/admin/content?status=draft&type=page").await;
    assert!(list.body.contains(">Show items<"));

    // C02 at 1440: Save view posts the filters in use.
    let list = a.get("/admin/content?status=draft&type=page").await;
    assert!(list.body.contains("Status: <b>Draft</b>"), "{}", list.body);
    assert!(list.body.contains("Save this view"));
    let r = a.post("/admin/content/views", "status=draft&name=").await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("Name the view"));
    assert!(
        r.body.contains("class=\"dd cl-save\" open"),
        "the panel stays open"
    );
    let r = a
        .post(
            "/admin/content/views",
            &format!("status=draft&type=page&name=Draft+pages&role={role}"),
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let id = view_id(&r.location);
    assert_eq!(
        r.location,
        format!("/admin/content?status=draft&type=page&view={id}&vdone=saved&vname=Draft%20pages")
    );
    let list = a.get(&r.location).await;
    assert!(
        list.body
            .contains("Saved the view \u{201c}Draft pages\u{201d}.")
    );
    assert!(
        list.body.contains(&format!(
            "href=\"/admin/content?status=draft&#38;type=page&#38;view={id}\" aria-current=\"true\""
        )),
        "the view's chip is current: {}",
        list.body
    );
    assert!(list.body.contains("Change this view"));
    assert!(list.body.contains("Every Editor sees this view"));
    // With views, the chips carry the values and the selects their labels only.
    assert!(list.body.contains("Type: <b>Page</b>"));
    assert!(!list.body.contains("Type: <strong>"));
    // The phone gets "Change view" for the viewer's own view.
    assert!(list.body.contains("class=\"cl-inuse cl-inuse-view\""));
    // A name already used is refused, in words that say so.
    let r = a
        .post("/admin/content/views", "status=archived&name=draft+pages")
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        r.body.contains(
            "You already have a view called \u{201c}draft pages\u{201d}. Use another name."
        ),
        "{}",
        r.body
    );
    assert!(r.body.contains("value=\"draft pages\""));
    // An emptied box stays empty, with its own message.
    let r = a
        .post("/admin/content/views", "status=archived&name=")
        .await;
    assert!(
        r.body.contains("Name the view")
            && r.body
                .contains("id=\"name\" name=\"name\" type=\"text\" value=\"\"")
    );
    // Someone in the role sees the shared view, without a way to change it.
    let r = a
        .send(
            Request::get(format!("/admin/content?status=draft&type=page&view={id}"))
                .header(crate::content::actor::PRINCIPAL_HEADER, other.to_string())
                .header(crate::content::actor::PERMISSIONS_HEADER, "content.view")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert!(
        r.body.contains("aria-current=\"true\"><svg"),
        "current for them too"
    );
    // They can't change it, but are told whose it is and can save their own copy.
    assert!(!r.body.contains("Change view"), "{}", r.body);
    assert!(r.body.contains("Save view"));
    assert!(
        r.body
            .contains("class=\"cl-shared-by\">Shared with Editors by ")
    );
    assert!(r.body.contains("(my copy)"));
    assert!(!r.body.contains("cl-save-delete"));
    assert!(list.body.contains("<title>Draft pages: Content"));
    // Other filters: the view is no longer current.
    let list = a
        .get(&format!(
            "/admin/content?status=archived&type=page&view={id}"
        ))
        .await;
    assert!(!list.body.contains("aria-current=\"true\"><svg"));
    assert!(list.body.contains("Save this view"));

    // C02 at 375: the sheet opens a view picked in it, over the fields it still shows.
    let r = a
        .post(
            "/admin/content/filters",
            &format!("was_view=&view={id}&status=archived"),
        )
        .await;
    assert_eq!(
        r.location,
        format!("/admin/content?status=draft&type=page&view={id}")
    );
    // The fields changed with the view kept: the filters win, without the view.
    let r = a
        .post(
            "/admin/content/filters",
            &format!("was_view={id}&view={id}&status=in_review&type=page"),
        )
        .await;
    assert_eq!(r.location, "/admin/content?status=in_review&type=page");
    let r = a
        .post(
            "/admin/content/filters",
            &format!("was_view={id}&view={id}&status=draft&type=page"),
        )
        .await;
    assert_eq!(
        r.location,
        format!("/admin/content?status=draft&type=page&view={id}")
    );
    // Save as a view from the sheet; without a name the sheet stays open with the problem.
    let r = a
        .post(
            "/admin/content/filters",
            "was_view=&view=&status=in_review&save=on&name=&role=",
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("sheet-open") && r.body.contains("c02-name-error"));
    let r = a
        .post(
            "/admin/content/filters",
            "was_view=&view=&status=in_review&save=on&name=Waiting&role=",
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(r.location.contains("vdone=saved&vname=Waiting"));
    let list = a.get("/admin/content").await;
    assert!(
        list.body
            .contains("<option value=\"\" selected>None</option>")
    );
    assert!(list.body.contains(">Waiting</option>"));

    // Rename and stop sharing; then delete after the X04.
    let r = a
        .post(&format!("/admin/content/views/{id}"), "name=Drafts&role=")
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(r.location.ends_with("vdone=changed&vname=Drafts"));
    let r = a
        .post(&format!("/admin/content/views/{id}"), "name=&role=")
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("Change this view") && r.body.contains("Name the view"));
    let d = a
        .get(&format!(
            "/admin/content?status=draft&type=page&view={id}&confirm_view=delete"
        ))
        .await;
    assert!(d.body.contains("Delete the view \u{201c}Drafts\u{201d}?"));
    assert!(
        d.body
            .contains(&format!("action=\"/admin/content/views/{id}/delete\""))
    );
    let r = a
        .post(
            &format!("/admin/content/views/{id}/delete"),
            "back=status%3Ddraft%26type%3Dpage",
        )
        .await;
    assert_eq!(
        r.location,
        "/admin/content?status=draft&type=page&vdone=deleted&vname=Drafts"
    );
    let all = a.ok("GET", "/api/v1/content/views", None).await;
    assert_eq!(all["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn show_in_menu_from_page_settings() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    let services = a
        .publish("page", "Services", "/services", json!({}), json!([]))
        .await;
    a.publish("page", "Elsewhere", "/elsewhere", json!({}), json!([]))
        .await;
    let top = a
        .ok(
            "POST",
            "/api/v1/menus/main/links",
            Some(json!({"label": "Services", "item_id": services})),
        )
        .await;
    let top = top["id"].as_str().unwrap().to_owned();
    let draft = a
        .ok(
            "POST",
            "/api/v1/content",
            Some(json!({"type": "page", "path": "/services/building-permit",
                        "values": {"title": "Apply for a building permit"}, "sections": []})),
        )
        .await;
    let draft = draft["id"].as_str().unwrap().to_owned();

    // C10's Menu panel: the menus and their top links to put it under.
    let s = a.get(&format!("/admin/content/{draft}/settings")).await;
    assert_eq!(s.status, StatusCode::OK);
    assert!(s.body.contains("Show in menu") && s.body.contains("Top of the menu"));
    assert!(
        s.body
            .contains(&format!("<option value=\"{top}\">Services</option>"))
    );
    assert!(s.body.contains("value=\"Apply for a building permit\""));

    // Ticked on a draft: the link is kept, but no page is rebuilt for a link nobody sees.
    a.page("/elsewhere").await;
    assert!(a.deps("/elsewhere").await.contains(&"menu:main".to_owned()));
    let form =
        format!("menu_shown=1&in_menu=on&menu=main&menu_parent={top}&menu_label=Building+permits");
    let r = a
        .post(&format!("/admin/content/{draft}/settings"), &form)
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert!(
        a.stored("/elsewhere").await,
        "a draft's link changes nothing"
    );
    let place = a
        .ok("GET", &format!("/api/v1/content/{draft}/menu-link"), None)
        .await;
    assert_eq!(place["place"]["label"], "Building permits");
    assert_eq!(place["place"]["parent_id"], top.as_str());
    let s = a.get(&format!("/admin/content/{draft}/settings")).await;
    assert!(s.body.contains("Adds a link to the Main menu."));
    assert!(s.body.contains("name=\"in_menu\" checked"));

    // Publishing rebuilds the pages showing the menu, and they show the link.
    a.ok(
        "POST",
        &format!("/api/v1/content/{draft}/transitions"),
        Some(json!({"action": "publish"})),
    )
    .await;
    assert!(!a.stored("/elsewhere").await);
    a.page("/elsewhere").await;
    // The header shows the top links; Services' pages show the links under it.
    let p = a.page("/services").await;
    assert!(p.body.contains(">Building permits</a>"), "{}", p.body);
    assert!(a.deps("/elsewhere").await.contains(&"menu:main".to_owned()));

    // Unpublishing (here from C10's status) takes it out everywhere.
    let r = a
        .post(
            &format!("/admin/content/{draft}/settings"),
            &format!("status=unpublish&{form}"),
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert!(!a.stored("/elsewhere").await);
    assert!(!a.page("/services").await.body.contains("Building permits"));

    // Live again, then unticked: the link goes and the pages are rebuilt.
    a.ok(
        "POST",
        &format!("/api/v1/content/{draft}/transitions"),
        Some(json!({"action": "publish"})),
    )
    .await;
    assert!(a.page("/services").await.body.contains("Building permits"));
    a.page("/elsewhere").await;
    let r = a
        .post(
            &format!("/admin/content/{draft}/settings"),
            &format!("menu_shown=1&menu=main&menu_parent={top}&menu_label=Building+permits"),
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(!a.stored("/elsewhere").await);
    assert!(!a.page("/services").await.body.contains("Building permits"));
    let place = a
        .ok("GET", &format!("/api/v1/content/{draft}/menu-link"), None)
        .await;
    assert_eq!(place["place"], Value::Null);

    // The API: an empty label takes the title; a page with links under it keeps its menu.
    let v = a
        .ok(
            "PUT",
            &format!("/api/v1/content/{draft}/menu-link"),
            Some(json!({"menu": "main", "parent_id": top})),
        )
        .await;
    assert_eq!(v["place"]["label"], "Apply for a building permit");
    let r = a
        .api(
            "PUT",
            &format!("/api/v1/content/{services}/menu-link"),
            Some(json!({"menu": "footer"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        r.body
            .contains("A link sits under this one. Move it first on Structure \u{203a} Menus."),
        "{}",
        r.body
    );
    let r = a
        .post(
            &format!("/admin/content/{services}/settings"),
            "menu_shown=1&menu=main&menu_parent=&menu_label=Services",
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("Show in menu: A link sits under this one."));
    // The fix is a link to the menu, and the switch stays as the editor left it (off).
    assert!(
        r.body
            .contains("<a href=\"/admin/structure/menus/main\">Open the Main menu</a>")
    );
    assert!(!r.body.contains("name=\"in_menu\" checked"));
    // A parent from another menu is refused.
    let r = a
        .api(
            "PUT",
            &format!("/api/v1/content/{draft}/menu-link"),
            Some(json!({"menu": "footer", "parent_id": top})),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    let r = a
        .api(
            "DELETE",
            &format!("/api/v1/content/{draft}/menu-link"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);

    // Without structure.change the panel says where the page is, and changes nothing.
    let r = a
        .as_other(
            Uuid::now_v7(),
            "content.view,content.edit",
            "GET",
            &format!("/admin/content/{services}/settings"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.body
            .contains("Shown in the Main menu, as \u{201c}Services\u{201d}."),
        "{}",
        r.body
    );
    assert!(!r.body.contains("name=\"in_menu\""));
}
