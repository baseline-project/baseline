//! Site isolation for R06 and the public search page: each site counts its own search terms,
//! reports only its own, and its `/search` finds only its own pages.

use crate::sites::{scope, tests::two};
use axum::http::StatusCode;
use serde_json::{Value, json};

const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";

async fn publish(t: &crate::sites::tests::Two, host: &str, title: &str, path: &str) {
    let (s, body) = t
        .send(
            "POST",
            host,
            "/api/v1/content",
            Some(json!({"type": "page", "path": path, "values": {"title": title},
                        "sections": [{"type": "text", "values": {"body": "<p>Opening hours.</p>"}}]})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (s, body) = t
        .send(
            "POST",
            host,
            &format!("/api/v1/content/{id}/transitions"),
            Some(json!({"action": "publish"})),
        )
        .await;
    assert!(s.is_success(), "{body}");
}

#[tokio::test]
async fn search_terms_and_public_search_stay_on_their_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    publish(&t, A, "Council chambers", "/council-chambers").await;
    publish(&t, B, "Quillwort meadow trail", "/quillwort-meadow").await;
    scope(t.a, super::sync(&t.db)).await.unwrap();
    scope(t.b, super::sync(&t.db)).await.unwrap();

    // Public /search: each site finds only its own pages.
    let (s, body) = t.get(B, "/search?q=quillwort").await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("Quillwort meadow trail"), "{body}");
    let (s, body) = t.get(A, "/search?q=quillwort").await;
    assert_eq!(s, StatusCode::OK);
    assert!(!body.contains("Quillwort meadow trail"), "{body}");
    assert!(body.contains("Nothing found"), "{body}");
    let (_, body) = t.get(B, "/search?q=council").await;
    assert!(!body.contains("Council chambers"), "{body}");
    // A host no site claims has no search.
    let (s, _) = t.get("nowhere.example.org", "/search?q=council").await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Counts are per site.
    super::terms::flush(&t.db).await.unwrap();
    let rows: Vec<(uuid::Uuid, String, i64)> = sqlx::query_as(
        "SELECT site_id, term, empty FROM search_term_day ORDER BY site_id = $1 DESC, term",
    )
    .bind(t.b)
    .fetch_all(&t.db)
    .await
    .unwrap();
    assert!(rows.contains(&(t.b, "quillwort".into(), 0)), "{rows:?}");
    assert!(rows.contains(&(t.a, "quillwort".into(), 1)), "{rows:?}");
    assert!(rows.contains(&(t.b, "council".into(), 1)), "{rows:?}");

    // R06 and its API show only the site's own terms.
    let (_, a_terms) = t.get(A, "/api/v1/reports/search-terms").await;
    let a_terms: Value = serde_json::from_str(&a_terms).unwrap();
    let names = |v: &Value, k: &str| -> Vec<String> {
        v[k].as_array()
            .unwrap()
            .iter()
            .map(|x| x["term"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(names(&a_terms, "most_searched"), ["quillwort"]);
    assert_eq!(names(&a_terms, "found_nothing"), ["quillwort"]);
    let (_, b_terms) = t.get(B, "/api/v1/reports/search-terms").await;
    let b_terms: Value = serde_json::from_str(&b_terms).unwrap();
    assert_eq!(names(&b_terms, "found_nothing"), ["council"]);
    let (s, page) = t.get(A, "/admin/reports/search-terms").await;
    assert_eq!(s, StatusCode::OK);
    assert!(!page.contains("council"), "{page}");

    // A pin names only the site's own pages.
    let (s, _) = t
        .send(
            "POST",
            A,
            "/api/v1/search/pins",
            Some(json!({"term": "trail", "page": "/quillwort-meadow"})),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}
