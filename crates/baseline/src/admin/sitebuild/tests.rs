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
