//! Unpublishing a live page that has a newer revision over it (a draft, one in review or one
//! scheduled): visitors stop seeing the page at once, and the newer revision stays exactly as
//! it is, in the state it is in. (Agents and approvals: `tests/agents.rs`.)

use super::live_settings_tests::{App, EDITOR, PUBLISHER, app, base_of};
use axum::http::StatusCode;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

/// Publishes "Ferry" at /ferry, then saves "Harbor boats" over it as revision 2.
async fn live_with_draft(a: &App) -> String {
    let id = a.published("Ferry timetable", "/ferry").await;
    let v = save(a, &id, "Harbor boats").await;
    assert_eq!(v["status"], "draft");
    id
}

async fn save(a: &App, id: &str, title: &str) -> Value {
    a.ok(
        "PUT",
        &format!("/api/v1/content/{id}/draft"),
        Some(json!({"values": {"title": title}, "sections": []})),
    )
    .await
}

async fn act(a: &App, id: &str, body: Value) -> Value {
    a.ok(
        "POST",
        &format!("/api/v1/content/{id}/transitions"),
        Some(body),
    )
    .await
}

async fn item(a: &App, id: &str) -> Value {
    a.ok("GET", &format!("/api/v1/content/{id}"), None).await
}

fn at(v: &Value) -> DateTime<Utc> {
    v.as_str().unwrap().parse().unwrap()
}

/// The moves of an item as (name, to, status), for the action.
fn moves(v: &Value, action: &str) -> Vec<(String, String, String)> {
    let s = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    v["moves"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["action"] == action)
        .map(|m| (s(&m["name"]), s(&m["to_name"]), s(&m["status"])))
        .collect()
}

#[tokio::test]
async fn unpublishing_under_a_draft_takes_the_page_down_and_keeps_the_draft() {
    let a = app().await;
    let id = live_with_draft(&a).await;
    a.published("Dog licenses", "/dogs").await;
    a.ok(
        "POST",
        "/api/v1/listings",
        Some(
            json!({"label": "By title", "content_type": "page", "sort": "title",
                    "per_page": 10, "fields": ["title"]}),
        ),
    )
    .await;
    crate::search::sync(&a.db).await.unwrap();
    let listed =
        async || a.ok("GET", "/api/v1/listings/by_title/results", None).await["items"].to_string();
    let titles = async || -> (String, Option<String>) {
        sqlx::query_as("SELECT title, published_title FROM content_item WHERE id = $1::uuid")
            .bind(&id)
            .fetch_one(&a.db)
            .await
            .unwrap()
    };
    // Visited, so it is in the page store.
    assert!(a.visit("/ferry").await.body.contains("Ferry timetable"));
    assert!(a.visit("/sitemap.xml").await.body.contains("/ferry<"));
    assert!(
        a.visit("/search?q=timetable")
            .await
            .body
            .contains("href=\"/ferry\"")
    );
    assert!(listed().await.contains("Ferry timetable"));
    let before = item(&a, &id).await;
    assert!(
        before["allowed_actions"]
            .as_array()
            .unwrap()
            .contains(&json!("unpublish")),
        "{before}"
    );
    // The move goes to where the item is already.
    assert_eq!(
        moves(&before, "unpublish"),
        [("Unpublish".into(), "Draft".into(), "draft".into())]
    );

    // It is a publisher's to make.
    let uri = format!("/api/v1/content/{id}/transitions");
    let unpublish = json!({"action": "unpublish", "message": "Out of date"});
    let r = a.api(EDITOR, "POST", &uri, Some(unpublish.clone())).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert!(r.body.contains("content.publish"), "{}", r.body);
    assert_eq!(a.visit("/ferry").await.status, StatusCode::OK);
    // Naming the state it is in asks for no move, and never takes the page down.
    let draft_state = before["state"]["id"].clone();
    let r = a
        .api(PUBLISHER, "POST", &uri, Some(json!({"to": draft_state})))
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(a.visit("/ferry").await.status, StatusCode::OK);

    let r = a
        .api(PUBLISHER, "POST", &uri, Some(unpublish.clone()))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // Gone at once: the page, the sitemap, the search, the listing.
    assert_eq!(a.visit("/ferry").await.status, StatusCode::NOT_FOUND);
    let map = a.visit("/sitemap.xml").await.body;
    assert!(!map.contains("/ferry<") && map.contains("/dogs<"), "{map}");
    let found = a.visit("/search?q=timetable").await.body;
    assert!(!found.contains("href=\"/ferry\""), "{found}");
    let list = listed().await;
    assert!(
        !list.contains("Ferry") && !list.contains("Harbor boats") && list.contains("Dog licenses"),
        "{list}"
    );
    assert_eq!(titles().await, ("Harbor boats".into(), None));
    // And once the index has run.
    crate::search::sync(&a.db).await.unwrap();
    for q in ["timetable", "boats"] {
        let found = a.visit(&format!("/search?q={q}")).await.body;
        assert!(!found.contains("href=\"/ferry\""), "{q}: {found}");
    }

    // The draft is as it was: the same revision, in the same state.
    let after = item(&a, &id).await;
    for same in ["status", "state", "latest_revision", "title", "path"] {
        assert_eq!(after[same], before[same], "{same}");
    }
    assert_eq!(after["published_revision"], Value::Null);
    let revisions = a
        .ok("GET", &format!("/api/v1/content/{id}/revisions"), None)
        .await;
    assert!(revisions.to_string().contains("Ferry timetable"));
    // Nothing is live now, so there is nothing more to unpublish.
    assert!(moves(&after, "unpublish").is_empty());
    let r = a.api(PUBLISHER, "POST", &uri, Some(unpublish)).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);

    // The usual audit entry, once.
    let log: Vec<(Uuid, Value, Value)> = sqlx::query_as(
        "SELECT actor_id, before, after FROM audit_event
          WHERE action = 'content.unpublish' AND target_id = $1",
    )
    .bind(&id)
    .fetch_all(&a.db)
    .await
    .unwrap();
    assert_eq!(log.len(), 1);
    let (who, was, now) = &log[0];
    assert_eq!(*who, a.who);
    assert!(was["published_revision_id"].is_string(), "{was}");
    assert_eq!(now["published_revision_id"], Value::Null);
    assert_eq!(
        (&now["status"], &now["message"]),
        (&json!("draft"), &json!("Out of date"))
    );

    // Published again: visitors get the draft.
    act(&a, &id, json!({"action": "publish"})).await;
    assert!(a.visit("/ferry").await.body.contains("Harbor boats"));
    assert_eq!(
        titles().await,
        ("Harbor boats".into(), Some("Harbor boats".into()))
    );
}

#[tokio::test]
async fn a_revision_in_review_stays_in_review() {
    let a = app().await;
    let id = live_with_draft(&a).await;
    act(&a, &id, json!({"action": "submit"})).await;
    let before = item(&a, &id).await;
    assert_eq!(
        moves(&before, "unpublish"),
        [("Unpublish".into(), "In review".into(), "in_review".into())]
    );
    // The review queue decides about the revision in review; this is not one of its moves.
    let queue = a.get("*", "/admin/content/review-queue?show=others").await;
    assert_eq!(queue.status, StatusCode::OK);
    assert!(queue.body.contains("Harbor boats"), "{}", queue.body);
    assert!(!queue.body.contains("Unpublish"), "{}", queue.body);

    act(&a, &id, json!({"action": "unpublish"})).await;
    let after = item(&a, &id).await;
    for same in ["status", "state", "latest_revision"] {
        assert_eq!(after[same], before[same], "{same}");
    }
    assert_eq!(a.visit("/ferry").await.status, StatusCode::NOT_FOUND);
    let queue = a.get("*", "/admin/content/review-queue?show=others").await;
    assert!(queue.body.contains("Harbor boats"), "{}", queue.body);
    act(&a, &id, json!({"action": "publish"})).await;
    assert!(a.visit("/ferry").await.body.contains("Harbor boats"));
}

/// A scheduled revision keeps its schedule and goes live on time. "Unpublish on" goes, unless
/// it is for that revision: a time after it goes live.
#[tokio::test]
async fn a_scheduled_revision_keeps_its_schedule() {
    let a = app().await;
    let id = live_with_draft(&a).await;
    let publish_at = Utc::now() + Duration::days(2);
    let settings = format!("/api/v1/content/{id}/settings");
    act(
        &a,
        &id,
        json!({"action": "schedule", "publish_at": publish_at.to_rfc3339()}),
    )
    .await;
    let off_at = publish_at + Duration::days(30);
    a.ok("PATCH", &settings, Some(json!({"unpublish_at": off_at})))
        .await;
    let before = item(&a, &id).await;
    assert_eq!(before["status"], "scheduled");

    act(&a, &id, json!({"action": "unpublish"})).await;
    assert_eq!(a.visit("/ferry").await.status, StatusCode::NOT_FOUND);
    let after = item(&a, &id).await;
    for same in ["status", "state", "latest_revision", "scheduled"] {
        assert_eq!(after[same], before[same], "{same}");
    }
    assert_eq!(at(&after["unpublish_at"]), at(&before["unpublish_at"]));

    // Its time comes, then the time to take it down again.
    sqlx::query("UPDATE content_item SET publish_at = now() - interval '1 second'")
        .execute(&a.db)
        .await
        .unwrap();
    assert_eq!(super::items::run_due(&a.db).await.unwrap().0, 1);
    assert!(a.visit("/ferry").await.body.contains("Harbor boats"));
    sqlx::query("UPDATE content_item SET unpublish_at = now() - interval '1 second'")
        .execute(&a.db)
        .await
        .unwrap();
    assert!(
        super::page::unpublish_due(&a.db, id.parse().unwrap())
            .await
            .unwrap()
    );
    assert_eq!(a.visit("/ferry").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn unpublish_on_goes_when_the_page_comes_down_by_hand() {
    let a = app().await;
    let soon = Utc::now() + Duration::days(1);
    // Under a draft, and before a later schedule: either way it was for the page that is gone.
    for (n, schedule) in [(1, false), (2, true)] {
        let path = format!("/ferry-{n}");
        let id = a.published("Ferry timetable", &path).await;
        a.ok(
            "PATCH",
            &format!("/api/v1/content/{id}/settings"),
            Some(json!({"unpublish_at": soon})),
        )
        .await;
        save(&a, &id, "Harbor boats").await;
        if schedule {
            let later = (soon + Duration::days(5)).to_rfc3339();
            act(&a, &id, json!({"action": "schedule", "publish_at": later})).await;
        }
        act(&a, &id, json!({"action": "unpublish"})).await;
        let v = item(&a, &id).await;
        assert_eq!(v["unpublish_at"], Value::Null, "{v}");
        assert_eq!(v["scheduled"].is_object(), schedule, "{v}");
        // The job queued for the old time finds nothing to do.
        assert!(
            !super::page::unpublish_due(&a.db, id.parse().unwrap())
                .await
                .unwrap()
        );
    }
}

/// The workflow's rule for Published to Draft holds with a newer draft over the page as it
/// does without one: its roles, and whether there is such a move at all.
#[tokio::test]
async fn the_workflows_own_rules_hold() {
    let a = app().await;
    let role = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO role (id, slug, name, permissions) VALUES ($1, 'clerk', 'Clerk', '{content.view}')",
    )
    .bind(role)
    .execute(&a.db)
    .await
    .unwrap();
    let w = a
        .ok(
            "POST",
            "/api/v1/workflows",
            Some(json!({"name": "Clerk's desk"})),
        )
        .await;
    let wf = format!("/api/v1/workflows/{}", w["id"].as_str().unwrap());
    let states =
        json!([{"name": "Writing", "shape": "draft"}, {"name": "Live", "shape": "published"}]);
    a.ok(
        "PUT",
        &wf,
        Some(json!({"states": states, "transitions": [
            {"from": "Writing", "to": "Live"},
            {"from": "Live", "to": "Writing", "name": "Take down", "roles": [role]},
        ]})),
    )
    .await;
    a.ok(
        "PUT",
        "/api/v1/content-types/page/workflow",
        Some(json!({"workflow": w["id"]})),
    )
    .await;
    let id = live_with_draft(&a).await;
    let v = item(&a, &id).await;
    assert_eq!(
        moves(&v, "unpublish"),
        [("Take down".into(), "Writing".into(), "draft".into())]
    );

    // `who` may publish but does not hold the role the workflow names.
    let uri = format!("/api/v1/content/{id}/transitions");
    let ask = Some(json!({"action": "unpublish"}));
    let r = a.api(PUBLISHER, "POST", &uri, ask.clone()).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert!(r.body.contains("Take down"), "{}", r.body);
    assert_eq!(a.visit("/ferry").await.status, StatusCode::OK);
    sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'person')")
        .bind(a.who)
        .execute(&a.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO principal_role (principal_id, role_id, site_id) VALUES ($1, $2, site_only())",
    )
    .bind(a.who)
    .bind(role)
    .execute(&a.db)
    .await
    .unwrap();
    // The role alone is not enough either: the move needs content.publish.
    let r = a.api(EDITOR, "POST", &uri, ask.clone()).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    let r = a.api(PUBLISHER, "POST", &uri, ask.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(a.visit("/ferry").await.status, StatusCode::NOT_FOUND);
    assert_eq!(r.json()["state"]["name"], "Writing");

    // A workflow with no move from Published to Draft: not offered, and refused.
    act(&a, &id, json!({"action": "publish"})).await;
    a.ok(
        "PUT",
        &wf,
        Some(json!({"transitions": [{"from": "Writing", "to": "Live"}]})),
    )
    .await;
    for draft in [false, true] {
        if draft {
            save(&a, &id, "Harbor boats, again").await;
        }
        assert!(moves(&item(&a, &id).await, "unpublish").is_empty());
        let r = a.api("*", "POST", &uri, ask.clone()).await;
        assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    }
    assert_eq!(a.visit("/ferry").await.status, StatusCode::OK);
}

#[tokio::test]
async fn page_settings_offer_unpublish_under_a_draft() {
    let a = app().await;
    let id = live_with_draft(&a).await;
    let uri = format!("/admin/content/{id}/settings");
    const HELP: &str =
        "Visitors see the published version. Taking it off the site keeps your draft.";
    const KEEP: &str = "Published, newer draft: keep as it is</option>";
    let page = a.get(PUBLISHER, &uri).await;
    for has in [
        "<option value=\"unpublish\">Take it off the site</option>",
        KEEP,
        HELP,
        "aria-describedby=\"st-status-help\"",
    ] {
        assert!(page.body.contains(has), "{has}: {}", page.body);
    }
    // Someone who may not publish is not offered what would be refused.
    let page = a.get(EDITOR, &uri).await;
    for not in ["value=\"unpublish\"", "value=\"publish\"", HELP] {
        assert!(!page.body.contains(not), "{not}: {}", page.body);
    }
    assert!(page.body.contains("value=\"submit\""), "{}", page.body);
    assert!(page.body.contains(KEEP), "{}", page.body);

    // "Unpublish on" is sent back as it was shown; the page coming down clears it for good.
    a.ok(
        "PATCH",
        &format!("/api/v1/content/{id}/settings"),
        Some(json!({"unpublish_at": "2099-01-05T15:00:00Z"})),
    )
    .await;
    let page = a.get(PUBLISHER, &uri).await;
    let (_, shown) = page.body.split_once("name=\"unpublish_on\"").unwrap();
    let date = shown.split("value=\"").nth(1).unwrap()[..10].to_owned();
    let (_, times) = page.body.split_once("name=\"unpublish_time\"").unwrap();
    let time = times
        .split("\" selected>")
        .next()
        .unwrap()
        .rsplit('"')
        .next()
        .unwrap()
        .replace(':', "%3A");
    let form = |status: &str| {
        format!(
            "base={}&path=%2Fferry&status={status}&unpublish_on={date}&unpublish_time={time}&summary=",
            base_of(&page.body)
        )
    };
    let r = a.form(EDITOR, &uri, &form("unpublish")).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert!(
        r.body
            .contains("Status: You do not have permission to do this."),
        "{}",
        r.body
    );
    assert_eq!(a.visit("/ferry").await.status, StatusCode::OK);
    let r = a.form(PUBLISHER, &uri, &form("unpublish")).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let v = item(&a, &id).await;
    assert_eq!(v["status"], "draft");
    assert_eq!(v["latest_revision"]["number"], 2);
    assert_eq!(v["published_revision"], Value::Null);
    assert_eq!(v["unpublish_at"], Value::Null, "{v}");
    assert_eq!(a.visit("/ferry").await.status, StatusCode::NOT_FOUND);
    let page = a.get(PUBLISHER, &uri).await;
    assert!(!page.body.contains("value=\"unpublish\"") && !page.body.contains("Published, "));

    // The same for a draft in review and for a scheduled update, with the day it goes out.
    act(&a, &id, json!({"action": "publish"})).await;
    save(&a, &id, "Harbor boats, again").await;
    act(&a, &id, json!({"action": "submit"})).await;
    let page = a.get(PUBLISHER, &uri).await;
    for has in ["Published, draft in review: keep as it is</option>", HELP] {
        assert!(page.body.contains(has), "{has}: {}", page.body);
    }
    act(
        &a,
        &id,
        json!({"action": "schedule", "publish_at": "2099-01-12T15:00:00Z"}),
    )
    .await;
    let page = a.get(PUBLISHER, &uri).await;
    for has in [
        "Published, update scheduled Jan 12, 2099: keep as it is</option>",
        "Visitors see the published version. Taking it off the site keeps the scheduled update.",
    ] {
        assert!(page.body.contains(has), "{has}: {}", page.body);
    }
}
