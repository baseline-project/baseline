//! Forms on an install with two sites: a form, its answers and its public endpoint belong to
//! one site, and on the other they are missing.

use crate::sites::tests::{Two, two};
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";

fn shelter() -> Value {
    json!({
        "label": "Book a shelter",
        "status": "published",
        "questions": [
            {"id": "when", "kind": "short_text", "label": "Which day?", "required": true}
        ],
        "confirmation": "Thanks. We will be in touch.",
        "store": true
    })
}

/// A visitor's post of `body` to `/forms/{id}` at `host`: (status, location).
async fn post_form(t: &Two, host: &str, id: Uuid, body: String) -> (StatusCode, String) {
    let res = t
        .router
        .clone()
        .oneshot(
            Request::post(format!("/forms/{id}"))
                .header(header::HOST, host)
                .header("content-type", "application/x-www-form-urlencoded")
                .header("sec-fetch-site", "same-origin")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let loc = res
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    (res.status(), loc)
}

async fn answers_of(t: &Two, form: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM form_submission WHERE form_id = $1")
        .bind(form)
        .fetch_one(&t.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn forms_and_answers_of_another_site_are_missing() {
    let t = two().await;
    t.admin_of(t.b).await;
    let (s, body) = t.send("POST", B, "/api/v1/forms", Some(shelter())).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let fid = Uuid::parse_str(v["id"].as_str().unwrap()).unwrap();
    let name = v["machine_name"].as_str().unwrap().to_owned();
    let site: Uuid = sqlx::query_scalar("SELECT site_id FROM form WHERE id = $1")
        .bind(fid)
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(site, t.b, "made on the site it was sent to");
    let sid = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO form_submission (id, form_id, answers, file_keys, page_path)
         VALUES ($1, $2, '{\"when\": \"Saturday\"}', '{}', '/shelters')",
    )
    .bind(sid)
    .bind(fid)
    .execute(&t.db)
    .await
    .unwrap();

    // Lists on A don't hold it.
    let (s, body) = t.get(A, "/api/v1/forms").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(!body.contains(&name), "{body}");
    let (s, body) = t.get(A, "/admin/structure/forms").await;
    assert_eq!(s, StatusCode::OK);
    assert!(!body.contains("Book a shelter"));

    // By name or id, from A: missing, and nothing changes.
    let mut changed = shelter();
    changed["label"] = json!("Changed from the wrong site");
    for (method, uri, body) in [
        ("GET", format!("/api/v1/forms/{name}"), None),
        ("PUT", format!("/api/v1/forms/{name}"), Some(changed)),
        ("GET", format!("/api/v1/forms/{name}/submissions"), None),
        (
            "GET",
            format!("/api/v1/forms/{name}/submissions/{sid}"),
            None,
        ),
        (
            "DELETE",
            format!("/api/v1/forms/{name}/submissions/{sid}"),
            None,
        ),
        ("DELETE", format!("/api/v1/forms/{name}"), None),
        ("GET", format!("/admin/structure/forms/{name}"), None),
        (
            "GET",
            format!("/admin/structure/forms/{name}/answers"),
            None,
        ),
        (
            "GET",
            format!("/admin/structure/forms/{name}/answers/{sid}"),
            None,
        ),
        (
            "GET",
            format!("/admin/structure/forms/{name}/answers.csv"),
            None,
        ),
        ("GET", format!("/admin/structure/forms/{name}/delete"), None),
    ] {
        let (s, b) = t.send(method, A, &uri, body).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{method} {uri}: {b}");
    }
    let label: String = sqlx::query_scalar("SELECT label FROM form WHERE id = $1")
        .bind(fid)
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(label, "Book a shelter");
    assert_eq!(answers_of(&t, fid).await, 1);
    // On B it is all there.
    let (s, body) = t.get(B, &format!("/api/v1/forms/{name}/submissions")).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains(&sid.to_string()));
}

#[tokio::test]
async fn the_public_endpoint_finds_forms_on_its_own_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    let (s, body) = t.send("POST", B, "/api/v1/forms", Some(shelter())).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let fid = Uuid::parse_str(
        serde_json::from_str::<Value>(&body).unwrap()["id"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let token = crate::forms::public::fresh_token(&t.db, fid, 30)
        .await
        .unwrap();
    let post = format!(
        "_page=%2Fshelters&_t={}&website=&when=Saturday",
        crate::admin::gate::enc(&token)
    );

    // On A, B's form is a form that isn't there: back to the page, nothing kept.
    let (s, loc) = post_form(&t, A, fid, post.clone()).await;
    let (s_none, loc_none) = post_form(&t, A, Uuid::now_v7(), post.clone()).await;
    assert_eq!((s, loc.as_str()), (s_none, loc_none.as_str()));
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(!loc.contains("sent="), "{loc}");
    assert_eq!(answers_of(&t, fid).await, 0);
    // Its confirmation is not shown on A either.
    let (s, body) = t.get(A, &format!("/shelters?sent={fid}")).await;
    assert!(!body.contains("We will be in touch"), "{s} {body}");

    // On B it is taken.
    let (s, loc) = post_form(&t, B, fid, post).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(loc.contains(&format!("sent={fid}")), "{loc}");
    assert_eq!(answers_of(&t, fid).await, 1);
}

#[tokio::test]
async fn jobs_read_forms_in_their_sites_scope() {
    let t = two().await;
    t.admin_of(t.b).await;
    let (_, body) = t.send("POST", B, "/api/v1/forms", Some(shelter())).await;
    let fid = Uuid::parse_str(
        serde_json::from_str::<Value>(&body).unwrap()["id"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let mut c = t.db.acquire().await.unwrap();
    let on_b = crate::sites::scope(t.b, super::by_id(&mut c, fid))
        .await
        .unwrap();
    assert!(on_b.is_some());
    let on_a = crate::sites::scope(t.a, super::by_id(&mut c, fid))
        .await
        .unwrap();
    assert!(on_a.is_none());
}
