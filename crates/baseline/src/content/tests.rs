//! Integration tests against a real Postgres. Each test gets its own throwaway
//! database on the `DATABASE_URL` server (`db::test_database`), with every migration applied.

use super::{items, render, seed};
use crate::AppState;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::time::{Duration, Instant};
use tower::ServiceExt;
use uuid::Uuid;

struct App {
    router: Router,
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
        router: crate::routes::router(state),
        editor: Uuid::now_v7(),
    }
}

impl App {
    async fn call_as(
        &self,
        actor: Uuid,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(super::actor::PRINCIPAL_HEADER, actor.to_string());
        let body = match body {
            Some(b) => {
                req = req.header("content-type", "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let res = self
            .router
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let v = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, v)
    }

    async fn call(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.call_as(self.editor, method, uri, body).await
    }

    async fn ok(&self, method: &str, uri: &str, body: Option<Value>) -> Value {
        let (s, v) = self.call(method, uri, body).await;
        assert!(s.is_success(), "{method} {uri}: {s} {v:#}");
        v
    }

    /// A public GET: (status, headers, body).
    async fn page(
        &self,
        path: &str,
        etag: Option<&str>,
    ) -> (StatusCode, axum::http::HeaderMap, String) {
        let mut req = Request::get(path);
        if let Some(e) = etag {
            req = req.header("if-none-match", e);
        }
        let res = self
            .router
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let (parts, body) = res.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        (
            parts.status,
            parts.headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    async fn create_page(&self, title: &str, extra: Value) -> Value {
        let mut body = json!({"type": "page", "values": {"title": title}, "sections": []});
        if let Value::Object(m) = extra {
            for (k, v) in m {
                body[k] = v;
            }
        }
        self.ok("POST", "/api/v1/content", Some(body)).await
    }

    async fn act(&self, id: &str, action: &str) -> (StatusCode, Value) {
        self.call(
            "POST",
            &format!("/api/v1/content/{id}/transitions"),
            Some(json!({"action": action})),
        )
        .await
    }
}

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

fn codes(v: &Value) -> Vec<(String, String)> {
    v["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["path"].as_str().unwrap().into(),
                e["code"].as_str().unwrap().into(),
            )
        })
        .collect()
}

#[tokio::test]
async fn needs_a_principal() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    let res = a
        .router
        .clone()
        .oneshot(Request::get("/api/v1/content").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn validation() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    // Missing title, unknown field, a bad summary.
    let (s, v) = a
        .call(
            "POST",
            "/api/v1/content",
            Some(json!({"type": "page", "values": {"nope": 1, "summary": "<p onclick=\"x\">hi</p>"}})),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let c = codes(&v);
    assert!(
        c.contains(&("values.title".into(), "required".into())),
        "{c:?}"
    );
    assert!(
        c.contains(&("values.nope".into(), "unknown_field".into())),
        "{c:?}"
    );
    assert!(
        c.contains(&("values.summary".into(), "html".into())),
        "{c:?}"
    );

    // Sections: unknown type, and a bad value inside a known one.
    let (s, v) = a
        .call(
            "POST",
            "/api/v1/content",
            Some(json!({"type": "page", "values": {"title": "T"}, "sections": [
                {"type": "nope"},
                {"type": "callout", "values": {"heading": "H", "message": "<p>m</p>", "tone": "loud"}},
            ]})),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let c = codes(&v);
    assert!(
        c.contains(&("sections[0].type".into(), "unknown_section_type".into())),
        "{c:?}"
    );
    assert!(
        c.contains(&("sections[1].values.tone".into(), "option".into())),
        "{c:?}"
    );

    // A type that allows only some sections.
    a.ok(
        "PUT",
        "/api/v1/section-types/steps",
        Some(json!({"machine_name": "steps", "label": "Steps", "icon": "list-ordered",
                    "allowed_everywhere": false, "allowed_on": ["page"],
                    "fields": [{"name": "steps", "label": "Steps", "kind": "text", "cardinality": 0, "required": true}]})),
    )
    .await;
    let svc = a
        .ok(
            "POST",
            "/api/v1/content-types",
            Some(json!({"machine_name": "service", "label": "Service", "icon": "hand-helping",
                "url_pattern": "/services/{title}",
                "fields": [
                    {"name": "title", "label": "Title", "kind": "text", "required": true, "max_length": 80},
                    {"name": "fee", "label": "Fee", "kind": "number", "min": 0, "max": 5000, "decimals": 2},
                    {"name": "topics", "label": "Topics", "kind": "reference", "target": "term", "cardinality": 3}
                ],
                "allowed_section_types": ["text"],
                "default_sections": [{"type": "page_head"}, {"type": "text", "hint": "Summary of the service"}]})),
        )
        .await;
    assert!(
        svc["allowed_section_types"]
            .as_array()
            .unwrap()
            .contains(&json!("callout"))
    );
    assert!(
        !svc["allowed_section_types"]
            .as_array()
            .unwrap()
            .contains(&json!("steps"))
    );
    let (s, v) = a
        .call(
            "POST",
            "/api/v1/content",
            Some(
                json!({"type": "service", "values": {"title": "Dog licences", "fee": 12.345,
                         "topics": ["a", "b", "c", "d"]},
                        "sections": [{"type": "steps", "values": {"steps": ["One"]}}]}),
            ),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let c = codes(&v);
    assert!(
        c.contains(&("values.fee".into(), "decimals".into())),
        "{c:?}"
    );
    assert!(
        c.contains(&("values.topics".into(), "cardinality".into())),
        "{c:?}"
    );
    assert!(
        c.contains(&("sections[0].type".into(), "section_not_allowed".into())),
        "{c:?}"
    );

    // Valid: default sections, the address pattern, and a field's kind is fixed once made.
    let item = a
        .ok(
            "POST",
            "/api/v1/content",
            Some(json!({"type": "service", "values": {"title": "Dog licences", "fee": 12.5}})),
        )
        .await;
    assert_eq!(item["path"], "/services/dog-licences");
    let secs = item["latest_revision"]["sections"].as_array().unwrap();
    assert_eq!(secs.len(), 2);
    assert_eq!(secs[1]["type"], "text");
    let again = a
        .ok(
            "POST",
            "/api/v1/content",
            Some(json!({"type": "service", "values": {"title": "Dog licences"}})),
        )
        .await;
    assert_eq!(again["path"], "/services/dog-licences-2");
    let (s, v) = a
        .call(
            "PUT",
            "/api/v1/content-types/service",
            Some(json!({"machine_name": "service", "label": "Service",
                "fields": [{"name": "title", "label": "Title", "kind": "text", "required": true},
                           {"name": "fee", "label": "Fee", "kind": "text"}]})),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(codes(&v)[0].1, "kind_fixed");
    let (s, _) = a
        .call(
            "POST",
            "/api/v1/content-types",
            Some(json!({"machine_name": "bad", "label": "Bad", "fields": [], "url_pattern": "/x/{slug}"})),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn revisions_and_compare() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    let item = a
        .create_page(
            "Apply for a building permit",
            json!({"values": {"title": "Apply for a building permit",
            "summary": "<p>Most permits are reviewed within 10 business days.</p>"},
            "sections": [{"type": "page_head"}, {"type": "text", "values": {"body": "<p>Start here.</p>"}}]}),
        )
        .await;
    let iid = id(&item);
    assert_eq!(item["latest_revision"]["number"], 1);
    assert_eq!(item["status"], "draft");
    let sections = item["latest_revision"]["sections"].clone();
    let text_id = sections[1]["id"].clone();

    let save = |summary: &str, body: &str, base: &Value| {
        json!({"values": {"title": "Apply for a building permit", "summary": summary},
               "sections": [sections[0].clone(), {"id": text_id, "type": "text", "values": {"body": body}}],
               "message": "edit", "base_revision_id": base})
    };
    let v2 = a
        .ok(
            "PUT",
            &format!("/api/v1/content/{iid}/draft"),
            Some(save(
                "<p>Most permits are reviewed within 10 business days.</p>",
                "<p>Bring a site plan.</p>",
                &item["latest_revision"]["id"],
            )),
        )
        .await;
    assert_eq!(v2["latest_revision"]["number"], 2);
    assert_eq!(a.act(&iid, "publish").await.0, StatusCode::OK);

    // An edit after publishing: visitors keep revision 2.
    let v3 = a
        .ok("PUT", &format!("/api/v1/content/{iid}/draft"),
            Some(save("<p>Most permits are reviewed within 5 business days. Large projects can take longer.</p>",
                      "<p>Bring a site plan.</p>", &v2["latest_revision"]["id"])))
        .await;
    assert_eq!(v3["status"], "draft");
    assert_eq!(v3["latest_revision"]["number"], 3);
    assert_eq!(v3["published_revision"]["number"], 2);

    // A save from a stale base is refused.
    let (s, v) = a
        .call(
            "PUT",
            &format!("/api/v1/content/{iid}/draft"),
            Some(save("<p>x</p>", "<p>y</p>", &v2["latest_revision"]["id"])),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(v["type"], "stale");

    let list = a
        .ok("GET", &format!("/api/v1/content/{iid}/revisions"), None)
        .await;
    let revs = list["items"].as_array().unwrap();
    assert_eq!(revs.len(), 3);
    assert_eq!(revs[0]["number"], 3);
    assert_eq!(revs[0]["is_latest"], true);
    assert_eq!(revs[1]["is_published"], true);
    assert_eq!(revs[1]["was_published"], true);
    assert_eq!(revs[2]["was_published"], false);

    let cmp = a
        .ok(
            "GET",
            &format!("/api/v1/content/{iid}/compare?from=2&to=3"),
            None,
        )
        .await;
    let fields = cmp["diff"]["fields"].as_array().unwrap();
    let title = fields.iter().find(|f| f["name"] == "title").unwrap();
    assert_eq!(title["changed"], false);
    let summary = fields.iter().find(|f| f["name"] == "summary").unwrap();
    assert_eq!(summary["changes"], 2);
    let words = summary["words"].as_array().unwrap();
    assert!(
        words.contains(&json!({"op": "delete", "text": "10"})),
        "{words:?}"
    );
    assert!(
        words.contains(&json!({"op": "insert", "text": "5"})),
        "{words:?}"
    );
    assert_eq!(cmp["diff"]["sections_changed"], 0);
    let cmp13 = a
        .ok(
            "GET",
            &format!("/api/v1/content/{iid}/compare?from=1&to=3"),
            None,
        )
        .await;
    let text = cmp13["diff"]["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["type"] == "text")
        .unwrap()
        .clone();
    assert_eq!(text["change"], "changed");

    // Restore revision 1 as revision 4.
    let r = a
        .ok(
            "POST",
            &format!("/api/v1/content/{iid}/revisions/1/restore"),
            None,
        )
        .await;
    assert_eq!(r["latest_revision"]["number"], 4);
    assert_eq!(r["latest_revision"]["restored_from"], revs[2]["id"]);
    assert_eq!(
        r["latest_revision"]["values"],
        item["latest_revision"]["values"]
    );

    // Revisions are immutable.
    let err = sqlx::query("UPDATE content_revision SET title = 'x'")
        .execute(&db)
        .await;
    assert!(err.is_err());
}

#[tokio::test]
async fn workflow_rules_and_audit() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    let iid = id(&a.create_page("Snow emergency routes", json!({})).await);

    let (s, v) = a.act(&iid, "submit").await;
    assert_eq!(
        (s, v["status"].as_str()),
        (StatusCode::OK, Some("in_review"))
    );
    let (s, v) = a.act(&iid, "submit").await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(v["type"], "transition_not_allowed");
    assert_eq!(a.act(&iid, "return").await.1["status"], "draft");

    // Schedule: needs a future time; a save cancels it.
    let (s, _) = a
        .call(
            "POST",
            &format!("/api/v1/content/{iid}/transitions"),
            Some(json!({"action": "schedule", "publish_at": "2020-01-01T00:00:00Z"})),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let at = (chrono::Utc::now() + chrono::Duration::days(1)).to_rfc3339();
    let v = a
        .ok(
            "POST",
            &format!("/api/v1/content/{iid}/transitions"),
            Some(json!({"action": "schedule", "publish_at": at})),
        )
        .await;
    assert_eq!(v["status"], "scheduled");
    assert!(v["scheduled"]["publish_at"].is_string());
    let v = a
        .ok(
            "PUT",
            &format!("/api/v1/content/{iid}/draft"),
            Some(json!({"values": {"title": "Snow emergency routes"}, "sections": []})),
        )
        .await;
    assert_eq!(v["status"], "draft");
    assert!(v["scheduled"].is_null());

    // A due schedule is published by the scheduler.
    a.ok(
        "POST",
        &format!("/api/v1/content/{iid}/transitions"),
        Some(json!({"action": "schedule", "publish_at": at})),
    )
    .await;
    sqlx::query(
        "UPDATE content_item SET publish_at = now() - interval '1 minute' WHERE id = $1::uuid",
    )
    .bind(&iid)
    .execute(&db)
    .await
    .unwrap();
    let (published, _) = items::run_due(&db).await.unwrap();
    assert_eq!(published, 1);
    let v = a.ok("GET", &format!("/api/v1/content/{iid}"), None).await;
    assert_eq!(v["status"], "published");
    assert_eq!(v["published_revision"]["number"], 2);

    // Archived items are frozen until unarchived.
    assert_eq!(a.act(&iid, "archive").await.1["status"], "archived");
    assert_eq!(a.act(&iid, "publish").await.0, StatusCode::CONFLICT);
    let (s, _) = a
        .call(
            "PUT",
            &format!("/api/v1/content/{iid}/draft"),
            Some(json!({"values": {"title": "x"}})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(a.act(&iid, "unarchive").await.1["status"], "draft");

    // Every step is in the audit trail, which is append-only.
    let actions: Vec<String> =
        sqlx::query_scalar("SELECT action FROM audit_event WHERE target_id = $1 ORDER BY id")
            .bind(&iid)
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(
        actions,
        [
            "content.create",
            "content.submit",
            "content.return",
            "content.schedule",
            "content.save",
            "content.schedule",
            "content.publish",
            "content.archive",
            "content.unarchive"
        ]
    );
    assert!(
        sqlx::query("UPDATE audit_event SET action = 'x'")
            .execute(&db)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("DELETE FROM audit_event")
            .execute(&db)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("TRUNCATE audit_event")
            .execute(&db)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn suggestions_accept_and_dismiss() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    let agent = Uuid::now_v7();
    let item = a
        .create_page(
            "Apply for a building permit",
            json!({"sections": [
        {"type": "text", "values": {"body": "<p>Reviewed within 30 days.</p>"}},
        {"type": "callout", "values": {"heading": "Note", "message": "<p>Bring ID.</p>"}}]}),
        )
        .await;
    let iid = id(&item);
    let text_id = item["latest_revision"]["sections"][0]["id"].clone();
    let callout_id = item["latest_revision"]["sections"][1]["id"].clone();

    // Invalid values are refused.
    let (s, _) = a
        .call_as(
            agent,
            "POST",
            &format!("/api/v1/content/{iid}/suggestions"),
            Some(json!({"section_id": text_id, "values": {"body": "<script></script>"}})),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);

    let (s, sug) = a
        .call_as(
            agent,
            "POST",
            &format!("/api/v1/content/{iid}/suggestions"),
            Some(
                json!({"section_id": text_id, "values": {"body": "<p>Reviewed within 21 days.</p>"},
                    "note": "to match the fee schedule updated Nov 30"}),
            ),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{sug}");
    assert_eq!(
        a.ok("GET", &format!("/api/v1/content/{iid}"), None).await["pending_suggestions"],
        1
    );

    let v = a
        .ok(
            "POST",
            &format!("/api/v1/suggestions/{}/accept", id(&sug)),
            None,
        )
        .await;
    assert_eq!(v["suggestion"]["status"], "accepted");
    let rev = &v["item"]["latest_revision"];
    assert_eq!(rev["number"], 2);
    assert_eq!(rev["author_id"], a.editor.to_string());
    assert_eq!(rev["credited_ids"], json!([agent.to_string()]));
    assert_eq!(
        rev["sections"][0]["values"]["body"],
        "<p>Reviewed within 21 days.</p>"
    );
    assert_eq!(rev["sections"][1], item["latest_revision"]["sections"][1]);
    assert_eq!(v["suggestion"]["resulting_revision_id"], rev["id"]);
    let (s, _) = a
        .call(
            "POST",
            &format!("/api/v1/suggestions/{}/accept", id(&sug)),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);

    // A suggestion on a section that changed since is stale.
    let (_, s2) = a.call_as(agent, "POST", &format!("/api/v1/content/{iid}/suggestions"),
        Some(json!({"section_id": callout_id, "values": {"heading": "Before you start", "message": "<p>Bring ID.</p>"}}))).await;
    let mut secs = rev["sections"].clone();
    secs[1]["values"]["heading"] = json!("Edited by a person");
    a.ok(
        "PUT",
        &format!("/api/v1/content/{iid}/draft"),
        Some(json!({"values": {"title": "Apply for a building permit"}, "sections": secs})),
    )
    .await;
    let (s, v) = a
        .call(
            "POST",
            &format!("/api/v1/suggestions/{}/accept", id(&s2)),
            None,
        )
        .await;
    assert_eq!(
        (s, v["type"].as_str()),
        (StatusCode::CONFLICT, Some("stale"))
    );

    // Dismissing needs a reason, and keeps it.
    let (s, _) = a
        .call(
            "POST",
            &format!("/api/v1/suggestions/{}/dismiss", id(&s2)),
            Some(json!({"reason": " "})),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let d = a
        .ok(
            "POST",
            &format!("/api/v1/suggestions/{}/dismiss", id(&s2)),
            Some(json!({"reason": "We already changed the heading"})),
        )
        .await;
    assert_eq!(d["status"], "dismissed");
    assert_eq!(d["dismiss_reason"], "We already changed the heading");
    assert_eq!(d["decided_by"], a.editor.to_string());
    let all = a
        .ok(
            "GET",
            &format!("/api/v1/content/{iid}/suggestions?status=pending"),
            None,
        )
        .await;
    assert_eq!(all["items"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn path_change_makes_a_redirect() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    let iid = id(&a
        .create_page("Building permits", json!({"path": "/services/permits"}))
        .await);
    // Unpublished: no redirect.
    a.ok(
        "PUT",
        &format!("/api/v1/content/{iid}/path"),
        Some(json!({"path": "/services/permits-draft"})),
    )
    .await;
    assert_eq!(
        a.ok("GET", "/api/v1/redirects", None).await["items"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    a.ok(
        "PUT",
        &format!("/api/v1/content/{iid}/path"),
        Some(json!({"path": "/services/permits"})),
    )
    .await;
    a.act(&iid, "publish").await;

    let v = a
        .ok(
            "PUT",
            &format!("/api/v1/content/{iid}/path"),
            Some(json!({"path": " /Services/Building-Permit/ "})),
        )
        .await;
    assert_eq!(v["path"], "/services/building-permit");
    let r = a.ok("GET", "/api/v1/redirects", None).await;
    assert_eq!(r["items"][0]["from_path"], "/services/permits");
    assert_eq!(r["items"][0]["to_path"], "/services/building-permit");
    let (s, h, _) = a.page("/services/permits", None).await;
    assert_eq!(s, StatusCode::MOVED_PERMANENTLY);
    assert_eq!(h["location"], "/services/building-permit");
    assert_eq!(
        a.page("/services/building-permit", None).await.0,
        StatusCode::OK
    );

    // A second move points the old redirect straight at the new address.
    a.ok(
        "PUT",
        &format!("/api/v1/content/{iid}/path"),
        Some(json!({"path": "/permits"})),
    )
    .await;
    let r = a.ok("GET", "/api/v1/redirects", None).await;
    let items = r["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|r| r["to_path"] == "/permits"));
    assert_eq!(
        a.ok("GET", "/api/v1/redirects/conflicts", None).await["items"],
        json!([])
    );

    // Moving back removes the redirect from that address.
    a.ok(
        "PUT",
        &format!("/api/v1/content/{iid}/path"),
        Some(json!({"path": "/services/permits"})),
    )
    .await;
    let r = a.ok("GET", "/api/v1/redirects", None).await;
    assert!(
        r["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["from_path"] != "/services/permits")
    );

    // Conflicts: an address taken by a page, a loop, a bad address, a duplicate.
    let other = id(&a.create_page("Other", json!({"path": "/other"})).await);
    let (s, v) = a
        .call(
            "PUT",
            &format!("/api/v1/content/{other}/path"),
            Some(json!({"path": "/services/permits"})),
        )
        .await;
    assert_eq!(
        (s, v["type"].as_str()),
        (StatusCode::CONFLICT, Some("path_taken"))
    );
    let (s, _) = a
        .call(
            "PUT",
            &format!("/api/v1/content/{other}/path"),
            Some(json!({"path": "/permits"})),
        )
        .await;
    assert_eq!(
        s,
        StatusCode::CONFLICT,
        "a redirect's from-address is taken too"
    );
    let (s, _) = a
        .call(
            "PUT",
            &format!("/api/v1/content/{other}/path"),
            Some(json!({"path": "/a b"})),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = a
        .call(
            "POST",
            "/api/v1/redirects",
            Some(json!({"from_path": "/other", "to_path": "/x"})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, r1) = a
        .call(
            "POST",
            "/api/v1/redirects",
            Some(json!({"from_path": "/Old/Page.html", "to_path": "/new", "status_code": 302})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{r1}");
    assert_eq!(r1["from_path"], "/old/page.html");
    let (s, _) = a
        .call(
            "POST",
            "/api/v1/redirects",
            Some(json!({"from_path": "/new", "to_path": "/old/page.html"})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = a
        .call(
            "POST",
            "/api/v1/redirects",
            Some(json!({"from_path": "/old/page.html", "to_path": "/x"})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = a
        .call(
            "POST",
            "/api/v1/redirects",
            Some(json!({"from_path": "/js", "to_path": "javascript:alert(1)"})),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    a.ok(
        "POST",
        "/api/v1/redirects",
        Some(json!({"from_path": "/newer", "to_path": "/old/page.html"})),
    )
    .await;
    let c = a.ok("GET", "/api/v1/redirects/conflicts", None).await;
    assert_eq!(c["items"][0]["kind"], "chain");
    let (s, h, _) = a.page("/old/page.html", None).await;
    assert_eq!(
        (s, h["location"].to_str().unwrap()),
        (StatusCode::FOUND, "/new")
    );
    assert_eq!(
        a.call("DELETE", &format!("/api/v1/redirects/{}", id(&r1)), None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
}

async fn rendered_at(db: &PgPool, path: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    sqlx::query_scalar("SELECT rendered_at FROM rendered_page WHERE path = $1")
        .bind(path)
        .fetch_optional(db)
        .await
        .unwrap()
}

#[tokio::test]
async fn publish_renders_and_invalidation_is_exact() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    let about = id(&a
        .create_page(
            "About <Port> Alder",
            json!({"path": "/about", "sections": [
        {"type": "text", "values": {"body": "<p>Hello &amp; welcome.</p>"}}]}),
        )
        .await);
    assert_eq!(
        a.page("/about", None).await.0,
        StatusCode::NOT_FOUND,
        "drafts are not public"
    );
    a.act(&about, "publish").await;
    assert!(
        rendered_at(&db, "/about").await.is_some(),
        "publish stores the page"
    );

    let (s, h, html) = a.page("/about", None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains("<h1>About &lt;Port&gt; Alder</h1>"), "{html}");
    assert!(html.contains("<p>Hello &amp; welcome.</p>"));
    assert!(html.contains("<main id=\"main\""));
    let etag = h["etag"].to_str().unwrap().to_string();
    assert_eq!(
        a.page("/about", Some(&etag)).await.0,
        StatusCode::NOT_MODIFIED
    );

    // A page that lists news, and an unrelated page.
    let home = id(&a
        .create_page(
            "Home",
            json!({"path": "/home", "sections": [
        {"type": "listing", "values": {"heading": "Latest news", "content_type": "news"}}]}),
        )
        .await);
    a.act(&home, "publish").await;
    let (_, _, html) = a.page("/home", None).await;
    assert!(html.contains("Nothing here yet."));
    let about_at = rendered_at(&db, "/about").await.unwrap();

    // Publishing news drops /home (it lists news) but not /about.
    let news = a
        .ok(
            "POST",
            "/api/v1/content",
            Some(json!({"type": "news",
        "values": {"title": "Winter parking ban", "summary": "<p>From December 15.</p>"}, "sections": []})),
        )
        .await;
    assert!(news["path"].as_str().unwrap().starts_with("/news/20"));
    a.act(&id(&news), "publish").await;
    assert!(
        rendered_at(&db, "/home").await.is_none(),
        "dependent page invalidated"
    );
    assert_eq!(
        rendered_at(&db, "/about").await,
        Some(about_at),
        "unrelated page kept"
    );
    let (_, _, html) = a.page("/home", None).await;
    assert!(
        html.contains("Winter parking ban"),
        "rebuilt on the next request"
    );
    assert!(rendered_at(&db, "/home").await.is_some());

    // A draft over a published item changes nothing for visitors.
    a.ok(
        "PUT",
        &format!("/api/v1/content/{about}/draft"),
        Some(json!({"values": {"title": "Draft title"}, "sections": []})),
    )
    .await;
    assert_eq!(rendered_at(&db, "/about").await, Some(about_at));
    assert!(
        a.page("/about", None)
            .await
            .2
            .contains("About &lt;Port&gt; Alder")
    );

    // Trash takes the page down, and the listing that showed it.
    a.call(
        "POST",
        &format!("/api/v1/content/{}/trash", id(&news)),
        None,
    )
    .await;
    assert_eq!(
        a.page(news["path"].as_str().unwrap(), None).await.0,
        StatusCode::NOT_FOUND
    );
    assert!(rendered_at(&db, "/home").await.is_none());
    assert!(!a.page("/home", None).await.2.contains("Winter parking ban"));

    // Untrash brings it back; delete for good only from the trash.
    let (s, _) = a
        .call("DELETE", &format!("/api/v1/content/{about}"), None)
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    a.call(
        "POST",
        &format!("/api/v1/content/{}/untrash", id(&news)),
        None,
    )
    .await;
    assert_eq!(
        a.page(news["path"].as_str().unwrap(), None).await.0,
        StatusCode::OK
    );
    a.call(
        "POST",
        &format!("/api/v1/content/{}/trash", id(&news)),
        None,
    )
    .await;
    let t = a.ok("GET", "/api/v1/trash", None).await;
    assert_eq!(t["items"][0]["id"], news["id"]);
    assert_eq!(
        a.call("DELETE", &format!("/api/v1/content/{}", id(&news)), None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        a.call("GET", &format!("/api/v1/content/{}", id(&news)), None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );

    // Changing a section type drops every page that uses it.
    a.page("/about", None).await;
    a.page("/home", None).await;
    let mut text: Value = a.ok("GET", "/api/v1/section-types/text", None).await;
    text["description"] = json!("Words");
    a.ok("PUT", "/api/v1/section-types/text", Some(text)).await;
    assert!(rendered_at(&db, "/about").await.is_none());
    assert!(rendered_at(&db, "/home").await.is_some());
    let _ = render::NoopPurger;
}

#[tokio::test]
async fn list_filters_cursor_and_counters() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    let other = Uuid::now_v7();
    let mut ids = Vec::new();
    for i in 0..7 {
        let v = a.create_page(&format!("Page {i}"), json!({})).await;
        ids.push(id(&v));
    }
    let n = a
        .call_as(
            other,
            "POST",
            "/api/v1/content",
            Some(json!({"type": "news",
        "values": {"title": "News", "summary": "<p>s</p>"}, "sections": []})),
        )
        .await
        .1;
    a.act(&ids[0], "publish").await;
    a.act(&ids[1], "submit").await;
    a.call("POST", &format!("/api/v1/content/{}/trash", ids[2]), None)
        .await;

    let c = a.ok("GET", "/api/v1/content/counts", None).await;
    assert_eq!(
        c,
        json!({"all": 7, "draft": 5, "in_review": 1, "scheduled": 0, "published": 1,
                         "archived": 0, "trash": 1})
    );

    let l = a.ok("GET", "/api/v1/content?status=draft", None).await;
    assert_eq!(l["items"].as_array().unwrap().len(), 5);
    let l = a.ok("GET", "/api/v1/content?type=news", None).await;
    assert_eq!(l["items"][0]["id"], n["id"]);
    let l = a
        .ok("GET", &format!("/api/v1/content?author={other}"), None)
        .await;
    assert_eq!(l["items"].as_array().unwrap().len(), 1);
    let l = a
        .ok(
            "GET",
            &format!("/api/v1/content?author={}&status=published", a.editor),
            None,
        )
        .await;
    assert_eq!(l["items"][0]["id"], ids[0]);
    assert_eq!(
        a.call("GET", "/api/v1/content?status=nope", None).await.0,
        StatusCode::BAD_REQUEST
    );

    // Cursor pagination walks every item once, newest change first.
    let mut seen = Vec::new();
    let mut uri = "/api/v1/content?limit=3".to_string();
    loop {
        let page = a.ok("GET", &uri, None).await;
        for it in page["items"].as_array().unwrap() {
            seen.push(it["id"].as_str().unwrap().to_string());
        }
        match page["next_cursor"].as_str() {
            Some(c) => uri = format!("/api/v1/content?limit=3&cursor={c}"),
            None => break,
        }
    }
    assert_eq!(seen.len(), 7);
    let mut dedup = seen.clone();
    dedup.sort();
    dedup.dedup();
    assert_eq!(dedup.len(), 7);
    assert!(!seen.contains(&ids[2]), "trashed items are not listed");

    // Counters follow deletes too.
    a.call("DELETE", &format!("/api/v1/content/{}", ids[2]), None)
        .await;
    assert_eq!(
        a.ok("GET", "/api/v1/content/counts", None).await["trash"],
        0
    );
}

/// Prints a timing, and appends it to `$BASELINE_PERF_LOG` when set (test runners that
/// capture output still leave the numbers somewhere).
macro_rules! report {
    ($($t:tt)*) => {{
        let line = format!($($t)*);
        eprintln!("{line}");
        if let Ok(p) = std::env::var("BASELINE_PERF_LOG") {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
                let _ = writeln!(f, "{line}");
            }
        }
    }};
}

/// Median of `runs` timings of `f`.
async fn median<F, Fut>(runs: usize, mut f: F) -> Duration
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let mut t = Vec::with_capacity(runs);
    for _ in 0..runs {
        let s = Instant::now();
        f().await;
        t.push(s.elapsed());
    }
    t.sort();
    t[runs / 2]
}

async fn explain_ms(db: &PgPool, sql: &str) -> f64 {
    let plan: Value = sqlx::query_scalar(&format!("EXPLAIN (ANALYZE, FORMAT JSON) {sql}"))
        .fetch_one(db)
        .await
        .unwrap();
    plan[0]["Execution Time"].as_f64().unwrap()
}

#[tokio::test]
async fn ten_thousand_items_stay_fast() {
    let db = crate::db::test_database().await;
    let authors: Vec<Uuid> = (0..50).map(|_| Uuid::now_v7()).collect();
    let site = seed::ensure_site(&db).await.unwrap();
    let start = Instant::now();
    seed::seed_items(&db, 10_000, &authors, "perf")
        .await
        .unwrap();
    report!("seeded 10,000 items in {:?}", start.elapsed());

    let counts = items::counts(&db, &super::Actor::system(Uuid::nil()))
        .await
        .unwrap();
    assert_eq!(counts["all"], 10_000);
    assert_eq!(counts["published"], 2_500);

    // The list's DB query, per filter, as Postgres measures it.
    let base = format!(
        "SELECT id, type, title, status, path, created_by, updated_by, updated_at, published_revision_id
           FROM content_item WHERE trashed_at IS NULL AND site_id = '{site}'"
    );
    let tail = "ORDER BY updated_at DESC, id DESC LIMIT 51";
    let cursor_at = chrono::Utc::now() - chrono::Duration::minutes(5_000);
    let filters = [
        ("none", String::new()),
        ("status", "AND status = 'published'".into()),
        ("type", "AND type = 'news'".into()),
        ("author", format!("AND created_by = '{}'", authors[3])),
        (
            "status+type",
            "AND status = 'draft' AND type = 'page'".into(),
        ),
        (
            "cursor",
            format!(
                "AND (updated_at, id) < ('{}', '{}')",
                cursor_at.to_rfc3339(),
                Uuid::max()
            ),
        ),
    ];
    for (name, f) in &filters {
        let sql = format!("{base} {f} {tail}");
        explain_ms(&db, &sql).await; // warm
        let ms = explain_ms(&db, &sql).await;
        report!("list query ({name}): {ms:.3}ms execution");
        assert!(ms < 10.0, "list query ({name}) took {ms}ms");
    }
    let counts_ms = explain_ms(
        &db,
        &format!("SELECT bucket, n FROM content_status_count WHERE site_id = '{site}'"),
    )
    .await;
    report!("counts query: {counts_ms:.3}ms execution");

    // And end to end through items::list (two queries, round trips included).
    for q in [
        items::ListQuery::default(),
        items::ListQuery {
            status: Some("draft".into()),
            ..Default::default()
        },
        items::ListQuery {
            author: Some(authors[7]),
            type_name: Some("news".into()),
            ..Default::default()
        },
    ] {
        let t = median(11, || async {
            items::list(&db, &super::Actor::system(Uuid::nil()), &q)
                .await
                .unwrap();
        })
        .await;
        report!(
            "items::list {:?}/{:?}/{:?}: {t:?} median wall",
            q.status,
            q.type_name,
            q.author
        );
        assert!(t < Duration::from_millis(10), "{t:?}");
    }

    // Public pages: render the published ones in a slice, then time the hot lookup.
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM content_item WHERE published_revision_id IS NOT NULL ORDER BY id LIMIT 500",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    let mut conn = db.acquire().await.unwrap();
    let t = Instant::now();
    for i in &ids {
        render::render_item(&mut conn, *i).await.unwrap().unwrap();
    }
    drop(conn);
    report!("rendered {} pages in {:?}", ids.len(), t.elapsed());
    let path: String =
        sqlx::query_scalar("SELECT path FROM rendered_page ORDER BY path LIMIT 1 OFFSET 250")
            .fetch_one(&db)
            .await
            .unwrap();
    let hot = format!(
        "SELECT html, etag FROM rendered_page
          WHERE site_id = (SELECT id FROM site ORDER BY created_at, id LIMIT 1) AND path = '{path}'"
    );
    explain_ms(&db, &hot).await;
    let ms = explain_ms(&db, &hot).await;
    report!("public page lookup: {ms:.3}ms execution");
    assert!(ms < 2.0);
    let a = app(db.clone()).await;
    let t = median(21, || async {
        assert_eq!(a.page(&path, None).await.0, StatusCode::OK);
    })
    .await;
    report!("public GET through the router: {t:?} median wall");
}

/// A call as a principal holding only `perms` (the dev/test permissions header).
async fn call_with(
    a: &App,
    perms: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header(super::actor::PRINCIPAL_HEADER, a.editor.to_string())
        .header(super::actor::PERMISSIONS_HEADER, perms);
    let body = match body {
        Some(b) => {
            req = req.header("content-type", "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let res = a
        .router
        .clone()
        .oneshot(req.body(body).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn permissions_are_enforced_by_the_service_layer() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    const VIEW: &str = "content.view";
    const EDITOR: &str = "content.view,content.edit,content.review";
    const PUBLISHER: &str = "content.view,content.edit,content.review,content.publish";
    let forbidden = |(s, v): (StatusCode, Value), perm: &str| {
        assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
        assert_eq!(v["type"], "forbidden");
        assert!(v["detail"].as_str().unwrap().contains(perm), "{v}");
    };

    // No content permission at all: not even the list.
    forbidden(
        call_with(&a, "people.view", "GET", "/api/v1/content", None).await,
        "content.view",
    );
    // content.view reads, but can't write.
    let (s, _) = call_with(&a, VIEW, "GET", "/api/v1/content/counts", None).await;
    assert_eq!(s, StatusCode::OK);
    let new = json!({"type": "page", "values": {"title": "Permits"}, "sections": []});
    forbidden(
        call_with(&a, VIEW, "POST", "/api/v1/content", Some(new.clone())).await,
        "content.edit",
    );

    // Editors write, submit and return; they can't publish or archive.
    let (s, item) = call_with(&a, EDITOR, "POST", "/api/v1/content", Some(new)).await;
    assert_eq!(s, StatusCode::CREATED, "{item}");
    let id = id(&item);
    let t = |action: &str| {
        (
            format!("/api/v1/content/{id}/transitions"),
            json!({"action": action}),
        )
    };
    for (action, perms, ok) in [
        ("publish", EDITOR, false),
        ("submit", EDITOR, true),
        ("return", VIEW, false),
        ("return", EDITOR, true),
        ("archive", EDITOR, false),
        ("publish", PUBLISHER, true),
    ] {
        let (uri, body) = t(action);
        let res = call_with(&a, perms, "POST", &uri, Some(body)).await;
        if ok {
            assert_eq!(res.0, StatusCode::OK, "{action} as {perms}: {}", res.1);
        } else {
            forbidden(
                res,
                super::actor::action_permission(serde_json::from_value(json!(action)).unwrap()),
            );
        }
    }

    // Trashing a live page is publishing; deleting for good needs content.delete.
    forbidden(
        call_with(
            &a,
            EDITOR,
            "POST",
            &format!("/api/v1/content/{id}/trash"),
            None,
        )
        .await,
        "content.publish",
    );
    let (s, _) = call_with(
        &a,
        PUBLISHER,
        "POST",
        &format!("/api/v1/content/{id}/trash"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    forbidden(
        call_with(
            &a,
            PUBLISHER,
            "DELETE",
            &format!("/api/v1/content/{id}"),
            None,
        )
        .await,
        "content.delete",
    );
    let (s, _) = call_with(
        &a,
        "content.*",
        "DELETE",
        &format!("/api/v1/content/{id}"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);

    // Redirects: content.view reads them, structure.change changes them.
    forbidden(
        call_with(&a, "people.view", "GET", "/api/v1/redirects", None).await,
        "content.view",
    );
    forbidden(
        call_with(
            &a,
            PUBLISHER,
            "POST",
            "/api/v1/redirects",
            Some(json!({"from_path": "/old", "to_path": "/new"})),
        )
        .await,
        "structure.change",
    );

    // The seeded roles carry them.
    let roles: Vec<(String, Vec<String>)> = sqlx::query_as(
        "SELECT slug, permissions FROM role WHERE slug IN ('editor', 'publisher') ORDER BY slug",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(roles.len(), 2);
    assert!(
        roles[0].1.contains(&"content.edit".to_string())
            && !roles[0].1.contains(&"content.publish".to_string())
    );
    assert!(
        roles[1].1.contains(&"content.publish".to_string())
            && !roles[1].1.contains(&"content.delete".to_string())
    );
}

// --- Custom workflows (S17, S18) -------------------------------------------------------------

/// The id of the state called `name` in workflow `w` (as the API returns it).
fn state_id(w: &Value, name: &str) -> String {
    w["states"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == name)
        .unwrap_or_else(|| panic!("no state {name} in {w:#}"))["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn custom_workflow_decides_the_moves() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    let w = a
        .ok(
            "POST",
            "/api/v1/workflows",
            Some(json!({"name": "Legal desk"})),
        )
        .await;
    let wid = id(&w);
    // Two review states; no Scheduled or Archived.
    let w = a
        .ok(
            "PUT",
            &format!("/api/v1/workflows/{wid}"),
            Some(json!({
                "states": [
                    {"id": state_id(&w, "Draft"), "name": "Draft", "shape": "draft"},
                    {"id": state_id(&w, "In review"), "name": "Legal review", "shape": "in_review"},
                    {"name": "Final review", "shape": "in_review"},
                    {"id": state_id(&w, "Published"), "name": "Published", "shape": "published"},
                ],
                "transitions": [
                    {"from": "Draft", "to": "Legal review"},
                    {"from": "Legal review", "to": "Final review", "name": "Cleared by legal"},
                    {"from": "Final review", "to": "Published"},
                    {"from": "Published", "to": "Draft"},
                ],
            })),
        )
        .await;
    assert_eq!(w["states"].as_array().unwrap().len(), 4);
    assert_eq!(w["transitions"][0]["name"], "Send for review");
    let final_review = state_id(&w, "Final review");

    // An item made before the type changes workflow keeps working afterwards.
    let iid = id(&a.create_page("Leaf collection", json!({})).await);
    a.ok(
        "PUT",
        "/api/v1/content-types/page/workflow",
        Some(json!({"workflow": wid})),
    )
    .await;

    let v = a.ok("GET", &format!("/api/v1/content/{iid}"), None).await;
    assert_eq!(v["state"]["name"], "Draft");
    assert_eq!(v["allowed_actions"], json!(["submit"]));
    assert_eq!(v["moves"].as_array().unwrap().len(), 1);
    // v1 would allow publishing a draft; this workflow does not.
    let (s, e) = a.act(&iid, "publish").await;
    assert_eq!(s, StatusCode::CONFLICT, "{e}");
    assert_eq!(e["type"], "transition_not_allowed");
    assert!(
        e["detail"].as_str().unwrap().contains("Send for review"),
        "{e}"
    );

    let v = a.act(&iid, "submit").await.1;
    assert_eq!(
        (v["status"].as_str(), v["state"]["name"].as_str()),
        (Some("in_review"), Some("Legal review"))
    );
    // The review queue (C14) still finds it: the status is the shape.
    let q = a.ok("GET", "/api/v1/content?status=in_review", None).await;
    assert!(q.to_string().contains(&iid), "{q}");
    assert_eq!(a.act(&iid, "publish").await.0, StatusCode::CONFLICT);

    // Between two states of one shape: by state id.
    let v = a
        .ok(
            "POST",
            &format!("/api/v1/content/{iid}/transitions"),
            Some(json!({"to": final_review})),
        )
        .await;
    assert_eq!(
        (v["status"].as_str(), v["state"]["name"].as_str()),
        (Some("in_review"), Some("Final review"))
    );
    assert_eq!(v["allowed_actions"], json!(["publish"]));
    let v = a.act(&iid, "publish").await.1;
    assert_eq!(v["status"], "published");
    let path = v["path"].as_str().unwrap().to_owned();
    assert_eq!(
        a.page(&path, None).await.0,
        StatusCode::OK,
        "public at {path}"
    );
    // No Archived state: archive is not a move here.
    assert_eq!(a.act(&iid, "archive").await.0, StatusCode::CONFLICT);
    let v = a.act(&iid, "unpublish").await.1;
    assert_eq!(
        (v["status"].as_str(), v["state"]["name"].as_str()),
        (Some("draft"), Some("Draft"))
    );
    assert_eq!(a.page(&path, None).await.0, StatusCode::NOT_FOUND);
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_event WHERE action = 'content.move' AND target_id = $1",
    )
    .bind(&iid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(n, 1);

    // Saving over a published page puts it back in the first Draft state.
    a.act(&iid, "submit").await;
    a.ok(
        "POST",
        &format!("/api/v1/content/{iid}/transitions"),
        Some(json!({"to": final_review})),
    )
    .await;
    a.act(&iid, "publish").await;
    let v = a
        .ok(
            "PUT",
            &format!("/api/v1/content/{iid}/draft"),
            Some(json!({"values": {"title": "Leaf collection dates"}, "sections": []})),
        )
        .await;
    assert_eq!(
        (v["status"].as_str(), v["state"]["name"].as_str()),
        (Some("draft"), Some("Draft"))
    );
}

#[tokio::test]
async fn a_type_moved_to_a_smaller_workflow_is_never_stuck() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    let iid = id(&a.create_page("Old notice", json!({})).await);
    a.act(&iid, "archive").await;
    let w = a
        .ok("POST", "/api/v1/workflows", Some(json!({"name": "Short"})))
        .await;
    let wid = id(&w);
    a.ok(
        "PUT",
        &format!("/api/v1/workflows/{wid}"),
        Some(json!({
            "states": [
                {"id": state_id(&w, "Draft"), "name": "Draft", "shape": "draft"},
                {"id": state_id(&w, "Published"), "name": "Published", "shape": "published"},
            ],
            "transitions": [{"from": "Draft", "to": "Published"}],
        })),
    )
    .await;
    a.ok(
        "PUT",
        "/api/v1/content-types/page/workflow",
        Some(json!({"workflow": wid})),
    )
    .await;
    let v = a.ok("GET", &format!("/api/v1/content/{iid}"), None).await;
    assert!(v["state"].is_null());
    assert_eq!(v["allowed_actions"], json!(["unarchive"]));
    let v = a.act(&iid, "unarchive").await.1;
    assert_eq!(
        (v["status"].as_str(), v["state"]["name"].as_str()),
        (Some("draft"), Some("Draft"))
    );
    assert_eq!(a.act(&iid, "publish").await.1["status"], "published");
}

#[tokio::test]
async fn roles_and_agents_are_held_to_the_workflow() {
    let db = crate::db::test_database().await;
    let mut a = app(db.clone()).await;
    const EDITOR_ROLE: &str = "01938a00-0000-7000-8000-00000000e001";
    const PUBLISHER_ROLE: &str = "01938a00-0000-7000-8000-00000000e002";
    const EDITOR: &str = "content.view,content.edit,content.review";
    let person = Uuid::now_v7();
    let agent = Uuid::now_v7();
    for (p, kind) in [(person, "person"), (agent, "agent")] {
        sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, $2)")
            .bind(p)
            .bind(kind)
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO principal_role (principal_id, role_id) VALUES ($1, $2::uuid)")
            .bind(p)
            .bind(EDITOR_ROLE)
            .execute(&db)
            .await
            .unwrap();
    }
    let iid = id(&a.create_page("Budget hearing", json!({})).await);
    let item_uri = format!("/api/v1/content/{iid}/transitions");
    let submit = json!({"action": "submit"});

    // The built-in workflow, untouched: the permission decides, as in v1.
    a.editor = person;
    let (s, v) = call_with(&a, EDITOR, "POST", &item_uri, Some(submit.clone())).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, _) = call_with(
        &a,
        EDITOR,
        "POST",
        &item_uri,
        Some(json!({"action": "return"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    // Only publishers may send for review now, and agents may not.
    let w = a
        .ok(
            "GET",
            &format!("/api/v1/workflows/{}", super::workflows::BUILT_IN),
            None,
        )
        .await;
    let mut moves: Vec<Value> = w["transitions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| json!({"name": t["name"], "from": t["from"], "to": t["to"], "roles": t["roles"], "agents": t["agents"]}))
        .collect();
    moves[0]["roles"] = json!([PUBLISHER_ROLE]);
    moves[0]["agents"] = json!(false);
    assert_eq!(moves[0]["name"], "Send for review");
    a.ok(
        "PUT",
        &format!("/api/v1/workflows/{}", super::workflows::BUILT_IN),
        Some(json!({"transitions": moves})),
    )
    .await;

    let (s, v) = call_with(&a, EDITOR, "POST", &item_uri, Some(submit.clone())).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    assert!(
        v["title"].as_str().unwrap().contains("Send for review"),
        "{v}"
    );
    a.editor = agent;
    let (s, v) = call_with(&a, EDITOR, "POST", &item_uri, Some(submit.clone())).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    assert!(v["detail"].as_str().unwrap().contains("agents"), "{v}");

    // Give the person the publisher role: allowed.
    sqlx::query("INSERT INTO principal_role (principal_id, role_id) VALUES ($1, $2::uuid)")
        .bind(person)
        .bind(PUBLISHER_ROLE)
        .execute(&db)
        .await
        .unwrap();
    a.editor = person;
    let (s, v) = call_with(&a, EDITOR, "POST", &item_uri, Some(submit)).await;
    assert_eq!(
        (s, v["status"].as_str()),
        (StatusCode::OK, Some("in_review")),
        "{v}"
    );
    // Other moves keep v1's rule.
    let (s, _) = call_with(
        &a,
        EDITOR,
        "POST",
        &item_uri,
        Some(json!({"action": "publish"})),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn workflows_are_checked_and_guarded() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    let built_in = super::workflows::BUILT_IN;
    let (s, v) = a
        .call("DELETE", &format!("/api/v1/workflows/{built_in}"), None)
        .await;
    assert_eq!(
        (s, v["type"].as_str()),
        (StatusCode::CONFLICT, Some("built_in"))
    );

    let w = a
        .ok(
            "POST",
            "/api/v1/workflows",
            Some(json!({"name": "News desk"})),
        )
        .await;
    let wid = id(&w);
    assert_eq!(
        w["states"].as_array().unwrap().len(),
        5,
        "a copy of Standard"
    );
    let (s, v) = a
        .call(
            "POST",
            "/api/v1/workflows",
            Some(json!({"name": "news DESK"})),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(codes(&v), vec![("name".into(), "taken".into())]);

    let (s, v) = a
        .call(
            "PUT",
            &format!("/api/v1/workflows/{wid}"),
            Some(json!({
                "states": [
                    {"name": "Draft", "shape": "draft"},
                    {"name": "draft", "shape": "in_review"},
                    {"name": "Gone", "shape": "archived"},
                    {"name": "Live", "shape": "published"},
                ],
                "transitions": [
                    {"from": "Gone", "to": "Live"},
                    {"from": "Draft", "to": "Nowhere"},
                    {"from": "Draft", "to": "Live"},
                    {"from": "Draft", "to": "Live"},
                ],
            })),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(
        codes(&v),
        vec![
            ("states[1].name".into(), "taken".into()),
            ("transitions[0].to".into(), "not_a_move".into()),
            ("transitions[1].to".into(), "unknown_state".into()),
            ("transitions[3].to".into(), "duplicate".into()),
        ]
    );

    // In use: refused until the type moves back.
    a.ok(
        "PUT",
        "/api/v1/content-types/news/workflow",
        Some(json!({"workflow": wid})),
    )
    .await;
    let (s, v) = a
        .call("DELETE", &format!("/api/v1/workflows/{wid}"), None)
        .await;
    assert_eq!(
        (s, v["type"].as_str()),
        (StatusCode::CONFLICT, Some("in_use")),
        "{v}"
    );
    let all = a.ok("GET", "/api/v1/workflows", None).await;
    assert_eq!(all["workflows"][0]["built_in"], true);
    assert_eq!(all["workflows"][1]["content_types"][0]["name"], "news");
    a.ok(
        "PUT",
        "/api/v1/content-types/news/workflow",
        Some(json!({"workflow": built_in})),
    )
    .await;
    let (s, _) = a
        .call("DELETE", &format!("/api/v1/workflows/{wid}"), None)
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);

    // A new content type uses the built-in workflow.
    let t: Uuid =
        sqlx::query_scalar("SELECT workflow_id FROM content_type WHERE machine_name = 'page'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(t, built_in);
}

// --- Translation (T02, C13) ------------------------------------------------------------------

/// Adds Spanish, live.
async fn spanish(a: &App) {
    let (s, v) = a
        .call(
            "POST",
            "/api/v1/languages",
            Some(json!({"code": "es", "live": true})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
}

async fn translated_permit_page(a: &App) -> (String, Value) {
    let item = a
        .create_page(
            "Apply for a building permit",
            json!({"path": "/permits", "values": {"title": "Apply for a building permit",
                "summary": "<p>Apply online or at the counter.</p>"},
             "sections": [
                {"type": "text", "values": {"body": "<p>Most permits take 5 days.</p>"}},
                {"type": "steps", "values": {"steps": ["Check", "Upload", "Pay", "Book"]}},
                {"type": "contact", "values": {"name": "Inspections", "email": "i@portalder.gov"}}]}),
        )
        .await;
    (id(&item), item)
}

fn part<'a>(t: &'a Value, key_start: &str, n: usize) -> &'a Value {
    t["parts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["key"].as_str().unwrap().starts_with(key_start))
        .nth(n)
        .unwrap_or_else(|| panic!("no part {key_start} {n} in {t:#}"))
}

#[tokio::test]
async fn languages_are_added_checked_and_removed() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    let (s, v) = a
        .call("POST", "/api/v1/languages", Some(json!({"code": ""})))
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(codes(&v), [("code".into(), "code".into())]);
    let (s, _) = a
        .call("POST", "/api/v1/languages", Some(json!({"code": "ES"})))
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "codes are lower case");
    spanish(&a).await;
    let (s, _) = a
        .call("POST", "/api/v1/languages", Some(json!({"code": "es"})))
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "no duplicates");
    let pt = a
        .ok(
            "POST",
            "/api/v1/languages",
            Some(json!({"code": "pt", "fallback": ["es", "en", "pt"]})),
        )
        .await;
    assert_eq!(pt["name"], "Portuguese");
    assert_eq!(pt["native_name"], "Português");
    assert_eq!(pt["live"], false);
    assert_eq!(
        pt["fallback"],
        json!(["es"]),
        "the default and itself are never in the chain"
    );
    let (s, _) = a
        .call(
            "PATCH",
            "/api/v1/languages/pt",
            Some(json!({"fallback": ["fr"]})),
        )
        .await;
    assert_eq!(
        s,
        StatusCode::UNPROCESSABLE_ENTITY,
        "only the site's own languages"
    );

    let list = a.ok("GET", "/api/v1/languages", None).await;
    let codes_: Vec<&str> = list["languages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes_, ["en", "es", "pt"], "the default first");
    assert_eq!(list["languages"][0]["default"], true);
    assert_eq!(list["missing"], "notice");

    let (s, _) = a.call("DELETE", "/api/v1/languages/en", None).await;
    assert_eq!(s, StatusCode::CONFLICT, "the default stays");
    let (s, _) = a.call("DELETE", "/api/v1/languages/es", None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let list = a.ok("GET", "/api/v1/languages", None).await;
    assert_eq!(list["languages"][2], Value::Null);
    assert_eq!(
        list["languages"][1]["fallback"],
        json!([]),
        "dropped from chains"
    );

    // A language with no translations can become the default; the old one keeps going.
    a.ok(
        "PATCH",
        "/api/v1/languages/pt",
        Some(json!({"make_default": true})),
    )
    .await;
    let list = a.ok("GET", "/api/v1/languages", None).await;
    assert_eq!(list["languages"][0]["code"], "pt");
    assert_eq!(list["languages"][0]["live"], true, "the default is live");
}

#[tokio::test]
async fn translations_go_part_by_part_and_notice_changes() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    spanish(&a).await;
    let (iid, item) = translated_permit_page(&a).await;
    let base = format!("/api/v1/content/{iid}/translations/es");
    let t = a.ok("GET", &base, None).await;
    assert_eq!(t["exists"], false);
    assert_eq!(t["from_lang"], "en");
    let keys: Vec<&str> = t["parts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["label"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["Title", "Summary", "Text", "Steps", "Contact"]);
    assert!(
        t["parts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["state"]["state"] == "not_started")
    );
    // The email is the same in every language: not part of the contact to translate.
    let contact = part(&t, "section:", 2);
    let names: Vec<&str> = contact["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["name"]);

    let text_id = item["latest_revision"]["sections"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let steps_id = item["latest_revision"]["sections"][1]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Problems are named by where they are.
    let (s, v) = a
        .call(
            "PUT",
            &base,
            Some(json!({"values": {"fee": "x"}, "sections": {text_id.clone(): {"body": "<script>x</script>"}}})),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    let c = codes(&v);
    assert!(
        c.iter()
            .any(|(p, k)| p == "values.fee" && k == "not_translated"),
        "{c:?}"
    );
    assert!(
        c.iter()
            .any(|(p, _)| p.starts_with(&format!("sections.{text_id}.body"))),
        "{c:?}"
    );

    let t = a
        .ok(
            "PUT",
            &base,
            Some(
                json!({"values": {"title": "Solicitar un permiso de construcción",
                                    "summary": "<p>Solicite en línea.</p>"},
                        "sections": {text_id.clone(): {"body": "<p>La mayoría tarda 5 días.</p>"},
                                     steps_id.clone(): {"steps": ["Compruebe", "Suba", "Pague"]}}}),
            ),
        )
        .await;
    assert_eq!(t["exists"], true);
    assert_eq!(t["status"], "draft");
    assert_eq!(t["latest_revision"]["number"], 1);
    assert_eq!(t["translated"], 3);
    assert_eq!(t["total"], 5);
    assert_eq!(part(&t, "field:title", 0)["state"]["state"], "translated");
    let steps = part(&t, "section:", 1);
    assert_eq!(steps["state"]["state"], "started");
    assert_eq!(steps["state"]["done"], 3);
    assert_eq!(steps["state"]["total"], 4);
    assert_eq!(part(&t, "section:", 2)["state"]["state"], "not_started");

    // Someone else saved since: refused, nothing lost.
    let (s, _) = a
        .call(
            "PUT",
            &base,
            Some(json!({"values": {"title": "Otra"}, "base_revision_id": Uuid::now_v7()})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);

    // The original changes its text: only that part is marked.
    let mut sections = item["latest_revision"]["sections"].clone();
    sections[0]["values"]["body"] = json!("<p>Most permits take 3 days.</p>");
    a.ok(
        "PUT",
        &format!("/api/v1/content/{iid}/draft"),
        Some(json!({"values": item["latest_revision"]["values"], "sections": sections})),
    )
    .await;
    let t = a.ok("GET", &base, None).await;
    assert_eq!(part(&t, "section:", 0)["state"]["state"], "changed");
    assert_eq!(part(&t, "field:title", 0)["state"]["state"], "translated");
    assert_eq!(t["translated"], 2);
    // Saving another part leaves the mark; translating the part again clears it.
    let t = a
        .ok("PUT", &base, Some(json!({"sections": {steps_id.clone(): {"steps": ["Compruebe", "Suba", "Pague", "Reserve"]}}})))
        .await;
    assert_eq!(part(&t, "section:", 0)["state"]["state"], "changed");
    assert_eq!(part(&t, "section:", 1)["state"]["state"], "translated");
    let t = a
        .ok(
            "PUT",
            &base,
            Some(
                json!({"sections": {text_id.clone(): {"body": "<p>La mayoría tarda 3 días.</p>"}}}),
            ),
        )
        .await;
    assert_eq!(part(&t, "section:", 0)["state"]["state"], "translated");
    assert_eq!(t["latest_revision"]["number"], 3);

    // A type that is not translated has no translations.
    a.ok(
        "PATCH",
        "/api/v1/translation-settings",
        Some(json!({"types": ["news"]})),
    )
    .await;
    let (s, v) = a.call("GET", &base, None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    a.ok(
        "PATCH",
        "/api/v1/translation-settings",
        Some(json!({"types": ["page", "news"], "fields": {"page": {"summary": false}}})),
    )
    .await;
    let t = a.ok("GET", &base, None).await;
    assert!(
        !t["parts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["key"] == "field:summary"),
        "summary is now the same in every language"
    );
    // The default language is not a translation.
    let (s, _) = a
        .call(
            "GET",
            &format!("/api/v1/content/{iid}/translations/en"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
}

async fn stored_lang(db: &PgPool, path: &str) -> Option<(String, Vec<String>)> {
    sqlx::query_as("SELECT lang, dependencies FROM rendered_page WHERE path = $1")
        .bind(path)
        .fetch_optional(db)
        .await
        .unwrap()
}

#[tokio::test]
async fn translated_pages_for_visitors() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    spanish(&a).await;
    let (iid, item) = translated_permit_page(&a).await;
    let text_id = item["latest_revision"]["sections"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    a.act(&iid, "publish").await;
    let base = format!("/api/v1/content/{iid}/translations/es");

    // No translation yet: the English page at the Spanish address, with a notice in Spanish.
    let (s, _, html) = a.page("/es/permits", None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains("<html lang=\"en\">"), "{html}");
    assert!(html.contains(
        "<p class=\"lang-notice\" lang=\"es\">Esta página aún no está disponible en español."
    ));
    assert!(
        !html.contains("hreflang"),
        "no alternates until there is a translation"
    );

    a.ok(
        "PUT",
        &base,
        Some(json!({"values": {"title": "Solicitar un permiso"},
                    "sections": {text_id.clone(): {"body": "<p>La mayoría tarda 5 días.</p>"}}})),
    )
    .await;
    // Not published yet: visitors still get the notice page.
    assert!(a.page("/es/permits", None).await.2.contains("lang-notice"));
    let (s, v) = a
        .call(
            "POST",
            &format!("{base}/transitions"),
            Some(json!({"action": "schedule"})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    let t = a
        .ok(
            "POST",
            &format!("{base}/transitions"),
            Some(json!({"action": "publish"})),
        )
        .await;
    assert_eq!(t["status"], "published");
    assert_eq!(t["published_revision"], 1);

    let (s, _, html) = a.page("/es/permits", None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains("<html lang=\"es\">"));
    assert!(html.contains("<h1>Solicitar un permiso</h1>"));
    assert!(html.contains("<p>La mayoría tarda 5 días.</p>"));
    assert!(!html.contains("lang-notice"));
    // Untranslated parts keep the original's words, marked as English; so is the frame.
    assert!(
        html.contains("<div lang=\"en\">\n<section class=\"steps\""),
        "{html}"
    );
    // The theme's own words are in Spanish.
    assert!(
        html.contains("<a class=\"skip\" href=\"#main\">Ir al contenido principal</a>"),
        "{html}"
    );
    assert!(html.contains("<nav class=\"crumbs\" aria-label=\"Ruta de navegación\">"));
    assert!(html.contains("<li><a href=\"/es\">Inicio</a></li>"));
    // Alternates and the switcher, on both pages.
    for p in ["/es/permits", "/permits"] {
        let html = a.page(p, None).await.2;
        assert!(
            html.contains(
                "<link rel=\"alternate\" hreflang=\"en\" href=\"https://portalder.gov/permits\">"
            ),
            "{p}: {html}"
        );
        assert!(html.contains(
            "<link rel=\"alternate\" hreflang=\"es\" href=\"https://portalder.gov/es/permits\">"
        ));
        assert!(html.contains(
            "<link rel=\"alternate\" hreflang=\"x-default\" href=\"https://portalder.gov/permits\">"
        ));
        assert!(html.contains("<a href=\"/es/permits\" hreflang=\"es\" lang=\"es\""));
    }
    assert!(
        a.page("/es/permits", None)
            .await
            .2
            .contains("<link rel=\"canonical\" href=\"https://portalder.gov/es/permits\">")
    );

    // The store keeps one page per language, both built from the item.
    let (lang, deps) = stored_lang(&db, "/es/permits").await.expect("stored");
    assert_eq!(lang, "es");
    assert!(deps.contains(&format!("item:{iid}")));
    assert!(deps.contains(&"languages".to_owned()));
    assert_eq!(stored_lang(&db, "/permits").await.unwrap().0, "");
    // A new original revision going live drops both; a settings change drops both.
    a.act(&iid, "unpublish").await;
    assert!(stored_lang(&db, "/es/permits").await.is_none());
    assert_eq!(
        a.page("/es/permits", None).await.0,
        StatusCode::NOT_FOUND,
        "the original is off"
    );
    a.act(&iid, "publish").await;
    a.page("/es/permits", None).await;
    assert!(stored_lang(&db, "/es/permits").await.is_some());
    a.ok(
        "PATCH",
        "/api/v1/translation-settings",
        Some(json!({"missing": "not_found"})),
    )
    .await;
    assert!(stored_lang(&db, "/es/permits").await.is_none());
    assert!(stored_lang(&db, "/permits").await.is_none());

    // Trailing slashes and odd case go to the address.
    let (s, h, _) = a.page("/es/permits/", None).await;
    assert_eq!(s, StatusCode::MOVED_PERMANENTLY);
    assert_eq!(h["location"], "/es/permits");

    // A page with no translation: by the setting.
    let other = id(&a.create_page("Parking", json!({"path": "/parking"})).await);
    a.act(&other, "publish").await;
    assert_eq!(a.page("/es/parking", None).await.0, StatusCode::NOT_FOUND);
    a.ok(
        "PATCH",
        "/api/v1/translation-settings",
        Some(json!({"missing": "home"})),
    )
    .await;
    let (s, h, _) = a.page("/es/parking", None).await;
    assert_eq!(s, StatusCode::FOUND);
    assert_eq!(h["location"], "/es");

    // Portuguese falls back to Spanish before English.
    a.ok(
        "POST",
        "/api/v1/languages",
        Some(json!({"code": "pt", "live": true, "fallback": ["es"]})),
    )
    .await;
    let (s, _, html) = a.page("/pt/permits", None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains("<html lang=\"es\">"));
    assert!(html.contains("<p class=\"lang-notice\" lang=\"pt\">Esta página ainda não está disponível em português. (Español)</p>"), "{html}");
    // A language that is not live has no addresses.
    a.ok(
        "PATCH",
        "/api/v1/languages/pt",
        Some(json!({"live": false})),
    )
    .await;
    assert_eq!(a.page("/pt/permits", None).await.0, StatusCode::NOT_FOUND);

    // A type that is not translated lives only at its own address.
    a.ok(
        "PATCH",
        "/api/v1/translation-settings",
        Some(json!({"types": ["news"]})),
    )
    .await;
    let (s, h, _) = a.page("/es/permits", None).await;
    assert_eq!(s, StatusCode::FOUND);
    assert_eq!(h["location"], "/permits");
    assert!(!a.page("/permits", None).await.2.contains("hreflang"));
}

#[tokio::test]
async fn suggested_translations_are_accepted_or_dismissed() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    spanish(&a).await;
    let (iid, item) = translated_permit_page(&a).await;
    let steps_id = item["latest_revision"]["sections"][1]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let agent = Uuid::now_v7();
    let base = format!("/api/v1/content/{iid}/translations/es");
    a.ok("POST", &format!("{base}/request"), None).await;
    let r = a.ok("GET", "/api/v1/translation-requests", None).await;
    assert_eq!(r["items"][0]["item_id"], iid.as_str());

    let (s, v) = a
        .call_as(
            agent,
            "POST",
            &format!("{base}/suggestions"),
            Some(json!({"part": format!("section:{steps_id}"),
                        "values": {"steps": ["Compruebe", "Suba", "Pague", "Reserve"]},
                        "note": "Machine translation, checked"})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let sid = id(&v);
    let r = a.ok("GET", "/api/v1/translation-requests", None).await;
    assert_eq!(r["items"], json!([]), "answered");
    let (s, _) = a
        .call_as(
            agent,
            "POST",
            &format!("{base}/suggestions"),
            Some(json!({"part": "field:nope", "values": {"x": "y"}})),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let t = a.ok("GET", &base, None).await;
    assert_eq!(t["pending_suggestions"][0]["id"], sid.as_str());

    let t = a
        .ok(
            "POST",
            &format!("/api/v1/translation-suggestions/{sid}/accept"),
            None,
        )
        .await;
    assert_eq!(part(&t, "section:", 1)["state"]["state"], "translated");
    assert_eq!(
        t["latest_revision"]["credited_ids"][0],
        agent.to_string().as_str()
    );
    assert_eq!(t["pending_suggestions"], json!([]));
    let (s, _) = a
        .call(
            "POST",
            &format!("/api/v1/translation-suggestions/{sid}/accept"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "decided once");

    let v = a
        .ok(
            "POST",
            &format!("{base}/suggestions"),
            Some(json!({"part": "field:title", "values": {"title": "Permiso"}})),
        )
        .await;
    let d = a
        .ok(
            "POST",
            &format!("/api/v1/translation-suggestions/{}/dismiss", id(&v)),
            Some(json!({"reason": "Too short"})),
        )
        .await;
    assert_eq!(d["status"], "dismissed");
}

#[tokio::test]
async fn translations_follow_the_workflow() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    spanish(&a).await;
    let (iid, _) = translated_permit_page(&a).await;
    let base = format!("/api/v1/content/{iid}/translations/es");
    let (s, _) = a
        .call(
            "POST",
            &format!("{base}/transitions"),
            Some(json!({"action": "publish"})),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "nothing to publish yet");
    let t = a
        .ok("PUT", &base, Some(json!({"values": {"title": "Permiso"}})))
        .await;
    let names: Vec<&str> = t["moves"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"Send for review"), "{names:?}");
    assert!(
        !t["moves"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["status"] == "scheduled")
    );
    let t = a
        .ok(
            "POST",
            &format!("{base}/transitions"),
            Some(json!({"action": "submit"})),
        )
        .await;
    assert_eq!(t["status"], "in_review");
    // Saving keeps it in review, as with the original.
    let t = a
        .ok("PUT", &base, Some(json!({"values": {"title": "Permisos"}})))
        .await;
    assert_eq!(t["status"], "in_review");
    let t = a
        .ok(
            "POST",
            &format!("{base}/transitions"),
            Some(json!({"action": "publish"})),
        )
        .await;
    assert_eq!(t["status"], "published");
    // A new revision over a published translation goes back to draft; visitors keep revision 2.
    let t = a
        .ok(
            "PUT",
            &base,
            Some(json!({"values": {"title": "Permisos de obra"}})),
        )
        .await;
    assert_eq!(t["status"], "draft");
    assert_eq!(t["published_revision"], 2);
    // The audit trail has each step.
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_event WHERE target_id = $1 AND action LIKE 'translation.%'",
    )
    .bind(&iid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(n, 5, "three saves, submit, publish");
    let list = a
        .ok("GET", &format!("/api/v1/content/{iid}/translations"), None)
        .await;
    assert_eq!(list["items"][0]["lang"], "es");
    assert_eq!(list["items"][0]["published"], true);
}

#[tokio::test]
async fn menus_follow_the_page_language() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    spanish(&a).await;
    let (iid, _) = translated_permit_page(&a).await;
    a.act(&iid, "publish").await;
    let base = format!("/api/v1/content/{iid}/translations/es");
    a.ok("PUT", &base, Some(json!({"values": {"title": "Permisos"}})))
        .await;
    a.ok(
        "POST",
        &format!("{base}/transitions"),
        Some(json!({"action": "publish"})),
    )
    .await;
    let other = id(&a.create_page("Parking", json!({"path": "/parking"})).await);
    a.act(&other, "publish").await;
    let (s, v) = a
        .call(
            "POST",
            "/api/v1/menus/main/links",
            Some(json!({"label": "Permits", "item_id": iid, "translations": {"fr": "Permis"}})),
        )
        .await;
    assert_eq!(
        s,
        StatusCode::UNPROCESSABLE_ENTITY,
        "only the site's languages: {v}"
    );
    let l = a
        .ok(
            "POST",
            "/api/v1/menus/main/links",
            Some(json!({"label": "Permits", "item_id": iid, "translations": {"es": "Permisos"}})),
        )
        .await;
    assert_eq!(l["translations"]["es"], "Permisos");
    a.ok(
        "POST",
        "/api/v1/menus/main/links",
        Some(json!({"label": "Parking", "item_id": other})),
    )
    .await;
    let (_, _, html) = a.page("/es/permits", None).await;
    assert!(
        html.contains("<a href=\"/es/permits\" aria-current=\"page\">Permisos</a>"),
        "{html}"
    );
    assert!(
        html.contains("<a href=\"/es/parking\" lang=\"en\">Parking</a>"),
        "an untranslated title keeps its language"
    );
    let html = a.page("/permits", None).await.2;
    assert!(html.contains("<a href=\"/permits\" aria-current=\"page\">Permits</a>"));
    // Changing a title drops the pages that show the menu.
    a.page("/es/permits", None).await;
    let lid = l["id"].as_str().unwrap();
    a.ok(
        "PUT",
        &format!("/api/v1/menu-links/{lid}"),
        Some(json!({"label": "Permits", "item_id": iid, "translations": {"es": "Licencias"}})),
    )
    .await;
    assert!(stored_lang(&db, "/es/permits").await.is_none());
    assert!(
        a.page("/es/permits", None)
            .await
            .2
            .contains(">Licencias</a>")
    );
}
