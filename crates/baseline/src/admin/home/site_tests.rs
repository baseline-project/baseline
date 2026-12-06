//! Several sites: a person's notifications are this site's (and the install's, for install
//! administrators); opening or marking another site's does nothing.

use crate::admin::content::site_tests::{A, B};
use crate::auth::dev::LOADTEST_ADMIN_ID;
use crate::sites::tests::{Two, two};
use axum::http::StatusCode;
use uuid::Uuid;

async fn note(t: &Two, site: Option<Uuid>, title: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO notification (id, principal_id, kind, title, href, action, source_key, site_id)
         VALUES ($1, $2, 'check', $3, '/admin/reports', 'Open', $1::text, $4)",
    )
    .bind(id)
    .bind(LOADTEST_ADMIN_ID)
    .bind(title)
    .bind(site)
    .execute(&t.db)
    .await
    .unwrap();
    id
}

async fn unread(t: &Two, id: Uuid) -> bool {
    sqlx::query_scalar("SELECT read_at IS NULL FROM notification WHERE id = $1")
        .bind(id)
        .fetch_one(&t.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn notifications_are_per_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    let a = note(&t, Some(t.a), "Alder notice").await;
    let b = note(&t, Some(t.b), "Parks notice").await;
    let install = note(&t, None, "Install notice").await;
    let (s, body) = t.get(A, "/admin/notifications").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("Alder notice"));
    assert!(!body.contains("Parks notice") && !body.contains("Install notice"));
    let (s, body) = t.get(B, "/api/v1/notifications").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("Parks notice") && !body.contains("Alder notice"));
    assert!(body.contains("\"unread\":1"), "{body}");

    // Opening B's from A: not found, still unread.
    let (s, _) = t
        .send("POST", A, &format!("/admin/notifications/{b}/open"), None)
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert!(unread(&t, b).await);
    let (s, _) = t
        .send(
            "POST",
            A,
            "/api/v1/notifications/read",
            Some(serde_json::json!({"id": b})),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    assert!(unread(&t, b).await);
    // Mark all read on A leaves B's (and the install's, which A does not show).
    let (s, _) = t.send("POST", A, "/admin/notifications/read", None).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(!unread(&t, a).await);
    assert!(unread(&t, b).await && unread(&t, install).await);

    // An install administrator sees the install's on every site.
    sqlx::query("UPDATE person SET install_admin = true WHERE id = $1")
        .bind(LOADTEST_ADMIN_ID)
        .execute(&t.db)
        .await
        .unwrap();
    let (_, body) = t.get(B, "/admin/notifications").await;
    assert!(body.contains("Install notice") && body.contains("Parks notice"));
    assert!(!body.contains("Alder notice"));
}
