//! People, roles and the audit log on an install with two sites (`crate::sites`): a person
//! shows on a site where they hold a role (or on every site while they hold none); role counts
//! and members are each site's; changing what every site shares needs an install administrator.
use crate::auth::dev::LOADTEST_ADMIN_ID;
use crate::auth::people::ADMIN_ROLE_ID;
use crate::sites::tests::{Two, two};
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";

/// A person, with `role` on `site` (or no role at all).
async fn person(t: &Two, name: &str, email: &str, grant: Option<(Uuid, Uuid)>) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'person')")
        .bind(id)
        .execute(&t.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO person (id, name, email, status) VALUES ($1, $2, $3, 'active')")
        .bind(id)
        .bind(name)
        .bind(email)
        .execute(&t.db)
        .await
        .unwrap();
    if let Some((role, site)) = grant {
        sqlx::query(
            "INSERT INTO principal_role (principal_id, role_id, site_id) VALUES ($1, $2, $3)",
        )
        .bind(id)
        .bind(role)
        .bind(site)
        .execute(&t.db)
        .await
        .unwrap();
    }
    id
}

async fn role(t: &Two, slug: &str, name: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO role (id, slug, name, permissions) VALUES ($1, $2, $3, '{content.view}')",
    )
    .bind(id)
    .bind(slug)
    .bind(name)
    .execute(&t.db)
    .await
    .unwrap();
    id
}

async fn form(t: &Two, host: &str, uri: &str, body: &str) -> (StatusCode, String) {
    let req = Request::post(uri)
        .header(header::HOST, host)
        .header(header::COOKIE, &t.cookie)
        .header(header::CONTENT_TYPE, super::FORM)
        .body(Body::from(body.to_owned()))
        .unwrap();
    let res = t.router.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 24)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn name_and_status(t: &Two, id: Uuid) -> (String, String) {
    sqlx::query_as("SELECT name, status FROM person WHERE id = $1")
        .bind(id)
        .fetch_one(&t.db)
        .await
        .unwrap()
}

async fn install_admin(t: &Two, on: bool) {
    sqlx::query("UPDATE person SET install_admin = $2 WHERE id = $1")
        .bind(LOADTEST_ADMIN_ID)
        .bind(on)
        .execute(&t.db)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_person_of_another_site_is_not_found() {
    let t = two().await;
    install_admin(&t, false).await;
    let ranger = person(
        &t,
        "Rhea Ranger",
        "rhea@parks.example",
        Some((ADMIN_ROLE_ID, t.b)),
    )
    .await;
    let clerk = person(
        &t,
        "Cal Clerk",
        "cal@portalder.example",
        Some((ADMIN_ROLE_ID, t.a)),
    )
    .await;
    let newbie = person(&t, "Nell New", "nell@example.org", None).await;

    // Lists on A: A's people and those with no role anywhere; not B's.
    let (s, body) = t.get(A, "/admin/people").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(
        body.contains("Cal Clerk") && body.contains("Nell New"),
        "{body}"
    );
    assert!(!body.contains("Rhea Ranger"), "{body}");
    let (s, body) = t.get(A, "/api/v1/people?limit=200").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains(&clerk.to_string()) && body.contains(&newbie.to_string()));
    assert!(!body.contains(&ranger.to_string()), "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let total = v["total"].as_i64().unwrap();
    assert_eq!(total, v["people"].as_array().unwrap().len() as i64);
    let (_, body) = t.get(A, "/api/v1/people?q=Rhea").await;
    assert!(!body.contains("Rhea"), "{body}");

    // By id: 404, and nothing changes.
    let uri = format!("/admin/people/{ranger}");
    assert_eq!(t.get(A, &uri).await.0, StatusCode::NOT_FOUND);
    let api = format!("/api/v1/people/{ranger}");
    assert_eq!(t.get(A, &api).await.0, StatusCode::NOT_FOUND);
    let (s, _) = t
        .send(
            "PATCH",
            A,
            &api,
            Some(json!({"name": "Renamed", "status": "suspended"})),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = t
        .send(
            "PUT",
            A,
            &format!("{api}/roles"),
            Some(json!({"roles": [{"role_id": ADMIN_ROLE_ID}]})),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    for path in ["sessions", "emergency-access"] {
        let (s, _) = if path == "sessions" {
            t.get(A, &format!("{api}/{path}")).await
        } else {
            t.send(
                "PUT",
                A,
                &format!("{api}/{path}"),
                Some(json!({"enabled": true})),
            )
            .await
        };
        assert_eq!(s, StatusCode::NOT_FOUND, "{path}");
    }
    let (s, _) = t
        .send("POST", A, &format!("{api}/sign-out-everywhere"), None)
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = form(&t, A, &format!("{uri}/status"), "status=suspended").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = form(&t, A, &uri, "name=Renamed&email=rhea%40parks.example").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(
        t.get(A, &format!("{uri}/remove")).await.0,
        StatusCode::NOT_FOUND
    );
    let (s, _) = form(&t, A, &format!("{uri}/remove"), "").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(
        name_and_status(&t, ranger).await,
        ("Rhea Ranger".into(), "active".into())
    );
    let roles_on_a: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM principal_role WHERE principal_id = $1 AND site_id = $2",
    )
    .bind(ranger)
    .bind(t.a)
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(roles_on_a, 0);

    // Who can, and the role's members: not B's people.
    let (_, body) = t
        .get(A, "/api/v1/people/who-can?permission=content.publish")
        .await;
    assert!(
        body.contains("Cal Clerk") && !body.contains("Rhea Ranger"),
        "{body}"
    );
    let (_, body) = t
        .get(A, &format!("/admin/people/roles/{ADMIN_ROLE_ID}"))
        .await;
    assert!(!body.contains("Rhea Ranger"), "{body}");

    // On B, the other way round.
    t.admin_of(t.b).await;
    let (s, body) = t.get(B, "/admin/people").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(
        body.contains("Rhea Ranger") && body.contains("Nell New"),
        "{body}"
    );
    assert!(!body.contains("Cal Clerk"), "{body}");
    assert_eq!(t.get(B, &uri).await.0, StatusCode::OK);
    assert_eq!(t.get(B, &api).await.0, StatusCode::OK);
    assert_eq!(
        t.get(B, &format!("/api/v1/people/{clerk}")).await.0,
        StatusCode::NOT_FOUND
    );
    // Someone with no role anywhere shows on both.
    assert_eq!(
        t.get(A, &format!("/api/v1/people/{newbie}")).await.0,
        StatusCode::OK
    );
    assert_eq!(
        t.get(B, &format!("/api/v1/people/{newbie}")).await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn roles_on_a_site_change_only_that_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    let editor = role(&t, "site_editor", "Site editor").await;
    let both = person(&t, "Bo Both", "bo@example.org", Some((editor, t.a))).await;
    sqlx::query("INSERT INTO principal_role (principal_id, role_id, site_id) VALUES ($1, $2, $3)")
        .bind(both)
        .bind(editor)
        .bind(t.b)
        .execute(&t.db)
        .await
        .unwrap();
    // Taking every role away on A leaves B's.
    let (s, body) = t
        .send(
            "PUT",
            A,
            &format!("/api/v1/people/{both}/roles"),
            Some(json!({"roles": []})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let held: Vec<Uuid> =
        sqlx::query_scalar("SELECT site_id FROM principal_role WHERE principal_id = $1")
            .bind(both)
            .fetch_all(&t.db)
            .await
            .unwrap();
    assert_eq!(held, vec![t.b]);
    // Now they hold a role on B only: not found on A.
    assert_eq!(
        t.get(A, &format!("/api/v1/people/{both}")).await.0,
        StatusCode::NOT_FOUND
    );
    // B's roles are listed on B only.
    let (_, body) = t.get(B, &format!("/api/v1/people/{both}")).await;
    assert!(body.contains("Site editor"), "{body}");
}

#[tokio::test]
async fn role_counts_are_per_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    let ranger = role(&t, "ranger", "Ranger").await;
    for i in 0..3 {
        person(
            &t,
            &format!("Ranger {i}"),
            &format!("r{i}@parks.example"),
            Some((ranger, t.b)),
        )
        .await;
    }
    person(&t, "Clerk", "clerk@portalder.example", Some((ranger, t.a))).await;
    let count = |body: &str| -> i64 {
        let v: Value = serde_json::from_str(body).unwrap();
        v["roles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["slug"] == "ranger")
            .unwrap()["people"]
            .as_i64()
            .unwrap()
    };
    let (_, a) = t.get(A, "/api/v1/people/roles").await;
    let (_, b) = t.get(B, "/api/v1/people/roles").await;
    assert_eq!((count(&a), count(&b)), (1, 3));
    let (_, page) = t.get(A, "/admin/people/roles").await;
    assert!(page.contains("1 person"), "{page}");
    let (_, page) = t.get(B, "/admin/people/roles").await;
    assert!(page.contains("3 people"), "{page}");
    // The role's page lists this site's members; "See all" filters this site's list.
    let (_, page) = t.get(A, &format!("/admin/people?role={ranger}")).await;
    assert!(
        page.contains("Clerk") && !page.contains("Ranger 0"),
        "{page}"
    );
}

#[tokio::test]
async fn shared_changes_need_an_install_administrator() {
    let t = two().await;
    install_admin(&t, false).await;
    let editor = role(&t, "editor_x", "Editor X").await;
    let clerk = person(
        &t,
        "Cal Clerk",
        "cal@portalder.example",
        Some((editor, t.a)),
    )
    .await;

    // Role definitions: refused through the API and the screens.
    let (s, body) = t
        .send(
            "PATCH",
            A,
            &format!("/api/v1/people/roles/{editor}"),
            Some(json!({"name": "Changed"})),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("install_admin_only"), "{body}");
    let (s, _) = t
        .send(
            "POST",
            A,
            "/api/v1/people/roles",
            Some(json!({"name": "New one"})),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = t
        .send("DELETE", A, &format!("/api/v1/people/roles/{editor}"), None)
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, body) = form(
        &t,
        A,
        &format!("/admin/people/roles/{editor}"),
        "name=Changed",
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{body}");
    let (s, _) = form(&t, A, "/admin/people/roles/new", "name=Another").await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let name: String = sqlx::query_scalar("SELECT name FROM role WHERE id = $1")
        .bind(editor)
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(name, "Editor X");

    // The account: refused; their roles here: allowed.
    let api = format!("/api/v1/people/{clerk}");
    let (s, _) = t
        .send("PATCH", A, &api, Some(json!({"status": "suspended"})))
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = form(
        &t,
        A,
        &format!("/admin/people/{clerk}/status"),
        "status=suspended",
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = form(&t, A, &format!("/admin/people/{clerk}/remove"), "").await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = t
        .send("POST", A, &format!("{api}/sign-out-everywhere"), None)
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(
        name_and_status(&t, clerk).await,
        ("Cal Clerk".into(), "active".into())
    );
    let (s, body) = t
        .send(
            "PUT",
            A,
            &format!("{api}/roles"),
            Some(json!({"roles": [{"role_id": ADMIN_ROLE_ID}]})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    // The person page saves roles with the name and email unchanged.
    let (s, body) = form(
        &t,
        A,
        &format!("/admin/people/{clerk}"),
        &format!("name=Cal+Clerk&email=cal%40portalder.example&role={editor}"),
    )
    .await;
    assert_eq!(s, StatusCode::SEE_OTHER, "{body}");

    // An install administrator may.
    install_admin(&t, true).await;
    let (s, _) = t
        .send(
            "PATCH",
            A,
            &format!("/api/v1/people/roles/{editor}"),
            Some(json!({"name": "Changed"})),
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = t
        .send("PATCH", A, &api, Some(json!({"status": "suspended"})))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn one_site_changes_role_definitions_as_before() {
    let db = crate::db::test_database().await;
    crate::content::seed::ensure_site(&db).await.unwrap();
    let cookie = crate::auth::dev::loadtest_cookie(&db, crate::sites::tests::ORIGIN)
        .await
        .unwrap();
    sqlx::query("UPDATE person SET install_admin = false WHERE id = $1")
        .bind(LOADTEST_ADMIN_ID)
        .execute(&db)
        .await
        .unwrap();
    let router = crate::routes::router(crate::sites::tests::state(db.clone()));
    let req = Request::post("/api/v1/people/roles")
        .header(header::HOST, "anything.example")
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"name": "Fine"}).to_string()))
        .unwrap();
    assert_eq!(
        router.oneshot(req).await.unwrap().status(),
        StatusCode::CREATED
    );
}

#[tokio::test]
async fn the_audit_log_is_per_site() {
    let t = two().await;
    install_admin(&t, false).await;
    t.admin_of(t.b).await;
    for (action, site) in [
        ("content.publish", Some(t.a)),
        ("content.unpublish", Some(t.b)),
        ("auth.sign_in", None),
    ] {
        sqlx::query(
            "INSERT INTO audit_event (id, actor_id, action, target_type, target_id, site_id)
             VALUES ($1, $2, $3, 'marker', $4, $5)",
        )
        .bind(Uuid::now_v7())
        .bind(LOADTEST_ADMIN_ID)
        .bind(action)
        .bind(format!("marker-{action}"))
        .bind(site)
        .execute(&t.db)
        .await
        .unwrap();
    }
    let has = |body: &str, a: &str| body.contains(&format!("marker-{a}"));
    let (s, body) = t.get(A, "/api/v1/people/audit").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(has(&body, "content.publish"), "{body}");
    assert!(
        !has(&body, "content.unpublish") && !has(&body, "auth.sign_in"),
        "{body}"
    );
    let (_, body) = t.get(B, "/api/v1/people/audit").await;
    assert!(
        has(&body, "content.unpublish") && !has(&body, "content.publish"),
        "{body}"
    );
    // Filtered by who: the same.
    let (_, body) = t
        .get(A, &format!("/api/v1/people/audit?who={LOADTEST_ADMIN_ID}"))
        .await;
    assert!(
        has(&body, "content.publish") && !has(&body, "content.unpublish"),
        "{body}"
    );
    let (_, csv) = t.get(A, "/admin/people/audit-log/export").await;
    assert!(csv.contains("marker-content.publish"), "{csv}");
    assert!(!csv.contains("marker-content.unpublish"), "{csv}");
    // An install administrator also sees the install's own rows.
    install_admin(&t, true).await;
    let (_, body) = t.get(A, "/api/v1/people/audit").await;
    assert!(
        has(&body, "auth.sign_in") && !has(&body, "content.unpublish"),
        "{body}"
    );
}
