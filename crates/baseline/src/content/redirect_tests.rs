//! Adding, changing and removing a redirect need `structure.change`, wherever the request
//! comes from: the JSON API, page settings, the Not found report. Reading them does not, and
//! the redirect an address change makes is part of that change. (Agents and approvals:
//! `tests/agents.rs`.)

use super::live_settings_tests::{App, EDITOR, PUBLISHER, Res, app, base_of};
use axum::http::StatusCode;
use serde_json::json;
use uuid::Uuid;

/// May change addresses and redirects.
const BUILDER: &str = "content.view,content.edit,structure.change";

fn refused(r: &Res) {
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert_eq!(r.content_type, "application/problem+json");
    let p = r.json();
    assert_eq!(p["type"], "forbidden", "{p}");
    assert!(
        p["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("structure.change"),
        "{p}"
    );
}

/// (from, to, code) of every redirect, by address.
async fn redirects(a: &App) -> Vec<(String, String, i16)> {
    sqlx::query_as("SELECT from_path, to_path, status_code FROM redirect ORDER BY from_path")
        .fetch_all(&a.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn changing_redirects_needs_structure_change() {
    let a = app().await;
    a.published("Permits", "/permits").await;
    let make = |to: &str| json!({"from_path": "/old-permits", "to_path": to, "status_code": 302});

    // Adding one.
    for perms in [EDITOR, PUBLISHER] {
        for to in ["/permits", "https://permits.example/apply"] {
            refused(
                &a.api(perms, "POST", "/api/v1/redirects", Some(make(to)))
                    .await,
            );
        }
    }
    assert!(redirects(&a).await.is_empty());
    assert_eq!(a.visit("/old-permits").await.status, StatusCode::NOT_FOUND);

    let r = a
        .api(BUILDER, "POST", "/api/v1/redirects", Some(make("/permits")))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let id = r.json()["id"].as_str().unwrap().to_owned();
    let uri = format!("/api/v1/redirects/{id}");
    let before = redirects(&a).await;
    let led = a.visit("/old-permits").await;
    assert_eq!(
        (led.status, led.location.as_str()),
        (StatusCode::FOUND, "/permits")
    );

    // Changing where it leads, and removing it.
    for perms in [EDITOR, PUBLISHER] {
        for to in ["/elsewhere", "https://permits.example/apply"] {
            refused(&a.api(perms, "PUT", &uri, Some(make(to))).await);
        }
        refused(&a.api(perms, "DELETE", &uri, None).await);
    }
    assert_eq!(redirects(&a).await, before);
    let led = a.visit("/old-permits").await;
    assert_eq!(
        (led.status, led.location.as_str()),
        (StatusCode::FOUND, "/permits")
    );
    // Reading them is as it was.
    let r = a.get(EDITOR, "/api/v1/redirects?to=%2Fpermits").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["items"][0]["id"], id.as_str());

    // With the permission: both.
    let to = "https://permits.example/apply";
    let r = a.api(BUILDER, "PUT", &uri, Some(make(to))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(a.visit("/old-permits").await.location, to);
    let r = a.api(BUILDER, "DELETE", &uri, None).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.body);
    assert_eq!(a.visit("/old-permits").await.status, StatusCode::NOT_FOUND);
}

/// Moving a live page is a publisher's, and its redirect comes with it: no
/// `structure.change` needed, one page or several.
#[tokio::test]
async fn an_address_change_makes_its_redirect_without_structure_change() {
    let a = app().await;
    let id = a.published("Winter parking", "/winter").await;
    let r = a
        .api(
            PUBLISHER,
            "PUT",
            &format!("/api/v1/content/{id}/path"),
            Some(json!({"path": "/parking"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = a
        .api(
            PUBLISHER,
            "POST",
            "/api/v1/content/move",
            Some(json!({"ids": [id], "parent": "/services"})),
        )
        .await;
    assert_eq!(r.json()["items"][0]["error"], "", "{}", r.body);
    let to = "/services/parking".to_owned();
    assert_eq!(
        redirects(&a).await,
        [
            ("/parking".to_owned(), to.clone(), 301),
            ("/winter".to_owned(), to.clone(), 301)
        ]
    );
    for old in ["/winter", "/parking"] {
        let r = a.visit(old).await;
        assert_eq!(r.status, StatusCode::MOVED_PERMANENTLY, "{old}");
        assert_eq!(r.location, to, "{old}");
    }
    // From the settings form, back to an address it had: that redirect goes.
    let uri = format!("/admin/content/{id}/settings");
    let page = a.get(PUBLISHER, &uri).await;
    let r = a
        .form(
            PUBLISHER,
            &uri,
            &format!("base={}&path=%2Fwinter&summary=", base_of(&page.body)),
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(
        redirects(&a).await,
        [
            ("/parking".to_owned(), "/winter".to_owned(), 301),
            (to, "/winter".to_owned(), 301)
        ]
    );
}

#[tokio::test]
async fn page_settings_offer_remove_to_those_who_may() {
    let a = app().await;
    let id = a.published("Winter parking", "/winter").await;
    a.ok(
        "PUT",
        &format!("/api/v1/content/{id}/path"),
        Some(json!({"path": "/parking"})),
    )
    .await;
    let rid: Uuid = sqlx::query_scalar("SELECT id FROM redirect")
        .fetch_one(&a.db)
        .await
        .unwrap();
    let uri = format!("/admin/content/{id}/settings");
    let remove = format!("/admin/content/{id}/redirects/{rid}/remove");
    const WHY: &str = "Only people who can change redirects can remove these.";

    for perms in [EDITOR, PUBLISHER] {
        let page = a.get(perms, &uri).await;
        // Still listed, without the button, and told why.
        assert!(
            page.body.contains("<span class=\"mono\">/winter</span>"),
            "{}",
            page.body
        );
        assert!(!page.body.contains(&remove), "{}", page.body);
        assert!(page.body.contains(WHY), "{}", page.body);
        let r = a.form(perms, &remove, "").await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        for has in [
            "You cannot change addresses and redirects",
            "<code>structure.change</code>",
        ] {
            assert!(r.body.contains(has), "{has}: {}", r.body);
        }
    }
    assert_eq!(redirects(&a).await.len(), 1);
    let page = a.get(BUILDER, &uri).await;
    assert!(page.body.contains(&remove) && !page.body.contains(WHY));
    let r = a.form(BUILDER, &remove, "").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert!(redirects(&a).await.is_empty());
    // With none, nothing to explain.
    assert!(!a.get(EDITOR, &uri).await.body.contains(WHY));
}
