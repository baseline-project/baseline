//! Several sites: section types are shared (only install administrators change them), and a
//! redirect of another site looks missing.

use crate::admin::content::site_tests::{A, B, form};
use crate::auth::dev::LOADTEST_ADMIN_ID;
use crate::sites::tests::{Two, two};
use axum::http::StatusCode;
use serde_json::json;
use uuid::Uuid;

async fn sections(t: &Two) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM section_type")
        .fetch_one(&t.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn section_types_are_the_installs_to_change() {
    let t = two().await;
    let n = sections(&t).await;
    let (s, body) = form(&t, A, "/admin/structure/sections", "label=Notice&icon=bell").await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("install administrator"), "{body}");
    assert_eq!(sections(&t).await, n);
    let (s, body) = form(&t, A, "/admin/structure/sections/callout/delete", "").await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{body}");
    let (s, body) = t
        .send("DELETE", A, "/api/v1/section-types/callout", None)
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("install_admin_only"), "{body}");
    let (s, body) = t
        .send(
            "POST",
            A,
            "/api/v1/section-types/callout/fields",
            Some(json!({"name": "note", "label": "Note", "kind": "text"})),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{body}");
    // Reading them is fine.
    let (s, _) = t.get(A, "/admin/structure/sections").await;
    assert_eq!(s, StatusCode::OK);
    // Content types are the site's own: still the site administrator's.
    let (s, body) = form(
        &t,
        A,
        "/admin/structure/content-types",
        "label=Alder+notice&icon=bell",
    )
    .await;
    assert_eq!(s, StatusCode::SEE_OTHER, "{body}");

    // An install administrator may.
    sqlx::query("UPDATE person SET install_admin = true WHERE id = $1")
        .bind(LOADTEST_ADMIN_ID)
        .execute(&t.db)
        .await
        .unwrap();
    let (s, body) = form(&t, A, "/admin/structure/sections", "label=Notice&icon=bell").await;
    assert_eq!(s, StatusCode::SEE_OTHER, "{body}");
    assert_eq!(sections(&t).await, n + 1);
}

#[tokio::test]
async fn another_sites_redirect_is_not_found() {
    let t = two().await;
    t.admin_of(t.b).await;
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO redirect (id, site_id, from_path, to_path, created_by)
         VALUES ($1, $2, '/old-trail', '/trail', $3)",
    )
    .bind(id)
    .bind(t.b)
    .bind(LOADTEST_ADMIN_ID)
    .execute(&t.db)
    .await
    .unwrap();
    let base = "/admin/structure/addresses/redirects";
    for uri in [format!("{base}/{id}"), format!("{base}/{id}/delete")] {
        let (s, _) = t.get(A, &uri).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{uri}");
        let (s, _) = t.get(B, &uri).await;
        assert_eq!(s, StatusCode::OK, "{uri}");
    }
    let (s, _) = t.get(A, &format!("/api/v1/redirects/{id}")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = t
        .send(
            "PUT",
            A,
            &format!("/api/v1/redirects/{id}"),
            Some(json!({"from_path": "/hijack", "to_path": "/"})),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = form(
        &t,
        A,
        &format!("{base}/{id}"),
        "from_path=%2Fhijack&to_path=%2F",
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = form(&t, A, &format!("{base}/{id}/delete"), "").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let from: String = sqlx::query_scalar("SELECT from_path FROM redirect WHERE id = $1")
        .bind(id)
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(from, "/old-trail");
    // The list counts this site's.
    let (_, body) = t.get(A, "/admin/structure/addresses").await;
    assert!(!body.contains("/old-trail"));
}
