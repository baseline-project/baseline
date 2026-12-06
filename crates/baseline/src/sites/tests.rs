use super::*;

#[test]
fn hosts_are_normalised() {
    let mut h = HeaderMap::new();
    h.insert(header::HOST, "Parks.PortAlder.gov.:443".parse().unwrap());
    assert_eq!(host_of(&h).as_deref(), Some("parks.portalder.gov:443"));
    h.insert(header::HOST, "Localhost:18605".parse().unwrap());
    assert_eq!(host_of(&h).as_deref(), Some("localhost:18605"));
    h.insert(header::HOST, "portalder.gov".parse().unwrap());
    assert_eq!(host_of(&h).as_deref(), Some("portalder.gov"));
    assert_eq!(host_of(&HeaderMap::new()), None);
}

#[tokio::test]
async fn scope_sets_the_current_site() {
    assert_eq!(current(), None);
    assert!(!scoped());
    let s = Uuid::now_v7();
    scope(s, async {
        assert_eq!(current(), Some(s));
        assert!(scoped());
    })
    .await;
    scope_none(async {
        assert_eq!(current(), None);
        assert!(scoped());
    })
    .await;
}

// ---- Against a real database: the site comes from the Host ----------------------------------

use crate::content::seed;
use axum::body::Body;
use axum::http::Request;
use tower::ServiceExt;

pub(crate) const ORIGIN: &str = "http://localhost";

pub(crate) struct Two {
    pub router: axum::Router,
    pub db: sqlx::PgPool,
    pub cookie: String,
    /// Port Alder (portalder.gov), the first site.
    pub a: Uuid,
    /// Parks (parks.portalder.gov), made from it.
    pub b: Uuid,
}

pub(crate) fn state(db: sqlx::PgPool) -> AppState {
    AppState {
        db,
        config: std::sync::Arc::new(crate::Config {
            bind: "127.0.0.1:0".into(),
            database_url: String::new(),
            origin: ORIGIN.into(),
            // Tests install the sample extensions from files.
            allow_unsigned_extensions: true,
        }),
        auth: crate::auth::AuthState::for_tests(ORIGIN),
    }
}

/// One install, two sites. The load-test administrator is an administrator of the first only.
pub(crate) async fn two() -> Two {
    let db = crate::db::test_database().await;
    let a = seed::ensure_site(&db).await.unwrap();
    let cookie = crate::auth::dev::loadtest_cookie(&db, ORIGIN)
        .await
        .unwrap();
    let b = create(&db, "Parks", "https://parks.portalder.gov", "UTC", a)
        .await
        .unwrap();
    Two {
        router: crate::routes::router(state(db.clone())),
        db,
        cookie,
        a,
        b,
    }
}

impl Two {
    pub async fn send(
        &self,
        method: &str,
        host: &str,
        uri: &str,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, String) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, host)
            .header(header::COOKIE, &self.cookie);
        if body.is_some() {
            req = req.header(header::CONTENT_TYPE, "application/json");
        }
        let body = body.map(|b| Body::from(b.to_string())).unwrap_or_default();
        let res = self
            .router
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 24)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    pub async fn get(&self, host: &str, uri: &str) -> (StatusCode, String) {
        self.send("GET", host, uri, None).await
    }

    /// An HTML form post (no `Origin`, as a script sends it).
    pub async fn send_form(&self, host: &str, uri: &str, form: &str) -> (StatusCode, String) {
        let req = Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::HOST, host)
            .header(header::COOKIE, &self.cookie)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(form.to_owned()))
            .unwrap();
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 24)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Makes the load-test administrator an administrator of `site` too.
    pub async fn admin_of(&self, site: Uuid) {
        sqlx::query(
            "INSERT INTO principal_role (principal_id, role_id, site_id) VALUES ($1, $2, $3)
             ON CONFLICT DO NOTHING",
        )
        .bind(crate::auth::dev::LOADTEST_ADMIN_ID)
        .bind(crate::auth::people::ADMIN_ROLE_ID)
        .bind(site)
        .execute(&self.db)
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn one_site_answers_on_any_host() {
    let db = crate::db::test_database().await;
    let a = seed::ensure_site(&db).await.unwrap();
    assert_eq!(
        resolve(&db, Some("anything.example:8090")).await.unwrap(),
        Resolved::Site(a)
    );
    assert_eq!(resolve(&db, None).await.unwrap(), Resolved::Site(a));
    let cookie = crate::auth::dev::loadtest_cookie(&db, ORIGIN)
        .await
        .unwrap();
    let res = crate::routes::router(state(db))
        .oneshot(
            Request::get("/api/v1/settings")
                .header(header::HOST, "10.0.0.5:8090")
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn before_install_nothing_resolves() {
    let db = crate::db::test_database().await;
    assert_eq!(
        resolve(&db, Some("portalder.gov")).await.unwrap(),
        Resolved::NotInstalled
    );
    assert!(matches!(
        id(&db).await,
        Err(IdError::NoSite(NoSite::NotInstalled))
    ));
}

#[tokio::test]
async fn the_host_picks_the_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    assert_eq!(
        resolve(&t.db, Some("parks.portalder.gov")).await.unwrap(),
        Resolved::Site(t.b)
    );
    // The port does not matter when the domain has none.
    assert_eq!(
        resolve(&t.db, Some("parks.portalder.gov:8443"))
            .await
            .unwrap(),
        Resolved::Site(t.b)
    );
    assert_eq!(
        resolve(&t.db, Some("portalder.gov")).await.unwrap(),
        Resolved::Site(t.a)
    );
    assert_eq!(
        resolve(&t.db, Some("elsewhere.example")).await.unwrap(),
        Resolved::Unknown
    );
    let (s, body) = t.get("parks.portalder.gov", "/api/v1/settings").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("\"name\":\"Parks\""), "{body}");
    let (s, body) = t.get("portalder.gov", "/api/v1/settings").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("\"name\":\"Port Alder\""), "{body}");
}

#[tokio::test]
async fn an_unknown_host_has_no_site() {
    let t = two().await;
    let (s, _) = t.get("elsewhere.example", "/").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // Background work outside any site refuses rather than guess.
    assert!(matches!(
        id(&t.db).await,
        Err(IdError::NoSite(NoSite::Unscoped))
    ));
}

#[tokio::test]
async fn roles_are_held_per_site() {
    let t = two().await;
    let (s, _) = t.get("portalder.gov", "/api/v1/settings").await;
    assert_eq!(s, StatusCode::OK);
    // An administrator of Port Alder is nobody on Parks.
    let (s, _) = t.get("parks.portalder.gov", "/api/v1/settings").await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // A role row with no site cannot be written once a site exists.
    let r = sqlx::query("INSERT INTO principal_role (principal_id, role_id) VALUES ($1, $2)")
        .bind(crate::auth::dev::LOADTEST_ADMIN_ID)
        .bind(crate::auth::people::ADMIN_ROLE_ID)
        .execute(&t.db)
        .await;
    assert!(r.is_err());
}

#[tokio::test]
async fn settings_are_per_site() {
    use crate::admin::settings::store::{self, Mcp, SignIn};
    let t = two().await;
    scope(t.a, async {
        let off = Mcp {
            enabled: false,
            ..Mcp::default()
        };
        store::put(&t.db, &off, Uuid::nil()).await.unwrap();
        store::put(
            &t.db,
            &SignIn {
                require_second_step: true,
            },
            Uuid::nil(),
        )
        .await
        .unwrap();
    })
    .await;
    let (a_mcp, a_sign) = scope(t.a, async {
        (
            store::get::<Mcp>(&t.db).await,
            store::get::<SignIn>(&t.db).await,
        )
    })
    .await;
    let (b_mcp, b_sign) = scope(t.b, async {
        (
            store::get::<Mcp>(&t.db).await,
            store::get::<SignIn>(&t.db).await,
        )
    })
    .await;
    assert!(!a_mcp.enabled);
    assert!(b_mcp.enabled, "Parks keeps its own MCP settings");
    // Sign-in rules are the install's.
    assert!(a_sign.require_second_step && b_sign.require_second_step);
}

#[tokio::test]
async fn a_new_site_gets_its_own_structure() {
    let t = two().await;
    let counts: Vec<(Uuid, i64, i64)> = sqlx::query_as(
        "SELECT s.id,
                (SELECT count(*) FROM content_type WHERE site_id = s.id),
                (SELECT count(*) FROM workflow WHERE site_id = s.id AND built_in)
           FROM site s ORDER BY s.created_at",
    )
    .fetch_all(&t.db)
    .await
    .unwrap();
    assert_eq!(counts.len(), 2);
    assert!(counts[0].1 > 0);
    assert_eq!(counts[0].1, counts[1].1, "the same content types");
    assert_eq!(
        (counts[0].2, counts[1].2),
        (1, 1),
        "a Standard workflow each"
    );
    // Each site's types use their own site's workflow.
    let crossed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM content_type ct JOIN workflow w ON w.id = ct.workflow_id
          WHERE w.site_id <> ct.site_id",
    )
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(crossed, 0);
    // A host another site uses is refused.
    assert!(matches!(
        create(&t.db, "Again", "https://parks.portalder.gov", "UTC", t.a).await,
        Err(CreateError::HostTaken(_))
    ));
}

#[tokio::test]
async fn jobs_run_for_their_site() {
    let t = two().await;
    let job = scope(t.b, async {
        crate::jobs::Job::new("x", serde_json::json!({}))
    })
    .await;
    assert_eq!(job.site, Some(t.b));
    let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
    let s2 = seen.clone();
    let handlers = crate::jobs::Handlers::new().on("sites.test", move |_, _| {
        let s2 = s2.clone();
        Box::pin(async move {
            *s2.lock().unwrap() = current();
            Ok(())
        })
    });
    scope(t.b, async {
        crate::jobs::enqueue(
            &t.db,
            crate::jobs::Job::new("sites.test", serde_json::json!({})),
        )
        .await
        .unwrap();
    })
    .await;
    crate::jobs::drain(&t.db, &handlers).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), Some(t.b));
}
