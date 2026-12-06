//! H05 end to end: the switcher, switching while signed in, and adding sites and addresses.
use super::tests::{ORIGIN, Two, state, two};
use crate::content::seed;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

struct Res {
    status: StatusCode,
    location: String,
    cookie: String,
    body: String,
}

async fn send(
    router: &axum::Router,
    method: &str,
    host: &str,
    uri: &str,
    cookie: &str,
    form: Option<&str>,
) -> Res {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, host);
    if !cookie.is_empty() {
        req = req.header(header::COOKIE, cookie);
    }
    if form.is_some() {
        req = req.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    }
    let res = router
        .clone()
        .oneshot(
            req.body(form.map(|f| Body::from(f.to_owned())).unwrap_or_default())
                .unwrap(),
        )
        .await
        .unwrap();
    let h = res.headers().clone();
    let get = |k: header::HeaderName| {
        h.get(k)
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default()
    };
    let location = get(header::LOCATION);
    let cookie = get(header::SET_COOKIE)
        .split(';')
        .next()
        .unwrap_or("")
        .to_owned();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 24)
        .await
        .unwrap();
    Res {
        status,
        location,
        cookie,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

async fn install_admin(t: &Two) {
    sqlx::query("UPDATE person SET install_admin = true WHERE id = $1")
        .bind(crate::auth::dev::LOADTEST_ADMIN_ID)
        .execute(&t.db)
        .await
        .unwrap();
}

#[tokio::test]
async fn one_site_has_no_switcher() {
    let db = crate::db::test_database().await;
    seed::ensure_site(&db).await.unwrap();
    let cookie = crate::auth::dev::loadtest_cookie(&db, ORIGIN)
        .await
        .unwrap();
    let router = crate::routes::router(state(db));
    let r = send(&router, "GET", "portalder.gov", "/admin", &cookie, None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("<a class=\"band-name\" href=\"/admin\">"));
    assert!(!r.body.contains("Switch site"));
}

#[tokio::test]
async fn the_switcher_lists_the_sites_you_can_reach() {
    let t = two().await;
    // An administrator of A only: one site, so no switcher.
    let r = send(&t.router, "GET", "portalder.gov", "/admin", &t.cookie, None).await;
    assert!(!r.body.contains("Switch site"));
    t.admin_of(t.b).await;
    let r = send(&t.router, "GET", "portalder.gov", "/admin", &t.cookie, None).await;
    assert!(r.body.contains("Switch site"), "{}", r.body);
    assert!(r.body.contains("parks.portalder.gov"));
    assert!(r.body.contains("aria-current=\"true\""));
    assert!(
        !r.body.contains("Add a site"),
        "only install administrators add sites"
    );
    install_admin(&t).await;
    let r = send(&t.router, "GET", "portalder.gov", "/admin", &t.cookie, None).await;
    assert!(r.body.contains("Add a site"));
}

#[tokio::test]
async fn switching_keeps_you_signed_in() {
    let t = two().await;
    // Not yet on B: the switch to it is refused like a site that isn't there.
    let form = format!("site={}", t.b);
    let r = send(
        &t.router,
        "POST",
        "portalder.gov",
        "/admin/sites/switch",
        &t.cookie,
        Some(&form),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    t.admin_of(t.b).await;
    let r = send(
        &t.router,
        "POST",
        "portalder.gov",
        "/admin/sites/switch",
        &t.cookie,
        Some(&form),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let prefix = "https://parks.portalder.gov/admin/sites/arrive?code=";
    assert!(r.location.starts_with(prefix), "{}", r.location);
    let arrive = &r.location["https://parks.portalder.gov".len()..];
    // The code only works on the site it was made for.
    let wrong = send(&t.router, "GET", "portalder.gov", arrive, "", None).await;
    assert_eq!(wrong.location, "/sign-in");
    // That attempt used it up? No: it was refused before being spent on the wrong site.
    let r = send(&t.router, "GET", "parks.portalder.gov", arrive, "", None).await;
    // The hand-over page: where you are going, then on to the admin home by itself.
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Switching to Parks"), "{}", r.body);
    assert!(
        r.body
            .contains("http-equiv=\"refresh\" content=\"0; url=/admin\"")
    );
    assert!(!r.cookie.is_empty());
    let home = send(
        &t.router,
        "GET",
        "parks.portalder.gov",
        "/admin",
        &r.cookie,
        None,
    )
    .await;
    assert_eq!(home.status, StatusCode::OK);
    assert!(home.body.contains("Parks"));
    // Single use.
    let again = send(&t.router, "GET", "parks.portalder.gov", arrive, "", None).await;
    assert_eq!(again.location, "/sign-in");
}

#[tokio::test]
async fn install_admins_add_sites_and_addresses() {
    let t = two().await;
    // Two sites now: a site administrator who isn't the install's can't add one.
    let r = send(
        &t.router,
        "GET",
        "portalder.gov",
        "/admin/sites/new",
        &t.cookie,
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let (s, _) = t
        .send(
            "POST",
            "portalder.gov",
            "/api/v1/sites",
            Some(json!({"name": "Library", "address": "library.portalder.gov"})),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    install_admin(&t).await;
    // The page, with errors beside the fields, then a save.
    let r = send(
        &t.router,
        "POST",
        "portalder.gov",
        "/admin/sites",
        &t.cookie,
        Some("name=&address=parks.portalder.gov&time_zone=UTC"),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("name, as visitors know it"), "{}", r.body);
    let r = send(
        &t.router,
        "POST",
        "portalder.gov",
        "/admin/sites",
        &t.cookie,
        Some("name=Library&address=parks.portalder.gov&time_zone=UTC"),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("already answers"));
    let r = send(
        &t.router,
        "POST",
        "portalder.gov",
        "/admin/sites",
        &t.cookie,
        Some("name=Library&address=library.portalder.gov&time_zone=UTC"),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let id = r
        .location
        .trim_start_matches("/admin/sites/")
        .split('?')
        .next()
        .unwrap()
        .to_owned();
    let page = send(
        &t.router,
        "GET",
        "portalder.gov",
        &r.location,
        &t.cookie,
        None,
    )
    .await;
    assert!(page.body.contains("library.portalder.gov"));
    // Its maker administers it.
    let (s, body) = t.get("library.portalder.gov", "/api/v1/settings").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    // Addresses through the API: add one, refuse a taken one, remove it, keep the primary.
    let (s, _) = t
        .send(
            "POST",
            "portalder.gov",
            &format!("/api/v1/sites/{id}/domains"),
            Some(json!({"host": "WWW.Library.PortAlder.gov"})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED);
    let (s, _) = t
        .send(
            "POST",
            "portalder.gov",
            &format!("/api/v1/sites/{id}/domains"),
            Some(json!({"host": "portalder.gov"})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let site: Uuid = id.parse().unwrap();
    assert_eq!(
        super::resolve(&t.db, Some("www.library.portalder.gov"))
            .await
            .unwrap(),
        super::Resolved::Site(site)
    );
    let (s, body) = t.get("portalder.gov", &format!("/api/v1/sites/{id}")).await;
    assert_eq!(s, StatusCode::OK);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["domains"].as_array().unwrap().len(), 2);
    let (s, _) = t
        .send(
            "DELETE",
            "portalder.gov",
            &format!("/api/v1/sites/{id}/domains/library.portalder.gov"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "the site's own address stays");
    let (s, _) = t
        .send(
            "DELETE",
            "portalder.gov",
            &format!("/api/v1/sites/{id}/domains/www.library.portalder.gov"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    // The list marks the current site.
    let (_, body) = t.get("portalder.gov", "/api/v1/sites").await;
    let v: Value = serde_json::from_str(&body).unwrap();
    let names: Vec<&str> = v["sites"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Port Alder", "Parks", "Library"]);
    assert_eq!(v["sites"][0]["current"], true);
}

#[tokio::test]
async fn a_site_you_cannot_reach_is_not_there() {
    let t = two().await;
    let (s, _) = t
        .get("portalder.gov", &format!("/api/v1/sites/{}", t.b))
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, body) = t.get("portalder.gov", "/api/v1/sites").await;
    assert!(!body.contains("Parks"));
}

#[tokio::test]
async fn an_agent_token_carries_its_site() {
    let t = two().await;
    // An install-wide agent (no site of its own), reader on both sites.
    let agent = Uuid::now_v7();
    for sql in [
        "INSERT INTO principal (id, kind) VALUES ($1, 'agent')",
        "INSERT INTO agent (id, name, site_id) VALUES ($1, 'Install bot', $2)",
        "UPDATE agent SET site_id = NULL WHERE id = $1",
    ] {
        sqlx::query(sql)
            .bind(agent)
            .bind(t.a)
            .execute(&t.db)
            .await
            .unwrap();
    }
    for site in [t.a, t.b] {
        sqlx::query(
            "INSERT INTO principal_role (principal_id, role_id, site_id) VALUES ($1, $2, $3)",
        )
        .bind(agent)
        .bind(crate::auth::people::ADMIN_ROLE_ID)
        .bind(site)
        .execute(&t.db)
        .await
        .unwrap();
    }
    // Made on Port Alder: claims Port Alder.
    let (_, token, _) = super::scope(
        t.a,
        crate::agents::tokens::mint(
            &t.db,
            agent,
            None,
            chrono::Duration::hours(1),
            "api",
            None,
            None,
        ),
    )
    .await
    .unwrap();
    let claim: Option<Uuid> =
        sqlx::query_scalar("SELECT site_id FROM agent_token WHERE agent_id = $1")
            .bind(agent)
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert_eq!(claim, Some(t.a));
    let call = |host: &'static str| {
        let router = t.router.clone();
        let token = token.clone();
        async move {
            router
                .oneshot(
                    Request::get("/api/v1/sites")
                        .header(header::HOST, host)
                        .header(header::AUTHORIZATION, format!("Bearer {token}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
                .status()
        }
    };
    assert_eq!(call("portalder.gov").await, StatusCode::OK);
    // The agent may act on Parks, but this token is Port Alder's.
    assert_eq!(call("parks.portalder.gov").await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn settings_lists_sites_for_install_admins_only() {
    let db = crate::db::test_database().await;
    seed::ensure_site(&db).await.unwrap();
    let cookie = crate::auth::dev::loadtest_cookie(&db, ORIGIN)
        .await
        .unwrap();
    let router = crate::routes::router(state(db.clone()));
    // A site administrator who doesn't run the install: no Sites, and the pages are closed.
    let r = send(
        &router,
        "GET",
        "portalder.gov",
        "/admin/settings",
        &cookie,
        None,
    )
    .await;
    assert!(!r.body.contains("href=\"/admin/sites\""));
    let r = send(
        &router,
        "GET",
        "portalder.gov",
        "/admin/sites",
        &cookie,
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    crate::auth::dev::make_loadtest_install_admin(&db)
        .await
        .unwrap();
    // The install's administrator: Settings › Sites, even with one site, and a line saying so.
    let r = send(
        &router,
        "GET",
        "portalder.gov",
        "/admin/settings",
        &cookie,
        None,
    )
    .await;
    assert!(r.body.contains("href=\"/admin/sites\""));
    let r = send(
        &router,
        "GET",
        "portalder.gov",
        "/admin/sites",
        &cookie,
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("This install runs one site"));
    assert!(r.body.contains("aria-current=\"page\">Sites</a>"));
    // Still no switcher with one site.
    assert!(!r.body.contains("Switch site"));
}

#[tokio::test]
async fn removing_a_site_deletes_it_and_only_it() {
    let t = two().await;
    install_admin(&t).await;
    t.admin_of(t.b).await;
    // Something on each site.
    for host in ["portalder.gov", "parks.portalder.gov"] {
        let (s, body) = t
            .send(
                "POST",
                host,
                "/api/v1/content",
                Some(json!({"type": "page", "path": "/hours", "values": {"title": "Hours"}, "sections": []})),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
    }
    for (site, sha) in [(t.a, "a".repeat(64)), (t.b, "b".repeat(64))] {
        sqlx::query(
            "INSERT INTO media (id, site_id, kind, filename, mime, ext, size, sha256, width, height, alt_text, uploaded_by)
             VALUES ($1, $2, 'image', 'dock.jpg', 'image/jpeg', 'jpg', 10, $3, 10, 10, 'The dock', $4)",
        )
        .bind(Uuid::now_v7())
        .bind(site)
        .bind(sha)
        .bind(crate::auth::dev::LOADTEST_ADMIN_ID)
        .execute(&t.db)
        .await
        .unwrap();
    }
    // v1.1 ops rows on each site: search term counts (R06), config sync state (T09), backups
    // and staging targets (T10).
    for site in [t.a, t.b] {
        for sql in [
            "INSERT INTO search_term_day (site_id, day, term, searches) VALUES ($1, current_date, 'hours', 3)",
            "INSERT INTO config_sync_base (site_id, path, value) VALUES ($1, 'settings/site', '{}')",
            "INSERT INTO backup (id, site_id, status) VALUES (gen_random_uuid(), $1, 'failed')",
            "INSERT INTO environment (site_id, name, url) VALUES ($1, 'staging', 'https://staging.example.org')",
        ] {
            sqlx::query(sql).bind(site).execute(&t.db).await.unwrap();
        }
    }
    let b = t.b.to_string();
    // Refused: the wrong name, the site you are on.
    let (s, _) = t
        .send(
            "DELETE",
            "portalder.gov",
            &format!("/api/v1/sites/{b}?confirm=Park"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let r = send(
        &t.router,
        "POST",
        "parks.portalder.gov",
        &format!("/admin/sites/{b}/remove"),
        &t.cookie,
        Some("confirm=Parks"),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("the site you are on"));
    // The page asks for the name first.
    let r = send(
        &t.router,
        "GET",
        "portalder.gov",
        &format!("/admin/sites/{b}/remove"),
        &t.cookie,
        None,
    )
    .await;
    assert!(r.body.contains("name to confirm"), "{}", r.body);
    let r = send(
        &t.router,
        "POST",
        "portalder.gov",
        &format!("/admin/sites/{b}/remove"),
        &t.cookie,
        Some("confirm=Parks"),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    // At once it answers nowhere.
    assert_eq!(
        super::resolve(&t.db, Some("parks.portalder.gov"))
            .await
            .unwrap(),
        super::Resolved::Unknown
    );
    // The job deletes it; Port Alder keeps everything.
    crate::jobs::drain(
        &t.db,
        &super::manage::handlers(crate::jobs::Handlers::new()),
    )
    .await
    .unwrap();
    let failed: Vec<Option<String>> = sqlx::query_scalar("SELECT last_error FROM job")
        .fetch_all(&t.db)
        .await
        .unwrap();
    assert!(failed.is_empty(), "{failed:?}");
    let left: (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM site WHERE id = $1),
                (SELECT count(*) FROM content_item WHERE site_id = $1),
                (SELECT count(*) FROM content_item WHERE site_id = $2),
                (SELECT count(*) FROM media WHERE site_id = $1),
                (SELECT count(*) FROM media WHERE site_id = $2)",
    )
    .bind(t.b)
    .bind(t.a)
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(left, (0, 0, 1, 0, 1));
    for table in [
        "search_term_day",
        "config_sync_base",
        "backup",
        "environment",
    ] {
        let (gone, kept): (i64, i64) = sqlx::query_as(&format!(
            "SELECT (SELECT count(*) FROM {table} WHERE site_id = $1),
                    (SELECT count(*) FROM {table} WHERE site_id = $2)"
        ))
        .bind(t.b)
        .bind(t.a)
        .fetch_one(&t.db)
        .await
        .unwrap();
        assert_eq!((gone, kept), (0, 1), "{table}");
    }
    // The last site stays.
    let a = t.a.to_string();
    let (s, _) = t
        .send(
            "DELETE",
            "parks.portalder.gov",
            &format!("/api/v1/sites/{a}?confirm=Port%20Alder"),
            None,
        )
        .await;
    assert!(
        s == StatusCode::CONFLICT || s == StatusCode::NOT_FOUND,
        "{s}"
    );
}
