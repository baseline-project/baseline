//! Site isolation for backups and environments (T10): a backup holds one site, restoring it
//! touches only that site's rows, and backups and staging targets are listed per site.

use crate::sites::{scope, tests::two};
use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";

pub(crate) fn backup_dir() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: set once before any backup in this test binary; nothing else sets it.
        unsafe {
            std::env::set_var(
                "BASELINE_BACKUP_DIR",
                std::env::temp_dir().join(format!("bl-backups-{}", std::process::id())),
            )
        };
    });
}

async fn page(t: &crate::sites::tests::Two, host: &str, title: &str, path: &str) -> String {
    let (s, body) = t
        .send(
            "POST",
            host,
            "/api/v1/content",
            Some(json!({"type": "page", "path": path, "values": {"title": title}, "sections": []})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn count(db: &sqlx::PgPool, sql: &str, site: Uuid) -> i64 {
    sqlx::query_scalar(sql)
        .bind(site)
        .fetch_one(db)
        .await
        .unwrap()
}

#[tokio::test]
async fn restoring_one_site_leaves_the_other_alone() {
    backup_dir();
    let t = two().await;
    t.admin_of(t.b).await;
    page(&t, A, "Council", "/council").await;
    page(&t, B, "Trails", "/trails").await;

    // A backup of B, as its job runs it (in B's scope).
    let (s, body) = t.send("POST", B, "/api/v1/backups", Some(json!({}))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let id: Uuid = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let job_site: Option<Uuid> =
        sqlx::query_scalar("SELECT site_id FROM job WHERE kind = 'backups.run'")
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert_eq!(job_site, Some(t.b));
    scope(t.b, super::run(&t.db, id)).await.unwrap();
    let status: String = sqlx::query_scalar("SELECT status FROM backup WHERE id = $1")
        .bind(id)
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(status, "complete");

    // Listed on B only; A cannot see, download or restore it.
    let (_, a_list) = t.get(A, "/api/v1/backups").await;
    assert!(!a_list.contains(&id.to_string()), "{a_list}");
    let (_, b_list) = t.get(B, "/api/v1/backups").await;
    assert!(b_list.contains(&id.to_string()));
    let (s, _) = t
        .get(
            A,
            &format!("/admin/settings/backups-and-environments/{id}/download"),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = t
        .send(
            "POST",
            A,
            &format!("/api/v1/backups/{id}/restore"),
            Some(json!({"confirm": "Port Alder"})),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert!(
        scope(t.a, super::restore(&t.db, id, Uuid::nil()))
            .await
            .is_err()
    );

    // A site's backup holds the site's tables, not the install's.
    {
        let mut c = t.db.acquire().await.unwrap();
        let plans = super::tables(&mut c, t.b).await.unwrap();
        assert!(plans.iter().any(|p| p.table == "content_revision"));
        assert!(
            plans
                .iter()
                .all(|p| p.table != "person" && p.table != "role")
        );
    }

    // Both sites change after the backup.
    page(&t, A, "Made on A later", "/a-later").await;
    page(&t, B, "Made on B later", "/b-later").await;
    sqlx::query("UPDATE content_type SET label = 'Changed' WHERE machine_name = 'page'")
        .execute(&t.db)
        .await
        .unwrap();
    let a_items = count(
        &t.db,
        "SELECT count(*) FROM content_item WHERE site_id = $1",
        t.a,
    )
    .await;
    let a_revs = count(
        &t.db,
        "SELECT count(*) FROM content_revision r JOIN content_item i ON i.id = r.item_id WHERE i.site_id = $1",
        t.a,
    )
    .await;

    // Restore B through the page (the site's name typed), then its job in B's scope.
    let (s, _) = t
        .send(
            "POST",
            B,
            &format!("/api/v1/backups/{id}/restore"),
            Some(json!({"confirm": "Parks"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    scope(t.b, super::restore(&t.db, id, Uuid::nil()))
        .await
        .unwrap();

    // B is as it was; A kept everything, including what changed after the backup.
    let b_later = count(
        &t.db,
        "SELECT count(*) FROM content_item WHERE site_id = $1 AND path = '/b-later'",
        t.b,
    )
    .await;
    assert_eq!(b_later, 0);
    let b_trails = count(
        &t.db,
        "SELECT count(*) FROM content_item WHERE site_id = $1 AND path = '/trails'",
        t.b,
    )
    .await;
    assert_eq!(b_trails, 1);
    let label = |site: Uuid| {
        let db = t.db.clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT label FROM content_type WHERE site_id = $1 AND machine_name = 'page'",
            )
            .bind(site)
            .fetch_one(&db)
            .await
            .unwrap()
        }
    };
    assert_eq!(label(t.b).await, "Page");
    assert_eq!(label(t.a).await, "Changed");
    assert_eq!(
        count(
            &t.db,
            "SELECT count(*) FROM content_item WHERE site_id = $1",
            t.a
        )
        .await,
        a_items
    );
    assert_eq!(
        count(
            &t.db,
            "SELECT count(*) FROM content_revision r JOIN content_item i ON i.id = r.item_id WHERE i.site_id = $1",
            t.a,
        )
        .await,
        a_revs
    );
    // People and roles are the install's: a restore of one site leaves them.
    let admins = count(
        &t.db,
        "SELECT count(*) FROM principal_role WHERE site_id = $1",
        t.a,
    )
    .await;
    assert!(admins >= 1);
    // The site row and its addresses stay.
    assert_eq!(
        count(
            &t.db,
            "SELECT count(*) FROM site_domain WHERE site_id = $1",
            t.b
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_backup_of_another_site_is_refused() {
    backup_dir();
    let t = two().await;
    t.admin_of(t.b).await;
    page(&t, A, "Council", "/council").await;
    // A's backup, then its row moved to B: loading it on B must not take A's rows.
    let id = scope(t.a, super::start(&t.db, t.a, "manual", None))
        .await
        .unwrap();
    scope(t.a, super::run(&t.db, id)).await.unwrap();
    sqlx::query("UPDATE backup SET site_id = $2 WHERE id = $1")
        .bind(id)
        .bind(t.b)
        .execute(&t.db)
        .await
        .unwrap();
    let before = count(
        &t.db,
        "SELECT count(*) FROM content_item WHERE site_id = $1",
        t.a,
    )
    .await;
    let r = scope(t.b, super::restore(&t.db, id, Uuid::nil())).await;
    assert!(r.is_err(), "loaded another site's rows");
    assert_eq!(
        count(
            &t.db,
            "SELECT count(*) FROM content_item WHERE site_id = $1",
            t.a
        )
        .await,
        before
    );
}

#[tokio::test]
async fn staging_targets_are_per_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    let (s, body) = t
        .send(
            "PUT",
            B,
            "/api/v1/environments/staging",
            Some(json!({"url": "https://staging.parks.example.org", "token": "x"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let (_, a) = t.get(A, "/api/v1/backups").await;
    assert!(!a.contains("staging.parks.example.org"), "{a}");
    let (s, _) = t
        .send(
            "POST",
            A,
            "/api/v1/environments/staging/copy",
            Some(json!({})),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, page) = t.get(A, "/admin/settings/backups-and-environments").await;
    assert!(!page.contains("staging.parks.example.org"));
    let (_, page) = t.get(B, "/admin/settings/backups-and-environments").await;
    assert!(page.contains("staging.parks.example.org"), "{page}");
    // With several sites, the pages say which site they are about.
    assert!(page.contains("Backups of Parks"), "{page}");
    let (_, page) = t.get(A, "/admin/settings/configuration-sync").await;
    assert!(page.contains("Configuration of Port Alder"), "{page}");
}
