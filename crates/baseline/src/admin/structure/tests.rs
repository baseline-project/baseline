//! Integration tests for the Structure screens and their API, against a real Postgres. Each
//! test gets its own database (`db::test_database`) with every migration applied.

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
    state: AppState,
    editor: Uuid,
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
        router: crate::routes::router(state.clone()),
        db,
        state,
        editor: Uuid::now_v7(),
    }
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

    async fn usage(&self, key: &str) -> i64 {
        sqlx::query_scalar("SELECT coalesce(sum(n), 0)::bigint FROM structure_usage WHERE key = $1")
            .bind(key)
            .fetch_one(&self.db)
            .await
            .unwrap()
    }

    async fn page_with(&self, title: &str, summary: Option<&str>) -> String {
        let mut values = json!({"title": title});
        if let Some(s) = summary {
            values["summary"] = json!(s);
        }
        let v = self
            .ok(
                "POST",
                "/api/v1/content",
                Some(json!({"type": "page", "values": values,
                            "sections": [{"type": "text", "values": {"body": "<p>Hi</p>"}}]})),
            )
            .await;
        v["id"].as_str().unwrap().to_owned()
    }
}

#[tokio::test]
async fn usage_counters_follow_saves_trash_and_deletes() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    let base_page = a.usage("type:page").await;
    let id = a.page_with("Dog licences", Some("<p>Every dog</p>")).await;
    a.page_with("Parking", None).await;
    assert_eq!(a.usage("type:page").await, base_page + 2);
    assert_eq!(a.usage("field:page.summary").await, 1);
    assert_eq!(a.usage("section:text").await, 2);
    assert_eq!(a.usage("section_field:text.body").await, 2);

    // A new revision without the summary takes it off the count.
    let item = a.ok("GET", &format!("/api/v1/content/{id}"), None).await;
    let sections = item["latest_revision"]["sections"].clone();
    a.ok(
        "PUT",
        &format!("/api/v1/content/{id}/draft"),
        Some(json!({"values": {"title": "Dog licences"}, "sections": sections})),
    )
    .await;
    assert_eq!(a.usage("field:page.summary").await, 0);

    a.ok("POST", &format!("/api/v1/content/{id}/trash"), None)
        .await;
    assert_eq!(a.usage("type:page").await, base_page + 1);
    assert_eq!(a.usage("section:text").await, 1);
    a.ok("POST", &format!("/api/v1/content/{id}/untrash"), None)
        .await;
    assert_eq!(a.usage("type:page").await, base_page + 2);
    a.ok("POST", &format!("/api/v1/content/{id}/trash"), None)
        .await;
    let r = a
        .api("DELETE", &format!("/api/v1/content/{id}"), None)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.body);
    assert_eq!(a.usage("type:page").await, base_page + 1);
    let dirty: i64 = sqlx::query_scalar("SELECT count(*) FROM content_item_usage_dirty")
        .fetch_one(&a.db)
        .await
        .unwrap();
    assert_eq!(dirty, 0);

    // Bulk inserts (the seed path) are counted in one pass at commit.
    seed::seed_items(&a.db, 500, &[a.editor], "u")
        .await
        .unwrap();
    assert_eq!(a.usage("type:page").await, base_page + 1 + 250);
    assert_eq!(a.usage("type:news").await, 250);
}

#[tokio::test]
async fn field_api_confirms_what_is_lost() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    let fee = json!({"name": "fee", "label": "Fee", "kind": "number", "min": 0, "decimals": 2});
    let v = a
        .ok(
            "POST",
            "/api/v1/content-types/page/fields",
            Some(fee.clone()),
        )
        .await;
    assert_eq!(v["name"], "fee");
    let dup = a
        .api("POST", "/api/v1/content-types/page/fields", Some(fee))
        .await;
    assert_eq!(dup.status, StatusCode::UNPROCESSABLE_ENTITY);

    // Settings change in place; a bad rule is refused.
    a.ok(
        "PUT",
        "/api/v1/content-types/page/fields/fee",
        Some(json!({"name": "fee", "label": "Fee", "kind": "number", "min": 0, "max": 500, "help": "Dollars"})),
    )
    .await;
    let bad = a
        .api(
            "PUT",
            "/api/v1/content-types/page/fields/fee",
            Some(json!({"name": "fee", "label": "Fee", "kind": "number", "min": 9, "max": 1})),
        )
        .await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", bad.body);

    // Nothing stored yet: the kind changes in place, without a confirm.
    let v = a
        .ok(
            "PUT",
            "/api/v1/content-types/page/fields/fee",
            Some(json!({"name": "fee", "label": "Fee", "kind": "text", "max_length": 20})),
        )
        .await;
    assert_eq!(
        (v["name"].as_str(), v["kind"].as_str()),
        (Some("fee"), Some("text"))
    );

    // With values: impact, then 409 without confirm, then a replacement field.
    let id = a
        .ok(
            "POST",
            "/api/v1/content",
            Some(
                json!({"type": "page", "values": {"title": "Permit", "fee": "85"}, "sections": []}),
            ),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let i = a
        .ok("GET", "/api/v1/content-types/page/fields/fee/impact", None)
        .await;
    assert_eq!(i["impact"]["items"], 1);
    assert_eq!(i["impact"]["examples"][0], "Permit");
    let r = a
        .api(
            "PUT",
            "/api/v1/content-types/page/fields/fee",
            Some(json!({"name": "fee", "label": "Fee", "kind": "number"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json()["type"], "confirm_needed");
    assert!(r.json()["detail"].as_str().unwrap().contains("1 item has"));
    let v = a
        .ok(
            "PUT",
            "/api/v1/content-types/page/fields/fee?confirm=true",
            Some(json!({"name": "fee", "label": "Fee", "kind": "number"})),
        )
        .await;
    assert_eq!(v["name"], "fee_number");

    // The old value is an orphan: sent back unchanged it is dropped, made up it is refused.
    let item = a.ok("GET", &format!("/api/v1/content/{id}"), None).await;
    let values = item["latest_revision"]["values"].clone();
    assert_eq!(values["fee"], "85");
    a.ok(
        "PUT",
        &format!("/api/v1/content/{id}/draft"),
        Some(json!({"values": values, "sections": []})),
    )
    .await;
    let r = a
        .api(
            "PUT",
            &format!("/api/v1/content/{id}/draft"),
            Some(json!({"values": {"title": "Permit", "made_up": 1}, "sections": []})),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);

    // Delete: a field with values needs confirm; the title never goes.
    a.ok(
        "PUT",
        &format!("/api/v1/content/{id}/draft"),
        Some(json!({"values": {"title": "Permit", "fee_number": 85}, "sections": []})),
    )
    .await;
    let r = a
        .api(
            "DELETE",
            "/api/v1/content-types/page/fields/fee_number",
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let v = a
        .ok(
            "DELETE",
            "/api/v1/content-types/page/fields/fee_number?confirm=true",
            None,
        )
        .await;
    assert_eq!(v["deleted"]["items"], 1);
    let r = a
        .api(
            "DELETE",
            "/api/v1/content-types/page/fields/title?confirm=true",
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);

    // Reorder needs every field once.
    let v = a
        .ok(
            "PUT",
            "/api/v1/content-types/page/field-order",
            Some(json!({"names": ["summary", "title"]})),
        )
        .await;
    assert_eq!(v["fields"][0]["name"], "summary");
    let r = a
        .api(
            "PUT",
            "/api/v1/content-types/page/field-order",
            Some(json!({"names": ["title"]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);

    // Section type fields work the same way.
    a.ok(
        "POST",
        "/api/v1/section-types/callout/fields",
        Some(json!({"name": "icon_note", "label": "Note", "kind": "text"})),
    )
    .await;
    let r = a
        .api(
            "DELETE",
            "/api/v1/section-types/callout/fields/icon_note",
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // Every change is audited.
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_event WHERE target_type IN ('content_type', 'section_type')",
    )
    .fetch_one(&a.db)
    .await
    .unwrap();
    assert!(n >= 8, "{n} audit rows");
}

#[tokio::test]
async fn types_and_sections_delete_only_when_unused() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    a.page_with("Home", None).await;
    let r = a.api("DELETE", "/api/v1/content-types/page", None).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json()["type"], "in_use");
    // `text` is on that page; `steps` is on nothing but news starts with page_head only.
    let r = a.api("DELETE", "/api/v1/section-types/text", None).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let r = a
        .api("DELETE", "/api/v1/section-types/related_links", None)
        .await;
    assert_eq!(
        r.status,
        StatusCode::CONFLICT,
        "news starts with it: {}",
        r.body
    );
    let r = a.api("DELETE", "/api/v1/section-types/steps", None).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.body);

    a.ok(
        "POST",
        "/api/v1/content-types",
        Some(json!({"machine_name": "notice", "label": "Notice",
                    "fields": [{"name": "title", "label": "Title", "kind": "text", "required": true}]})),
    )
    .await;
    let r = a.api("DELETE", "/api/v1/content-types/notice", None).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.body);
    let r = a.api("GET", "/api/v1/content-types/notice", None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn redirects_can_be_read_and_edited() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    a.page_with("About", None).await;
    let r = a
        .ok(
            "POST",
            "/api/v1/redirects",
            Some(json!({"from_path": "/old-about", "to_path": "/about"})),
        )
        .await;
    let id = r["id"].as_str().unwrap().to_owned();
    let v = a.ok("GET", &format!("/api/v1/redirects/{id}"), None).await;
    assert_eq!(v["to_path"], "/about");
    let v = a
        .ok(
            "PUT",
            &format!("/api/v1/redirects/{id}"),
            Some(json!({"from_path": "/old-about", "to_path": "/elsewhere", "status_code": 302})),
        )
        .await;
    assert_eq!(
        (v["to_path"].as_str(), v["status_code"].as_i64()),
        (Some("/elsewhere"), Some(302))
    );
    // Pointing a page's own address elsewhere is refused.
    let r = a
        .api(
            "PUT",
            &format!("/api/v1/redirects/{id}"),
            Some(json!({"from_path": "/about", "to_path": "/elsewhere"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json()["type"], "path_taken");
}

#[tokio::test]
async fn screens_render_and_need_permission() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    a.page_with("About", Some("<p>Us</p>")).await;
    let redirect = a
        .ok(
            "POST",
            "/api/v1/redirects",
            Some(json!({"from_path": "/about-us", "to_path": "/about"})),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    for uri in [
        "/admin/structure".to_owned(),
        "/admin/structure/content-types/new".into(),
        "/admin/structure/content-types/page".into(),
        "/admin/structure/content-types/page/icon?q=file".into(),
        "/admin/structure/content-types/page/delete".into(),
        "/admin/structure/content-types/page/add-field?q=num".into(),
        "/admin/structure/content-types/page/add-field/list".into(),
        "/admin/structure/content-types/page/fields/summary".into(),
        "/admin/structure/content-types/page/fields/summary/delete".into(),
        "/admin/structure/content-types/page/fields/summary/kind".into(),
        "/admin/structure/content-types/page/fields/summary/kind?kind=text".into(),
        "/admin/structure/sections".into(),
        "/admin/structure/sections/new?draft=1&label=Box&icon_q=bell".into(),
        "/admin/structure/sections/callout".into(),
        "/admin/structure/sections/callout/delete".into(),
        "/admin/structure/sections/callout/fields/tone".into(),
        "/admin/structure/addresses".into(),
        "/admin/structure/addresses?show=patterns".into(),
        "/admin/structure/addresses?show=conflicts".into(),
        "/admin/structure/addresses/redirects/new".into(),
        format!("/admin/structure/addresses/redirects/{redirect}"),
        format!("/admin/structure/addresses/redirects/{redirect}/delete"),
    ] {
        let r = a.get(&uri).await;
        assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.body);
        assert!(r.body.contains("<h1>"), "{uri}");
    }
    let r = a.get("/admin/structure").await;
    assert!(r.body.contains("Page") && r.body.contains("News"));
    let r = a
        .get("/admin/structure/content-types/page/fields/summary/delete")
        .await;
    assert!(r.body.contains("1 item will lose"), "{}", r.body);
    assert!(r.body.contains(" inert"));
    let r = a
        .get("/admin/structure/sections/new?draft=1&label=Box&icon_q=bell")
        .await;
    assert!(
        r.body.contains("value=\"Box\""),
        "the typed name comes back: {}",
        &r.body[r.body.find("id=\"label\"").unwrap_or(0)..][..200]
    );
    assert!(r.body.contains("value=\"bell\""));

    // Signed out: to sign-in. Signed in without the permission: 403.
    let r = a
        .send(
            Request::get("/admin/structure")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(r.location.starts_with("/sign-in?next=%2Fadmin%2Fstructure"));
    let nobody = Uuid::now_v7();
    sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'person')")
        .bind(nobody)
        .execute(&a.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO person (id, name, email, status) VALUES ($1, 'No Roles', 'nr@example.org', 'active')")
        .bind(nobody)
        .execute(&a.db)
        .await
        .unwrap();
    let cookie = crate::auth::dev::mint_session_cookie(&a.db, &a.state.auth.config, nobody)
        .await
        .unwrap();
    let r = a
        .send(
            Request::get("/admin/structure")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = a
        .send(
            Request::delete("/api/v1/content-types/page")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn forms_save_reorder_and_confirm() {
    let db = crate::db::test_database().await;
    let a = app(db).await;

    // S02: rename, move Summary first, drop a default section, change the pattern.
    let r = a
        .post(
            "/admin/structure/content-types/page",
            "label=Plain+page&description=Info&icon=file-text&url_pattern=%2Finfo%2F%7Btitle%7D\
             &sections_shown=1&pos.title=2&pos.summary=1&defaults_shown=1\
             &default_type=page_head&default_hint=&default_pos=1\
             &default_type=text&default_hint=Body&default_pos=2&then=save",
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let t = a.ok("GET", "/api/v1/content-types/page", None).await;
    assert_eq!(t["label"], "Plain page");
    assert_eq!(t["fields"][0]["name"], "summary");
    assert_eq!(t["url_pattern"], "/info/{title}");
    assert_eq!(t["default_sections"][1]["hint"], "Body");
    let r = a
        .post(
            "/admin/structure/content-types/page",
            "label=Plain+page&sections_shown=1&defaults_shown=1&default_type=page_head\
             &default_pos=1&default_type=text&default_pos=2&remove_default=0",
        )
        .await;
    assert_eq!(
        r.location,
        "/admin/structure/content-types/page#starts-with"
    );
    let t = a.ok("GET", "/api/v1/content-types/page", None).await;
    assert_eq!(t["default_sections"].as_array().unwrap().len(), 1);

    // A bad pattern comes back with the error and what was typed.
    let r = a
        .post(
            "/admin/structure/content-types/page",
            "label=Plain+page&url_pattern=%2Fno-token",
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("/no-token") && r.body.contains("aria-invalid"));

    // S02 new type, then "Add field" goes on to S03.
    let r = a
        .post(
            "/admin/structure/content-types",
            "label=Public+notice&then=add_field",
        )
        .await;
    assert_eq!(
        r.location,
        "/admin/structure/content-types/public_notice/add-field"
    );

    // S03 → S04 → saved field.
    let r = a
        .get("/admin/structure/content-types/public_notice/add-field/go?kind=number")
        .await;
    assert_eq!(
        r.location,
        "/admin/structure/content-types/public_notice/add-field/number"
    );
    let r = a
        .post(
            "/admin/structure/content-types/public_notice/add-field/number",
            "label=Fee&help=Dollars&min=0&max=5000&decimals=2&cardinality=1&default=85",
        )
        .await;
    assert_eq!(
        r.location,
        "/admin/structure/content-types/public_notice/fields/fee"
    );
    let r = a
        .post(
            "/admin/structure/content-types/public_notice/add-field/number",
            "label=Fee&min=lots",
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    let r = a
        .post(
            "/admin/structure/content-types/public_notice/fields/fee",
            "label=Fee+in+dollars&required=on&min=0&decimals=0&cardinality=1",
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let t = a
        .ok("GET", "/api/v1/content-types/public_notice", None)
        .await;
    assert_eq!(t["fields"][1]["label"], "Fee in dollars");
    assert_eq!(t["fields"][1]["required"], true);

    // Change kind with no data, then delete through the confirm.
    let r = a
        .post(
            "/admin/structure/content-types/public_notice/fields/fee/kind",
            "kind=text",
        )
        .await;
    assert!(
        r.location
            .starts_with("/admin/structure/content-types/public_notice/fields/fee?")
    );
    let r = a
        .post(
            "/admin/structure/content-types/public_notice/fields/fee/delete",
            "",
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let r = a
        .post("/admin/structure/content-types/public_notice/delete", "")
        .await;
    assert_eq!(r.location, "/admin/structure");

    // S06: a new section with an icon and where it can go; then delete it.
    let r = a
        .post(
            "/admin/structure/sections",
            "draft=1&label=Opening+hours&description=When+we+are+open&icon=clock&allowed_on=page&then=save",
        )
        .await;
    assert_eq!(
        r.location,
        "/admin/structure/sections/opening_hours?saved=1"
    );
    let st = a
        .ok("GET", "/api/v1/section-types/opening_hours", None)
        .await;
    assert_eq!(
        (st["icon"].as_str(), st["allowed_on"][0].as_str()),
        (Some("clock"), Some("page"))
    );
    let r = a
        .post("/admin/structure/sections/opening_hours/delete", "")
        .await;
    assert_eq!(r.location, "/admin/structure/sections");

    // S14: patterns, a redirect made, refused, edited and deleted.
    let r = a
        .post(
            "/admin/structure/addresses/patterns",
            "pattern.news=%2Fnews%2F%7Btitle%7D&pattern.page=",
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let r = a
        .post(
            "/admin/structure/addresses/patterns",
            "pattern.news=%2Fnews",
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    let r = a
        .post(
            "/admin/structure/addresses/redirects",
            "from_path=%2Fold&to_path=%2Fnew&status_code=302",
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let r = a
        .post(
            "/admin/structure/addresses/redirects",
            "from_path=%2Fold&to_path=%2Fnew",
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("already redirects"));
    let id: Uuid = sqlx::query_scalar("SELECT id FROM redirect WHERE from_path = '/old'")
        .fetch_one(&a.db)
        .await
        .unwrap();
    let r = a
        .post(
            &format!("/admin/structure/addresses/redirects/{id}"),
            "from_path=%2Fold&to_path=%2Fnewer&status_code=301",
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let r = a
        .post(
            &format!("/admin/structure/addresses/redirects/{id}/delete"),
            "",
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM redirect")
        .fetch_one(&a.db)
        .await
        .unwrap();
    assert_eq!(n, 0);
}

/// A drag renumbers every Position select to the rows' new order; the save keeps exactly it.
#[test]
fn renumbered_positions_keep_a_dragged_order() {
    let items = vec!["a", "b", "c", "d"];
    // b, d, a, c on screen: each select says its row's new place.
    let chosen = [Some(3), Some(1), Some(4), Some(2)];
    assert_eq!(super::types::reorder(items, &chosen), ["b", "d", "a", "c"]);
}

// --- S17, S18: workflows ----------------------------------------------------------------------

fn enc(s: &str) -> String {
    s.replace(' ', "+")
}

#[tokio::test]
async fn workflow_screens_list_create_edit_and_delete() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    let builtin = crate::content::workflows::BUILT_IN;

    let r = a.get("/admin/structure/workflows").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.body.contains("Standard") && r.body.contains("In review"),
        "S17"
    );
    // The name is a visible link; Edit is a 44px button.
    assert!(r.body.contains("class=\"row-title wf-link\""));
    assert!(
        r.body
            .contains("class=\"btn btn-s btn-outline\" href=\"/admin/structure/workflows/")
    );
    let r = a.get("/admin/structure/workflows?new=1").await;
    assert!(r.body.contains("role=\"dialog\"") && r.body.contains("Create workflow"));

    // New workflow: the name is required, then it opens in S18.
    let r = a.post("/admin/structure/workflows", "name=").await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("Give it a name."));
    let r = a
        .post(
            "/admin/structure/workflows",
            &format!("name=News+desk&copy_of={builtin}"),
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let edit = r.location.clone();
    let id: Uuid = edit.rsplit('/').next().unwrap().parse().unwrap();
    let r = a.get(&edit).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("<svg class=\"wf-svg\""), "the diagram");
    assert!(r.body.contains("Who can move content"));
    assert!(r.body.contains("No content type uses it yet"));
    assert!(r.body.contains("in this order") && !r.body.contains("left to right"));
    assert!(r.body.contains("Other moves are in the table below."));
    assert!(r.body.contains(">Counts as</th>") && r.body.contains(">State name</label>"));
    // On a phone each move is a closed disclosure naming who can make it.
    assert!(r.body.contains("class=\"wf-move-d hide-d\""));
    assert!(r.body.contains("Remove this move"));

    // The form as S18 sends it: rename, drop Scheduled, rename a state, tick only Editor
    // for "Send for review", untick Agents for publishing, add a move.
    let w = a.ok("GET", &format!("/api/v1/workflows/{id}"), None).await;
    let states = w["states"].as_array().unwrap();
    let sid = |n: &str| {
        states.iter().find(|s| s["name"] == n).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let mut f = vec!["name=News+desk+2".to_owned()];
    for (i, s) in states.iter().enumerate() {
        let name = s["name"].as_str().unwrap();
        let shown = if name == "In review" {
            "Copy desk"
        } else {
            name
        };
        f.push(format!(
            "state_id={}&state_name={}&state_shape={}&state_pos={}",
            s["id"].as_str().unwrap(),
            enc(shown),
            s["shape"].as_str().unwrap(),
            i + 1
        ));
    }
    f.push(format!("remove_state={}", sid("Scheduled")));
    let editor_role = "01938a00-0000-7000-8000-00000000e001";
    for (i, t) in w["transitions"].as_array().unwrap().iter().enumerate() {
        f.push(format!(
            "move_from={}&move_to={}&move_name={}",
            t["from"].as_str().unwrap(),
            t["to"].as_str().unwrap(),
            enc(t["name"].as_str().unwrap())
        ));
        if i == 0 {
            f.push(format!("m{i}_role={editor_role}&m{i}_agents=1"));
        } else if t["name"] == "Unarchive" {
            f.push(format!("m{i}_remove=1"));
        }
        // Other rows send no ticks: "nobody but the system" for people, no agents.
    }
    f.push(format!(
        "new_state_name=Legal&new_state_shape=in_review&new_move_from={}&new_move_to={}",
        sid("Archived"),
        sid("Draft")
    ));
    let r = a.post(&edit, &f.join("&")).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let w = a.ok("GET", &format!("/api/v1/workflows/{id}"), None).await;
    assert_eq!(w["name"], "News desk 2");
    let names: Vec<&str> = w["states"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["Draft", "Copy desk", "Published", "Archived", "Legal"]
    );
    let ts = w["transitions"].as_array().unwrap();
    assert_eq!(ts[0]["name"], "Send for review");
    assert_eq!(ts[0]["roles"], json!([editor_role]));
    assert_eq!(ts[0]["agents"], true);
    assert_eq!(ts[1]["agents"], false);
    assert!(
        ts.iter().all(|t| t["name"] != "Schedule"),
        "Scheduled took its moves"
    );
    let last = ts.last().unwrap();
    assert_eq!(
        (last["name"].as_str(), last["from"].as_str()),
        (Some("Unarchive"), Some(sid("Archived").as_str()))
    );

    // A refused save shows the form again with the problem at its row.
    let r = a
        .post(
            &edit,
            &format!(
                "name=News+desk+2&state_id={}&state_name=Draft&state_shape=draft&state_pos=1&new_state_name=draft",
                sid("Draft")
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("Two states have this name."));

    // S02 chooses it; then it cannot be deleted.
    let r = a.get("/admin/structure/content-types/news").await;
    assert!(r.body.contains("News desk 2"), "S02 lists workflows");
    let r = a
        .post(
            "/admin/structure/content-types/news",
            &format!("label=News&workflow={id}"),
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let used: Uuid =
        sqlx::query_scalar("SELECT workflow_id FROM content_type WHERE machine_name = 'news'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(used, id);
    let r = a.get(&format!("{edit}/delete")).await;
    assert!(
        r.body.contains("is in use") && r.body.contains("News uses it"),
        "{}",
        r.body
    );
    assert!(
        r.body
            .contains("<a href=\"/admin/structure/content-types/news#workflow\">News</a>")
    );
    let r = a.post(&format!("{edit}/delete"), "").await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let r = a.get("/admin/structure/workflows").await;
    assert!(r.body.contains("News desk 2"));

    a.post(
        "/admin/structure/content-types/news",
        &format!("label=News&workflow={builtin}"),
    )
    .await;
    let r = a.post(&format!("{edit}/delete"), "").await;
    assert_eq!(
        (r.status, r.location.as_str()),
        (StatusCode::SEE_OTHER, "/admin/structure/workflows")
    );
    let r = a
        .get(&format!("/admin/structure/workflows/{builtin}/delete"))
        .await;
    assert!(r.body.contains("cannot be deleted"));
    let r = a
        .get(&format!("/admin/structure/workflows/{builtin}"))
        .await;
    assert!(r.body.contains("The built-in workflow cannot be deleted."));
}
