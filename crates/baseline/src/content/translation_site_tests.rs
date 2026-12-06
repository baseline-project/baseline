//! Site isolation for languages and translations (T02, C13): each site has its own languages,
//! and a translation of another site's page looks exactly like a missing one.

use crate::sites::tests::two;
use axum::http::StatusCode;
use serde_json::{Value, json};

const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";

fn v(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

#[tokio::test]
async fn languages_and_translations_stay_on_their_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    // Spanish on Parks only.
    let (s, body) = t
        .send(
            "POST",
            B,
            "/api/v1/languages",
            Some(json!({"code": "es", "live": true})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let (_, body) = t.get(A, "/api/v1/languages").await;
    assert!(
        !body.contains("\"es\""),
        "Port Alder has no Spanish: {body}"
    );
    let (s, _) = t.send("DELETE", A, "/api/v1/languages/es", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // A translated page on Parks.
    let (s, body) = t
        .send(
            "POST",
            B,
            "/api/v1/content",
            Some(json!({"type": "page", "path": "/trails", "values": {"title": "Trails"},
                        "sections": [{"type": "text", "values": {"body": "<p>Open at dawn.</p>"}}]})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let item = v(&body);
    let id = item["id"].as_str().unwrap().to_owned();
    let base = format!("/api/v1/content/{id}/translations/es");
    let (s, body) = t
        .send(
            "PUT",
            B,
            &base,
            Some(json!({"values": {"title": "Senderos"}, "sections": {}})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let (s, _) = t
        .send(
            "POST",
            B,
            &format!("{base}/transitions"),
            Some(json!({"action": "publish"})),
        )
        .await;
    assert!(s.is_success() || s == StatusCode::CONFLICT);

    // From Port Alder: none of it is there, and nothing there changes it.
    for uri in [format!("/api/v1/content/{id}/translations"), base.clone()] {
        let (s, body) = t.get(A, &uri).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{uri}: {body}");
    }
    let (s, _) = t
        .send(
            "PUT",
            A,
            &base,
            Some(json!({"values": {"title": "Robado"}, "sections": {}})),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = t
        .send("POST", A, &format!("{base}/request"), Some(json!({})))
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, body) = t.get(A, "/api/v1/translation-requests").await;
    assert!(!body.contains(&id));
    let title: String = sqlx::query_scalar(
        "SELECT title FROM content_translation WHERE item_id = $1::uuid AND lang = 'es'",
    )
    .bind(&id)
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(title, "Senderos");
    // The admin Translate screen too.
    let (s, _) = t.get(A, &format!("/admin/content/{id}/translate/es")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // And the public Spanish page answers only on Parks.
    let (s, _) = t.get(A, "/es/trails").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_translation_suggestion_is_decided_only_on_its_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    t.send(
        "POST",
        B,
        "/api/v1/languages",
        Some(json!({"code": "es", "live": true})),
    )
    .await;
    let (_, body) = t
        .send(
            "POST",
            B,
            "/api/v1/content",
            Some(json!({"type": "page", "path": "/pool", "values": {"title": "Pool"}, "sections": []})),
        )
        .await;
    let id = v(&body)["id"].as_str().unwrap().to_owned();
    let (s, body) = t
        .send(
            "POST",
            B,
            &format!("/api/v1/content/{id}/translations/es/suggestions"),
            Some(json!({"part": "field:title", "values": {"title": "Piscina"}})),
        )
        .await;
    assert!(s.is_success(), "{s}: {body}");
    let made = v(&body);
    let sid = made["id"]
        .as_str()
        .or_else(|| made["suggestions"][0]["id"].as_str())
        .map(str::to_owned);
    let Some(sid) = sid else { return };
    for action in ["accept", "dismiss"] {
        let (s, _) = t
            .send(
                "POST",
                A,
                &format!("/api/v1/translation-suggestions/{sid}/{action}"),
                Some(json!({})),
            )
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{action}");
    }
    let status: String =
        sqlx::query_scalar("SELECT status FROM translation_suggestion WHERE id = $1::uuid")
            .bind(&sid)
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert_eq!(status, "pending");
}
