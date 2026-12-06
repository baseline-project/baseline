//! Site isolation for configuration sync (T09): a site's files hold only its own configuration,
//! and importing them changes only that site.

use crate::sites::tests::two;
use axum::http::StatusCode;
use serde_json::{Value, json};

const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";

#[tokio::test]
async fn export_and_import_cover_only_the_current_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    // Something only B has, and B's own page type label.
    sqlx::query(
        "INSERT INTO vocabulary (id, site_id, machine_name, label) VALUES (gen_random_uuid(), $1, 'trails', 'Trails')",
    )
    .bind(t.b)
    .execute(&t.db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE content_type SET label = 'Park page' WHERE site_id = $1 AND machine_name = 'page'",
    )
    .bind(t.b)
    .execute(&t.db)
    .await
    .unwrap();

    let files = |host: &'static str| {
        let t = &t;
        async move {
            let (s, body) = t.get(host, "/api/v1/config").await;
            assert_eq!(s, StatusCode::OK, "{body}");
            serde_json::from_str::<Value>(&body).unwrap()["files"].clone()
        }
    };
    let a = files(A).await;
    let b = files(B).await;
    assert!(
        a.get("taxonomies/trails.toml").is_none(),
        "A's files hold B's taxonomy"
    );
    assert!(b.get("taxonomies/trails.toml").is_some());
    assert!(
        a["content_types/page.toml"]
            .as_str()
            .unwrap()
            .contains("label = \"Page\"")
    );
    assert!(
        b["content_types/page.toml"]
            .as_str()
            .unwrap()
            .contains("label = \"Park page\"")
    );
    // Nothing the install shares, and no install settings.
    for f in a.as_object().unwrap().keys() {
        assert!(
            !f.starts_with("roles/")
                && !f.starts_with("section_types/")
                && !f.starts_with("image_sizes/")
                && f != "settings/email.toml",
            "{f}"
        );
    }

    // B's snapshot before A imports B's files.
    let snap = |site| {
        let db = t.db.clone();
        async move {
            let mut c = db.acquire().await.unwrap();
            super::snapshot(&mut c, site).await.unwrap()
        }
    };
    let b_before = snap(t.b).await;
    let (s, body) = t
        .send(
            "POST",
            A,
            "/api/v1/config/import",
            Some(json!({"files": b})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    // A took B's configuration; B is exactly as it was.
    let label: String = sqlx::query_scalar(
        "SELECT label FROM content_type WHERE site_id = $1 AND machine_name = 'page'",
    )
    .bind(t.a)
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(label, "Park page");
    let trails: i64 =
        sqlx::query_scalar("SELECT count(*) FROM vocabulary WHERE machine_name = 'trails'")
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert_eq!(trails, 2, "one on each site");
    assert_eq!(snap(t.b).await, b_before, "importing on A changed B");

    // Each site's last export is its own, and so is its folder.
    let (da, db) = {
        let mut c = t.db.acquire().await.unwrap();
        (
            super::site_dir(&mut c, t.a).await.unwrap(),
            super::site_dir(&mut c, t.b).await.unwrap(),
        )
    };
    assert_ne!(da, db);
    let mut c = t.db.acquire().await.unwrap();
    super::set_base(&mut c, t.a, &snap(t.a).await)
        .await
        .unwrap();
    let base_b: i64 =
        sqlx::query_scalar("SELECT count(*) FROM config_sync_base WHERE site_id = $1")
            .bind(t.b)
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert_eq!(base_b, 0);
}
