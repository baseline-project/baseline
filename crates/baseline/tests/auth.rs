//! Sign-in end to end, through the real router, against a throwaway database
//! per test (`baseline::db::test_database`) and a mock OpenID Connect provider.
// The manage build only: the public edition has none of this (docs/public-edition.md).
#![cfg(feature = "manage")]
use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use baseline::{
    AppState, Config,
    auth::{AuthConfig, AuthState, ConsoleMailer, dev, totp},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;
use tower::ServiceExt;

mod mock_oidc;
use mock_oidc::{Claims, MockIdp};

struct App {
    router: Router,
    db: PgPool,
    mailer: Arc<ConsoleMailer>,
}

const ORIGIN: &str = "http://localhost:8090";

fn app(db: PgPool) -> App {
    app_with(db, None)
}

/// `install_token`: `BASELINE_INSTALL_TOKEN`, as the server reads it.
fn app_with(db: PgPool, install_token: Option<&str>) -> App {
    let mut cfg = AuthConfig::new(ORIGIN).unwrap();
    cfg.install_token = install_token.map(str::to_owned);
    cfg.argon2 = argon2::Params::new(8, 1, 1, None).unwrap();
    cfg.secret_key = Some([7u8; 32]);
    let mailer = Arc::new(ConsoleMailer::default());
    let state = AppState {
        db: db.clone(),
        config: Arc::new(Config {
            bind: "127.0.0.1:0".into(),
            database_url: String::new(),
            origin: ORIGIN.into(),
            allow_unsigned_extensions: false,
        }),
        auth: AuthState::new(cfg, mailer.clone()).unwrap(),
    };
    App {
        router: baseline::routes::router(state),
        db,
        mailer,
    }
}

struct Res {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

impl Res {
    fn cookie(&self, name: &str) -> Option<String> {
        self.headers
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(|v| v.split(';').next())
            .find(|kv| kv.starts_with(&format!("{name}=")))
            .map(str::to_string)
            .filter(|kv| !kv.ends_with('='))
    }
    fn location(&self) -> String {
        self.headers[header::LOCATION].to_str().unwrap().to_string()
    }
    fn code(&self) -> &str {
        self.body["error"]["code"].as_str().unwrap_or("")
    }
}

impl App {
    async fn call(
        &self,
        method: Method,
        path: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> Res {
        let mut req = Request::builder().method(method).uri(path);
        if let Some(c) = cookie {
            req = req.header(header::COOKIE, c);
        }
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
        let headers = res.headers().clone();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Res {
            status,
            headers,
            body,
        }
    }
    async fn get(&self, path: &str, cookie: Option<&str>) -> Res {
        self.call(Method::GET, path, cookie, None).await
    }
    async fn post(&self, path: &str, cookie: Option<&str>, body: Value) -> Res {
        self.call(Method::POST, path, cookie, Some(body)).await
    }
    async fn put(&self, path: &str, cookie: Option<&str>, body: Value) -> Res {
        self.call(Method::PUT, path, cookie, Some(body)).await
    }

    async fn admin(&self) -> String {
        let id = dev::ensure_loadtest_admin(&self.db).await.unwrap();
        let cfg = AuthConfig::new(ORIGIN).unwrap();
        dev::mint_session_cookie(&self.db, &cfg, id).await.unwrap()
    }

    async fn role(&self, admin: &str, name: &str, perms: &[&str]) -> String {
        let r = self
            .post(
                "/api/v1/people/roles",
                Some(admin),
                json!({ "name": name, "permissions": perms }),
            )
            .await;
        if r.status == StatusCode::CONFLICT {
            // A starting role (migration 0301 seeds Editor and Publisher): use it.
            let list = self.get("/api/v1/people/roles", Some(admin)).await;
            let found = list.body["roles"]
                .as_array()
                .unwrap()
                .iter()
                .find(|x| x["name"] == name)
                .expect("the conflicting role");
            return found["id"].as_str().unwrap().to_string();
        }
        assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
        r.body["id"].as_str().unwrap().to_string()
    }

    fn last_link(&self, prefix: &str) -> String {
        let mail = self.mailer.sent().pop().expect("a mail was sent");
        let at = mail.text.find(prefix).expect("link in mail") + prefix.len();
        mail.text[at..]
            .split_whitespace()
            .next()
            .unwrap()
            .to_string()
    }
}

fn base32_decode(s: &str) -> Vec<u8> {
    let (mut buf, mut bits, mut out) = (0u32, 0u32, Vec::new());
    for c in s.bytes() {
        let v = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"
            .iter()
            .position(|x| *x == c)
            .unwrap() as u32;
        buf = (buf << 5) | v;
        bits += 5;
        if bits >= 8 {
            out.push((buf >> (bits - 8)) as u8);
            bits -= 8;
        }
    }
    out
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

// ---- Password, TOTP, invitations, sessions -----------------------------------

/// Invite, accept with a password, set up TOTP, sign out, sign in again with a
/// recovery code, and check codes cannot be replayed.
#[tokio::test]
async fn invitation_password_and_second_step() {
    let db = baseline::db::test_database().await;
    let app = app(db);
    let admin = app.admin().await;
    let editor = app.role(&admin, "Editor", &["content.edit"]).await;
    let r = app
        .post(
            "/api/v1/people/invitations",
            Some(&admin),
            json!({ "email": "Marisol.Vega@portalder.gov", "roles": [{ "role_id": editor, "departments": ["Parks"] }] }),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let token = app.last_link("/invite/");

    let r = app
        .get(&format!("/api/v1/auth/invitations/{token}"), None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["email"], "marisol.vega@portalder.gov");
    assert_eq!(r.body["invited_by"], "Load test");
    assert_eq!(r.body["roles"][0]["name"], "Editor");

    let short = app
        .post(
            &format!("/api/v1/auth/invitations/{token}/accept"),
            None,
            json!({ "name": "Marisol Vega", "method": "password", "password": "short" }),
        )
        .await;
    assert_eq!(short.code(), "password_too_short");
    let r = app
        .post(
            &format!("/api/v1/auth/invitations/{token}/accept"),
            None,
            json!({ "name": "Marisol Vega", "method": "password", "password": "a long enough password" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["next"], "totp_setup");
    let challenge = r.body["challenge"].as_str().unwrap().to_string();
    // Single use.
    let again = app
        .get(&format!("/api/v1/auth/invitations/{token}"), None)
        .await;
    assert_eq!(again.status, StatusCode::GONE);

    let setup = app
        .post(
            "/api/v1/auth/totp/setup",
            None,
            json!({ "challenge": challenge }),
        )
        .await;
    assert_eq!(setup.status, StatusCode::OK, "{:?}", setup.body);
    assert!(
        setup.body["otpauth_uri"]
            .as_str()
            .unwrap()
            .starts_with("otpauth://totp/")
    );
    let secret = base32_decode(setup.body["secret"].as_str().unwrap());
    let code = totp::code_at(&secret, now());
    let done = app
        .post(
            "/api/v1/auth/totp/confirm",
            None,
            json!({ "setup_id": setup.body["setup_id"], "code": code, "challenge": challenge }),
        )
        .await;
    assert_eq!(done.status, StatusCode::OK, "{:?}", done.body);
    assert_eq!(done.body["status"], "signed_in");
    let codes: Vec<String> = serde_json::from_value(done.body["recovery_codes"].clone()).unwrap();
    assert_eq!(codes.len(), 10);
    let cookie = done.cookie("baseline_session").expect("session cookie");
    let set_cookie = done.headers[header::SET_COOKIE].to_str().unwrap();
    assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("SameSite=Lax"));

    let me = app.get("/api/v1/auth/me", Some(&cookie)).await;
    assert_eq!(me.status, StatusCode::OK);
    assert_eq!(me.body["principal"]["name"], "Marisol Vega");
    assert_eq!(me.body["roles"][0]["departments"], json!(["Parks"]));
    assert_eq!(me.body["sign_in"]["totp"], true);

    // Sign out, then password again: the second step is required.
    let out = app
        .post("/api/v1/auth/sign-out", Some(&cookie), json!({}))
        .await;
    assert_eq!(out.status, StatusCode::OK);
    assert_eq!(
        app.get("/api/v1/auth/me", Some(&cookie)).await.status,
        StatusCode::UNAUTHORIZED
    );

    let r = app
        .post(
            "/api/v1/auth/password",
            None,
            json!({ "email": "marisol.vega@portalder.gov", "password": "a long enough password" }),
        )
        .await;
    assert_eq!(r.body["next"], "totp", "{:?}", r.body);
    let ch = r.body["challenge"].as_str().unwrap().to_string();
    // The code used at setup cannot be used again.
    let replay = app
        .post(
            "/api/v1/auth/second-step",
            None,
            json!({ "challenge": ch, "code": code }),
        )
        .await;
    assert_eq!(replay.code(), "wrong_code");
    let ok = app
        .post(
            "/api/v1/auth/second-step",
            None,
            json!({ "challenge": ch, "recovery_code": codes[0].to_lowercase() }),
        )
        .await;
    assert_eq!(ok.status, StatusCode::OK, "{:?}", ok.body);
    assert!(ok.cookie("baseline_session").is_some());

    // A recovery code works once.
    let r = app
        .post(
            "/api/v1/auth/password",
            None,
            json!({ "email": "marisol.vega@portalder.gov", "password": "a long enough password" }),
        )
        .await;
    let ch = r.body["challenge"].as_str().unwrap();
    let reused = app
        .post(
            "/api/v1/auth/second-step",
            None,
            json!({ "challenge": ch, "recovery_code": codes[0] }),
        )
        .await;
    assert_eq!(reused.code(), "wrong_code");
}

#[tokio::test]
async fn password_attempts_are_rate_limited_per_account() {
    let db = baseline::db::test_database().await;
    let app = app(db);
    for i in 0..10 {
        let r = app
            .post(
                "/api/v1/auth/password",
                None,
                json!({ "email": "nobody@example.org", "password": format!("guess {i}") }),
            )
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    let r = app
        .post(
            "/api/v1/auth/password",
            None,
            json!({ "email": "NOBODY@example.org", "password": "guess" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(r.headers.contains_key(header::RETRY_AFTER));
    // Another account is unaffected.
    let r = app
        .post(
            "/api/v1/auth/password",
            None,
            json!({ "email": "other@example.org", "password": "guess" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn sessions_list_revoke_and_expire() {
    let db = baseline::db::test_database().await;
    let app = app(db.clone());
    let a = app.admin().await;
    let b = app.admin().await;
    let list = app.get("/api/v1/auth/sessions", Some(&a)).await;
    let sessions = list.body["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 2);
    let other = sessions.iter().find(|s| s["current"] == false).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = app
        .call(
            Method::DELETE,
            &format!("/api/v1/auth/sessions/{other}"),
            Some(&a),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(
        app.get("/api/v1/auth/me", Some(&b)).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.get("/api/v1/auth/me", Some(&a)).await.status,
        StatusCode::OK
    );

    // Seen again over a minute later: the next request marks it (idle expiry counts from it).
    sqlx::query("UPDATE auth_session SET last_seen_at = now() - interval '2 minutes'")
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(
        app.get("/api/v1/auth/me", Some(&a)).await.status,
        StatusCode::OK
    );
    let marked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM auth_session WHERE last_seen_at > now() - interval '1 minute'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(marked, 1);

    // Idle expiry.
    sqlx::query("UPDATE auth_session SET last_seen_at = now() - interval '9 hours'")
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(
        app.get("/api/v1/auth/me", Some(&a)).await.status,
        StatusCode::UNAUTHORIZED
    );

    // Absolute expiry.
    let c = app.admin().await;
    sqlx::query("UPDATE auth_session SET expires_at = now() - interval '1 second'")
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(
        app.get("/api/v1/auth/me", Some(&c)).await.status,
        StatusCode::UNAUTHORIZED
    );

    // Sign out everywhere.
    let d = app.admin().await;
    let e = app.admin().await;
    let r = app
        .post("/api/v1/auth/sign-out-everywhere", Some(&d), json!({}))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        app.get("/api/v1/auth/me", Some(&e)).await.status,
        StatusCode::UNAUTHORIZED
    );

    // Tokens are stored hashed.
    let raw = e.split_once('=').unwrap().1;
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM auth_session WHERE token_hash = convert_to($1, 'UTF8')",
    )
    .bind(raw)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn permissions_are_enforced() {
    let db = baseline::db::test_database().await;
    let app = app(db);
    let admin = app.admin().await;
    let r = app
        .post(
            "/api/v1/people/invitations",
            Some(&admin),
            json!({ "email": "reader@example.org" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let token = app.last_link("/invite/");
    let r = app
        .post(
            &format!("/api/v1/auth/invitations/{token}/accept"),
            None,
            json!({ "name": "Reader", "method": "password", "password": "reader password 1" }),
        )
        .await;
    let ch = r.body["challenge"].as_str().unwrap();
    let setup = app
        .post("/api/v1/auth/totp/setup", None, json!({ "challenge": ch }))
        .await;
    let secret = base32_decode(setup.body["secret"].as_str().unwrap());
    let done = app
        .post("/api/v1/auth/totp/confirm", None, json!({ "setup_id": setup.body["setup_id"], "code": totp::code_at(&secret, now()), "challenge": ch }))
        .await;
    let reader = done.cookie("baseline_session").unwrap();
    let r = app.get("/api/v1/people", Some(&reader)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.code(), "missing_permission");
    assert_eq!(
        app.get("/api/v1/people", None).await.status,
        StatusCode::UNAUTHORIZED
    );
    let r = app.get("/api/v1/people", Some(&admin)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["total"], 2);
}

#[tokio::test]
async fn reset_sets_a_new_password_and_ends_sessions() {
    let db = baseline::db::test_database().await;
    let app = app(db.clone());
    let admin = app.admin().await;
    sqlx::query("UPDATE person SET email = 'owner@example.org'")
        .execute(&db)
        .await
        .unwrap();
    let r = app
        .post(
            "/api/v1/auth/reset",
            None,
            json!({ "email": "owner@example.org" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    // The link lasts 30 minutes (G03), and the email says so.
    let mail = app.mailer.sent().pop().expect("a mail was sent");
    assert!(mail.text.contains("for 30 minutes"), "{}", mail.text);
    let expires: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT expires_at FROM access_reset ORDER BY expires_at DESC LIMIT 1")
            .fetch_one(&db)
            .await
            .unwrap();
    let left = expires - chrono::Utc::now();
    assert!(left <= chrono::Duration::minutes(30) && left > chrono::Duration::minutes(29));
    let token = app.last_link("/reset/");
    let r = app
        .post(
            &format!("/api/v1/auth/reset/{token}"),
            None,
            json!({ "password": "brand new password" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["next"], "totp_setup");
    assert_eq!(
        app.get("/api/v1/auth/me", Some(&admin)).await.status,
        StatusCode::UNAUTHORIZED
    );
    let again = app
        .post(
            &format!("/api/v1/auth/reset/{token}"),
            None,
            json!({ "password": "another new password" }),
        )
        .await;
    assert_eq!(again.status, StatusCode::GONE);
    // Unknown emails get the same answer and no mail.
    let before = app.mailer.sent().len();
    let r = app
        .post(
            "/api/v1/auth/reset",
            None,
            json!({ "email": "nobody@example.org" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    assert_eq!(app.mailer.sent().len(), before);
}

#[tokio::test]
async fn bootstrap_only_once() {
    let db = baseline::db::test_database().await;
    let app = app(db);
    let r = app
        .post(
            "/api/v1/auth/bootstrap",
            None,
            json!({ "name": "Priya Raman", "email": "priya@example.org" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert!(
        r.body["invitation_url"]
            .as_str()
            .unwrap()
            .contains("/invite/")
    );
    let r = app
        .post(
            "/api/v1/auth/bootstrap",
            None,
            json!({ "name": "Mallory", "email": "m@example.org" }),
        )
        .await;
    assert_eq!(r.code(), "already_installed");
}

/// With `BASELINE_INSTALL_TOKEN` set, the JSON door needs the install code too: a stranger who
/// skips the install screen still cannot make themselves the owner.
#[tokio::test]
async fn bootstrap_needs_the_install_code_when_one_is_set() {
    let db = baseline::db::test_database().await;
    let app = app_with(db, Some("s3cret-install-code"));
    for body in [
        json!({ "name": "Mallory", "email": "m@example.org" }),
        json!({ "name": "Mallory", "email": "m@example.org", "install_code": "guess" }),
        // Checked before anything else, so a bad request learns nothing either.
        json!({ "name": "Mallory", "email": "not an email" }),
    ] {
        let r = app.post("/api/v1/auth/bootstrap", None, body).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{:?}", r.body);
        assert_eq!(r.code(), "install_code");
        assert!(r.body.to_string().find("invitation").is_none());
    }
    let people: i64 = sqlx::query_scalar("SELECT count(*) FROM person")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(people, 0, "a wrong code makes nobody");
    let r = app
        .post(
            "/api/v1/auth/bootstrap",
            None,
            json!({ "name": "Priya Raman", "email": "priya@example.org", "install_code": "s3cret-install-code" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
}

/// The 15ms budget: the endpoints that run on every page stay far below it.
#[tokio::test]
async fn hot_endpoints_are_fast() {
    let db = baseline::db::test_database().await;
    let app = app(db);
    let admin = app.admin().await;
    for (path, body) in [
        ("/api/v1/auth/me", None),
        ("/api/v1/auth/sessions", None),
        (
            "/api/v1/auth/start",
            Some(json!({ "email": "a@example.org" })),
        ),
        ("/api/v1/auth/passkeys/login/start", Some(json!({}))),
    ] {
        // A debug build sharing the machine with the rest of the suite: take the best of three
        // rounds, so a busy moment does not fail it. The release load test is the real gate.
        let mut best = std::time::Duration::MAX;
        for _ in 0..3 {
            let mut times = Vec::new();
            for _ in 0..30 {
                let t = std::time::Instant::now();
                let r = match &body {
                    Some(b) => app.post(path, Some(&admin), b.clone()).await,
                    None => app.get(path, Some(&admin)).await,
                };
                times.push(t.elapsed());
                assert_eq!(r.status, StatusCode::OK, "{path}");
            }
            times.sort();
            best = best.min(times[times.len() / 2]);
            if best < std::time::Duration::from_millis(15) {
                break;
            }
        }
        assert!(
            best < std::time::Duration::from_millis(15),
            "{path}: p50 {best:?} in the best of three rounds"
        );
    }
}

// ---- Single sign-on ------------------------------------------------------------

struct Sso {
    app: App,
    idp: MockIdp,
    admin: String,
    provider: String,
    editor: String,
    reviewer: String,
}

async fn sso(db: PgPool, jit: bool, sso_only: bool) -> Sso {
    let app = app(db);
    let idp = MockIdp::start().await;
    let admin = app.admin().await;
    let editor = app.role(&admin, "Editor", &["content.edit"]).await;
    let reviewer = app.role(&admin, "Reviewer", &["content.review"]).await;
    let r = app
        .post(
            "/api/v1/auth/providers",
            Some(&admin),
            json!({
                "name": "Town staff accounts", "vendor": "Microsoft Entra ID",
                "issuer_url": idp.issuer, "client_id": "baseline-test", "client_secret": "s3cret-4f2a",
                "email_domains": ["PortAlder.gov", "@portalderschools.org"],
                "jit_create": jit, "sso_only": sso_only,
            }),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    assert_eq!(r.body["client_secret_hint"], "4f2a");
    assert_eq!(
        r.body["email_domains"],
        json!(["portalder.gov", "portalderschools.org"])
    );
    assert_eq!(r.body["redirect_url"], format!("{ORIGIN}/sso/callback"));
    let provider = r.body["id"].as_str().unwrap().to_string();
    let r = app
        .put(
            &format!("/api/v1/auth/providers/{provider}/mapping"),
            Some(&admin),
            json!({
                "groups_claim": "groups", "default_role_id": null, "remove_stale_roles": true,
                "rules": [
                    { "group": "WEB-Editors-DPW", "role_id": editor, "departments": ["Public Works", "Parks"] },
                    { "group": "WEB-Reviewers", "role_id": reviewer },
                ],
            }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    Sso {
        app,
        idp,
        admin,
        provider,
        editor,
        reviewer,
    }
}

impl Sso {
    /// Run the browser's side of the flow. `tamper` edits the ID token claims
    /// the provider will issue. Returns the callback's response.
    async fn sign_in(&self, email: &str, tamper: impl FnOnce(&mut Claims)) -> Res {
        let start = self
            .app
            .get(
                &format!(
                    "/api/v1/auth/oidc/{}/start?login_hint={email}&return_to=/admin",
                    self.provider
                ),
                None,
            )
            .await;
        assert_eq!(start.status, StatusCode::SEE_OTHER);
        let to = url::Url::parse(&start.location()).unwrap();
        assert!(
            to.as_str()
                .starts_with(&format!("{}/authorize", self.idp.issuer))
        );
        let q: std::collections::HashMap<String, String> = to.query_pairs().into_owned().collect();
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["login_hint"], email);
        assert!(q["scope"].contains("openid") && q["scope"].contains("email"));
        let flow_cookie = start.cookie("baseline_oidc").unwrap();
        let mut claims = Claims::new(&self.idp.issuer, "baseline-test", email, &q["nonce"]);
        tamper(&mut claims);
        self.idp.expect(claims, &q["code_challenge"]);
        self.app
            .get(
                &format!("/sso/callback?code=the-code&state={}", q["state"]),
                Some(&flow_cookie),
            )
            .await
    }

    async fn roles_of(&self, email: &str) -> Vec<(String, Value)> {
        let r = self
            .app
            .get(&format!("/api/v1/people?q={email}"), Some(&self.admin))
            .await;
        let id = r.body["people"][0]["id"].as_str().unwrap().to_string();
        let p = self
            .app
            .get(&format!("/api/v1/people/{id}"), Some(&self.admin))
            .await;
        p.body["roles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| {
                (
                    g["name"].as_str().unwrap().to_string(),
                    g["departments"].clone(),
                )
            })
            .collect()
    }
}

#[tokio::test]
async fn sso_happy_path_with_jit_and_role_mapping() {
    let db = baseline::db::test_database().await;
    let s = sso(db, true, false).await;
    let r = s
        .sign_in("luis.ferreira@portalder.gov", |c| {
            c.groups = vec![
                "WEB-Editors-DPW".into(),
                "WEB-Reviewers".into(),
                "All-Staff".into(),
            ];
            c.name = Some("Luis Ferreira".into());
        })
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location(), "/admin");
    let cookie = r.cookie("baseline_session").expect("signed in");
    assert!(
        s.idp.pkce_checked(),
        "the token request carried a matching PKCE verifier"
    );

    let me = s.app.get("/api/v1/auth/me", Some(&cookie)).await;
    assert_eq!(me.body["principal"]["name"], "Luis Ferreira");
    assert_eq!(me.body["sign_in"]["sso_provider"], "Town staff accounts");
    let mut roles = s.roles_of("luis.ferreira").await;
    roles.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        roles,
        vec![
            ("Editor".into(), json!(["Public Works", "Parks"])),
            ("Reviewer".into(), json!([])),
        ]
    );

    // Rules are re-applied at every sign-in; a group that is gone removes its role.
    let r = s
        .sign_in("luis.ferreira@portalder.gov", |c| {
            c.groups = vec!["WEB-Reviewers".into()]
        })
        .await;
    assert!(r.cookie("baseline_session").is_some(), "{}", r.location());
    assert_eq!(
        s.roles_of("luis.ferreira").await,
        vec![("Reviewer".into(), json!([]))]
    );

    // A role given by hand survives.
    let id = me.body["principal"]["id"].as_str().unwrap();
    let r = s
        .app
        .put(
            &format!("/api/v1/people/{id}/roles"),
            Some(&s.admin),
            json!({ "roles": [{ "role_id": s.editor }] }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = s
        .sign_in("luis.ferreira@portalder.gov", |c| {
            c.groups = vec!["WEB-Reviewers".into()]
        })
        .await;
    assert!(r.cookie("baseline_session").is_some());
    let r = s
        .app
        .get(&format!("/api/v1/people/{id}"), Some(&s.admin))
        .await;
    let sources: Vec<(String, String)> = r.body["roles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g["name"].as_str().unwrap().into(),
                g["source"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert!(sources.contains(&("Editor".into(), "manual".into())));
    assert!(sources.contains(&("Reviewer".into(), "sso".into())));
    assert_eq!(r.body["sign_in"]["groups"], json!(["WEB-Reviewers"]));

    // The mapping screen counts people per group.
    let m = s
        .app
        .get(
            &format!("/api/v1/auth/providers/{}/mapping", s.provider),
            Some(&s.admin),
        )
        .await;
    assert_eq!(m.body["rules"][1]["people"], 1);
    assert_eq!(m.body["rules"][0]["people"], 0);
}

#[tokio::test]
async fn sso_check_a_person_and_default_role() {
    let db = baseline::db::test_database().await;
    let s = sso(db, true, false).await;
    let url = format!("/api/v1/auth/providers/{}/mapping/check", s.provider);
    let r = s
        .app
        .post(&url, Some(&s.admin), json!({ "email": "luis.ferreira@portalder.gov", "groups": ["WEB-Editors-DPW", "WEB-Reviewers"] }))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["summary"], "Would get 2 roles");
    assert_eq!(r.body["roles"][0]["role_name"], "Editor");
    assert_eq!(
        r.body["roles"][0]["from_groups"],
        json!(["WEB-Editors-DPW"])
    );

    let r = s
        .app
        .post(
            &url,
            Some(&s.admin),
            json!({ "email": "x@portalder.gov", "groups": ["Nope"] }),
        )
        .await;
    assert_eq!(r.body["access"], false);

    // Nobody matches and there is no default role: refused, and nothing is created.
    let r = s
        .sign_in("nobody@portalder.gov", |c| c.groups = vec!["Nope".into()])
        .await;
    assert_eq!(r.location(), "/sign-in?sso_error=no_access");
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM person WHERE email = 'nobody@portalder.gov'")
            .fetch_one(&s.app.db)
            .await
            .unwrap();
    assert_eq!(n, 0);

    // With a default role, they get it.
    let r = s
        .app
        .put(
            &format!("/api/v1/auth/providers/{}/mapping", s.provider),
            Some(&s.admin),
            json!({ "default_role_id": s.reviewer, "remove_stale_roles": true, "rules": [] }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = s
        .sign_in("nobody@portalder.gov", |c| c.groups = vec!["Nope".into()])
        .await;
    assert!(r.cookie("baseline_session").is_some(), "{}", r.location());
    assert_eq!(
        s.roles_of("nobody@portalder").await,
        vec![("Reviewer".into(), json!([]))]
    );
}

#[tokio::test]
async fn sso_rejects_wrong_nonce() {
    let db = baseline::db::test_database().await;
    let s = sso(db, true, false).await;
    let r = s
        .sign_in("a@portalder.gov", |c| c.nonce = "not-the-nonce".into())
        .await;
    assert_eq!(r.location(), "/sign-in?sso_error=nonce_mismatch");
    assert!(r.cookie("baseline_session").is_none());
}

#[tokio::test]
async fn sso_rejects_wrong_audience() {
    let db = baseline::db::test_database().await;
    let s = sso(db, true, false).await;
    let r = s
        .sign_in("a@portalder.gov", |c| c.aud = "some-other-app".into())
        .await;
    assert_eq!(r.location(), "/sign-in?sso_error=audience_mismatch");
}

#[tokio::test]
async fn sso_rejects_expired_token() {
    let db = baseline::db::test_database().await;
    let s = sso(db, true, false).await;
    let r = s
        .sign_in("a@portalder.gov", |c| {
            c.iat -= 7200;
            c.exp = c.iat + 600;
        })
        .await;
    assert_eq!(r.location(), "/sign-in?sso_error=token_expired");
}

#[tokio::test]
async fn sso_rejects_a_token_signed_with_another_key() {
    let db = baseline::db::test_database().await;
    let s = sso(db, true, false).await;
    let r = s
        .sign_in("a@portalder.gov", |c| c.sign_with_rogue_key = true)
        .await;
    assert_eq!(r.location(), "/sign-in?sso_error=bad_signature");
}

#[tokio::test]
async fn sso_rejects_state_from_another_browser() {
    let db = baseline::db::test_database().await;
    let s = sso(db, true, false).await;
    let start = s
        .app
        .get(&format!("/api/v1/auth/oidc/{}/start", s.provider), None)
        .await;
    let to = url::Url::parse(&start.location()).unwrap();
    let state = to
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .to_string();
    let r = s
        .app
        .get(&format!("/sso/callback?code=x&state={state}"), None)
        .await;
    assert_eq!(r.location(), "/sign-in?sso_error=state_mismatch");
}

#[tokio::test]
async fn sso_without_jit_needs_an_account() {
    let db = baseline::db::test_database().await;
    let s = sso(db, false, false).await;
    let r = s
        .sign_in("new.person@portalder.gov", |c| {
            c.groups = vec!["WEB-Reviewers".into()]
        })
        .await;
    assert_eq!(r.location(), "/sign-in?sso_error=no_account");

    // Invited people can sign in, and the invitation counts as accepted.
    let r = s
        .app
        .post(
            "/api/v1/people/invitations",
            Some(&s.admin),
            json!({ "email": "new.person@portalder.gov" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let token = s.app.last_link("/invite/");
    let inv = s
        .app
        .get(&format!("/api/v1/auth/invitations/{token}"), None)
        .await;
    assert_eq!(inv.body["methods"], json!(["sso", "passkey", "password"]));
    let r = s
        .sign_in("new.person@portalder.gov", |c| {
            c.groups = vec!["WEB-Reviewers".into()]
        })
        .await;
    assert!(r.cookie("baseline_session").is_some(), "{}", r.location());
    let inv = s
        .app
        .get(&format!("/api/v1/auth/invitations/{token}"), None)
        .await;
    assert_eq!(inv.status, StatusCode::GONE);

    // A provider cannot vouch for an email outside its domains.
    let r = s
        .sign_in("someone@elsewhere.org", |c| {
            c.groups = vec!["WEB-Reviewers".into()]
        })
        .await;
    assert_eq!(r.location(), "/sign-in?sso_error=domain_not_claimed");
}

#[tokio::test]
async fn domain_routing_and_sso_only() {
    let db = baseline::db::test_database().await;
    let s = sso(db.clone(), true, true).await;
    let r = s
        .app
        .post(
            "/api/v1/auth/start",
            None,
            json!({ "email": "Dana.Okafor@PortAlder.gov" }),
        )
        .await;
    assert_eq!(r.body["method"], "sso");
    assert_eq!(r.body["provider"]["name"], "Town staff accounts");
    assert_eq!(r.body["sso_only"], true);
    assert!(
        r.body["redirect_url"]
            .as_str()
            .unwrap()
            .starts_with(&format!(
                "/api/v1/auth/oidc/{}/start?login_hint=dana.okafor%40portalder.gov",
                s.provider
            ))
    );
    let r = s
        .app
        .post(
            "/api/v1/auth/start",
            None,
            json!({ "email": "someone@example.org" }),
        )
        .await;
    assert_eq!(r.body["method"], "local");

    // People on an SSO-only domain cannot use a password or passkey...
    sqlx::query("UPDATE person SET email = 'priya.raman@portalder.gov'")
        .execute(&db)
        .await
        .unwrap();
    let r = s
        .app
        .post(
            "/api/v1/auth/password",
            None,
            json!({ "email": "dana@portalder.gov", "password": "whatever it is" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.code(), "sso_only");
    let r = s
        .app
        .post(
            "/api/v1/auth/passkeys/login/start",
            None,
            json!({ "email": "dana@portalder.gov" }),
        )
        .await;
    assert_eq!(r.code(), "sso_only");
    let r = s
        .app
        .post(
            "/api/v1/auth/reset",
            None,
            json!({ "email": "priya.raman@portalder.gov" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    assert!(
        s.app
            .mailer
            .sent()
            .iter()
            .all(|m| !m.text.contains("/reset/"))
    );

    // ...except the person with emergency access, by passkey.
    let id = dev::LOADTEST_ADMIN_ID;
    let r = s
        .app
        .put(
            &format!("/api/v1/people/{id}/emergency-access"),
            Some(&s.admin),
            json!({ "enabled": true }),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = s
        .app
        .post(
            "/api/v1/auth/passkeys/login/start",
            None,
            json!({ "email": "priya.raman@portalder.gov" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert!(r.body["challenge"].is_string());
    assert!(r.body["options"]["publicKey"]["challenge"].is_string());
    let r = s
        .app
        .post(
            "/api/v1/auth/password",
            None,
            json!({ "email": "priya.raman@portalder.gov", "password": "whatever it is" }),
        )
        .await;
    assert_eq!(r.code(), "sso_only");
    // And the last emergency holder cannot lose it.
    let r = s
        .app
        .put(
            &format!("/api/v1/people/{id}/emergency-access"),
            Some(&s.admin),
            json!({ "enabled": false }),
        )
        .await;
    assert_eq!(r.code(), "last_emergency_access");
}

#[tokio::test]
async fn test_connection_reports_plainly() {
    let db = baseline::db::test_database().await;
    let s = sso(db, true, false).await;
    let r = s
        .app
        .post(
            &format!("/api/v1/auth/providers/{}/test", s.provider),
            Some(&s.admin),
            json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["ok"], true, "{:?}", r.body);
    assert_eq!(r.body["signing_keys"], 1);
    assert!(
        r.body["message"]
            .as_str()
            .unwrap()
            .starts_with("Connection works.")
    );
    let p = s
        .app
        .get(
            &format!("/api/v1/auth/providers/{}", s.provider),
            Some(&s.admin),
        )
        .await;
    assert_eq!(p.body["status"], "working");

    let r = s
        .app
        .post(
            "/api/v1/auth/providers/test",
            Some(&s.admin),
            json!({ "issuer_url": "http://127.0.0.1:9" }),
        )
        .await;
    assert_eq!(r.body["ok"], false);
    assert!(
        r.body["message"]
            .as_str()
            .unwrap()
            .starts_with("Baseline could not reach"),
        "{:?}",
        r.body
    );

    let r = s
        .app
        .post(
            "/api/v1/auth/providers/test",
            Some(&s.admin),
            json!({ "issuer_url": format!("{}/elsewhere", s.idp.issuer) }),
        )
        .await;
    assert_eq!(r.body["ok"], false);

    // A domain can belong to one provider only.
    let r = s
        .app
        .post(
            "/api/v1/auth/providers",
            Some(&s.admin),
            json!({ "name": "Other", "issuer_url": s.idp.issuer, "client_id": "x", "email_domains": ["portalder.gov"] }),
        )
        .await;
    assert_eq!(r.code(), "domain_claimed");
}

/// Content's `Actor` reads the session, so the content API works with a cookie.
#[tokio::test]
async fn content_api_takes_a_session() {
    let db = baseline::db::test_database().await;
    let app = app(db);
    assert_eq!(
        app.get("/api/v1/content-types", None).await.status,
        StatusCode::UNAUTHORIZED
    );
    let admin = app.admin().await;
    let r = app.get("/api/v1/content-types", Some(&admin)).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
}

/// Auth changes land in the shared, append-only audit log.
#[tokio::test]
async fn auth_events_are_audited() {
    let db = baseline::db::test_database().await;
    let app = app(db.clone());
    let admin = app.admin().await;
    app.role(&admin, "Reviewer", &["content.review"]).await;
    app.post("/api/v1/auth/sign-out", Some(&admin), json!({}))
        .await;
    let actions: Vec<String> =
        sqlx::query_scalar("SELECT action FROM audit_event WHERE actor_id = $1 ORDER BY at")
            .bind(dev::LOADTEST_ADMIN_ID)
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(actions, vec!["role.create", "auth.sign_out"]);
}

/// G02 "Set up later": a password account may skip the second step unless the site requires
/// it; turning the app off asks for the password again and is refused while required; wrong
/// codes are rate-limited.
#[tokio::test]
async fn second_step_later_required_and_turned_off() {
    let db = baseline::db::test_database().await;
    let app = app(db.clone());
    let admin = app.admin().await;
    let r = app
        .post(
            "/api/v1/people/invitations",
            Some(&admin),
            json!({ "email": "priya@portalder.gov" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let token = app.last_link("/invite/");
    let pw = "priya's long password";
    let r = app
        .post(
            &format!("/api/v1/auth/invitations/{token}/accept"),
            None,
            json!({ "name": "Priya Raman", "method": "password", "password": pw }),
        )
        .await;
    assert_eq!(r.body["next"], "totp_setup", "{:?}", r.body);
    assert_eq!(r.body["optional"], true, "off by default: set up later");
    let ch = r.body["challenge"].as_str().unwrap().to_string();
    let later = app
        .post(
            "/api/v1/auth/second-step/later",
            None,
            json!({ "challenge": ch }),
        )
        .await;
    assert_eq!(later.status, StatusCode::OK, "{:?}", later.body);
    let cookie = later.cookie("baseline_session").expect("signed in");
    let me = app.get("/api/v1/auth/me", Some(&cookie)).await;
    assert_eq!(me.body["sign_in"]["totp"], false);
    // The challenge is spent.
    let again = app
        .post(
            "/api/v1/auth/second-step/later",
            None,
            json!({ "challenge": ch }),
        )
        .await;
    assert_ne!(again.status, StatusCode::OK);

    // The admin requires it.
    let s = app
        .call(
            Method::PATCH,
            "/api/v1/settings/sign_in",
            Some(&admin),
            Some(json!({ "require_second_step": true })),
        )
        .await;
    assert_eq!(s.status, StatusCode::OK, "{:?}", s.body);
    assert_eq!(s.body["require_second_step"], true);
    let got = app.get("/api/v1/settings", Some(&admin)).await;
    assert_eq!(got.body["sign_in"]["require_second_step"], true);
    let r = app
        .post(
            "/api/v1/auth/password",
            None,
            json!({ "email": "priya@portalder.gov", "password": pw }),
        )
        .await;
    assert_eq!(r.body["optional"], false);
    let ch = r.body["challenge"].as_str().unwrap().to_string();
    let refused = app
        .post(
            "/api/v1/auth/second-step/later",
            None,
            json!({ "challenge": ch }),
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert_eq!(refused.code(), "second_step_required");

    // Add the app: a wrong first code is refused, the right one signs in.
    let setup = app
        .post("/api/v1/auth/totp/setup", None, json!({ "challenge": ch }))
        .await;
    assert_eq!(setup.status, StatusCode::OK, "{:?}", setup.body);
    let uri = setup.body["otpauth_uri"].as_str().unwrap();
    assert!(uri.contains("algorithm=SHA1&digits=6&period=30"), "{uri}");
    let secret = base32_decode(setup.body["secret"].as_str().unwrap());
    let good = totp::code_at(&secret, now());
    let bad = if good == "000000" { "111111" } else { "000000" };
    let wrong = app
        .post(
            "/api/v1/auth/totp/confirm",
            None,
            json!({ "setup_id": setup.body["setup_id"], "code": bad, "challenge": ch }),
        )
        .await;
    assert_eq!(wrong.code(), "wrong_code");
    let done = app
        .post(
            "/api/v1/auth/totp/confirm",
            None,
            json!({ "setup_id": setup.body["setup_id"], "code": good, "challenge": ch }),
        )
        .await;
    assert_eq!(done.status, StatusCode::OK, "{:?}", done.body);
    let cookie = done.cookie("baseline_session").unwrap();
    // Recovery codes are stored hashed, never as typed.
    let codes: Vec<String> = serde_json::from_value(done.body["recovery_codes"].clone()).unwrap();
    let stored: Vec<Vec<u8>> = sqlx::query_scalar("SELECT code_hash FROM recovery_code")
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(stored.len(), 10);
    assert!(
        stored
            .iter()
            .all(|h| codes.iter().all(|c| h.as_slice() != c.as_bytes()))
    );
    // The secret is encrypted at rest.
    let enc: Vec<u8> = sqlx::query_scalar("SELECT secret_enc FROM totp")
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(!enc.windows(secret.len()).any(|w| w == secret.as_slice()));

    // Required: it cannot be turned off.
    let off = app
        .call(
            Method::DELETE,
            "/api/v1/auth/me/totp",
            Some(&cookie),
            Some(json!({ "password": pw })),
        )
        .await;
    assert_eq!(off.code(), "second_step_required");

    // Not required: the password again, then it is off.
    app.call(
        Method::PATCH,
        "/api/v1/settings/sign_in",
        Some(&admin),
        Some(json!({ "require_second_step": false })),
    )
    .await;
    let off = app
        .call(Method::DELETE, "/api/v1/auth/me/totp", Some(&cookie), None)
        .await;
    assert_eq!(off.code(), "password_required");
    let off = app
        .call(
            Method::DELETE,
            "/api/v1/auth/me/totp",
            Some(&cookie),
            Some(json!({ "password": "not my password" })),
        )
        .await;
    assert_eq!(off.code(), "wrong_password");
    let off = app
        .call(
            Method::DELETE,
            "/api/v1/auth/me/totp",
            Some(&cookie),
            Some(json!({ "password": pw })),
        )
        .await;
    assert_eq!(off.status, StatusCode::NO_CONTENT, "{:?}", off.body);
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM recovery_code")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(left, 0);
    assert_eq!(
        app.get("/api/v1/auth/me", Some(&cookie)).await.body["sign_in"]["totp"],
        false
    );
}

/// Guessing second-step codes stops at the account's limit (429).
#[tokio::test]
async fn second_step_codes_are_rate_limited() {
    let db = baseline::db::test_database().await;
    let app = app(db);
    let admin = app.admin().await;
    app.post(
        "/api/v1/people/invitations",
        Some(&admin),
        json!({ "email": "luis@portalder.gov" }),
    )
    .await;
    let token = app.last_link("/invite/");
    let pw = "luis's long password";
    let r = app
        .post(
            &format!("/api/v1/auth/invitations/{token}/accept"),
            None,
            json!({ "name": "Luis Ferreira", "method": "password", "password": pw }),
        )
        .await;
    let ch = r.body["challenge"].as_str().unwrap().to_string();
    let setup = app
        .post("/api/v1/auth/totp/setup", None, json!({ "challenge": ch }))
        .await;
    let secret = base32_decode(setup.body["secret"].as_str().unwrap());
    app.post(
        "/api/v1/auth/totp/confirm",
        None,
        json!({ "setup_id": setup.body["setup_id"], "code": totp::code_at(&secret, now()), "challenge": ch }),
    )
    .await;
    let r = app
        .post(
            "/api/v1/auth/password",
            None,
            json!({ "email": "luis@portalder.gov", "password": pw }),
        )
        .await;
    assert_eq!(r.body["next"], "totp");
    let ch = r.body["challenge"].as_str().unwrap().to_string();
    let mut limited = false;
    for _ in 0..15 {
        let g = app
            .post(
                "/api/v1/auth/second-step",
                None,
                json!({ "challenge": ch, "recovery_code": "AAAA-BBBB" }),
            )
            .await;
        if g.status == StatusCode::TOO_MANY_REQUESTS {
            limited = true;
            break;
        }
        assert_eq!(g.code(), "wrong_code");
    }
    assert!(limited, "wrong codes hit the limit");
    // Even the right code waits now.
    let g = app
        .post(
            "/api/v1/auth/second-step",
            None,
            json!({ "challenge": ch, "code": totp::code_at(&secret, now() + 30) }),
        )
        .await;
    assert_eq!(g.status, StatusCode::TOO_MANY_REQUESTS);
}
