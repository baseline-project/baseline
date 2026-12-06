//! Settings on an install with two sites (`crate::sites`): each site's pages save for that site
//! only; what every site shares (privacy, sign-in, email, image sizes) needs an install
//! administrator; a site's address cannot be one another site answers at.
use crate::auth::dev::LOADTEST_ADMIN_ID;
use crate::sites::tests::{Two, two};
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";

async fn form(t: &Two, host: &str, uri: &str, body: &str) -> (StatusCode, String) {
    let req = Request::post(uri)
        .header(header::HOST, host)
        .header(header::COOKIE, &t.cookie)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let res = t.router.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 24)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn install_admin(t: &Two, on: bool) {
    sqlx::query("UPDATE person SET install_admin = $2 WHERE id = $1")
        .bind(LOADTEST_ADMIN_ID)
        .bind(on)
        .execute(&t.db)
        .await
        .unwrap();
}

async fn settings(t: &Two, host: &str) -> Value {
    let (s, body) = t.get(host, "/api/v1/settings").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    serde_json::from_str(&body).unwrap()
}

#[tokio::test]
async fn a_sites_settings_stay_its_own() {
    let t = two().await;
    t.admin_of(t.b).await;
    install_admin(&t, false).await;
    let (s, body) = t
        .send(
            "PATCH",
            A,
            "/api/v1/settings/formats",
            Some(json!({"headings": false})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let (s, _) = form(
        &t,
        A,
        "/admin/settings/mcp-and-api",
        "policy=draft&rate=120",
    )
    .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let (a, b) = (settings(&t, A).await, settings(&t, B).await);
    assert_eq!(a["formats"]["headings"], false);
    assert_eq!(b["formats"]["headings"], true);
    assert_eq!(a["mcp"]["enabled"], false);
    assert_eq!(b["mcp"]["enabled"], true);

    // Synonyms: B's are not listed on A, and A cannot remove them.
    let (s, _) = form(
        &t,
        B,
        "/admin/settings/search/synonyms",
        "term=pool&also=aquatic+center",
    )
    .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let syn: Uuid = sqlx::query_scalar("SELECT id FROM search_synonym WHERE term = 'pool'")
        .fetch_one(&t.db)
        .await
        .unwrap();
    let (_, page) = t.get(A, "/admin/settings/search").await;
    assert!(!page.contains("aquatic center"), "{page}");
    let (_, page) = t.get(B, "/admin/settings/search").await;
    assert!(page.contains("aquatic center"), "{page}");
    let (s, _) = form(
        &t,
        A,
        &format!("/admin/settings/search/synonyms/{syn}/remove"),
        "",
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM search_synonym WHERE id = $1")
        .bind(syn)
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(left, 1);
}

#[tokio::test]
async fn shared_settings_need_an_install_administrator() {
    let t = two().await;
    install_admin(&t, false).await;
    let (s, body) = t
        .send(
            "PATCH",
            A,
            "/api/v1/settings/privacy",
            Some(json!({"trash_days": 7})),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{body}");
    let (s, _) = t
        .send(
            "PATCH",
            A,
            "/api/v1/settings/sign_in",
            Some(json!({"require_second_step": true})),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = form(
        &t,
        A,
        "/admin/settings/privacy-and-retention",
        "activity_days=90&audit_days=730&submissions_days=365&revisions_keep=50&trash_days=7",
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = form(
        &t,
        A,
        "/admin/settings/image-sizes",
        "label=Banner&shape=scale&width=900",
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = form(
        &t,
        A,
        "/admin/settings/email/test",
        "to=someone%40example.org",
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = t
        .send(
            "PUT",
            A,
            "/api/v1/email-templates/reset",
            Some(json!({"subject": "Reset", "body": "Go to {link}"})),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(settings(&t, A).await["privacy"]["trash_days"], 30);
    install_admin(&t, true).await;
    let (s, body) = t
        .send(
            "PATCH",
            A,
            "/api/v1/settings/privacy",
            Some(json!({"trash_days": 7})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    // The install's: the same on B.
    t.admin_of(t.b).await;
    assert_eq!(settings(&t, B).await["privacy"]["trash_days"], 7);
}

#[tokio::test]
async fn a_site_cannot_take_another_sites_address() {
    let t = two().await;
    let (s, body) = form(
        &t,
        A,
        "/admin/settings",
        "name=Port+Alder&origin=https%3A%2F%2Fparks.portalder.gov&time_zone=America%2FLos_Angeles&language=en&visibility=open",
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        body.contains("Another site on this install answers at parks.portalder.gov"),
        "{body}"
    );
    let origin: String = sqlx::query_scalar("SELECT origin FROM site WHERE id = $1")
        .bind(t.a)
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_ne!(origin, "https://parks.portalder.gov");
    // Its own name and a new address of its own are fine, and change only A.
    let (s, body) = form(
        &t,
        A,
        "/admin/settings",
        "name=Port+Alder+City&origin=https%3A%2F%2Fwww.portalder.gov&time_zone=America%2FLos_Angeles&language=en&visibility=open",
    )
    .await;
    assert_eq!(s, StatusCode::SEE_OTHER, "{body}");
    let names: Vec<(Uuid, String)> = sqlx::query_as("SELECT id, name FROM site ORDER BY name")
        .fetch_all(&t.db)
        .await
        .unwrap();
    assert!(names.contains(&(t.a, "Port Alder City".into())));
    assert!(names.contains(&(t.b, "Parks".into())));
}
