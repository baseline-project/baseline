//! Site isolation (`crate::sites`): a site's content, redirects, suggestions and saved views are
//! its own. From another site's host they look exactly like missing rows (404), lists and
//! counts leave them out, and nothing there changes them.

use crate::sites::tests::{Two, two};
use axum::http::StatusCode;
use serde_json::{Value, json};

const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";

fn v(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

/// A published page on `host`, returns its JSON.
async fn published(t: &Two, host: &str, title: &str, path: &str) -> Value {
    let (s, body) = t
        .send(
            "POST",
            host,
            "/api/v1/content",
            Some(json!({"type": "page", "values": {"title": title}, "path": path,
                        "sections": [{"type": "text", "values": {"body": "<p>Trails open at dawn.</p>"}}]})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let item = v(&body);
    let id = item["id"].as_str().unwrap().to_owned();
    let (s, body) = t
        .send(
            "POST",
            host,
            &format!("/api/v1/content/{id}/transitions"),
            Some(json!({"action": "publish"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    v(&body)
}

#[tokio::test]
async fn another_sites_item_is_missing_through_the_api() {
    let t = two().await;
    t.admin_of(t.b).await;
    let item = published(&t, B, "Trail closures", "/trails").await;
    let id = item["id"].as_str().unwrap();
    let rev = item["latest_revision"].clone();
    let section = rev["sections"][0]["id"].clone();

    // Reads by id.
    for uri in [
        format!("/api/v1/content/{id}"),
        format!("/api/v1/content/{id}/revisions"),
        format!("/api/v1/content/{id}/revisions/1"),
        format!("/api/v1/content/{id}/compare?from=1&to=1"),
    ] {
        let (s, body) = t.get(A, &uri).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{uri}: {body}");
    }
    // Writes by id.
    let writes = [
        (
            "PUT",
            format!("/api/v1/content/{id}/draft"),
            Some(json!({"values": {"title": "Hijacked"}, "sections": []})),
        ),
        (
            "POST",
            format!("/api/v1/content/{id}/transitions"),
            Some(json!({"action": "unpublish"})),
        ),
        (
            "PUT",
            format!("/api/v1/content/{id}/path"),
            Some(json!({"path": "/elsewhere"})),
        ),
        (
            "PATCH",
            format!("/api/v1/content/{id}/settings"),
            Some(json!({"search_title": "Hijacked"})),
        ),
        (
            "POST",
            format!("/api/v1/content/{id}/revisions/1/restore"),
            None,
        ),
        ("POST", format!("/api/v1/content/{id}/trash"), None),
        ("POST", format!("/api/v1/content/{id}/untrash"), None),
        ("DELETE", format!("/api/v1/content/{id}"), None),
        (
            "POST",
            format!("/api/v1/content/{id}/suggestions"),
            Some(json!({"section_id": section, "values": {"body": "<p>x</p>"}})),
        ),
    ];
    for (m, uri, body) in writes {
        let (s, text) = t.send(m, A, &uri, body).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{m} {uri}: {text}");
    }
    // A move of B's page from A changes nothing either.
    let (s, body) = t
        .send(
            "POST",
            A,
            "/api/v1/content/move",
            Some(json!({"ids": [id], "parent": "/moved"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_ne!(v(&body)["items"][0]["error"], "");

    // Unchanged on B.
    let (s, body) = t.get(B, &format!("/api/v1/content/{id}")).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let after = v(&body);
    assert_eq!(after["title"], "Trail closures");
    assert_eq!(after["status"], "published");
    assert_eq!(after["path"], "/trails");
    assert_eq!(after["latest_revision"]["number"], 1);
    assert_eq!(after["search_title"], "");
    assert!(after["trashed_at"].is_null());
    assert_eq!(after["pending_suggestions"], 0);

    // Lists and counts on A leave it out; B's have it.
    let (_, body) = t.get(A, "/api/v1/content").await;
    assert!(!body.contains(id), "{body}");
    let (_, body) = t.get(B, "/api/v1/content").await;
    assert!(body.contains(id), "{body}");
    let (_, body) = t.get(A, "/api/v1/content/counts").await;
    assert_eq!(v(&body)["published"], 0, "{body}");
    let (_, body) = t.get(B, "/api/v1/content/counts").await;
    assert_eq!(v(&body)["published"], 1, "{body}");

    // And the other way round: A's page is missing on B.
    let a_item = published(&t, A, "Council minutes", "/minutes").await;
    let aid = a_item["id"].as_str().unwrap();
    let (s, _) = t.get(B, &format!("/api/v1/content/{aid}")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = t
        .send("DELETE", B, &format!("/api/v1/content/{aid}"), None)
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = t.get(A, &format!("/api/v1/content/{aid}")).await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn trash_of_another_site_is_out_of_reach() {
    let t = two().await;
    t.admin_of(t.b).await;
    let item = published(&t, B, "Old notice", "/old-notice").await;
    let id = item["id"].as_str().unwrap();
    let (s, _) = t
        .send("POST", B, &format!("/api/v1/content/{id}/trash"), None)
        .await;
    assert_eq!(s, StatusCode::OK);
    let (_, body) = t.get(A, "/api/v1/trash").await;
    assert!(!body.contains(id), "{body}");
    let (s, _) = t
        .send("DELETE", A, &format!("/api/v1/content/{id}"), None)
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = t
        .send("POST", A, &format!("/api/v1/content/{id}/untrash"), None)
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, body) = t.get(B, "/api/v1/trash").await;
    assert!(body.contains(id), "{body}");
}

#[tokio::test]
async fn public_pages_answer_only_on_their_own_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    published(&t, B, "Trail closures", "/trails").await;
    let (s, body) = t.get(B, "/trails").await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("Trail closures"));
    let (s, body) = t.get(A, "/trails").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert!(!body.contains("Trail closures"));
    // `?page=2` takes the listing path; still B's only.
    let (s, _) = t.get(A, "/trails?page=2").await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // The same address on both sites: each shows its own.
    published(&t, A, "Port Alder hours", "/hours").await;
    published(&t, B, "Parks hours", "/hours").await;
    let (_, a) = t.get(A, "/hours").await;
    let (_, b) = t.get(B, "/hours").await;
    assert!(
        a.contains("Port Alder hours") && !a.contains("Parks hours"),
        "{a}"
    );
    assert!(
        b.contains("Parks hours") && !b.contains("Port Alder hours"),
        "{b}"
    );
}

#[tokio::test]
async fn redirects_are_per_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    let (s, body) = t
        .send(
            "POST",
            B,
            "/api/v1/redirects",
            Some(json!({"from_path": "/old-trails", "to_path": "/trails", "status_code": 301})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let rid = v(&body)["id"].as_str().unwrap().to_owned();

    // Visitors: only on B.
    let (s, _) = t.get(B, "/old-trails").await;
    assert_eq!(s, StatusCode::MOVED_PERMANENTLY);
    let (s, _) = t.get(A, "/old-trails").await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // The API on A: not listed, not deletable; the same address is free on A.
    let (_, body) = t.get(A, "/api/v1/redirects").await;
    assert!(!body.contains(&rid), "{body}");
    let (s, _) = t
        .send("DELETE", A, &format!("/api/v1/redirects/{rid}"), None)
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, body) = t
        .send(
            "POST",
            A,
            "/api/v1/redirects",
            Some(json!({"from_path": "/old-trails", "to_path": "/elsewhere", "status_code": 302})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let (_, body) = t.get(B, "/api/v1/redirects").await;
    assert!(body.contains(&rid) && body.contains("/trails"), "{body}");
    let hits: i64 = sqlx::query_scalar("SELECT count(*) FROM redirect WHERE id = $1")
        .bind(uuid::Uuid::parse_str(&rid).unwrap())
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(hits, 1);
}

#[tokio::test]
async fn suggestions_are_decided_only_on_their_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    let item = published(&t, B, "Trail closures", "/trails").await;
    let id = item["id"].as_str().unwrap();
    let section = item["latest_revision"]["sections"][0]["id"].clone();
    let (s, body) = t
        .send(
            "POST",
            B,
            &format!("/api/v1/content/{id}/suggestions"),
            Some(
                json!({"section_id": section, "values": {"body": "<p>Trails open at six.</p>"},
                        "note": "new hours"}),
            ),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let sid = v(&body)["id"].as_str().unwrap().to_owned();

    let (_, body) = t.get(A, &format!("/api/v1/content/{id}/suggestions")).await;
    assert!(!body.contains(&sid), "{body}");
    let (s, _) = t
        .send(
            "POST",
            A,
            &format!("/api/v1/suggestions/{sid}/accept"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = t
        .send(
            "POST",
            A,
            &format!("/api/v1/suggestions/{sid}/dismiss"),
            Some(json!({"reason": "no"})),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, body) = t.get(B, &format!("/api/v1/content/{id}/suggestions")).await;
    assert!(body.contains(&sid) && body.contains("pending"), "{body}");
}

#[tokio::test]
async fn saved_views_are_per_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    let (s, body) = t
        .send(
            "POST",
            B,
            "/api/v1/content/views",
            Some(json!({"name": "Parks drafts", "filters": {"status": "draft"}})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let vid = v(&body)["id"].as_str().unwrap().to_owned();

    let (_, body) = t.get(A, "/api/v1/content/views").await;
    assert!(!body.contains(&vid), "{body}");
    let (s, _) = t.get(A, &format!("/api/v1/content/views/{vid}")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = t
        .send(
            "PUT",
            A,
            &format!("/api/v1/content/views/{vid}"),
            Some(json!({"name": "Hijacked"})),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = t
        .send("DELETE", A, &format!("/api/v1/content/views/{vid}"), None)
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, body) = t.get(B, &format!("/api/v1/content/views/{vid}")).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v(&body)["name"], "Parks drafts");
}

#[tokio::test]
async fn section_types_are_the_install_admins_to_change() {
    let t = two().await;
    sqlx::query("UPDATE person SET install_admin = false WHERE id = $1")
        .bind(crate::auth::dev::LOADTEST_ADMIN_ID)
        .execute(&t.db)
        .await
        .unwrap();
    let (s, body) = t.get(A, "/api/v1/section-types/text").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let before = body.clone();
    let mut st = v(&body);
    st["label"] = json!("Changed");
    let (s, body) = t
        .send("PUT", A, "/api/v1/section-types/text", Some(st.clone()))
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("install_admin_only"), "{body}");
    let (_, after) = t.get(A, "/api/v1/section-types/text").await;
    assert_eq!(before, after);
    // An install administrator may.
    sqlx::query("UPDATE person SET install_admin = true WHERE id = $1")
        .bind(crate::auth::dev::LOADTEST_ADMIN_ID)
        .execute(&t.db)
        .await
        .unwrap();
    let (s, body) = t
        .send("PUT", A, "/api/v1/section-types/text", Some(st))
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn a_reference_to_another_sites_item_renders_nothing() {
    let t = two().await;
    t.admin_of(t.b).await;
    let theirs = published(&t, B, "Secret parks page", "/secret").await;
    let ours = published(&t, A, "Council minutes", "/minutes").await;
    let (s, body) = t
        .send(
            "POST",
            A,
            "/api/v1/content-types",
            Some(
                json!({"machine_name": "linker", "label": "Linker", "url_pattern": "/{title}",
                "fields": [
                    {"name": "title", "label": "Title", "kind": "text", "required": true},
                    {"name": "see", "label": "See also", "kind": "reference", "target": "content",
                     "cardinality": 0}
                ]}),
            ),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let (s, body) = t
        .send(
            "POST",
            A,
            "/api/v1/content",
            Some(json!({"type": "linker", "path": "/linker", "sections": [],
                        "values": {"title": "Linker", "see": [ours["id"], theirs["id"]]}})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let id = v(&body)["id"].as_str().unwrap().to_owned();
    let (s, body) = t
        .send(
            "POST",
            A,
            &format!("/api/v1/content/{id}/transitions"),
            Some(json!({"action": "publish"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let (s, html) = t.get(A, "/linker").await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains("Council minutes"), "{html}");
    assert!(!html.contains("Secret parks page"), "{html}");
    assert!(!html.contains("/secret"), "{html}");
}

/// What someone may do is decided on each site by the roles they hold there. A publisher of A
/// who only edits on B trashes, redirects and unpublishes on A, and none of it on B.
#[tokio::test]
async fn a_live_page_follows_the_roles_held_on_its_own_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    let mut ids = Vec::new();
    for host in [A, B] {
        let item = published(&t, host, "Trail closures", "/trails").await;
        let id = item["id"].as_str().unwrap().to_owned();
        let (s, body) = t
            .send(
                "PUT",
                host,
                &format!("/api/v1/content/{id}/draft"),
                Some(json!({"values": {"title": "Trail closures 2027"}, "sections": []})),
            )
            .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        ids.push(id);
    }
    let who = uuid::Uuid::now_v7();
    for sql in [
        "INSERT INTO principal (id, kind) VALUES ($1, 'person')",
        "INSERT INTO person (id, name, email, status) VALUES ($1, 'Rosa', 'rosa@example.org', 'active')",
        "INSERT INTO role (id, slug, name, permissions)
         VALUES ($1, 'desk_lead', 'Desk lead', '{content.view,content.edit,content.publish,structure.change}')",
    ] {
        sqlx::query(sql).bind(who).execute(&t.db).await.unwrap();
    }
    for (slug, site) in [("desk_lead", t.a), ("editor", t.b)] {
        sqlx::query(
            "INSERT INTO principal_role (principal_id, role_id, site_id)
             SELECT $1, id, $3 FROM role WHERE slug = $2",
        )
        .bind(who)
        .bind(slug)
        .bind(site)
        .execute(&t.db)
        .await
        .unwrap();
    }
    let cfg = crate::auth::AuthConfig::new(crate::sites::tests::ORIGIN).unwrap();
    let rosa = Two {
        router: t.router.clone(),
        db: t.db.clone(),
        cookie: crate::auth::dev::mint_session_cookie(&t.db, &cfg, who)
            .await
            .unwrap(),
        a: t.a,
        b: t.b,
    };
    let calls = |id: &str| {
        let item = format!("/api/v1/content/{id}");
        [
            (format!("{item}/trash"), None),
            (format!("{item}/untrash"), None),
            (
                "/api/v1/redirects".to_owned(),
                Some(json!({"from_path": "/old-trails", "to_path": "/trails"})),
            ),
            (
                format!("{item}/transitions"),
                Some(json!({"action": "unpublish"})),
            ),
        ]
    };
    for (uri, body) in calls(&ids[0]) {
        let (s, text) = rosa.send("POST", A, &uri, body).await;
        assert!(s.is_success(), "{uri}: {s} {text}");
    }
    let (s, _) = t.get(A, "/trails").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    for (uri, body) in calls(&ids[1]) {
        if uri.ends_with("untrash") {
            continue; // it never got there
        }
        let (s, text) = rosa.send("POST", B, &uri, body).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{uri}: {text}");
    }
    let (s, _) = t.get(B, "/trails").await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = t.get(B, "/old-trails").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}
