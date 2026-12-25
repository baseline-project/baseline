//! The admin menu lists only the pages this person can open: each built-in page is checked
//! against its handler, permission by permission, and the Editor role's menu has no Extend.
// The manage build only: the public edition has none of this (docs/public-edition.md).
#![cfg(feature = "manage")]
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use baseline::{
    AppState, Config,
    admin::gate,
    auth::{AuthConfig, AuthState, ConsoleMailer, dev},
};
use baseline_ui::Section;
use sqlx::PgPool;
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

const ORIGIN: &str = "http://localhost:8090";
/// Content › Review queue (C14).
const REVIEW_QUEUE: &str = "/admin/content/review-queue";
/// The built-in Editor role (migrations/0301_content_roles.sql).
const EDITOR_ROLE: &str = "01938a00-0000-7000-8000-00000000e001";
/// Every permission a built-in page asks for, and some it doesn't.
const PERMISSIONS: &[&str] = &[
    "agents.connect",
    "agents.review",
    "audit.view",
    "content.delete",
    "content.edit",
    "content.publish",
    "content.review",
    "content.view",
    "forms.change",
    "forms.submissions.view",
    "media.delete",
    "media.edit",
    "media.upload",
    "media.view",
    "people.invite",
    "people.manage",
    "people.view",
    "reports.view",
    "settings.change",
    "structure.change",
];

async fn app() -> (Router, PgPool) {
    let db = baseline::db::test_database().await;
    baseline::content::seed::ensure_site(&db).await.unwrap();
    let mut cfg = AuthConfig::new(ORIGIN).unwrap();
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
    (baseline::routes::router(state), db)
}

/// An active person holding `role` on the site; returns their session cookie.
async fn person(db: &PgPool, name: &str, role: Uuid) -> String {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'person')")
        .bind(id)
        .execute(db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO person (id, name, email, status) VALUES ($1, $2, $3, 'active')")
        .bind(id)
        .bind(name)
        .bind(format!("{}@example.org", name.to_lowercase()))
        .execute(db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO principal_role (principal_id, role_id, site_id) VALUES ($1, $2, site_only())",
    )
    .bind(id)
    .bind(role)
    .execute(db)
    .await
    .unwrap();
    dev::mint_session_cookie(db, &AuthConfig::new(ORIGIN).unwrap(), id)
        .await
        .unwrap()
}

/// A person with a new role holding just `perms`.
async fn holding(db: &PgPool, name: &str, perms: &[&str]) -> String {
    let role = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO role (id, slug, name, description, permissions) VALUES ($1, $2, $2, '', $3)",
    )
    .bind(role)
    .bind(name)
    .bind(perms)
    .execute(db)
    .await
    .unwrap();
    person(db, name, role).await
}

async fn get(app: &Router, cookie: &str, path: &str) -> (StatusCode, String) {
    let res = app
        .clone()
        .oneshot(
            Request::get(path)
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 24)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The main menu's HTML.
fn menu(html: &str) -> &str {
    let at = html.find("aria-label=\"Main\"").expect("a main menu");
    &html[at..at + html[at..].find("</nav>").unwrap()]
}

/// With each permission alone (and none), a page is in the menu exactly when its handler lets
/// you in: `gate::page_permissions` can't drift from the handlers' own checks.
#[tokio::test]
async fn every_menu_page_is_listed_exactly_when_it_opens() {
    let (app, db) = app().await;
    let mut sets: Vec<&[&str]> = vec![&[]];
    sets.extend(PERMISSIONS.iter().map(std::slice::from_ref));
    for (i, set) in sets.into_iter().enumerate() {
        let cookie = holding(&db, &format!("probe{i}"), set).await;
        for s in Section::ALL {
            for &page in s.pages() {
                let href = s.page_href(page);
                let listed = gate::may_open(s, page, &|q| set.contains(&q));
                let (status, _) = get(&app, &cookie, &href).await;
                if listed {
                    assert_ne!(status, StatusCode::FORBIDDEN, "{href} listed for {set:?}");
                } else {
                    // Not listed: refused.
                    assert_ne!(status, StatusCode::OK, "{href} left out for {set:?}");
                }
                // The review queue (C14) is a page of its own, not an item called
                // "review-queue": it opens for exactly the people its menu entry is shown to.
                if href == REVIEW_QUEUE {
                    let want = if listed {
                        StatusCode::OK
                    } else {
                        StatusCode::FORBIDDEN
                    };
                    assert_eq!(status, want, "{href} for {set:?}");
                }
            }
        }
    }
}

/// QA: the Editor role has no `ext.*` or settings permission, so no Extend in the menu.
#[tokio::test]
async fn an_editor_sees_no_extend_and_an_admin_does() {
    let (app, db) = app().await;
    let editor = person(&db, "Edie", EDITOR_ROLE.parse().unwrap()).await;
    let (status, html) = get(&app, &editor, "/admin/content").await;
    assert_eq!(status, StatusCode::OK);
    let m = menu(&html);
    assert!(!m.contains("href=\"/admin/extend"), "{m}");
    assert!(!m.contains(">Extend<"), "{m}");
    assert!(!m.contains("href=\"/admin/settings"), "{m}");
    assert!(m.contains("href=\"/admin/content\""), "{m}");
    // Every link drawn opens.
    for href in m
        .split("href=\"")
        .skip(1)
        .map(|r| &r[..r.find('"').unwrap()])
    {
        let (s, _) = get(&app, &editor, href).await;
        assert_ne!(s, StatusCode::FORBIDDEN, "{href}");
    }
    // The review queue among them: the page, with its own entry marked in the menu.
    assert!(m.contains(&format!("href=\"{REVIEW_QUEUE}\"")), "{m}");
    let (s, html) = get(&app, &editor, REVIEW_QUEUE).await;
    assert_eq!(s, StatusCode::OK, "{html}");
    assert!(html.contains("<h1>Review queue</h1>"), "{html}");
    assert!(
        menu(&html).contains(&format!("href=\"{REVIEW_QUEUE}\" aria-current=\"page\"")),
        "{html}"
    );
    // The 403 page is still there for the address itself.
    assert_eq!(
        get(&app, &editor, "/admin/extend").await.0,
        StatusCode::FORBIDDEN
    );

    let admin_id = dev::ensure_loadtest_admin(&db).await.unwrap();
    let admin = dev::mint_session_cookie(&db, &AuthConfig::new(ORIGIN).unwrap(), admin_id)
        .await
        .unwrap();
    let (_, html) = get(&app, &admin, "/admin/content").await;
    let m = menu(&html);
    assert!(m.contains("href=\"/admin/extend\""), "{m}");
    assert!(m.contains("href=\"/admin/extend/updates\""), "{m}");
}
