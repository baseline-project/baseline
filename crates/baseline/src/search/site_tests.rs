//! Site isolation (`crate::sites`): each site searches only its own content, words, synonyms and
//! pinned results.

use super::{ContentQuery, content};
use crate::sites::{scope, tests::two};
use axum::http::StatusCode;
use serde_json::json;
use uuid::Uuid;

const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";

async fn titles(db: &sqlx::PgPool, site: Uuid, q: &str) -> Vec<String> {
    let cq = ContentQuery {
        q,
        type_name: None,
        published_only: false,
        limit: 20,
        offset: 0,
    };
    scope(site, content(db, &cq))
        .await
        .unwrap()
        .0
        .into_iter()
        .map(|h| h.title)
        .collect()
}

#[tokio::test]
async fn a_site_finds_only_its_own_content() {
    let t = two().await;
    t.admin_of(t.b).await;
    for (host, title, body) in [
        (
            B,
            "Zygomorphic flower walk",
            "<p>Meet at the quillwort meadow.</p>",
        ),
        (A, "Council agenda", "<p>Budget hearing.</p>"),
    ] {
        let (s, text) = t
            .send(
                "POST",
                host,
                "/api/v1/content",
                Some(json!({"type": "page", "values": {"title": title},
                            "sections": [{"type": "text", "values": {"body": body}}]})),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{text}");
    }
    // The index job runs once per site, in its scope.
    assert_eq!(scope(t.a, super::sync(&t.db)).await.unwrap(), 1);
    assert_eq!(scope(t.b, super::sync(&t.db)).await.unwrap(), 1);
    // Full text (body words) and titles.
    assert_eq!(
        titles(&t.db, t.b, "quillwort").await,
        ["Zygomorphic flower walk"]
    );
    assert!(titles(&t.db, t.a, "quillwort").await.is_empty());
    assert!(titles(&t.db, t.a, "zygomorphic").await.is_empty());
    // "Did you mean": A has no such word.
    assert!(titles(&t.db, t.a, "zygomorfic").await.is_empty());
    assert_eq!(titles(&t.db, t.b, "zygomorfic").await.len(), 1);

    // Synonyms and pins are the site's own.
    let walk: Uuid = sqlx::query_scalar("SELECT id FROM content_item WHERE site_id = $1")
        .bind(t.b)
        .fetch_one(&t.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO search_synonym (id, term, also, site_id) VALUES ($1, 'stroll', 'flower walk', $2)")
        .bind(Uuid::now_v7())
        .bind(t.b)
        .execute(&t.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO search_pin (id, term, item_id) VALUES ($1, 'budget', $2)")
        .bind(Uuid::now_v7())
        .bind(walk)
        .execute(&t.db)
        .await
        .unwrap();
    assert_eq!(titles(&t.db, t.b, "stroll").await.len(), 1);
    assert!(titles(&t.db, t.a, "stroll").await.is_empty());
    assert_eq!(titles(&t.db, t.a, "budget").await, ["Council agenda"]);

    // The ⌘K box and the search page on A.
    let (s, body) = t.get(A, "/admin/search?in=content&q=zygomorphic").await;
    assert_eq!(s, StatusCode::OK);
    assert!(!body.contains("Zygomorphic flower walk"), "{body}");
    let (s, body) = t.get(B, "/admin/search?in=content&q=zygomorphic").await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("Zygomorphic flower walk"));

    // Rebuilding A's index leaves B's alone.
    scope(t.a, super::rebuild(&t.db)).await.unwrap();
    let b_docs: i64 = sqlx::query_scalar("SELECT count(*) FROM search_doc WHERE site_id = $1")
        .bind(t.b)
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(b_docs, 1);
}
