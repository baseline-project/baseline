//! Moving a live page to the trash and restoring it need `content.publish`, wherever the
//! request comes from: the JSON API, the content list's Delete, the trash screen. An item
//! nobody has published or scheduled stays `content.edit`'s. (Agents and approvals:
//! `tests/agents.rs`.)

use super::live_settings_tests::{App, EDITOR, PUBLISHER, Res, app};
use axum::http::StatusCode;
use serde_json::json;

/// A 403 in the API's problem format that names the permission and says why.
fn refused(r: &Res, why: &str) {
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert_eq!(r.content_type, "application/problem+json");
    let p = r.json();
    assert_eq!(p["type"], "forbidden", "{p}");
    let detail = p["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains(why) && detail.contains("content.publish"),
        "{p}"
    );
}

async fn trashed(a: &App, id: &str) -> bool {
    sqlx::query_scalar("SELECT trashed_at IS NOT NULL FROM content_item WHERE id = $1::uuid")
        .bind(id)
        .fetch_one(&a.db)
        .await
        .unwrap()
}

async fn schedule(a: &App, id: &str) {
    let at = (chrono::Utc::now() + chrono::Duration::days(2)).to_rfc3339();
    a.ok(
        "POST",
        &format!("/api/v1/content/{id}/transitions"),
        Some(json!({"action": "schedule", "publish_at": at})),
    )
    .await;
}

#[tokio::test]
async fn trashing_and_restoring_a_live_page_need_content_publish() {
    let a = app().await;
    let id = a.published("Winter parking", "/winter").await;
    let before = a.visit("/winter").await;
    assert_eq!(before.status, StatusCode::OK);
    let trash = format!("/api/v1/content/{id}/trash");
    let untrash = format!("/api/v1/content/{id}/untrash");

    let r = a.api(EDITOR, "POST", &trash, None).await;
    refused(
        &r,
        "This page is live, so moving it to the trash needs the content.publish permission.",
    );
    assert!(!trashed(&a, &id).await);
    let after = a.visit("/winter").await;
    assert_eq!((after.status, &after.body), (StatusCode::OK, &before.body));

    // A newer draft does not change what visitors see, so the page is as live as before.
    a.ok(
        "PUT",
        &format!("/api/v1/content/{id}/draft"),
        Some(json!({"values": {"title": "Winter parking 2027"}, "sections": []})),
    )
    .await;
    refused(
        &a.api(EDITOR, "POST", &trash, None).await,
        "This page is live",
    );

    // Someone who may publish takes it down; bringing it back is theirs too.
    let r = a.api(PUBLISHER, "POST", &trash, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(a.visit("/winter").await.status, StatusCode::NOT_FOUND);
    let list = a.ok("GET", "/api/v1/trash", None).await;
    assert_eq!(list["items"][0]["live"], true, "{list}");
    let r = a.api(EDITOR, "POST", &untrash, None).await;
    refused(
        &r,
        "This page was live when it went to the trash, so restoring it needs the content.publish permission.",
    );
    assert!(trashed(&a, &id).await);
    assert_eq!(a.visit("/winter").await.status, StatusCode::NOT_FOUND);
    let r = a.api(PUBLISHER, "POST", &untrash, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(a.visit("/winter").await.body, before.body);

    // Only the two moves that were made are in the audit log.
    assert_eq!(
        a.count(
            "SELECT count(*) FROM audit_event WHERE action IN ('content.trash', 'content.untrash')"
        )
        .await,
        2
    );
    // The permission adds to content.edit, it does not stand in for it.
    let r = a
        .api("content.view,content.publish", "POST", &trash, None)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert!(r.body.contains("content.edit"), "{}", r.body);
}

#[tokio::test]
async fn an_item_nobody_has_published_is_trashed_and_restored_with_content_edit() {
    let a = app().await;
    let id = a.draft("Spring cleanup", "/spring").await;
    for (op, there) in [("trash", true), ("untrash", false)] {
        let r = a
            .api(EDITOR, "POST", &format!("/api/v1/content/{id}/{op}"), None)
            .await;
        assert_eq!(r.status, StatusCode::OK, "{op}: {}", r.body);
        assert_eq!(trashed(&a, &id).await, there, "{op}");
    }
    // Twice is a conflict, not a refusal.
    let r = a
        .api(
            EDITOR,
            "POST",
            &format!("/api/v1/content/{id}/untrash"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);

    // Scheduled, it would go live by itself: it counts as live.
    schedule(&a, &id).await;
    let r = a
        .api(EDITOR, "POST", &format!("/api/v1/content/{id}/trash"), None)
        .await;
    refused(
        &r,
        "This page is scheduled to go live, so moving it to the trash needs",
    );
    let r = a
        .api(
            PUBLISHER,
            "POST",
            &format!("/api/v1/content/{id}/trash"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = a
        .api(
            EDITOR,
            "POST",
            &format!("/api/v1/content/{id}/untrash"),
            None,
        )
        .await;
    refused(
        &r,
        "This page was scheduled to go live when it went to the trash, so restoring it needs",
    );

    // Taken off the site first, it is an editor's again.
    let was = a.published("Leaf pickup", "/leaves").await;
    a.ok(
        "POST",
        &format!("/api/v1/content/{was}/transitions"),
        Some(json!({"action": "unpublish"})),
    )
    .await;
    let r = a
        .api(
            EDITOR,
            "POST",
            &format!("/api/v1/content/{was}/trash"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

#[tokio::test]
async fn deleting_from_the_list_leaves_live_pages_and_says_so() {
    let a = app().await;
    let live = a.published("Permit fees", "/permit-fees").await;
    let due = a.draft("Budget hearing", "/budget").await;
    schedule(&a, &due).await;
    let draft = a.draft("Hours", "/hours").await;
    let before = a.visit("/permit-fees").await.body;

    // The dialog lists and counts what goes, and says what stays, before anything is deleted.
    let ask = |ids: &[&String]| {
        format!(
            "/admin/content?confirm=trash{}",
            ids.iter().map(|i| format!("&ids={i}")).collect::<String>()
        )
    };
    let d = a.get(EDITOR, &ask(&[&live, &due, &draft])).await;
    assert_eq!(d.status, StatusCode::OK);
    for has in [
        "Delete 1 item?",
        "This item leaves portalder.gov now:",
        "<li>Hours</li>",
        "2 others you chose are live or scheduled and will stay where they are: deleting them needs someone who can publish.",
    ] {
        assert!(d.body.contains(has), "{has}: {}", d.body);
    }
    assert!(
        !d.body.contains("<li>Permit fees</li>") && !d.body.contains("<li>Budget hearing</li>")
    );
    let d = a.get(EDITOR, &ask(&[&live, &draft])).await;
    assert!(
        d.body.contains(
            "1 other you chose is live or scheduled and will stay where it is: deleting it needs someone who can publish."
        ),
        "{}",
        d.body
    );
    // Only live pages chosen: nothing to confirm.
    let d = a.get(EDITOR, &ask(&[&live])).await;
    assert!(
        d.body.contains(
            "This page is live or scheduled and will stay where it is: deleting it needs someone who can publish."
        ),
        "{}",
        d.body
    );
    let button = "<span class=\"btn-label\">Delete 1 item</span>";
    assert!(!d.body.contains(button), "{}", d.body);
    // Someone who may publish is asked about all three, as before.
    let d = a.get(PUBLISHER, &ask(&[&live, &due, &draft])).await;
    assert!(d.body.contains("Delete 3 items?") && !d.body.contains("will stay where"));
    assert!(d.body.contains("<li>Permit fees</li>"), "{}", d.body);
    // So is an editor who chose only their own drafts.
    let d = a.get(EDITOR, &ask(&[&draft])).await;
    assert!(d.body.contains(button), "{}", d.body);

    let form = format!("op=trash&ids={live}&ids={due}&ids={draft}&back=");
    let r = a.form(EDITOR, "/admin/content/bulk", &form).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(r.location, "/admin/content?done=trash&ok=1&failed=0&live=2");
    let list = a.get(EDITOR, &r.location).await;
    assert!(
        list.body.contains(
            "Moved 1 item to the trash. 2 items are live or scheduled and stayed where they are: deleting them needs someone who can publish."
        ),
        "{}",
        list.body
    );
    assert!(!trashed(&a, &live).await && !trashed(&a, &due).await);
    assert!(trashed(&a, &draft).await);
    assert_eq!(a.visit("/permit-fees").await.body, before);

    let form = format!("op=trash&ids={live}&ids={due}&back=");
    let r = a.form(PUBLISHER, "/admin/content/bulk", &form).await;
    assert_eq!(r.location, "/admin/content?done=trash&ok=2&failed=0");
    assert_eq!(a.visit("/permit-fees").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_trash_screen_offers_restore_to_those_who_may() {
    let a = app().await;
    let live = a.published("Permit fees", "/permit-fees").await;
    let draft = a.draft("Hours", "/hours").await;
    for id in [&live, &draft] {
        a.ok("POST", &format!("/api/v1/content/{id}/trash"), None)
            .await;
    }
    let restore = |id: &str| format!("/admin/content/trash/{id}/restore");
    const WHY: &str = "It was live or scheduled: only people who can publish can restore it.";

    let page = a.get(EDITOR, "/admin/content/trash").await;
    assert!(page.body.contains(&restore(&draft)), "{}", page.body);
    assert!(!page.body.contains(&restore(&live)), "{}", page.body);
    assert_eq!(page.body.matches(WHY).count(), 1, "{}", page.body);
    let page = a.get(PUBLISHER, "/admin/content/trash").await;
    assert!(page.body.contains(&restore(&live)) && page.body.contains(&restore(&draft)));
    assert!(!page.body.contains(WHY));
    // Someone who only reads is offered nothing, and owed no reason.
    let page = a.get("content.view", "/admin/content/trash").await;
    assert!(!page.body.contains("/restore") && !page.body.contains(WHY));

    // Posted by hand: a page that says why, and nothing is restored.
    let r = a.form(EDITOR, &restore(&live), "").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    for has in [
        "You cannot do this",
        "This page was live when it went to the trash, so restoring it needs the content.publish permission.",
        "<code>content.publish</code>",
    ] {
        assert!(r.body.contains(has), "{has}: {}", r.body);
    }
    assert!(trashed(&a, &live).await);
    let r = a.form(EDITOR, &restore(&draft), "").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let r = a.form(PUBLISHER, &restore(&live), "").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(a.visit("/permit-fees").await.status, StatusCode::OK);
}
