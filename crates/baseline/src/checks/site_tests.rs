//! Several sites: the nightly checks queued for a site read that site's rows only.

use crate::auth::dev::LOADTEST_ADMIN_ID;
use crate::sites::tests::{Two, two};
use uuid::Uuid;

async fn pdf(t: &Two, site: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO media (id, site_id, kind, filename, mime, ext, size, sha256, uploaded_by)
         VALUES ($1, $2, 'document', 'x.pdf', 'application/pdf', 'pdf', 10, repeat('b', 64), $3)",
    )
    .bind(id)
    .bind(site)
    .bind(LOADTEST_ADMIN_ID)
    .execute(&t.db)
    .await
    .unwrap();
    id
}

async fn checked(t: &Two, id: Uuid) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pdf_check WHERE media_id = $1)")
        .bind(id)
        .fetch_one(&t.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_pdf_check_reads_its_sites_files() {
    let t = two().await;
    let a = pdf(&t, t.a).await;
    let b = pdf(&t, t.b).await;
    let (n, _) = crate::sites::scope(t.a, super::pdf::check_all(&t.db))
        .await
        .unwrap();
    assert_eq!(n, 1);
    assert!(checked(&t, a).await && !checked(&t, b).await);
    // Unscoped with several sites, it refuses rather than guess.
    assert!(super::pdf::check_all(&t.db).await.is_err());
    crate::sites::scope(t.b, super::pdf::check_all(&t.db))
        .await
        .unwrap();
    assert!(checked(&t, b).await);
    // The line it logs is the site's.
    let sites: Vec<Option<Uuid>> = sqlx::query_scalar(
        "SELECT site_id FROM activity_log WHERE source = 'PDF check' ORDER BY id",
    )
    .fetch_all(&t.db)
    .await
    .unwrap();
    assert_eq!(sites, vec![Some(t.a), Some(t.b)]);
}

#[tokio::test]
async fn site_checks_are_kept_per_site() {
    let t = two().await;
    pdf(&t, t.b).await;
    sqlx::query(
        "INSERT INTO pdf_check (media_id, sha256, result) SELECT id, sha256, 'damaged' FROM media",
    )
    .execute(&t.db)
    .await
    .unwrap();
    let failing = |checks: Vec<super::status::Check>| {
        checks
            .into_iter()
            .find(|c| c.name == "Inaccessible PDFs")
            .and_then(|c| c.count)
    };
    // `checks` caches: each site keeps its own.
    let b = crate::sites::scope(t.b, super::status::checks(&t.db))
        .await
        .unwrap();
    let a = crate::sites::scope(t.a, super::status::checks(&t.db))
        .await
        .unwrap();
    assert_eq!(failing(b), Some(1));
    assert_eq!(failing(a), Some(0));
}
