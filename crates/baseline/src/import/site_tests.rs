//! The Drupal import on an install with two sites: each site has its own source, runs and
//! problems; nothing one site does to its import reaches the other's.

use crate::sites::tests::two;
use axum::http::StatusCode;
use serde_json::json;
use uuid::Uuid;

const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";

#[tokio::test]
async fn an_import_stays_on_its_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    // Parks has a source, a running import and a problem.
    let source = Uuid::now_v7();
    let run = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO import_source (id, site_id, base_url) VALUES ($1, $2, 'https://old.parks.example')",
    )
    .bind(source)
    .bind(t.b)
    .execute(&t.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO import_run (id, source_id, mode, status) VALUES ($1, $2, 'import', 'running')",
    )
    .bind(run)
    .bind(source)
    .execute(&t.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO import_problem (run_id, severity, subject, message)
         VALUES ($1, 'error', 'Page: Parks history', 'The Parks problem')",
    )
    .bind(run)
    .execute(&t.db)
    .await
    .unwrap();
    let still_running = || async {
        sqlx::query_scalar::<_, String>("SELECT status FROM import_run WHERE id = $1")
            .bind(run)
            .fetch_one(&t.db)
            .await
            .unwrap()
            == "running"
    };

    // Port Alder sees none of it.
    let (s, body) = t.get(A, "/api/v1/import").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(!body.contains("old.parks.example"), "{body}");
    assert!(body.contains("\"source\":null"), "{body}");
    let (s, body) = t
        .get(A, &format!("/api/v1/import/runs/{run}/problems"))
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(!body.contains("Parks problem"), "{body}");
    assert!(body.contains("\"total\":0"), "{body}");
    let (s, body) = t.get(A, "/admin/content/import").await;
    assert_eq!(s, StatusCode::OK);
    assert!(!body.contains("old.parks.example") && !body.contains("Parks problem"));

    // Stopping Port Alder's import, or giving it a new source, leaves Parks' running.
    let (s, body) = t.send("POST", A, "/api/v1/import/cancel", None).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("\"cancelled\":false"), "{body}");
    assert!(still_running().await);
    let (s, body) = t
        .send(
            "POST",
            A,
            "/api/v1/import/source",
            Some(json!({"url": "https://old.alder.example"})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert!(still_running().await, "another site's import was stopped");
    let a_source: Uuid = sqlx::query_scalar(
        "SELECT id FROM import_source WHERE base_url = 'https://old.alder.example'",
    )
    .fetch_one(&t.db)
    .await
    .unwrap();
    let site: Uuid = sqlx::query_scalar("SELECT site_id FROM import_source WHERE id = $1")
        .bind(a_source)
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(site, t.a);

    // Parks sees its own, and not Port Alder's.
    let (s, body) = t.get(B, "/api/v1/import").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("old.parks.example") && !body.contains("old.alder.example"));
    let (_, body) = t
        .get(B, &format!("/api/v1/import/runs/{run}/problems"))
        .await;
    assert!(body.contains("The Parks problem"), "{body}");
    let (_, body) = t.get(B, "/admin/content/import").await;
    assert!(body.contains("old.parks.example") && !body.contains("old.alder.example"));
    // Parks stopping its import does not stop Port Alder's plan.
    let (_, body) = t.send("POST", B, "/api/v1/import/cancel", None).await;
    assert!(body.contains("\"cancelled\":true"), "{body}");
    let alder_active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM import_run WHERE source_id = $1 AND status IN ('queued', 'running')",
    )
    .bind(a_source)
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(alder_active, 1);
}
