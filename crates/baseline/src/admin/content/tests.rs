//! The Content screens end to end against a real Postgres (`db::test_database`: a throwaway
//! database per test, every migration applied), through the router with form posts.

use crate::AppState;
use crate::content::seed;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

struct App {
    router: Router,
    editor: Uuid,
}

async fn app(db: PgPool) -> App {
    seed::ensure_site(&db).await.unwrap();
    let state = AppState {
        db,
        config: std::sync::Arc::new(crate::Config {
            bind: "127.0.0.1:0".into(),
            database_url: String::new(),
            origin: "http://localhost".into(),
            allow_unsigned_extensions: false,
        }),
        auth: crate::auth::AuthState::for_tests("http://localhost"),
    };
    App {
        router: crate::routes::router(state),
        editor: Uuid::now_v7(),
    }
}

fn enc(s: &str) -> String {
    super::fmt::q(s)
}

impl App {
    /// (status, Location, body)
    async fn send(
        &self,
        method: &str,
        uri: &str,
        form: &[(&str, &str)],
    ) -> (StatusCode, String, String) {
        let body: String = form
            .iter()
            .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
            .collect::<Vec<_>>()
            .join("&");
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(
                crate::content::actor::PRINCIPAL_HEADER,
                self.editor.to_string(),
            )
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(body))
            .unwrap();
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let loc = res
            .headers()
            .get(header::LOCATION)
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 22)
            .await
            .unwrap();
        (status, loc, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn get(&self, uri: &str) -> String {
        let (s, _, body) = self.send("GET", uri, &[]).await;
        assert_eq!(s, StatusCode::OK, "GET {uri}: {body}");
        body
    }

    /// The edit form's hidden fields: base revision and each section's id and type.
    async fn hidden(&self, id: &str) -> Vec<(String, String)> {
        let html = self.get(&format!("/admin/content/{id}")).await;
        let mut out = Vec::new();
        for part in html.split("<input type=\"hidden\" name=\"").skip(1) {
            let (name, rest) = part.split_once('"').unwrap();
            let value = rest
                .split("value=\"")
                .nth(1)
                .unwrap()
                .split('"')
                .next()
                .unwrap();
            out.push((name.to_string(), value.to_string()));
        }
        out
    }

    async fn post_edit(&self, id: &str, extra: &[(&str, &str)]) -> (StatusCode, String, String) {
        let hidden = self.hidden(id).await;
        let mut form: Vec<(&str, &str)> = hidden
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        form.extend_from_slice(extra);
        self.send("POST", &format!("/admin/content/{id}"), &form)
            .await
    }
}

#[tokio::test]
async fn signed_out_goes_to_sign_in() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    let res = a
        .router
        .clone()
        .oneshot(
            Request::get("/admin/content?status=draft")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        res.headers()[header::LOCATION],
        "/sign-in?next=%2Fadmin%2Fcontent%3Fstatus%3Ddraft"
    );
}

#[tokio::test]
async fn create_edit_check_and_publish() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    let (s, loc, _) = a
        .send(
            "POST",
            "/admin/content/new/page",
            &[("v.title", "Apply for a building permit")],
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    // New items open in the inline editor (inline by default); the form is the fallback.
    let id = loc
        .trim_start_matches("/admin/content/")
        .split(['?', '/'])
        .next()
        .unwrap()
        .to_string();
    assert_eq!(loc, format!("/admin/content/{id}/edit?done=create"));
    let html = a.get(&loc).await;
    assert!(html.contains("Created as a draft."));
    let html = a.get(&format!("/admin/content/{id}")).await;
    assert!(html.contains("Page head") && html.contains("name=\"s.1.type\" value=\"text\""));

    // A title is required even in a draft: the form comes back with the message beside it.
    let (s, _, html) = a.post_edit(&id, &[("v.title", ""), ("op", "save")]).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(html.contains("aria-invalid=\"true\""), "{html}");

    // Add a section, then move it up: plain form posts.
    let (s, loc, _) = a
        .post_edit(
            &id,
            &[
                ("v.title", "Apply for a building permit"),
                ("s.1.body", "Most work needs a permit."),
                ("op", "add:steps"),
            ],
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(loc.contains("done=add#s-"), "{loc}");
    let (_, loc, _) = a
        .post_edit(
            &id,
            &[
                ("v.title", "Apply for a building permit"),
                ("s.1.body", "Most work needs a permit."),
                ("s.2.steps", "Check\nApply"),
                ("op", "up:2"),
            ],
        )
        .await;
    assert!(loc.contains("done=up"), "{loc}");
    let hidden = a.hidden(&id).await;
    let s1 = hidden.iter().find(|(k, _)| k == "s.1.type").unwrap();
    assert_eq!(s1.1, "steps");

    // A heading that skips a level and "click here": the check blocks sending for review.
    let (_, loc, _) = a
        .post_edit(
            &id,
            &[
                ("v.title", "Apply for a building permit"),
                ("s.1.steps", "Check\nApply"),
                (
                    "s.2.body",
                    "Most work needs a permit.\n\n#### Fees\n\n[Click here](/fees).",
                ),
                ("op", "submit"),
            ],
        )
        .await;
    assert!(loc.contains("blocked=submit&n=2"), "{loc}");
    let html = a.get(&format!("/admin/content/{id}")).await;
    assert!(html.contains("2 accessibility problems on this page"));
    assert!(html.contains("Send for review: fix 2 first"));
    assert!(html.contains("Heading skips a level"));
    let status: String = sqlx::query_scalar("SELECT status FROM content_item WHERE id = $1::uuid")
        .bind(&id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(status, "draft");

    // Fixed: publishing goes through, and the page's check is stored for R04.
    let (_, loc, _) = a
        .post_edit(
            &id,
            &[
                ("v.title", "Apply for a building permit"),
                ("s.1.heading", "How to apply"),
                ("s.1.steps", "Check\nApply"),
                (
                    "s.2.body",
                    "Most work needs a permit.\n\n## Fees\n\n[See the fee table](/fees).",
                ),
                ("op", "publish"),
            ],
        )
        .await;
    assert!(loc.contains("done=publish"), "{loc}");
    let checked: i64 =
        sqlx::query_scalar("SELECT count(*) FROM a11y_page_check WHERE item_id = $1::uuid")
            .bind(&id)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(checked, 1);
    let report = a.get("/admin/reports/accessibility").await;
    assert!(report.contains("Accessibility checks"));

    // Nothing changed: no new revision.
    let before: i32 =
        sqlx::query_scalar("SELECT revision_count FROM content_item WHERE id = $1::uuid")
            .bind(&id)
            .fetch_one(&db)
            .await
            .unwrap();
    let hidden = a.hidden(&id).await;
    let html = a.get(&format!("/admin/content/{id}")).await;
    assert!(html.contains("How to apply"));
    // Editors see the stored HTML as text, never as tags (CHECK-wave2 blocker 2).
    assert!(html.contains("## Fees"), "formatted text shows as text");
    assert!(!html.contains("&lt;h2&gt;") && !html.contains("&lt;p&gt;"));
    let stored: String = sqlx::query_scalar(
        "SELECT r.sections->2->'values'->>'body' FROM content_item i
           JOIN content_revision r ON r.id = i.latest_revision_id WHERE i.id = $1::uuid",
    )
    .bind(&id)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(
        stored,
        "<p>Most work needs a permit.</p><h2>Fees</h2><p><a href=\"/fees\">See the fee table</a>.</p>"
    );
    let mut form: Vec<(&str, &str)> = hidden
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    form.extend([
        ("v.title", "Apply for a building permit"),
        ("s.1.heading", "How to apply"),
        ("s.1.steps", "Check\nApply"),
        (
            "s.2.body",
            "Most work needs a permit.\n\n## Fees\n\n[See the fee table](/fees).",
        ),
        ("op", "save"),
    ]);
    let (_, loc, _) = a.send("POST", &format!("/admin/content/{id}"), &form).await;
    assert!(loc.contains("done=same"), "{loc}");
    let after: i32 =
        sqlx::query_scalar("SELECT revision_count FROM content_item WHERE id = $1::uuid")
            .bind(&id)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(before, after);

    // Every other screen draws for it.
    for uri in [
        format!("/admin/content/{id}/settings"),
        format!("/admin/content/{id}/revisions"),
        format!("/admin/content/{id}/revisions?from=1&restore=1"),
        "/admin/content".to_string(),
        "/admin/content/new".to_string(),
        format!("/admin/content?confirm=publish&ids={id}"),
    ] {
        a.get(&uri).await;
    }
}

#[tokio::test]
async fn bulk_trash_restore_and_delete() {
    let db = crate::db::test_database().await;
    let a = app(db.clone()).await;
    let mut ids = Vec::new();
    for t in ["One", "Two"] {
        let (_, loc, _) = a
            .send("POST", "/admin/content/new/page", &[("v.title", t)])
            .await;
        ids.push(
            loc.trim_start_matches("/admin/content/")
                .split(['?', '/'])
                .next()
                .unwrap()
                .to_string(),
        );
    }
    let confirm = a
        .get(&format!(
            "/admin/content?confirm=trash&ids={}&ids={}",
            ids[0], ids[1]
        ))
        .await;
    assert!(confirm.contains("Delete 2 items?"));
    let (s, loc, _) = a
        .send(
            "POST",
            "/admin/content/bulk",
            &[
                ("op", "trash"),
                ("back", ""),
                ("ids", &ids[0]),
                ("ids", &ids[1]),
            ],
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert_eq!(loc, "/admin/content?done=trash&ok=2&failed=0");
    let trash = a.get("/admin/content/trash").await;
    assert!(trash.contains("One") && trash.contains("Two"));
    let confirm = a
        .get(&format!("/admin/content/trash?delete={}", ids[0]))
        .await;
    assert!(confirm.contains("Delete for good?"));
    a.send(
        "POST",
        &format!("/admin/content/trash/{}/delete", ids[0]),
        &[],
    )
    .await;
    a.send(
        "POST",
        &format!("/admin/content/trash/{}/restore", ids[1]),
        &[],
    )
    .await;
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM content_item WHERE trashed_at IS NULL")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(left, 1);
}

#[tokio::test]
async fn missing_permissions_show_x03() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    let (_, loc, _) = a
        .send("POST", "/admin/content/new/page", &[("v.title", "Permits")])
        .await;
    let id = loc
        .trim_start_matches("/admin/content/")
        .split(['?', '/'])
        .next()
        .unwrap()
        .to_string();
    let as_ = |perms: &'static str, method: &'static str, uri: String, body: &'static str| {
        let router = a.router.clone();
        let editor = a.editor;
        async move {
            let req = Request::builder()
                .method(method)
                .uri(uri)
                .header(crate::content::actor::PRINCIPAL_HEADER, editor.to_string())
                .header(crate::content::actor::PERMISSIONS_HEADER, perms)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap();
            let res = router.oneshot(req).await.unwrap();
            let status = res.status();
            let bytes = axum::body::to_bytes(res.into_body(), 1 << 22)
                .await
                .unwrap();
            (status, String::from_utf8_lossy(&bytes).into_owned())
        }
    };
    // Without content.view: the list is an X03 page, not JSON.
    let (s, html) = as_("people.view", "GET", "/admin/content".into(), "").await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert!(
        html.contains("You cannot see content") && html.contains("content.view"),
        "{html}"
    );
    // A viewer sees the list without the New content button, and can't open the new form.
    let (s, html) = as_("content.view", "GET", "/admin/content".into(), "").await;
    assert_eq!(s, StatusCode::OK);
    assert!(!html.contains("href=\"/admin/content/new\""));
    let (s, html) = as_("content.view", "GET", "/admin/content/new".into(), "").await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert!(html.contains("You cannot change content"));
    // An editor's form has no Publish; posting publish anyway is refused by the service.
    let (s, html) = as_(
        "content.view,content.edit",
        "GET",
        format!("/admin/content/{id}"),
        "",
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(!html.contains("value=\"publish\""));
    let (s, html) = as_(
        "content.view,content.edit",
        "POST",
        format!("/admin/content/{id}"),
        "v.title=Permits&op=publish",
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert!(html.contains("You cannot publish"), "{html}");
    // Deleting for good needs content.delete.
    let (s, _) = as_(
        "content.view,content.edit,content.publish",
        "POST",
        format!("/admin/content/trash/{id}/delete"),
        "",
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

/// Inline by default: a new item asks only for its title (its address is made from it), then
/// opens on the page. C09 has Preview: it saves, then shows the saved draft as visitors see it,
/// with the way back to the form.
#[tokio::test]
async fn new_items_ask_only_the_title_and_the_form_previews() {
    let db = crate::db::test_database().await;
    let a = app(db).await;
    let html = a.get("/admin/content/new/page").await;
    assert!(html.contains("name=\"v.title\""), "{html}");
    assert!(!html.contains("name=\"v.summary\""), "{html}");
    assert!(html.contains("type the rest on the page"));

    let (_, loc, _) = a
        .send(
            "POST",
            "/admin/content/new/page",
            &[("v.title", "Dog licences")],
        )
        .await;
    let id = loc
        .trim_start_matches("/admin/content/")
        .split('/')
        .next()
        .unwrap()
        .to_string();
    let form = a.get(&format!("/admin/content/{id}")).await;
    assert!(form.contains("name=\"op\" value=\"preview\""), "{form}");
    let (s, loc, _) = a
        .post_edit(
            &id,
            &[("v.title", "Dog and cat licences"), ("op", "preview")],
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert_eq!(
        loc,
        format!("/admin/content/{id}/preview?from=form&saved=1")
    );
    let pv = a.get(&loc).await;
    assert!(
        pv.contains("Dog and cat licences"),
        "saved before the preview"
    );
    assert!(pv.contains(&format!(
        "href=\"/admin/content/{id}\" aria-label=\"Back to the form\""
    )));
    let pv = a.get(&format!("/admin/content/{id}/preview")).await;
    assert!(pv.contains("aria-label=\"Back to the editor\""));
}
