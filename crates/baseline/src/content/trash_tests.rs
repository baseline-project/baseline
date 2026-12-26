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
    assert_eq!(list["items"][0]["live"], "live", "{list}");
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

    a.ok(
        "PUT",
        &format!("/api/v1/content/{live}/draft"),
        Some(json!({"values": {"title": "Permit fees <2027>"}, "sections": []})),
    )
    .await;

    // The dialog lists what goes and what stays, each by name, before anything is deleted.
    let ask = |ids: &[&String]| {
        format!(
            "/admin/content?confirm=trash{}",
            ids.iter().map(|i| format!("&ids={i}")).collect::<String>()
        )
    };
    let holds = |body: &str, all: &[&str]| {
        for has in all {
            assert!(body.contains(has), "{has}: {body}");
        }
        assert!(!body.contains("live or scheduled"), "{body}");
    };
    let d = a.get(EDITOR, &ask(&[&live, &due, &draft])).await;
    assert_eq!(d.status, StatusCode::OK);
    holds(
        &d.body,
        &[
            "Delete 1 item?",
            "This item goes to the trash:",
            "<li>Hours</li>",
            "These 2 stay, because deleting them needs someone who can publish:",
            "<li>Permit fees &#60;2027&#62; (live, with a newer draft)</li>",
            "<li>Budget hearing (scheduled)</li>",
        ],
    );
    let d = a.get(EDITOR, &ask(&[&due, &draft])).await;
    holds(
        &d.body,
        &[
            "This one stays, because deleting it needs someone who can publish:",
            "<li>Budget hearing (scheduled)</li>",
        ],
    );
    // Nothing chosen can go: it says why, and its one button closes it.
    let button = "<span class=\"btn-label\">Delete 1 item</span>";
    const OK: &str = "autofocus><span class=\"btn-label\">OK</span>";
    let d = a.get(EDITOR, &ask(&[&due])).await;
    holds(
        &d.body,
        &[
            "Budget hearing can&#39;t be deleted by you",
            "It&#39;s scheduled. Deleting it needs someone who can publish.",
            OK,
        ],
    );
    assert!(!d.body.contains("Delete 1 item") && !d.body.contains(">Cancel<"));
    let d = a.get(EDITOR, &ask(&[&live, &due])).await;
    holds(
        &d.body,
        &[
            "These 2 items can&#39;t be deleted by you",
            "Deleting them needs someone who can publish:",
            "(live, with a newer draft)</li>",
            "<li>Budget hearing (scheduled)</li>",
            OK,
        ],
    );
    // Someone who may publish is asked about all three, as before.
    let d = a.get(PUBLISHER, &ask(&[&live, &due, &draft])).await;
    holds(
        &d.body,
        &[
            "Delete 3 items?",
            "These 3 items leave portalder.gov now:",
            "<li>Permit fees &#60;2027&#62; (live, with a newer draft)</li>",
            "<li>Budget hearing (scheduled)</li>",
            "<li>Hours (draft)</li>",
        ],
    );
    assert!(!d.body.contains("needs someone who can"), "{}", d.body);
    // Alike, they need no state: both on the site, or neither.
    let d = a.get(PUBLISHER, &ask(&[&live])).await;
    holds(
        &d.body,
        &[
            "This item leaves portalder.gov now:",
            "<li>Permit fees &#60;2027&#62;</li>",
        ],
    );
    let d = a.get(PUBLISHER, &ask(&[&due, &draft])).await;
    holds(
        &d.body,
        &[
            "These 2 items go to the trash:",
            "<li>Hours</li>",
            "<li>Budget hearing</li>",
        ],
    );
    // So is an editor who chose only their own drafts.
    let d = a.get(EDITOR, &ask(&[&draft])).await;
    assert!(d.body.contains(button), "{}", d.body);

    let form = format!("op=trash&ids={live}&ids={due}&ids={draft}&back=");
    let r = a.form(EDITOR, "/admin/content/bulk", &form).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(
        r.location,
        format!("/admin/content?done=trash&ok=1&failed=0&live=2&stayed={live}&stayed={due}")
    );
    let list = a.get(EDITOR, &r.location).await;
    holds(
        &list.body,
        &[
            "Moved 1 item to the trash. Budget hearing and Permit fees &lt;2027&gt; stayed: deleting them needs someone who can publish.",
        ],
    );
    assert!(!trashed(&a, &live).await && !trashed(&a, &due).await);
    assert!(trashed(&a, &draft).await);
    // The list was read again: what went is not in it.
    let row = |id: &str| format!("id=\"sel-{id}\"");
    assert!(!list.body.contains(&row(&draft)), "{}", list.body);
    assert!(list.body.contains(&row(&live)) && list.body.contains(&row(&due)));
    assert_eq!(a.visit("/permit-fees").await.body, before);

    // Nothing went: only what stayed. More than three are counted, not named.
    let r = a
        .form(
            EDITOR,
            "/admin/content/bulk",
            &format!("op=trash&ids={due}&back="),
        )
        .await;
    let list = a.get(EDITOR, &r.location).await;
    holds(
        &list.body,
        &["Budget hearing stayed: deleting it needs someone who can publish."],
    );
    assert!(!list.body.contains("Moved 0"), "{}", list.body);
    let mut ids = vec![live.clone(), due.clone()];
    for n in 1..=2 {
        ids.push(
            a.published(&format!("Notice {n}"), &format!("/notice-{n}"))
                .await,
        );
    }
    let form = format!(
        "op=trash&back={}",
        ids.iter().map(|i| format!("&ids={i}")).collect::<String>()
    );
    let r = a.form(EDITOR, "/admin/content/bulk", &form).await;
    assert_eq!(r.location, "/admin/content?done=trash&ok=0&failed=0&live=4");
    let list = a.get(EDITOR, &r.location).await;
    holds(
        &list.body,
        &["4 items stayed: deleting them needs someone who can publish."],
    );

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
    let due = a.draft("Budget hearing", "/budget").await;
    schedule(&a, &due).await;
    a.ok("POST", &format!("/api/v1/content/{due}/trash"), None)
        .await;
    const WHY: &str = "It was live: only people who can publish can restore it.";
    const WHY_DUE: &str = "It was scheduled: only people who can publish can restore it.";

    let page = a.get(EDITOR, "/admin/content/trash").await;
    assert!(page.body.contains(&restore(&draft)), "{}", page.body);
    assert!(!page.body.contains(&restore(&live)), "{}", page.body);
    assert_eq!(page.body.matches(WHY).count(), 1, "{}", page.body);
    assert_eq!(page.body.matches(WHY_DUE).count(), 1, "{}", page.body);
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
        "This page was live when it went to the trash, so restoring it needs someone who can publish. A site administrator can give you that under People › Roles.",
        "<p class=\"help\">For the administrator: the permission is <code>content.publish</code>.</p>",
    ] {
        assert!(r.body.contains(has), "{has}: {}", r.body);
    }
    // The permission's name is in that line alone.
    assert_eq!(r.body.matches("content.publish").count(), 1, "{}", r.body);
    assert!(trashed(&a, &live).await);
    let r = a.form(EDITOR, &restore(&draft), "").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let r = a.form(PUBLISHER, &restore(&live), "").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(a.visit("/permit-fees").await.status, StatusCode::OK);
}
