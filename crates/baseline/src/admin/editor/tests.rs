//! The inline editor's server side against a real Postgres (`db::test_database`), through the
//! router: the page, autosave into a working copy, one revision per session, merges and
//! conflicts, Send for review blocked by accessibility problems, presence.
//! (`sanitize`, `tracked` and `session::merge` have their own unit tests.)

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
}

async fn app(db: PgPool) -> App {
    seed::ensure_site(&db).await.unwrap();
    let state = AppState {
        db,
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
    }
}

impl App {
    async fn call(
        &self,
        who: Uuid,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, String) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(crate::content::actor::PRINCIPAL_HEADER, who.to_string());
        if body.is_some() {
            req = req.header(header::CONTENT_TYPE, "application/json");
        }
        let req = req
            .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
            .unwrap();
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 22)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn json(&self, who: Uuid, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
        let (s, text) = self.call(who, method, uri, Some(body)).await;
        (s, serde_json::from_str(&text).unwrap_or(Value::Null))
    }
}

/// A draft page with two text sections; returns (item id, base revision, section ids).
async fn page(a: &App, who: Uuid, second: &str) -> (String, String, Vec<String>) {
    let (s, v) = a
        .json(
            who,
            "POST",
            "/api/v1/content",
            json!({"type": "page", "values": {"title": "Permits"}, "sections": [
                {"type": "text", "values": {"body": "<p>Most work needs a permit.</p>"}},
                {"type": "text", "values": {"body": second}},
            ]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let ids = v["latest_revision"]["sections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_string())
        .collect();
    (
        v["id"].as_str().unwrap().to_string(),
        v["latest_revision"]["id"].as_str().unwrap().to_string(),
        ids,
    )
}

fn body(
    session: Uuid,
    base: &str,
    version: Option<i64>,
    ids: &[String],
    first: &str,
    second: &str,
) -> Value {
    json!({
        "session": session, "base_revision_id": base, "version": version,
        "values": {"title": "Permits"},
        "sections": [
            {"id": ids[0], "type": "text", "values": {"body": first}},
            {"id": ids[1], "type": "text", "values": {"body": second}},
        ],
    })
}

#[tokio::test]
async fn autosave_is_one_revision_per_session() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    let me = Uuid::now_v7();
    let (id, base, ids) = page(&a, me, "<p>Reviewed within 30 days.</p>").await;

    // The editor page draws the theme's own page into the canvas.
    let (s, html) = a
        .call(me, "GET", &format!("/admin/content/{id}/edit"), None)
        .await;
    assert_eq!(s, StatusCode::OK, "{html}");
    assert!(
        html.contains("srcdoc=\"&#60;!doctype html&#62;"),
        "canvas is a whole page"
    );
    assert!(html.contains("data-section=&#34;"), "sections are marked");
    assert!(html.contains("id=\"ie-data\""));

    // Autosave: browser HTML comes back as the allowed subset, and makes no revision.
    let session = Uuid::now_v7();
    let save = format!("/admin/content/{id}/edit/save");
    let mut b = body(
        session,
        &base,
        None,
        &ids,
        "Most work <b style=\"x\">needs</b> a permit.<div>Second line</div>",
        "<p>Reviewed within 30 days.</p>",
    );
    b["render"] = json!([ids[0]]);
    let (s, v) = a.json(me, "PUT", &save, b).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["version"], 1);
    assert_eq!(v["checks"]["count"], 0);
    let drawn = v["html"][&ids[0]].as_str().unwrap();
    assert!(
        drawn.contains("<p>Most work <strong>needs</strong> a permit.</p><p>Second line</p>"),
        "{drawn}"
    );
    // A second save in the session, with the version it saw.
    let (s, v) = a
        .json(
            me,
            "PUT",
            &save,
            body(
                session,
                &base,
                Some(1),
                &ids,
                "<p>Edited again.</p>",
                "<p>Reviewed within 30 days.</p>",
            ),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["version"], 2);
    // An old version: another tab saved since.
    let (s, v) = a
        .json(
            me,
            "PUT",
            &save,
            body(session, &base, Some(1), &ids, "<p>x</p>", "<p>y</p>"),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["type"], "session_moved");
    // Someone else can't write into my session.
    let (s, _) = a
        .json(
            Uuid::now_v7(),
            "PUT",
            &save,
            body(session, &base, Some(2), &ids, "<p>x</p>", "<p>y</p>"),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);

    let (_, v) = a
        .json(me, "GET", &format!("/api/v1/content/{id}"), json!({}))
        .await;
    assert_eq!(
        v["latest_revision"]["number"], 1,
        "autosaves make no revision"
    );

    // The session ends: one revision.
    let (s, v) = a
        .json(
            me,
            "POST",
            &format!("/admin/content/{id}/edit/commit"),
            json!({"session": session}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["revision"], 2);
    let (_, v) = a
        .json(me, "GET", &format!("/api/v1/content/{id}"), json!({}))
        .await;
    assert_eq!(
        v["latest_revision"]["sections"][0]["values"]["body"],
        "<p>Edited again.</p>"
    );
    // Committing again does nothing.
    let (_, v) = a
        .json(
            me,
            "POST",
            &format!("/admin/content/{id}/edit/commit"),
            json!({"session": session}),
        )
        .await;
    assert_eq!(v["revision"], 2);
}

#[tokio::test]
async fn sessions_merge_by_section_and_refuse_clashes() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    let (me, luis) = (Uuid::now_v7(), Uuid::now_v7());
    let (id, base, ids) = page(&a, me, "<p>Reviewed within 30 days.</p>").await;
    let save = format!("/admin/content/{id}/edit/save");
    let commit = format!("/admin/content/{id}/edit/commit");
    let (s1, s2) = (Uuid::now_v7(), Uuid::now_v7());

    // Two people from the same revision, on different sections: both kept.
    a.json(
        me,
        "PUT",
        &save,
        body(
            s1,
            &base,
            None,
            &ids,
            "<p>Mine.</p>",
            "<p>Reviewed within 30 days.</p>",
        ),
    )
    .await;
    a.json(
        luis,
        "PUT",
        &save,
        body(
            s2,
            &base,
            None,
            &ids,
            "<p>Most work needs a permit.</p>",
            "<p>Theirs.</p>",
        ),
    )
    .await;
    let (s, _) = a.json(luis, "POST", &commit, json!({"session": s2})).await;
    assert_eq!(s, StatusCode::OK);
    let (s, v) = a.json(me, "POST", &commit, json!({"session": s1})).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (_, v) = a
        .json(me, "GET", &format!("/api/v1/content/{id}"), json!({}))
        .await;
    assert_eq!(
        v["latest_revision"]["sections"][0]["values"]["body"],
        "<p>Mine.</p>"
    );
    assert_eq!(
        v["latest_revision"]["sections"][1]["values"]["body"],
        "<p>Theirs.</p>"
    );
    let base = v["latest_revision"]["id"].as_str().unwrap().to_string();

    // Both change the same section: the second is refused, naming the section.
    let (s3, s4) = (Uuid::now_v7(), Uuid::now_v7());
    a.json(
        me,
        "PUT",
        &save,
        body(
            s3,
            &base,
            None,
            &ids,
            "<p>Mine again.</p>",
            "<p>Theirs.</p>",
        ),
    )
    .await;
    a.json(
        luis,
        "PUT",
        &save,
        body(
            s4,
            &base,
            None,
            &ids,
            "<p>Theirs again.</p>",
            "<p>Theirs.</p>",
        ),
    )
    .await;
    a.json(luis, "POST", &commit, json!({"session": s4})).await;
    let (s, v) = a.json(me, "POST", &commit, json!({"session": s3})).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert!(
        v["title"]
            .as_str()
            .unwrap()
            .contains("changed Text while you were editing it"),
        "{v}"
    );

    // The content API refuses a stale save too.
    let (s, v) = a
        .json(
            me,
            "PUT",
            &format!("/api/v1/content/{id}/draft"),
            json!({"base_revision_id": base, "values": {"title": "x"}}),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert!(v["title"].as_str().unwrap().contains("newer revision"));
}

#[tokio::test]
async fn send_for_review_waits_for_accessibility() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    let me = Uuid::now_v7();
    let (id, base, ids) = page(&a, me, "<p>Fees.</p><h4>Costs</h4>").await;
    let session = Uuid::now_v7();

    // The page shows the problem and a blocked button.
    let (_, html) = a
        .call(me, "GET", &format!("/admin/content/{id}/edit"), None)
        .await;
    assert!(
        html.contains("1 accessibility problem on this page"),
        "strip"
    );
    assert!(html.contains("Send for review: fix 1 first"));

    let (s, v) = a
        .json(
            me,
            "POST",
            &format!("/admin/content/{id}/edit/submit"),
            json!({"session": session}),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["type"], "accessibility");

    // Fixed in the session (the autosave reports no problems), then sent.
    let (_, v) = a
        .json(
            me,
            "PUT",
            &format!("/admin/content/{id}/edit/save"),
            body(
                session,
                &base,
                None,
                &ids,
                "<p>Most work needs a permit.</p>",
                "<p>Fees.</p><h2>Costs</h2>",
            ),
        )
        .await;
    assert_eq!(v["checks"]["count"], 0, "{v}");
    let (s, v) = a
        .json(
            me,
            "POST",
            &format!("/admin/content/{id}/edit/submit"),
            json!({"session": session}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["status"], "in_review");
}

#[tokio::test]
async fn suggestion_is_tracked_then_accepted() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    let (me, agent) = (Uuid::now_v7(), Uuid::now_v7());
    let (id, _, ids) = page(&a, me, "<p>Reviewed within 30 days.</p>").await;
    let (s, sug) = a
        .json(
            agent,
            "POST",
            &format!("/api/v1/content/{id}/suggestions"),
            json!({
            "section_id": ids[1], "values": {"body": "<p>Reviewed within 21 days.</p>"},
            "note": "to match the fee schedule"}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{sug}");
    let (_, html) = a
        .call(me, "GET", &format!("/admin/content/{id}/edit"), None)
        .await;
    assert!(
        html.contains(r#"<del data-bl-track=\"\">30<\/del> <ins data-bl-track=\"\">21<\/ins>"#),
        "tracked change in the data"
    );
    assert!(html.contains("suggests 21, to match the fee schedule."));
    let (s, v) = a
        .json(
            me,
            "POST",
            &format!(
                "/admin/content/{id}/edit/suggestions/{}/accept",
                sug["id"].as_str().unwrap()
            ),
            json!({"session": Uuid::now_v7()}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["revision"], 2);
}

#[tokio::test]
async fn presence_shows_others_and_take_over() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    let (me, luis) = (Uuid::now_v7(), Uuid::now_v7());
    let (id, _, ids) = page(&a, me, "<p>x</p>").await;
    let beat = format!("/admin/content/{id}/edit/presence");
    let (mine, theirs) = (Uuid::now_v7(), Uuid::now_v7());
    a.json(
        luis,
        "POST",
        &beat,
        json!({"session": theirs, "section": ids[1]}),
    )
    .await;
    let (s, v) = a.json(me, "POST", &beat, json!({"session": mine})).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["others"][0]["section"], ids[1].as_str());
    let (s, _) = a
        .json(
            me,
            "POST",
            &format!("/admin/content/{id}/edit/take-over"),
            json!({"session": mine, "section": ids[1]}),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let (_, v) = a
        .json(
            luis,
            "POST",
            &beat,
            json!({"session": theirs, "section": ids[1]}),
        )
        .await;
    assert_eq!(v["taken_over_by"], "Dev editor", "{v}");
    // Leaving forgets the session at once.
    a.json(
        luis,
        "POST",
        &beat,
        json!({"session": theirs, "gone": true}),
    )
    .await;
    let (_, v) = a.json(me, "POST", &beat, json!({"session": mine})).await;
    assert_eq!(v["others"], json!([]), "{v}");
}

#[tokio::test]
async fn an_agents_suggestion_is_drawn_with_the_bot() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    let me = Uuid::now_v7();
    let agent = Uuid::now_v7();
    sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'agent')")
        .bind(agent)
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO agent (id, name) VALUES ($1, 'Permit Desk agent')")
        .bind(agent)
        .execute(&db)
        .await
        .unwrap();
    let (id, _, ids) = page(&a, me, "<p>Reviewed within 30 days.</p>").await;
    let (s, v) = a
        .json(
            agent,
            "POST",
            &format!("/api/v1/content/{id}/suggestions"),
            json!({"section_id": ids[1], "values": {"body": "<p>Reviewed within 21 days.</p>"}}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let (_, html) = a
        .call(me, "GET", &format!("/admin/content/{id}/edit"), None)
        .await;
    assert!(
        html.contains(r#""by":"Permit Desk agent","agent":true"#),
        "the agent is named and marked as one"
    );
}
