//! Several sites: every report counts and lists this site's rows only (R02–R05, R08, R09, the
//! site checks); the install's own log lines show to install administrators.

use crate::admin::content::site_tests::{A, B, item};
use crate::sites::tests::{Two, two};
use axum::http::StatusCode;
use uuid::Uuid;

async fn log(t: &Two, site: Option<Uuid>, message: &str) {
    sqlx::query(
        "INSERT INTO activity_log (level, source, message, site_id) VALUES ('info', 'Search', $1, $2)",
    )
    .bind(message)
    .bind(site)
    .execute(&t.db)
    .await
    .unwrap();
}

async fn broken(t: &Two, item: Uuid, url: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO link_problem (id, item_id, url, problem) VALUES ($1, $2, $3, 'not_found')",
    )
    .bind(id)
    .bind(item)
    .bind(url)
    .execute(&t.db)
    .await
    .unwrap();
    id
}

async fn pdf(t: &Two, site: Uuid, name: &str) {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO media (id, site_id, kind, filename, mime, ext, size, sha256, uploaded_by)
         VALUES ($1, $2, 'document', $3, 'application/pdf', 'pdf', 10, repeat('a', 64), $4)",
    )
    .bind(id)
    .bind(site)
    .bind(name)
    .bind(crate::auth::dev::LOADTEST_ADMIN_ID)
    .execute(&t.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO pdf_check (media_id, sha256, result) VALUES ($1, repeat('a', 64), 'cannot_read')",
    )
    .bind(id)
    .execute(&t.db)
    .await
    .unwrap();
}

async fn broken_count(t: &Two, site: Uuid) -> Option<i64> {
    crate::sites::scope(site, crate::checks::status::fresh(&t.db))
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.name == "Broken links")
        .and_then(|c| c.count)
}

#[tokio::test]
async fn the_activity_log_is_per_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    log(&t, Some(t.a), "Alder line").await;
    log(&t, Some(t.b), "Parks line").await;
    log(&t, None, "Install line").await;
    let (s, body) = t.get(A, "/admin/reports/activity-log").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("Alder line"));
    assert!(!body.contains("Parks line"), "B's log on A");
    assert!(
        !body.contains("Install line"),
        "the install's log to a site admin"
    );
    let (s, body) = t.get(B, "/api/v1/reports/activity").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("Parks line") && !body.contains("Alder line"));
    assert!(!body.contains("Install line"));
    // An install administrator sees the install's lines on every site.
    sqlx::query("UPDATE person SET install_admin = true WHERE id = $1")
        .bind(crate::auth::dev::LOADTEST_ADMIN_ID)
        .execute(&t.db)
        .await
        .unwrap();
    let (_, body) = t.get(A, "/admin/reports/activity-log").await;
    assert!(body.contains("Install line") && !body.contains("Parks line"));
    let (_, body) = t.get(B, "/api/v1/reports/activity").await;
    assert!(body.contains("Install line") && !body.contains("Alder line"));
}

#[tokio::test]
async fn broken_links_are_per_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    let a1 = item(&t, t.a, "Alder harbour", "/alder-harbour", false).await;
    let b1 = item(&t, t.b, "Parks trail", "/parks-trail", false).await;
    broken(&t, a1, "https://alder.example/gone").await;
    let bp = broken(&t, b1, "https://parks.example/gone").await;
    broken(&t, b1, "https://parks.example/also-gone").await;
    let (s, body) = t.get(A, "/admin/reports/broken-links").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("alder.example"));
    assert!(!body.contains("parks.example"), "B's broken link on A");
    let (_, body) = t.get(A, "/api/v1/reports/broken-links").await;
    assert!(body.contains("alder.example") && !body.contains("parks.example"));
    let (_, body) = t.get(B, "/api/v1/reports/broken-links").await;
    assert!(body.contains("parks.example") && !body.contains("alder.example"));
    // Ignoring B's from A: not found, and still open.
    let (s, _) = t
        .send(
            "POST",
            A,
            &format!("/admin/reports/broken-links/{bp}/ignore"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let ignored: bool =
        sqlx::query_scalar("SELECT ignored_at IS NOT NULL FROM link_problem WHERE id = $1")
            .bind(bp)
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert!(!ignored);
    // The site checks count each site's own.
    assert_eq!(broken_count(&t, t.a).await, Some(1));
    assert_eq!(broken_count(&t, t.b).await, Some(2));
}

#[tokio::test]
async fn not_found_is_per_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    for (site, path) in [
        (t.a, "/alder-missing"),
        (t.b, "/parks-missing"),
        (t.a, "/both"),
    ] {
        sqlx::query(
            "INSERT INTO not_found_30d (site_id, path, hits, referrer) VALUES ($1, $2, 7, '')",
        )
        .bind(site)
        .bind(path)
        .execute(&t.db)
        .await
        .unwrap();
    }
    // B's redirect from /both does not hide A's 404 there.
    sqlx::query(
        "INSERT INTO redirect (id, site_id, from_path, to_path, created_by) VALUES ($1, $2, '/both', '/', $3)",
    )
    .bind(Uuid::now_v7())
    .bind(t.b)
    .bind(crate::auth::dev::LOADTEST_ADMIN_ID)
    .execute(&t.db)
    .await
    .unwrap();
    let (s, body) = t.get(A, "/admin/reports/not-found").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("/alder-missing") && body.contains("/both"));
    assert!(!body.contains("/parks-missing"));
    let (_, body) = t.get(B, "/api/v1/reports/not-found").await;
    assert!(body.contains("/parks-missing"));
    assert!(!body.contains("/alder-missing") && !body.contains("/both"));
}

#[tokio::test]
async fn pdf_and_page_reports_are_per_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    pdf(&t, t.a, "alder-minutes.pdf").await;
    pdf(&t, t.b, "parks-map.pdf").await;
    let (s, body) = t.get(A, "/admin/reports/inaccessible-pdfs").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("alder-minutes.pdf") && !body.contains("parks-map.pdf"));
    let (_, body) = t.get(A, "/admin/reports/inaccessible-pdfs.csv").await;
    assert!(body.contains("alder-minutes.pdf") && !body.contains("parks-map.pdf"));
    let (_, body) = t.get(B, "/api/v1/reports/pdfs").await;
    assert!(body.contains("parks-map.pdf") && !body.contains("alder-minutes.pdf"));

    // R09: published pages with problems.
    item(&t, t.a, "Alder harbour", "/alder-harbour", true).await;
    item(&t, t.b, "Parks trail", "/parks-trail", true).await;
    sqlx::query("UPDATE a11y_page_check SET problems = 2")
        .execute(&t.db)
        .await
        .unwrap();
    let (s, body) = t
        .get(A, "/admin/reports/pages-with-accessibility-issues")
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("Alder harbour") && !body.contains("Parks trail"));
    let (_, body) = t
        .get(B, "/admin/reports/pages-with-accessibility-issues.csv")
        .await;
    assert!(body.contains("Parks trail") && !body.contains("Alder harbour"));
}
