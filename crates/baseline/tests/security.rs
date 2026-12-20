//! Regression tests from the pre-production security pass, through the real router, against a
//! throwaway database per test. Each test names the hole it keeps closed.
// The manage build only: the public edition has none of this (docs/public-edition.md).
#![cfg(feature = "manage")]
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use baseline::{
    AppState, Config,
    auth::{AuthConfig, AuthState, ConsoleMailer, dev},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

const ORIGIN: &str = "http://localhost:8090";
const ADMIN_ROLE: &str = "01938a00-0000-7000-8000-000000000001";

struct App {
    router: Router,
    db: PgPool,
    admin: String,
}

struct Res {
    status: StatusCode,
    body: Value,
}

async fn app() -> App {
    let db = baseline::db::test_database().await;
    baseline::content::seed::ensure_site(&db).await.unwrap();
    let mut cfg = AuthConfig::new(ORIGIN).unwrap();
    cfg.argon2 = argon2::Params::new(8, 1, 1, None).unwrap();
    cfg.secret_key = Some([7u8; 32]);
    let state = AppState {
        db: db.clone(),
        config: Arc::new(Config {
            bind: "127.0.0.1:0".into(),
            database_url: String::new(),
            origin: ORIGIN.into(),
            allow_unsigned_extensions: false,
        }),
        auth: AuthState::new(cfg, Arc::new(ConsoleMailer::default())).unwrap(),
    };
    let id = dev::ensure_loadtest_admin(&db).await.unwrap();
    let admin = dev::mint_session_cookie(&db, &AuthConfig::new(ORIGIN).unwrap(), id)
        .await
        .unwrap();
    App {
        router: baseline::routes::router(state),
        db,
        admin,
    }
}

impl App {
    /// `auth` is a whole header: `("cookie", …)` or `("authorization", …)`.
    async fn send(
        &self,
        method: Method,
        path: &str,
        auth: (&str, &str),
        body: Option<Value>,
    ) -> Res {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(auth.0, auth.1);
        let body = match body {
            Some(b) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let res = self
            .router
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 16 << 20)
            .await
            .unwrap();
        Res {
            status,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        }
    }

    async fn admin(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        let r = self
            .send(method.clone(), path, ("cookie", &self.admin), body)
            .await;
        assert!(
            r.status.is_success(),
            "{method} {path}: {} {:#}",
            r.status,
            r.body
        );
        r.body
    }

    async fn role(&self, name: &str, perms: &[&str]) -> String {
        self.admin(
            Method::POST,
            "/api/v1/people/roles",
            Some(json!({"name": name, "permissions": perms})),
        )
        .await["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// An active person holding `role` on the site; returns (id, session cookie).
    async fn person(&self, name: &str, role: &str) -> (Uuid, String) {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'person')")
            .bind(id)
            .execute(&self.db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO person (id, name, email, status) VALUES ($1, $2, $3, 'active')")
            .bind(id)
            .bind(name)
            .bind(format!("{}@example.org", name.to_lowercase()))
            .execute(&self.db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO principal_role (principal_id, role_id, site_id)
             VALUES ($1, $2::uuid, site_only())",
        )
        .bind(id)
        .bind(role)
        .execute(&self.db)
        .await
        .unwrap();
        let cookie = dev::mint_session_cookie(&self.db, &AuthConfig::new(ORIGIN).unwrap(), id)
            .await
            .unwrap();
        (id, cookie)
    }

    /// A new agent with a new role; returns (agent id, token).
    async fn agent(&self, name: &str, perms: &[&str], policy: &str) -> (String, String) {
        let role = self.role(&format!("{name} role"), perms).await;
        let v = self
            .admin(
                Method::POST,
                "/api/v1/agents",
                Some(json!({"name": name, "role_id": role, "policy": policy,
                            "connects_as": "Claude, over MCP"})),
            )
            .await;
        (
            v["agent"]["id"].as_str().unwrap().to_owned(),
            v["token"].as_str().unwrap().to_owned(),
        )
    }

    async fn page(&self, title: &str) -> String {
        self.admin(
            Method::POST,
            "/api/v1/content",
            Some(json!({"type": "page", "values": {"title": title},
                        "sections": [{"type": "page_head"},
                                     {"type": "text", "values": {"body": "<p>Open 8 to 4.</p>"}}]})),
        )
        .await["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn status_of(&self, id: &str) -> String {
        self.admin(Method::GET, &format!("/api/v1/content/{id}"), None)
            .await["status"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

const PUBLISHER: &[&str] = &["content.view", "content.edit", "content.publish"];

/// An agent's token sent as the session cookie used to skip the agent gate: no policy, no
/// approvals, no limits, no call log. It must be no one.
#[tokio::test]
async fn an_agent_token_in_the_session_cookie_is_no_one() {
    let app = app().await;
    let (_, token) = app.agent("Drafter", PUBLISHER, "draft").await;
    let id = app.page("Board meeting").await;
    let path = format!("/api/v1/content/{id}/transitions");
    let cookie = format!("baseline_session={token}");
    let r = app
        .send(
            Method::POST,
            &path,
            ("cookie", &cookie),
            Some(json!({"action": "publish"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{:#}", r.body);
    assert_eq!(app.status_of(&id).await, "draft");
    // Reading is refused the same way.
    let r = app
        .send(
            Method::GET,
            &format!("/api/v1/content/{id}"),
            ("cookie", &cookie),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // The right way in still works, and is held for approval by the policy.
    let bearer = format!("Bearer {token}");
    let r = app
        .send(
            Method::POST,
            &path,
            ("authorization", &bearer),
            Some(json!({"action": "publish"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:#}", r.body);
    assert_eq!(app.status_of(&id).await, "draft");
}

/// The gate judged a call on the query string while the handler ran the body:
/// `?action=submit` with `{"action":"publish"}` published without approval.
#[tokio::test]
async fn the_query_string_cannot_say_one_thing_and_the_body_another() {
    let app = app().await;
    let (_, token) = app.agent("Drafter", PUBLISHER, "draft").await;
    let id = app.page("Budget hearing").await;
    let bearer = format!("Bearer {token}");
    let r = app
        .send(
            Method::POST,
            &format!("/api/v1/content/{id}/transitions?action=submit"),
            ("authorization", &bearer),
            Some(json!({"action": "publish"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{:#}", r.body);
    assert_eq!(r.body["error"]["code"], "conflicting_arguments");
    assert_eq!(app.status_of(&id).await, "draft");
    // Saying the same thing twice is fine.
    let r = app
        .send(
            Method::POST,
            &format!("/api/v1/content/{id}/transitions?action=submit"),
            ("authorization", &bearer),
            Some(json!({"action": "submit"})),
        )
        .await;
    assert!(r.status.is_success(), "{} {:#}", r.status, r.body);
}

/// `people.manage` could give any role over the API, to itself included, and take over
/// an administrator's account by changing its email or resetting its second step.
#[tokio::test]
async fn managing_people_does_not_reach_past_your_own_permissions() {
    let app = app().await;
    let hr_role = app
        .role("HR", &["people.view", "people.invite", "people.manage"])
        .await;
    let viewer_role = app.role("Directory", &["people.view"]).await;
    let (hr, cookie) = app.person("Harriet", &hr_role).await;
    let me = ("cookie", cookie.as_str());
    let admin_id = dev::LOADTEST_ADMIN_ID;

    // Giving herself the administrator role.
    let r = app
        .send(
            Method::PUT,
            &format!("/api/v1/people/{hr}/roles"),
            me,
            Some(json!({"roles": [{"role_id": hr_role}, {"role_id": ADMIN_ROLE}]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{:#}", r.body);
    assert_eq!(r.body["error"]["code"], "role_too_broad");
    // Inviting an accomplice as an administrator.
    let r = app
        .send(
            Method::POST,
            "/api/v1/people/invitations",
            me,
            Some(json!({"email": "friend@example.org", "roles": [{"role_id": ADMIN_ROLE}]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{:#}", r.body);
    // Taking the administrator's roles away.
    let r = app
        .send(
            Method::PUT,
            &format!("/api/v1/people/{admin_id}/roles"),
            me,
            Some(json!({"roles": []})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{:#}", r.body);
    // Pointing the administrator's account at her own mailbox, or dropping its second step.
    let r = app
        .send(
            Method::PATCH,
            &format!("/api/v1/people/{admin_id}"),
            me,
            Some(json!({"email": "harriet+admin@example.org"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{:#}", r.body);
    assert_eq!(r.body["error"]["code"], "outranks_you");
    let r = app
        .send(
            Method::POST,
            &format!("/api/v1/people/{admin_id}/reset-second-step"),
            me,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{:#}", r.body);
    let roles: i64 =
        sqlx::query_scalar("SELECT count(*) FROM principal_role WHERE principal_id = $1")
            .bind(hr)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(roles, 1, "nothing was given");

    // What she holds, she can give; and she can manage someone who does not outrank her.
    let (clerk, _) = app.person("Clerk", &viewer_role).await;
    let r = app
        .send(
            Method::PUT,
            &format!("/api/v1/people/{clerk}/roles"),
            me,
            Some(json!({"roles": [{"role_id": hr_role}]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:#}", r.body);
    let r = app
        .send(
            Method::PATCH,
            &format!("/api/v1/people/{clerk}"),
            me,
            Some(json!({"name": "Clerk Kent"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:#}", r.body);
}

/// The site keeps an administrator: the last one cannot be demoted, by anyone.
#[tokio::test]
async fn the_last_administrator_stays() {
    let app = app().await;
    let r = app
        .send(
            Method::PUT,
            &format!("/api/v1/people/{}/roles", dev::LOADTEST_ADMIN_ID),
            ("cookie", &app.admin),
            Some(json!({"roles": []})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{:#}", r.body);
    assert_eq!(r.body["error"]["code"], "last_administrator");
}

/// `settings.change` could add `*` to its own role, or map a sign-on group to the
/// administrator role.
#[tokio::test]
async fn changing_settings_does_not_make_an_administrator() {
    let app = app().await;
    let role = app
        .role("Settings", &["settings.change", "people.view"])
        .await;
    let (_, cookie) = app.person("Sett", &role).await;
    let me = ("cookie", cookie.as_str());
    let r = app
        .send(
            Method::PATCH,
            &format!("/api/v1/people/roles/{role}"),
            me,
            Some(json!({"permissions": ["*"]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{:#}", r.body);
    let r = app
        .send(
            Method::POST,
            "/api/v1/people/roles",
            me,
            Some(json!({"name": "Everything", "permissions": ["content.*", "people.manage"]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{:#}", r.body);
    // Within what they hold, roles are theirs to make and change.
    let r = app
        .send(
            Method::POST,
            "/api/v1/people/roles",
            me,
            Some(json!({"name": "Lookers", "permissions": ["people.view"]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:#}", r.body);
    let r = app
        .send(
            Method::PATCH,
            &format!("/api/v1/people/roles/{role}"),
            me,
            Some(json!({"name": "Settings people"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:#}", r.body);
}

/// `agents.connect` could make a token for an agent with a stronger role than its own, or
/// make a new agent with the administrator role.
#[tokio::test]
async fn connecting_agents_does_not_borrow_a_stronger_agent() {
    let app = app().await;
    let (strong, _) = app.agent("Publisher bot", PUBLISHER, "act_alone").await;
    let role = app
        .role("Connector", &["agents.connect", "content.view"])
        .await;
    let (_, cookie) = app.person("Connie", &role).await;
    let me = ("cookie", cookie.as_str());
    let r = app
        .send(
            Method::POST,
            &format!("/api/v1/agents/{strong}/tokens"),
            me,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{:#}", r.body);
    assert_eq!(r.body["error"]["code"], "outranks_you");
    let r = app
        .send(
            Method::POST,
            "/api/v1/people/agents",
            me,
            Some(json!({"name": "Mine", "roles": [{"role_id": ADMIN_ROLE}]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{:#}", r.body);
    // An agent no stronger than she is, she can make a token for.
    let (weak, _) = app
        .agent("Reader bot", &["content.view"], "read_only")
        .await;
    let r = app
        .send(
            Method::POST,
            &format!("/api/v1/agents/{weak}/tokens"),
            me,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:#}", r.body);
}

/// Creating or replacing a content type or section type had no permission check at all:
/// any signed-in person could redefine `page`.
#[tokio::test]
async fn content_and_section_types_need_the_structure_permission() {
    let app = app().await;
    let role = app.role("Writer", &["content.view", "content.edit"]).await;
    let (_, cookie) = app.person("Wren", &role).await;
    let me = ("cookie", cookie.as_str());
    let page = app
        .admin(Method::GET, "/api/v1/content-types/page", None)
        .await;
    let r = app
        .send(
            Method::PUT,
            "/api/v1/content-types/page",
            me,
            Some(page.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{:#}", r.body);
    let mut copy = page.clone();
    copy["machine_name"] = json!("page_two");
    copy["label"] = json!("Page two");
    let r = app
        .send(Method::POST, "/api/v1/content-types", me, Some(copy))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{:#}", r.body);
    let text = app
        .admin(Method::GET, "/api/v1/section-types/text", None)
        .await;
    let r = app
        .send(
            Method::PUT,
            "/api/v1/section-types/text",
            me,
            Some(text.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{:#}", r.body);
    let mut copy = text;
    copy["machine_name"] = json!("text_two");
    let r = app
        .send(Method::POST, "/api/v1/section-types", me, Some(copy))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{:#}", r.body);
    // An administrator still can.
    app.admin(Method::PUT, "/api/v1/content-types/page", Some(page))
        .await;
}

/// `POST /forms/{id}` took up to 52 MB into memory before checking anything, for a form
/// without file questions or one that does not exist. Anyone could send many at once.
/// The body here is 16 MB handed over in pieces; the server must stop asking for more soon
/// after 256 KB, whatever the post claims to be.
#[tokio::test]
async fn a_big_post_to_a_form_without_files_is_not_taken_into_memory() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    const PIECE: usize = 64 * 1024;
    let app = app().await;
    for content_type in [
        "application/x-www-form-urlencoded",
        "multipart/form-data; boundary=x",
    ] {
        let taken = Arc::new(AtomicUsize::new(0));
        let counter = taken.clone();
        let pieces = futures_util::stream::iter((0..256).map(move |_| {
            counter.fetch_add(PIECE, Ordering::SeqCst);
            Ok::<_, std::io::Error>(vec![b'a'; PIECE])
        }));
        let res = app
            .router
            .clone()
            .oneshot(
                Request::post(format!("/forms/{}", Uuid::now_v7()))
                    .header(header::CONTENT_TYPE, content_type)
                    .body(Body::from_stream(pieces))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(
            res.status() == StatusCode::PAYLOAD_TOO_LARGE
                || res.status() == StatusCode::BAD_REQUEST,
            "{content_type}: {}",
            res.status()
        );
        let taken = taken.load(Ordering::SeqCst);
        assert!(
            taken <= 512 * 1024,
            "{content_type}: the server read {taken} bytes of a post it should refuse"
        );
    }
    // An ordinary post to a form that is gone still goes back to its page.
    let res = app
        .router
        .clone()
        .oneshot(
            Request::post(format!("/forms/{}", Uuid::now_v7()))
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from("_page=%2Fabout&answer=hello"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
}

/// Anyone may register an OAuth client, and each one is a row: an address gets ten an hour,
/// and a redirect address has a longest length.
#[tokio::test]
async fn registering_oauth_clients_is_limited() {
    let app = app().await;
    let nobody = ("x-nobody", "1");
    let long = format!("https://example.org/{}", "a".repeat(5000));
    let r = app
        .send(
            Method::POST,
            "/oauth/register",
            nobody,
            Some(json!({"client_name": "Long", "redirect_uris": [long]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{:#}", r.body);
    let good =
        json!({"client_name": "Flood", "redirect_uris": ["http://127.0.0.1:33418/callback"]});
    for _ in 0..9 {
        let r = app
            .send(Method::POST, "/oauth/register", nobody, Some(good.clone()))
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{:#}", r.body);
    }
    let r = app
        .send(Method::POST, "/oauth/register", nobody, Some(good.clone()))
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{:#}", r.body);
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM oauth_client")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(stored, 9);
    // Asking to authorize a client that does not exist stores nothing and is not counted.
    for _ in 0..40 {
        let r = app
            .send(
                Method::GET,
                "/oauth/authorize?response_type=code&client_id=nobody",
                nobody,
                None,
            )
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
    }
}

/// Changing a password left every other session of that person signed in, including the
/// one that made them change it.
#[tokio::test]
async fn changing_a_password_ends_the_other_sessions() {
    let app = app().await;
    let role = app.role("Reader", &["content.view"]).await;
    let (id, here) = app.person("Pat", &role).await;
    let elsewhere = dev::mint_session_cookie(&app.db, &AuthConfig::new(ORIGIN).unwrap(), id)
        .await
        .unwrap();
    let me = |cookie: &str| {
        let cookie = cookie.to_owned();
        let app = &app;
        async move {
            app.send(Method::GET, "/api/v1/auth/me", ("cookie", &cookie), None)
                .await
                .status
        }
    };
    assert_eq!(me(&elsewhere).await, StatusCode::OK);
    let r = app
        .send(
            Method::PUT,
            "/api/v1/auth/me/password",
            ("cookie", &here),
            Some(json!({"new_password": "a long new password"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:#}", r.body);
    assert_eq!(me(&here).await, StatusCode::OK, "this session stays");
    assert_eq!(me(&elsewhere).await, StatusCode::UNAUTHORIZED);
}
