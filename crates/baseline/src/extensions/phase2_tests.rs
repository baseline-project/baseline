//! Extensions API 1.1 against a real database, with the sample (examples/ext-hello): its content
//! type, field type, listing, tools (through the agent gate), hooks and settings. Two sites, so
//! every test also checks nothing leaks.
use super::tests::fixture;
use crate::agents::site_tests::{agent, bearer, tool};
use crate::sites::scope;
use crate::sites::tests::{Two, two};
use axum::http::StatusCode;
use base64::Engine;
use serde_json::{Value, json};
use uuid::Uuid;

const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";

fn v(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

async fn install(t: &Two, host: &str) {
    let pkg = base64::engine::general_purpose::STANDARD.encode(fixture("hello.bext"));
    let (s, body) = t
        .send(
            "POST",
            host,
            "/api/v1/extensions",
            Some(json!({"package": pkg})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
}

async fn event(t: &Two, host: &str, title: &str, values: Value) -> (StatusCode, Value) {
    let mut values = values;
    values["title"] = json!(title);
    let (s, body) = t
        .send(
            "POST",
            host,
            "/api/v1/content",
            Some(json!({"type": "hello.event", "values": values})),
        )
        .await;
    (s, v(&body))
}

async fn publish(t: &Two, host: &str, id: &str) {
    let (s, body) = t
        .send(
            "POST",
            host,
            &format!("/api/v1/content/{id}/transitions"),
            Some(json!({"action": "publish"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn a_content_type_with_a_field_type_a_check_and_an_after_publish_hook() {
    let t = two().await;
    install(&t, A).await;
    let (_, types) = t.get(A, "/api/v1/content-types").await;
    assert!(types.contains("\"hello.event\""), "{types}");
    // The field type's parts, under one group.
    assert!(
        types.contains("place__address") && types.contains("\"field_type\":\"hello.location\"")
    );

    // The save check refuses, at its field.
    let (s, body) = event(&t, A, "Picnic TBD", json!({"starts": "2027-06-01"})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["errors"][0]["path"], "values.title", "{body}");
    assert!(body.to_string().contains("TBD"), "{body}");
    // The field type's own check: latitude without longitude.
    let (s, body) = event(
        &t,
        A,
        "Picnic",
        json!({"starts": "2027-06-01", "place__address": "Waterfront park", "place__lat": 48.1}),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        body["errors"][0]["message"]
            .as_str()
            .unwrap()
            .starts_with("Place:"),
        "{body}"
    );

    let (s, body) = event(
        &t,
        A,
        "Picnic",
        json!({"starts": "2027-06-01", "place__address": "Waterfront park",
               "place__lat": 48.1, "place__lng": -123.4}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let id = body["id"].as_str().unwrap().to_owned();
    assert_eq!(body["path"], "/events/picnic");
    publish(&t, A, &id).await;

    // The page shows the place as the extension draws it, stored at publish.
    let (_, html) = t.get(A, "/events/picnic").await;
    assert!(html.contains("<dt>Place</dt>"), "{html}");
    assert!(html.contains("See Waterfront park on a map"), "{html}");

    // A Details section draws the place where it is, and the list at the end is left out.
    let (_, at_the_end) = html.split_once("<section class=\"details\"").unwrap();
    let (list, _) = at_the_end.split_once("</dl>").unwrap();
    let list = &list[list.find("<dl>").unwrap()..];
    let (s, body) = t
        .send(
            "PUT",
            A,
            &format!("/api/v1/content/{id}/draft"),
            Some(json!({"values": body["latest_revision"]["values"],
                        "sections": [{"type": "details", "values": {"heading": "Where"}},
                                     {"type": "text", "values": {"body": "<p>Bring a chair.</p>"}}]})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    publish(&t, A, &id).await;
    let (_, html) = t.get(A, "/events/picnic").await;
    let (before, after) = html.split_once("Bring a chair.").unwrap();
    assert!(
        before.contains("Where</h2>") && before.contains(list),
        "{html}"
    );
    assert!(!after.contains("<dl"), "{html}");

    // The after-publish hook is queued, not run: it makes a draft announcement when the job runs.
    let job: Value =
        sqlx::query_scalar("SELECT payload FROM job WHERE kind = 'extensions.after_publish'")
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert_eq!(job["item"], id);
    let item: Uuid = id.parse().unwrap();
    for _ in 0..2 {
        // Twice: a retried job makes no second draft.
        scope(
            t.a,
            super::hooks::run_after_publish(
                &t.db,
                "hello",
                item,
                crate::auth::dev::LOADTEST_ADMIN_ID,
            ),
        )
        .await
        .unwrap();
    }
    let drafts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM content_item WHERE title = 'Coming up: Picnic' AND status = 'draft'
            AND type = 'page' AND site_id = $1",
    )
    .bind(t.a)
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(drafts, 1);

    // Structure can't change what the extension declared.
    let (s, body) = t
        .send("DELETE", A, "/api/v1/content-types/hello.event", None)
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
    assert!(body.contains("from_extension"), "{body}");
    // Removing it holds its items for 30 days (E03-remove); the dialog says so.
    let (_, dlg) = t.get(A, "/admin/extend/hello/remove").await;
    assert!(
        dlg.contains("1 Event comes off the site and is kept, hidden, for 30 days."),
        "{dlg}"
    );
    assert!(dlg.contains("After that the Events are deleted for good."));
    assert!(dlg.contains("The Upcoming events listing, 5 agent tools and 2 pages are removed."));
    assert!(dlg.contains("form=\"rm-form\""));
    // The editor's form groups the field type's parts.
    let (_, form) = t.get(A, &format!("/admin/content/{id}")).await;
    assert!(form.contains("<fieldset class=\"fld-group\"><legend class=\"lbl\"><span class=\"lbl-text\">Place</span></legend>"), "{form}");
    assert!(form.contains(">Latitude<") && !form.contains("Place: Latitude"));

    // Its listing is a site listing.
    let (_, listings) = t.get(A, "/api/v1/listings").await;
    assert!(listings.contains("hello.upcoming"), "{listings}");
}

#[tokio::test]
async fn tools_go_through_the_agent_gate_like_baselines_own() {
    let t = two().await;
    install(&t, A).await;
    let (s, e1) = event(&t, A, "Fair", json!({"starts": "2027-08-01"})).await;
    assert_eq!(s, StatusCode::CREATED, "{e1}");
    publish(&t, A, e1["id"].as_str().unwrap()).await;

    // A person calls the route.
    let (s, body) = t
        .send("POST", A, "/api/v1/x/hello/count_events", Some(json!({})))
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(v(&body)["published"], 1);
    let (s, body) = t
        .send(
            "POST",
            A,
            "/api/v1/x/hello/draft_event",
            Some(json!({"title": "Fete"})),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("starts is required"));

    // Agents see them in tools/list, shaped like Baseline's own.
    let (_, token) = agent(&t, A, "Events bot", "suggest").await;
    let (s, _, list) = bearer(
        &t,
        "POST",
        A,
        "/mcp",
        &token,
        Some(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let tools = v(&list)["result"]["tools"].clone();
    assert!(tools.is_array(), "{}", &list[..list.len().min(2000)]);
    let count = tools
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "hello.count_events")
        .expect("listed");
    assert_eq!(count["annotations"]["readOnlyHint"], true);
    assert!(
        tools
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "content.list")
    );

    // A read tool: allowed for a "suggest" agent, and logged.
    let (s, body) = tool(&t, A, &token, "hello.count_events", json!({})).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("published"), "{body}");
    // A draft tool under "suggest": an approval request, not a draft.
    let (_, body) = tool(
        &t,
        A,
        &token,
        "hello.draft_event",
        json!({"title": "Concert", "starts": "2027-09-01"}),
    )
    .await;
    assert!(body.contains("waiting_for_approval"), "{body}");
    let made: i64 = sqlx::query_scalar("SELECT count(*) FROM content_item WHERE title = 'Concert'")
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(made, 0);
    let logged: i64 =
        sqlx::query_scalar("SELECT count(*) FROM agent_call WHERE tool = 'extensions.call'")
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert_eq!(logged, 2);
    // A "draft" agent makes the draft through the extension, and the save check still runs.
    let (_, drafter) = agent(&t, A, "Drafter", "draft").await;
    let (_, body) = tool(
        &t,
        A,
        &drafter,
        "hello.draft_event",
        json!({"title": "Concert", "starts": "2027-09-01"}),
    )
    .await;
    assert!(
        body.contains("\"status\":\"draft\"") || body.contains("draft"),
        "{body}"
    );
    let made: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM content_item WHERE title = 'Concert' AND type = 'hello.event'",
    )
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(made, 1);
    let (_, body) = tool(
        &t,
        A,
        &drafter,
        "hello.draft_event",
        json!({"title": "Gig TBD", "starts": "2027-09-01"}),
    )
    .await;
    assert!(body.contains("TBD"), "{body}");
    // A read-only agent can't run a draft tool.
    let (_, reader) = agent(&t, A, "Reader", "read_only").await;
    let (_, body) = tool(
        &t,
        A,
        &reader,
        "hello.draft_event",
        json!({"title": "Play", "starts": "2027-09-01"}),
    )
    .await;
    assert!(body.contains("read_only"), "{body}");

    // Turned off, its tools go from tools/list and the route.
    t.send(
        "POST",
        A,
        "/api/v1/extensions/hello/disable",
        Some(json!({})),
    )
    .await;
    let (_, _, list) = bearer(
        &t,
        "POST",
        A,
        "/mcp",
        &token,
        Some(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})),
    )
    .await;
    assert!(!list.contains("hello.count_events"));
    let (s, _) = t
        .send("POST", A, "/api/v1/x/hello/count_events", Some(json!({})))
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn settings_are_a_form_and_pages_that_read_them_are_drawn_again() {
    let t = two().await;
    install(&t, A).await;
    let (s, body) = t.get(A, "/api/v1/extensions/hello/settings").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(v(&body)["fields"][0]["name"], "sign_off");
    let (_, created) = t
        .send(
            "POST",
            A,
            "/api/v1/content",
            Some(
                json!({"type": "page", "path": "/hi", "values": {"title": "Hi"},
                        "sections": [{"type": "hello.greeting", "values": {"heading": "Hello"}}]}),
            ),
        )
        .await;
    let id = v(&created)["id"].as_str().unwrap().to_owned();
    publish(&t, A, &id).await;
    let deps: Vec<String> =
        sqlx::query_scalar("SELECT dependencies FROM rendered_page WHERE path = '/hi'")
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert!(deps.contains(&"ext-settings:hello".to_owned()), "{deps:?}");

    // Through the E02 form (no JavaScript).
    let (s, _) = t
        .send_form(
            A,
            "/admin/extend/hello/settings",
            "sign_off=The+Port+Alder+team",
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let (_, saved) = t.get(A, "/admin/extend/hello?done=settings").await;
    assert!(saved.contains("Saved your settings."));
    let gone: Option<String> =
        sqlx::query_scalar("SELECT html FROM rendered_page WHERE path = '/hi'")
            .fetch_optional(&t.db)
            .await
            .unwrap();
    assert!(gone.is_none(), "the page is dropped and queued");
    let item: Uuid = id.parse().unwrap();
    scope(t.a, async {
        let mut tx = t.db.begin().await.unwrap();
        crate::content::render::render_item(&mut tx, item)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    })
    .await;
    let (_, html) = t.get(A, "/hi").await;
    assert!(html.contains("<p>The Port Alder team</p>"), "{html}");

    // Too long: the form shows the error at the field.
    let long = "x".repeat(200);
    let (s, page) = t
        .send_form(
            A,
            "/admin/extend/hello/settings",
            &format!("sign_off={long}"),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(page.contains("err-sum"), "{page}");

    // E02 lists what it adds now.
    let (_, e02) = t.get(A, "/admin/extend/hello").await;
    for want in [
        "One content type: <a class=\"ex-add-link\" href=\"/admin/structure/content-types/hello.event\">Event</a>",
        "One listing: <a class=\"ex-add-link\" href=\"/admin/structure/listings/hello.upcoming\">Upcoming events</a>",
        "Five tools for AI agents (MCP):",
        "Two pages under Content:",
        "<code>hello.count_events</code>",
        "Makes drafts of Events and Pages",
        "Save settings",
    ] {
        assert!(e02.contains(want), "{want} missing");
    }
}

/// Everything API 1.1 adds is per site.
#[tokio::test]
async fn content_types_tools_and_settings_do_not_leak_between_sites() {
    let t = two().await;
    t.admin_of(t.b).await;
    install(&t, A).await;
    let (_, b_types) = t.get(B, "/api/v1/content-types").await;
    assert!(!b_types.contains("hello.event"), "{b_types}");
    let (s, body) = event(&t, B, "Sneaky", json!({"starts": "2027-01-01"})).await;
    assert!(s.is_client_error(), "{body}");
    let (_, b_listings) = t.get(B, "/api/v1/listings").await;
    assert!(!b_listings.contains("hello.upcoming"));
    let (s, _) = t
        .send("POST", B, "/api/v1/x/hello/count_events", Some(json!({})))
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = t.get(B, "/api/v1/extensions/hello/settings").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, token) = agent(&t, B, "Parks bot", "act_alone").await;
    let (_, _, list) = bearer(
        &t,
        "POST",
        B,
        "/mcp",
        &token,
        Some(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})),
    )
    .await;
    assert!(!list.contains("hello."), "B's agents don't see A's tools");
    let (_, body) = tool(&t, B, &token, "hello.count_events", json!({})).await;
    assert!(body.contains("Unknown tool"), "{body}");
    // A's settings stay A's when B installs its own copy.
    install(&t, B).await;
    t.send(
        "PUT",
        A,
        "/api/v1/extensions/hello/settings",
        Some(json!({"values": {"sign_off": "From A"}})),
    )
    .await;
    let (_, b) = t.get(B, "/api/v1/extensions/hello/settings").await;
    assert!(v(&b)["values"]["sign_off"].is_null(), "{b}");
}
