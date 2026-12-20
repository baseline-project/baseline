//! The sign-in, install, account and SSO screens as a browser without script
//! uses them: HTML form posts through the real router, against a throwaway
//! database per test (`baseline::db::test_database`). The browser version (WebAuthn, the
//! mock provider, axe) is `tests/browser/auth_e2e.mjs`.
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
use sqlx::PgPool;
use std::{collections::HashMap, sync::Arc};
use tower::ServiceExt;

const ORIGIN: &str = "http://localhost:8090";

fn router(db: PgPool) -> Router {
    router_with(db, None)
}

/// `install_token`: `BASELINE_INSTALL_TOKEN`, as the server reads it.
fn router_with(db: PgPool, install_token: Option<&str>) -> Router {
    let mut cfg = AuthConfig::new(ORIGIN).unwrap();
    cfg.install_token = install_token.map(str::to_owned);
    cfg.argon2 = argon2::Params::new(8, 1, 1, None).unwrap();
    cfg.secret_key = Some([7u8; 32]);
    let state = AppState {
        db,
        config: Arc::new(Config {
            bind: "127.0.0.1:0".into(),
            database_url: "postgres://baseline:secret@db.internal:5432/site".into(),
            origin: ORIGIN.into(),
            allow_unsigned_extensions: false,
        }),
        auth: AuthState::new(cfg, Arc::new(ConsoleMailer::default())).unwrap(),
    };
    baseline::routes::router(state)
}

/// A cookie jar and a router: just enough browser.
struct Browser {
    app: Router,
    jar: HashMap<String, String>,
}

struct Page {
    status: StatusCode,
    headers: HeaderMap,
    html: String,
}

impl Page {
    fn location(&self) -> &str {
        self.headers
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    }
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

impl Browser {
    fn new(db: PgPool) -> Self {
        Browser {
            app: router(db),
            jar: HashMap::new(),
        }
    }

    async fn send(
        &mut self,
        method: Method,
        path: &str,
        form: &[(&str, &str)],
        origin: Option<&str>,
    ) -> Page {
        let mut req = Request::builder().method(method.clone()).uri(path);
        if !self.jar.is_empty() {
            let c: Vec<String> = self.jar.iter().map(|(k, v)| format!("{k}={v}")).collect();
            req = req.header(header::COOKIE, c.join("; "));
        }
        if let Some(o) = origin {
            req = req.header(header::ORIGIN, o);
        }
        let body = if method == Method::POST {
            req = req.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
            let b: Vec<String> = form
                .iter()
                .map(|(k, v)| format!("{k}={}", enc(v)))
                .collect();
            Body::from(b.join("&"))
        } else {
            Body::empty()
        };
        let res = self
            .app
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        for v in res.headers().get_all(header::SET_COOKIE) {
            let kv = v.to_str().unwrap().split(';').next().unwrap();
            let (k, val) = kv.split_once('=').unwrap();
            if val.is_empty() {
                self.jar.remove(k);
            } else {
                self.jar.insert(k.to_string(), val.to_string());
            }
        }
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 22)
            .await
            .unwrap();
        Page {
            status,
            headers,
            html: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    async fn get(&mut self, path: &str) -> Page {
        self.send(Method::GET, path, &[], None).await
    }

    async fn post(&mut self, path: &str, form: &[(&str, &str)]) -> Page {
        self.send(Method::POST, path, form, Some(ORIGIN)).await
    }
}

fn between<'a>(html: &'a str, start: &str, end: &str) -> &'a str {
    let at = html.find(start).expect(start) + start.len();
    &html[at..at + html[at..].find(end).unwrap()]
}

fn base32_decode(s: &str) -> Vec<u8> {
    let (mut buf, mut bits, mut out) = (0u32, 0u32, Vec::new());
    for c in s.bytes().filter(|c| !c.is_ascii_whitespace()) {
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

/// With `BASELINE_INSTALL_TOKEN` set, step 1 asks for it: nobody becomes the owner without it.
#[tokio::test]
async fn install_needs_the_install_code_when_one_is_set() {
    let db = baseline::db::test_database().await;
    let mut b = Browser {
        app: router_with(db.clone(), Some("s3cret-install-code")),
        jar: HashMap::new(),
    };
    let p = b.get("/install").await;
    assert_eq!(p.status, StatusCode::OK);
    assert!(p.html.contains("name=\"install_code\""), "{}", p.html);
    assert!(!p.html.contains("s3cret-install-code"));

    let form = |code: &'static str| {
        [
            ("site_name", "Port Alder"),
            ("site_address", "https://portalder.gov/"),
            ("name", "Dana Okafor"),
            ("email", "dana@portalder.gov"),
            ("install_code", code),
        ]
    };
    for wrong in ["", "guess", "s3cret-install-code-and-more"] {
        let p = b.post("/install", &form(wrong)).await;
        assert_eq!(p.status, StatusCode::BAD_REQUEST, "{wrong:?}");
        assert!(p.html.contains("Enter the install code"), "{}", p.html);
        assert!(p.html.contains("value=\"Port Alder\""), "keeps the answers");
        assert!(
            !p.html.contains("s3cret-install-code"),
            "never echoes a code"
        );
    }
    let people: i64 = sqlx::query_scalar("SELECT count(*) FROM person")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(people, 0, "a wrong code makes nobody");

    let p = b.post("/install", &form("s3cret-install-code")).await;
    assert_eq!(p.status, StatusCode::SEE_OTHER, "{}", p.html);
    assert_eq!(p.location(), "/install/checks");

    // Without a token set, the field is not there (the other install test covers the rest).
    let db2 = baseline::db::test_database().await;
    let p = Browser::new(db2).get("/install").await;
    assert!(!p.html.contains("install_code"));
}

/// G05 → G06 → G07 → G04 (password) → G02 (app) → recovery codes → signed in,
/// then the installer is locked; then sign out and back in with password + TOTP.
#[tokio::test]
async fn install_then_password_and_totp_without_script() {
    let db = baseline::db::test_database().await;
    let mut b = Browser::new(db.clone());
    let p = b.get("/install").await;
    assert_eq!(p.status, StatusCode::OK);
    assert!(p.html.contains("Site and first admin"));

    let p = b
        .post(
            "/install",
            &[
                ("site_name", "Port Alder"),
                ("site_address", "https://portalder.gov/"),
                ("name", "Dana Okafor"),
                ("email", "dana@portalder.gov"),
            ],
        )
        .await;
    assert_eq!(p.status, StatusCode::SEE_OTHER, "{}", p.html);
    assert_eq!(p.location(), "/install/checks");

    // Another browser cannot continue this install.
    let mut other = Browser::new(db.clone());
    assert!(
        other
            .get("/install")
            .await
            .html
            .contains("Someone is installing Baseline")
    );

    let p = b.get("/install/checks").await;
    assert_eq!(p.status, StatusCode::OK);
    assert!(p.html.contains("db.internal"), "shows DATABASE_URL's host");
    assert!(
        !p.html.contains("secret"),
        "never shows the database password"
    );
    assert!(p.html.contains("Database tables are up to date"));

    let p = b.post("/install/start", &[("start", "starter")]).await;
    assert_eq!(p.status, StatusCode::SEE_OTHER, "{}", p.html);
    let invite = p.location().to_string();
    assert!(invite.starts_with("/invite/"));
    let pages: i64 =
        sqlx::query_scalar("SELECT count(*) FROM content_item WHERE status = 'published'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(pages, 4, "starter pages are published");
    let site: String = sqlx::query_scalar("SELECT origin FROM site")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(site, "https://portalder.gov");

    let p = b.get(&invite).await;
    assert!(p.html.contains("Join Port Alder"));
    let p = b
        .post(
            &invite,
            &[
                ("name", "Dana Okafor"),
                ("method", "password"),
                ("password", "short"),
            ],
        )
        .await;
    assert_eq!(p.status, StatusCode::BAD_REQUEST);
    assert!(p.html.contains("at least 12 characters"));
    let p = b
        .post(
            &invite,
            &[
                ("name", "Dana Okafor"),
                ("method", "password"),
                ("password", "correct horse battery"),
            ],
        )
        .await;
    assert_eq!(p.location(), "/sign-in/set-up");

    let p = b.get("/sign-in/set-up").await;
    assert!(p.html.contains("Secure your account"));
    let p = b.post("/sign-in/set-up/app", &[]).await;
    assert_eq!(p.location(), "/sign-in/set-up/app");
    let p = b.get("/sign-in/set-up/app").await;
    assert!(p.html.contains("<svg"), "QR code drawn server-side");
    let secret = base32_decode(between(
        &p.html,
        "<p class=\"secret\" aria-labelledby=\"secret-label\">",
        "</p>",
    ));
    let p = b
        .post("/sign-in/set-up/app/confirm", &[("code", "000000")])
        .await;
    assert_eq!(p.status, StatusCode::BAD_REQUEST);
    let p = b
        .post(
            "/sign-in/set-up/app/confirm",
            &[("code", &totp::code_at(&secret, now()))],
        )
        .await;
    assert_eq!(p.status, StatusCode::OK);
    assert_eq!(p.html.matches("<li>").count(), 10, "ten recovery codes");
    let recovery = between(&p.html, "<li>", "</li>").to_string();

    let p = b.get("/admin/account").await;
    assert_eq!(p.status, StatusCode::OK, "signed in: {}", p.location());
    assert!(p.html.contains("Authenticator app"));
    assert!(
        b.get("/install")
            .await
            .html
            .contains("Baseline is installed")
    );

    // Preferences, then sign out.
    let p = b
        .post(
            "/admin/account/preferences",
            &[("theme", "dark"), ("email_review", "on")],
        )
        .await;
    assert_eq!(p.location(), "/admin/account?done=prefs");
    let (theme, mention): (String, bool) =
        sqlx::query_as("SELECT theme, email_mention FROM account_preference")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!((theme.as_str(), mention), ("dark", false));
    let p = b.post("/sign-out", &[]).await;
    assert_eq!(p.location(), "/sign-in?signed_out=1");
    assert_eq!(
        b.get("/admin/account").await.location(),
        "/sign-in?next=%2Fadmin%2Faccount"
    );

    // Sign in: email first, then password, then a recovery code (the app's step is burned).
    let p = b
        .post(
            "/sign-in",
            &[("email", "Dana@Portalder.gov"), ("next", "/admin/account")],
        )
        .await;
    // The password step is drawn in answer to the post: the email never goes in an address.
    assert_eq!(p.status, StatusCode::OK);
    assert!(p.html.contains("dana@portalder.gov"));
    assert!(p.html.contains(r#"name="next" value="/admin/account""#));
    let p = b
        .post(
            "/sign-in/local",
            &[
                ("email", "dana@portalder.gov"),
                ("password", "wrong password!"),
                ("next", "/admin/account"),
            ],
        )
        .await;
    assert_eq!(p.status, StatusCode::UNAUTHORIZED);
    assert!(p.html.contains("do not match"));
    let p = b
        .post(
            "/sign-in/local",
            &[
                ("email", "dana@portalder.gov"),
                ("password", "correct horse battery"),
                ("next", "/admin/account"),
            ],
        )
        .await;
    assert_eq!(p.location(), "/sign-in/second-step?next=%2Fadmin%2Faccount");
    let p = b
        .post(
            "/sign-in/second-step",
            &[("code", "123456"), ("next", "/admin/account")],
        )
        .await;
    assert_eq!(p.status, StatusCode::UNAUTHORIZED);
    let p = b
        .post(
            "/sign-in/second-step",
            &[("recovery_code", &recovery), ("next", "/admin/account")],
        )
        .await;
    assert_eq!(p.location(), "/admin/account");
    assert_eq!(b.get("/admin/account").await.status, StatusCode::OK);
}

/// `next` only ever leads to a path on this site, and cross-site form posts are refused.
#[tokio::test]
async fn next_and_origin_are_checked() {
    let db = baseline::db::test_database().await;
    let mut b = Browser::new(db);
    let p = b
        .post(
            "/sign-in",
            &[("email", "a@example.org"), ("next", "//evil.example/x")],
        )
        .await;
    assert_eq!(p.status, StatusCode::OK);
    assert!(p.html.contains("a@example.org"));
    assert!(!p.html.contains("evil.example"));
    let p = b.get("/sign-in?next=https://evil.example/").await;
    assert!(!p.html.contains("evil.example"));
    let p = b
        .send(
            Method::POST,
            "/sign-in",
            &[("email", "a@example.org")],
            Some("https://evil.example"),
        )
        .await;
    assert_eq!(p.status, StatusCode::FORBIDDEN);
    // A signed-out admin page sends you to sign in and back.
    assert_eq!(
        b.get("/admin/settings/single-sign-on?new=1")
            .await
            .location(),
        "/sign-in?next=%2Fadmin%2Fsettings%2Fsingle-sign-on%3Fnew%3D1"
    );
    // Unknown admin pages: sign in first, then 404.
    assert_eq!(b.get("/admin/nope").await.status, StatusCode::SEE_OTHER);
}

/// QA: `/sign-in?next=/admin/x/hello/places` lands there, not on /admin, by every way in: the
/// email step, the passkey button, password + setting up the app, and password + a code. The
/// browser posts back what each page drew, so `next` is read from the HTML, not assumed.
#[tokio::test]
async fn sign_in_follows_next_by_every_way_in() {
    const NEXT: &str = "/admin/x/hello/places";
    const NEXT_ENC: &str = "%2Fadmin%2Fx%2Fhello%2Fplaces";
    let db = baseline::db::test_database().await;
    let id = dev::ensure_loadtest_admin(&db).await.unwrap();
    let pw = "correct horse battery";
    let hash =
        baseline::auth::crypto::hash_password(&argon2::Params::new(8, 1, 1, None).unwrap(), pw)
            .unwrap();
    sqlx::query("UPDATE person SET password_hash = $2 WHERE id = $1")
        .bind(id)
        .bind(hash)
        .execute(&db)
        .await
        .unwrap();
    let email: String = sqlx::query_scalar("SELECT email FROM person WHERE id = $1")
        .bind(id)
        .fetch_one(&db)
        .await
        .unwrap();
    let hidden_next = |html: &str| between(html, "name=\"next\" value=\"", "\"").to_string();

    // A signed-out visit sends you to sign in with next.
    let mut b = Browser::new(db.clone());
    assert_eq!(
        b.get(NEXT).await.location(),
        format!("/sign-in?next={NEXT_ENC}")
    );
    // Email first: the form and the "passkey or password" link both carry it.
    let p = b.get(&format!("/sign-in?next={NEXT}")).await;
    assert_eq!(hidden_next(&p.html), NEXT);
    assert!(
        p.html
            .contains(&format!("href=\"/sign-in/local?next={NEXT_ENC}\""))
    );
    let next = hidden_next(&p.html);
    let p = b
        .post("/sign-in", &[("email", &email), ("next", &next)])
        .await;
    assert_eq!(p.status, StatusCode::OK);
    // The passkey button goes there after the passkey (auth.js reads data-next).
    assert!(
        p.html.contains(&format!("data-next=\"{NEXT}\"")),
        "{}",
        p.html
    );
    assert!(!p.html.contains("data-next=\"/admin\""));
    let next = hidden_next(&p.html);

    // Password, then set up the app: the codes page continues there.
    let p = b
        .post(
            "/sign-in/local",
            &[("email", &email), ("password", pw), ("next", &next)],
        )
        .await;
    assert_eq!(p.location(), format!("/sign-in/set-up?next={NEXT_ENC}"));
    let p = b
        .post(&format!("/sign-in/set-up/app?next={NEXT_ENC}"), &[])
        .await;
    assert_eq!(p.location(), format!("/sign-in/set-up/app?next={NEXT_ENC}"));
    let p = b.get(&format!("/sign-in/set-up/app?next={NEXT_ENC}")).await;
    let secret = base32_decode(
        &between(
            &p.html,
            "<p class=\"secret\" aria-labelledby=\"secret-label\">",
            "</p>",
        )
        .replace(' ', ""),
    );
    let p = b
        .post(
            &format!("/sign-in/set-up/app/confirm?next={NEXT_ENC}"),
            &[("code", &totp::code_at(&secret, now()))],
        )
        .await;
    assert_eq!(p.status, StatusCode::OK, "{}", p.html);
    assert!(p.html.contains(&format!("href=\"{NEXT}\"")), "{}", p.html);

    // Signed out, and back with password + a code: straight there.
    b.post("/sign-out", &[]).await;
    let p = b.get(&format!("/sign-in/local?next={NEXT_ENC}")).await;
    let next = hidden_next(&p.html);
    let p = b
        .post(
            "/sign-in/local",
            &[("email", &email), ("password", pw), ("next", &next)],
        )
        .await;
    assert_eq!(
        p.location(),
        format!("/sign-in/second-step?next={NEXT_ENC}")
    );
    let p = b.get(p.location()).await;
    let next = hidden_next(&p.html);
    // The app's step for this window was used by the setup: the step after it.
    let p = b
        .post(
            "/sign-in/second-step",
            &[
                ("code", &totp::code_at(&secret, now() + 30)),
                ("next", &next),
            ],
        )
        .await;
    assert_eq!(p.location(), NEXT, "{}", p.html);

    // A path with markup in it is escaped wherever it is drawn: the form, the link, the button.
    let mut c = Browser::new(db.clone());
    let markup = "/admin/\"><script>alert(1)</script>";
    let p = c.get(&format!("/sign-in?next={}", enc(markup))).await;
    assert!(!p.html.contains("<script>alert(1)"), "{}", p.html);
    let p = c
        .post("/sign-in", &[("email", &email), ("next", markup)])
        .await;
    assert!(!p.html.contains("<script>alert(1)"), "{}", p.html);
    assert!(!p.html.contains("\"><script"), "{}", p.html);

    // Another site's address is never followed, by any step.
    for bad in [
        "//evil.example/x",
        "/\\evil.example",
        "https://evil.example/",
    ] {
        let p = c.get(&format!("/sign-in?next={}", enc(bad))).await;
        assert!(!p.html.contains("evil.example"), "{bad}");
        let p = c
            .post(
                "/sign-in/local",
                &[("email", &email), ("password", pw), ("next", bad)],
            )
            .await;
        assert_eq!(p.location(), "/sign-in/second-step", "{bad}");
    }
}

/// T12 and P12 with an administrator, and the 403 page for someone without settings access.
#[tokio::test]
async fn single_sign_on_screens() {
    let db = baseline::db::test_database().await;
    let mut b = Browser::new(db.clone());
    let id = dev::ensure_loadtest_admin(&db).await.unwrap();
    let cookie = dev::mint_session_cookie(&db, &AuthConfig::new(ORIGIN).unwrap(), id)
        .await
        .unwrap();
    let (k, v) = cookie.split_once('=').unwrap();
    b.jar.insert(k.into(), v.into());

    let p = b
        .post(
            "/admin/settings/single-sign-on",
            &[
                ("name", "Town staff accounts"),
                ("issuer_url", "https://login.example.org/v2.0"),
                ("client_id", "3f9a2c1e"),
                ("client_secret", "s3cret-4f2a"),
                ("email_domains", "portalder.gov, portalderschools.org"),
                ("sso_only", "on"),
            ],
        )
        .await;
    assert_eq!(p.status, StatusCode::SEE_OTHER, "{}", p.html);
    let edit = p.location().to_string();
    let p = b.get(&edit).await;
    assert!(p.html.contains("Editing: Town staff accounts"));
    assert!(
        p.html.contains("ends in 4f2a"),
        "secret is write-only, with a hint"
    );
    assert!(!p.html.contains("s3cret"));
    assert!(
        p.html
            .contains("http:/<wbr>/<wbr>localhost:8090/<wbr>sso/<wbr>callback"),
        "breaks only after / and ."
    );
    let provider: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM oidc_provider WHERE name = 'Town staff accounts'")
            .fetch_one(&db)
            .await
            .unwrap();

    // A wrong issuer address, by Save or by Test connection, is a form error: the summary links
    // to the field, the field is marked, and what was typed comes back (not the secret).
    for action in [
        "/admin/settings/single-sign-on",
        "/admin/settings/single-sign-on/test",
    ] {
        let p = b
            .post(
                action,
                &[
                    ("name", "Library staff"),
                    ("vendor", "Okta"),
                    ("issuer_url", "login dot example"),
                    ("client_id", "lib-77"),
                    ("client_secret", "typed-secret"),
                    ("email_domains", "library.portalder.gov"),
                ],
            )
            .await;
        assert!(p.status.is_client_error(), "{action}: {}", p.html);
        assert!(
            p.html.contains("href=\"#issuer_url\""),
            "{action}: summary links to the field"
        );
        assert!(
            between(&p.html, "id=\"issuer_url\"", ">").contains("aria-invalid=\"true\""),
            "{action}: the field is marked"
        );
        for typed in [
            "Library staff",
            "Okta",
            "login dot example",
            "lib-77",
            "library.portalder.gov",
        ] {
            assert!(
                p.html.contains(&format!("value=\"{typed}\"")),
                "{action}: kept {typed}"
            );
        }
        assert!(
            between(
                &p.html,
                "id=\"test-result\" aria-live=\"polite\">",
                "</div>"
            )
            .trim()
            .is_empty(),
            "{action}: no connection box"
        );
    }

    // An email on a claimed domain goes straight to the provider.
    let mut anon = Browser::new(db.clone());
    let p = anon
        .post("/sign-in", &[("email", "dana@portalder.gov")])
        .await;
    assert!(
        p.location()
            .starts_with(&format!("/api/v1/auth/oidc/{provider}/start?login_hint=")),
        "{}",
        p.location()
    );
    let p = anon.get("/sign-in?email=dana%40portalder.gov").await;
    assert!(
        p.html
            .contains("signs in with <span data-provider>Town staff accounts</span>")
    );

    // Saving with an empty secret keeps the saved one.
    let p = b
        .post(
            &format!("/admin/settings/single-sign-on/{provider}"),
            &[
                ("name", "Town staff"),
                ("issuer_url", "https://login.example.org/v2.0"),
                ("client_id", "3f9a2c1e"),
                ("client_secret", ""),
                ("email_domains", "portalder.gov"),
            ],
        )
        .await;
    assert_eq!(p.status, StatusCode::SEE_OTHER, "{}", p.html);
    let (secret, sso_only): (bool, bool) = sqlx::query_as(
        "SELECT client_secret_enc IS NOT NULL, sso_only FROM oidc_provider WHERE id = $1",
    )
    .bind(provider)
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(secret && !sso_only);

    // P12: add two rules, move one, save the mapping, check a person.
    // The Editor role is seeded by migration 0301.
    let (editor,): (uuid::Uuid,) = sqlx::query_as("SELECT id FROM role WHERE slug = 'editor'")
        .fetch_one(&db)
        .await
        .unwrap();
    let editor = editor.to_string();
    let rules = format!("/admin/people/role-mapping/{provider}/rules");
    let p = b
        .post(
            &format!("{rules}?op=add"),
            &[
                ("group", "WEB-Editors"),
                ("role", &editor),
                ("departments", "Parks, Public Works"),
            ],
        )
        .await;
    assert_eq!(p.status, StatusCode::SEE_OTHER, "{}", p.html);
    b.post(
        &format!("{rules}?op=add"),
        &[
            ("group", "WEB-Admins"),
            ("role", "01938a00-0000-7000-8000-000000000001"),
            ("departments", ""),
        ],
    )
    .await;
    b.post(&format!("{rules}?op=up&index=1"), &[]).await;
    let p = b
        .post(&format!("{rules}?op=add"), &[("group", "X"), ("role", "")])
        .await;
    assert_eq!(p.status, StatusCode::BAD_REQUEST);
    assert!(p.html.contains("Choose the role"));
    let p = b
        .post(
            &format!("/admin/people/role-mapping/{provider}"),
            &[("groups_claim", "roles"), ("default_role", &editor)],
        )
        .await;
    assert_eq!(p.status, StatusCode::SEE_OTHER);
    let p = b
        .get(&format!(
            "/admin/people/role-mapping?provider={provider}&check=nobody%40portalder.gov"
        ))
        .await;
    assert_eq!(p.status, StatusCode::OK);
    let first = p.html.find("WEB-Admins").unwrap();
    assert!(first < p.html.find("WEB-Editors").unwrap(), "moved up");
    assert!(
        p.html.contains("Would get 1 role"),
        "no groups: the default role"
    );
    let (claim, stale): (String, bool) =
        sqlx::query_as("SELECT groups_claim, remove_stale_roles FROM oidc_provider WHERE id = $1")
            .bind(provider)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!((claim.as_str(), stale), ("roles", false));

    // Someone without settings access gets the 403 page that names who can help.
    sqlx::query(
        "UPDATE person SET name = 'Priya Raman', email = 'priya@portalder.gov' WHERE id = $1",
    )
    .bind(id)
    .execute(&db)
    .await
    .unwrap();
    let pid = uuid::Uuid::now_v7();
    sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'person')")
        .bind(pid)
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO person (id, name, email, status) VALUES ($1, 'Luis', 'luis@example.org', 'active')")
        .bind(pid)
        .execute(&db)
        .await
        .unwrap();
    let mut luis = Browser::new(db.clone());
    let c = dev::mint_session_cookie(&db, &AuthConfig::new(ORIGIN).unwrap(), pid)
        .await
        .unwrap();
    let (k, v) = c.split_once('=').unwrap();
    luis.jar.insert(k.into(), v.into());
    let p = luis.get("/admin/settings/single-sign-on").await;
    assert_eq!(p.status, StatusCode::FORBIDDEN);
    assert!(p.html.contains("Ask Priya Raman"), "{}", p.html);
    assert_eq!(luis.get("/admin/nope").await.status, StatusCode::NOT_FOUND);
    assert_eq!(luis.get("/admin/account").await.status, StatusCode::OK);
}

/// Reset access: always "sent", and the link sets a password and goes to the second step.
#[tokio::test]
async fn reset_access_by_form() {
    let db = baseline::db::test_database().await;
    let mut b = Browser::new(db.clone());
    let p = b
        .post(
            "/reset",
            &[("what", "device"), ("email", "nobody@example.org")],
        )
        .await;
    assert_eq!(p.location(), "/reset?sent=1&what=device");
    assert!(b.get(p.location()).await.html.contains("recovery codes"));
    // G03 says how long the link lasts: 30 minutes.
    assert!(b.get("/reset").await.html.contains("works for 30 minutes"));
    let p = b.get("/reset/not-a-token").await;
    assert_eq!(p.status, StatusCode::GONE);
    assert!(p.html.contains("Ask for a new link"));
}

/// G02 without script: "Set up later" at sign-in, the admin switch that removes it, and turning
/// the app off from My account after the password again.
#[tokio::test]
async fn set_up_later_and_required_second_step() {
    let db = baseline::db::test_database().await;
    let id = dev::ensure_loadtest_admin(&db).await.unwrap();
    let pw = "correct horse battery";
    let hash =
        baseline::auth::crypto::hash_password(&argon2::Params::new(8, 1, 1, None).unwrap(), pw)
            .unwrap();
    sqlx::query("UPDATE person SET password_hash = $2 WHERE id = $1")
        .bind(id)
        .bind(hash)
        .execute(&db)
        .await
        .unwrap();
    let email: String = sqlx::query_scalar("SELECT email FROM person WHERE id = $1")
        .bind(id)
        .fetch_one(&db)
        .await
        .unwrap();

    let mut b = Browser::new(db.clone());
    let p = b
        .post(
            "/sign-in/local",
            &[
                ("email", &email),
                ("password", pw),
                ("next", "/admin/account"),
            ],
        )
        .await;
    assert_eq!(p.location(), "/sign-in/set-up?next=%2Fadmin%2Faccount");
    let p = b.get("/sign-in/set-up?next=%2Fadmin%2Faccount").await;
    assert!(p.html.contains("Set up later"), "{}", p.html);
    assert!(
        p.html
            .contains("You will be asked again next time you sign in.")
    );
    // One way at sign-in: no radio to choose it, straight to the steps.
    assert!(!p.html.contains("type=\"radio\""));
    assert!(p.html.contains("name=\"method\" value=\"totp\""));
    let p = b
        .post("/sign-in/set-up/later?next=%2Fadmin%2Faccount", &[])
        .await;
    assert_eq!(p.location(), "/admin/account");
    let p = b.get("/admin/account").await;
    assert_eq!(p.status, StatusCode::OK, "signed in");
    assert!(p.html.contains("Not set up."));

    // From My account it is "Add a second step", and Cancel goes back.
    let p = b.get("/admin/account/second-step").await;
    assert!(p.html.contains("Add a second step") && !p.html.contains("Secure your account"));
    assert!(
        p.html
            .contains("href=\"/admin/account\"><span class=\"btn-label\">Cancel")
    );
    assert!(!p.html.contains("Set up later"));

    // Add the app from My account, then turn it off: the password is asked again.
    let p = b.post("/admin/account/second-step/app", &[]).await;
    assert_eq!(p.location(), "/admin/account/second-step/app");
    let p = b.get("/admin/account/second-step/app").await;
    let secret = base32_decode(
        &between(
            &p.html,
            "<p class=\"secret\" aria-labelledby=\"secret-label\">",
            "</p>",
        )
        .replace(' ', ""),
    );
    let p = b
        .post(
            "/admin/account/second-step/app/confirm",
            &[("code", &totp::code_at(&secret, now()))],
        )
        .await;
    assert_eq!(p.status, StatusCode::OK, "{}", p.html);
    let p = b.get("/admin/account").await;
    assert!(p.html.contains("Turn off the app"));
    let p = b
        .post(
            "/admin/account/totp/remove",
            &[("totp_off_password", "not my password")],
        )
        .await;
    assert_eq!(p.status, StatusCode::BAD_REQUEST);
    assert!(p.html.contains("current password is not right"));
    assert!(p.html.contains("<details class=\"item-act wide\" open>"));
    let p = b
        .post("/admin/account/totp/remove", &[("totp_off_password", pw)])
        .await;
    assert_eq!(p.location(), "/admin/account?done=app-removed");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM totp")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(n, 0);

    // The admin switch: off by default; on removes "Set up later".
    let p = b.get("/admin/settings/single-sign-on").await;
    assert!(
        p.html
            .contains("Require a second step for all password accounts")
    );
    assert!(!between(&p.html, "id=\"require_second_step\"", ">").contains("checked"));
    let p = b
        .post(
            "/admin/settings/single-sign-on/passwords",
            &[("require_second_step", "on")],
        )
        .await;
    assert_eq!(
        p.location(),
        "/admin/settings/single-sign-on?done=passwords-on"
    );
    let mut b2 = Browser::new(db.clone());
    b2.post(
        "/sign-in/local",
        &[("email", &email), ("password", pw), ("next", "/admin")],
    )
    .await;
    let p = b2.get("/sign-in/set-up").await;
    assert!(p.html.contains("Secure your account"));
    assert!(!p.html.contains("Set up later"));
    assert!(
        p.html.contains(
            "This site requires a second step for everyone who signs in with a password."
        )
    );
    let p = b2.post("/sign-in/set-up/later", &[]).await;
    assert_eq!(p.location(), "/sign-in/set-up");
    assert_eq!(
        b2.get("/admin/account").await.status,
        StatusCode::SEE_OTHER,
        "still signed out"
    );
}
