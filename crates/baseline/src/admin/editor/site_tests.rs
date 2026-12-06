//! Site isolation (`crate::sites`): the editor opens, saves and shows presence only for the
//! request's site's items; another site's item is a missing one.

use crate::sites::tests::two;
use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";

#[tokio::test]
async fn another_sites_item_is_missing_in_the_editor() {
    let t = two().await;
    t.admin_of(t.b).await;
    let (s, body) = t
        .send(
            "POST",
            B,
            "/api/v1/content",
            Some(
                json!({"type": "page", "values": {"title": "Trail closures"},
                        "sections": [{"type": "text", "values": {"body": "<p>Closed.</p>"}}]}),
            ),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let item: Value = serde_json::from_str(&body).unwrap();
    let id = item["id"].as_str().unwrap();
    let rev = item["latest_revision"]["id"].clone();
    let session = Uuid::now_v7();

    let (s, body) = t.get(B, &format!("/admin/content/{id}/edit")).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    for uri in [
        format!("/admin/content/{id}/edit"),
        format!("/admin/content/{id}/preview"),
    ] {
        let (s, body) = t.get(A, &uri).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{uri}");
        assert!(!body.contains("Trail closures"), "{uri}: {body}");
    }
    let (s, body) = t
        .send(
            "PUT",
            A,
            &format!("/admin/content/{id}/edit/save"),
            Some(json!({"session": session, "base_revision_id": rev,
                        "values": {"title": "Hijacked"}, "sections": []})),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{body}");
    let (s, body) = t
        .send(
            "POST",
            A,
            &format!("/api/v1/content/{id}/presence"),
            Some(json!({"session": session})),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{body}");
    let n: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM editor_presence WHERE item_id = $1)
              + (SELECT count(*) FROM editor_working_copy WHERE item_id = $1)",
    )
    .bind(Uuid::parse_str(id).unwrap())
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(n, 0, "nothing written for B's item from A");
    let (s, body) = t
        .send(
            "POST",
            A,
            &format!("/admin/content/{id}/edit/commit"),
            Some(json!({"session": session})),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{body}");
    let (_, body) = t.get(B, &format!("/api/v1/content/{id}")).await;
    let after: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(after["title"], "Trail closures");
    assert_eq!(after["latest_revision"]["number"], 1);
}
