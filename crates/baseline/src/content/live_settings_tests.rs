//! A live page's own settings (finding 2026-12-25-baseline-live-settings-need-only-content-edit).
//!
//! A page's address, title for search and sharing image are the item's, not a revision's:
//! visitors see a change at once. So on a page that is live (or scheduled) changing one needs
//! `content.publish`, wherever the change comes from: the JSON API, the page settings form,
//! the bulk move. A page nobody has published stays `content.edit`'s, and sending the values
//! that are already stored is refused nowhere. (Agents and approvals: `tests/agents.rs`.)

use crate::AppState;
use crate::content::seed;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

/// May create and change content, not publish it.
pub(crate) const EDITOR: &str = "content.view,content.edit";
pub(crate) const PUBLISHER: &str = "content.view,content.edit,content.publish";

pub(crate) struct App {
    pub(crate) router: Router,
    pub(crate) db: PgPool,
    /// The person the limited calls are made as.
    pub(crate) who: Uuid,
}

pub(crate) struct Res {
    pub(crate) status: StatusCode,
    pub(crate) location: String,
    pub(crate) content_type: String,
    pub(crate) body: String,
}

impl Res {
    pub(crate) fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
}

pub(crate) async fn app() -> App {
    let db = crate::db::test_database().await;
    seed::ensure_site(&db).await.unwrap();
    let state = AppState {
        db: db.clone(),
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
        db,
        who: Uuid::now_v7(),
    }
}

impl App {
    /// `perms`: the caller's permissions (comma separated); `None` is a visitor, with no
    /// principal at all.
    pub(crate) async fn send(
        &self,
        perms: Option<&str>,
        method: &str,
        uri: &str,
        body: Option<(&str, String)>,
    ) -> Res {
        let mut r = Request::builder().method(method).uri(uri);
        if let Some(p) = perms {
            r = r
                .header(
                    crate::content::actor::PRINCIPAL_HEADER,
                    self.who.to_string(),
                )
                .header(crate::content::actor::PERMISSIONS_HEADER, p);
        }
        let body = match body {
            Some((ct, b)) => {
                r = r.header(header::CONTENT_TYPE, ct);
                Body::from(b)
            }
            None => Body::empty(),
        };
        let res = self
            .router
            .clone()
            .oneshot(r.body(body).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let head = |k| {
            res.headers()
                .get(k)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned()
        };
        let (location, content_type) = (head(header::LOCATION), head(header::CONTENT_TYPE));
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        Res {
            status,
            location,
            content_type,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    pub(crate) async fn api(
        &self,
        perms: &str,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> Res {
        self.send(
            Some(perms),
            method,
            uri,
            body.map(|b| ("application/json", b.to_string())),
        )
        .await
    }

    /// As someone with every permission; the call must succeed.
    pub(crate) async fn ok(&self, method: &str, uri: &str, body: Option<Value>) -> Value {
        let r = self.api("*", method, uri, body).await;
        assert!(
            r.status.is_success(),
            "{method} {uri}: {} {}",
            r.status,
            r.body
        );
        r.json()
    }

    pub(crate) async fn get(&self, perms: &str, uri: &str) -> Res {
        self.send(Some(perms), "GET", uri, None).await
    }

    pub(crate) async fn form(&self, perms: &str, uri: &str, form: &str) -> Res {
        self.send(
            Some(perms),
            "POST",
            uri,
            Some(("application/x-www-form-urlencoded", form.to_owned())),
        )
        .await
    }

    /// A public page, as a visitor.
    pub(crate) async fn visit(&self, path: &str) -> Res {
        self.send(None, "GET", path, None).await
    }

    pub(crate) async fn draft(&self, title: &str, path: &str) -> String {
        let item = self
            .ok(
                "POST",
                "/api/v1/content",
                Some(
                    json!({"type": "page", "path": path, "values": {"title": title},
                            "sections": []}),
                ),
            )
            .await;
        item["id"].as_str().unwrap().to_owned()
    }

    pub(crate) async fn published(&self, title: &str, path: &str) -> String {
        let id = self.draft(title, path).await;
        self.ok(
            "POST",
            &format!("/api/v1/content/{id}/transitions"),
            Some(json!({"action": "publish"})),
        )
        .await;
        id
    }

    /// An image in the media library.
    pub(crate) async fn image(&self, name: &str) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO media (id, site_id, kind, filename, mime, ext, size, sha256, width, height, alt_text, uploaded_by)
             VALUES ($1, (SELECT id FROM site LIMIT 1), 'image', $2, 'image/jpeg', 'jpg', 10, $3, 1200, 630, 'The harbour', $4)",
        )
        .bind(id)
        .bind(name)
        .bind(format!("{:064x}", id.as_u128()))
        .bind(self.who)
        .execute(&self.db)
        .await
        .unwrap();
        id
    }

    /// (address, title for search, sharing image) as stored.
    async fn stored(&self, id: &str) -> (String, String, Option<Uuid>) {
        sqlx::query_as(
            "SELECT path, search_title, share_image FROM content_item WHERE id = $1::uuid",
        )
        .bind(id)
        .fetch_one(&self.db)
        .await
        .unwrap()
    }

    pub(crate) async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(&self.db).await.unwrap()
    }
}

/// A refusal in the API's problem format that names the permission.
fn refused(r: &Res, what: &str) {
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{what}: {}", r.body);
    assert_eq!(r.content_type, "application/problem+json", "{what}");
    let p = r.json();
    assert_eq!(p["type"], "forbidden", "{what}: {p}");
    let detail = p["detail"].as_str().unwrap_or_default();
    assert!(detail.contains("content.publish"), "{what}: {p}");
    assert!(detail.contains(what), "{what}: {p}");
}

/// The value of the form's hidden `base` field.
pub(crate) fn base_of(html: &str) -> String {
    let at = html.find("name=\"base\" value=\"").expect("the base field") + 19;
    html[at..at + 36].to_owned()
}

#[tokio::test]
async fn an_editor_cannot_change_a_live_pages_settings_through_the_api() {
    let a = app().await;
    let id = a.published("Winter parking", "/winter").await;
    let pic = a.image("harbour.jpg").await;
    let before = a.visit("/winter").await;
    assert_eq!(before.status, StatusCode::OK);
    assert!(
        before.body.contains("<title>Winter parking"),
        "{}",
        before.body
    );
    let settings = format!("/api/v1/content/{id}/settings");

    let r = a
        .api(
            EDITOR,
            "PATCH",
            &settings,
            Some(json!({"search_title": "Anything"})),
        )
        .await;
    refused(&r, "title for search");
    let r = a
        .api(
            EDITOR,
            "PATCH",
            &settings,
            Some(json!({"share_image": pic})),
        )
        .await;
    refused(&r, "sharing image");
    // Refused before the image is looked up: the answer is the same for one that is not there.
    let r = a
        .api(
            EDITOR,
            "PATCH",
            &settings,
            Some(json!({"share_image": Uuid::now_v7()})),
        )
        .await;
    refused(&r, "sharing image");
    // And before the title is measured.
    let r = a
        .api(
            EDITOR,
            "PATCH",
            &settings,
            Some(json!({"search_title": "x".repeat(61), "share_image": pic})),
        )
        .await;
    refused(&r, "title for search and sharing image");
    let r = a
        .api(
            EDITOR,
            "PUT",
            &format!("/api/v1/content/{id}/path"),
            Some(json!({"path": "/elsewhere"})),
        )
        .await;
    refused(&r, "address");
    assert!(
        r.json()["detail"].as_str().unwrap().contains("is live"),
        "{}",
        r.body
    );

    // Nothing changed: the stored values, the page visitors get, no redirect, no audit entry.
    assert_eq!(a.stored(&id).await, ("/winter".into(), String::new(), None));
    let after = a.visit("/winter").await;
    assert_eq!(after.status, StatusCode::OK);
    assert_eq!(after.body, before.body, "the live page is as it was");
    assert_eq!(a.visit("/elsewhere").await.status, StatusCode::NOT_FOUND);
    assert_eq!(a.count("SELECT count(*) FROM redirect").await, 0);
    assert_eq!(
        a.count(
            "SELECT count(*) FROM audit_event
              WHERE action IN ('content.settings', 'content.change_path')"
        )
        .await,
        0
    );

    // Someone who may publish changes all three, and visitors see them.
    let r = a
        .api(
            PUBLISHER,
            "PATCH",
            &settings,
            Some(json!({"search_title": "Winter parking rules", "share_image": pic})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = a
        .api(
            PUBLISHER,
            "PUT",
            &format!("/api/v1/content/{id}/path"),
            Some(json!({"path": "/parking/winter"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let live = a.visit("/parking/winter").await;
    assert!(
        live.body.contains("<title>Winter parking rules</title>"),
        "{}",
        live.body
    );
    assert!(live.body.contains("property=\"og:image\""), "{}", live.body);
    let old = a.visit("/winter").await;
    assert_eq!(old.status, StatusCode::MOVED_PERMANENTLY);
    assert_eq!(old.location, "/parking/winter");
}

#[tokio::test]
async fn an_editor_changes_the_settings_of_a_page_nobody_has_published() {
    let a = app().await;
    let id = a.draft("Spring cleanup", "/spring").await;
    let pic = a.image("broom.jpg").await;
    let r = a
        .api(
            EDITOR,
            "PATCH",
            &format!("/api/v1/content/{id}/settings"),
            Some(json!({"search_title": "Spring cleanup week", "share_image": pic})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = a
        .api(
            EDITOR,
            "PUT",
            &format!("/api/v1/content/{id}/path"),
            Some(json!({"path": "/cleanup"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = a
        .api(
            EDITOR,
            "POST",
            "/api/v1/content/move",
            Some(json!({"ids": [id], "parent": "/services"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["items"][0]["error"], "");
    assert_eq!(
        a.stored(&id).await,
        (
            "/services/cleanup".into(),
            "Spring cleanup week".into(),
            Some(pic)
        )
    );
    // The same through the page settings form, which offers the fields to them.
    let page = a
        .get(EDITOR, &format!("/admin/content/{id}/settings"))
        .await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("name=\"path\""), "{}", page.body);
    assert!(page.body.contains("name=\"search_title\""));
    assert!(page.body.contains("name=\"share_image\""));
    assert!(!page.body.contains("Only people who can publish"));
    let r = a
        .form(
            EDITOR,
            &format!("/admin/content/{id}/settings"),
            &format!(
                "base={}&path=%2Fservices%2Fspring&search_title=Cleanup+week&share_image=",
                base_of(&page.body)
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(
        a.stored(&id).await,
        ("/services/spring".into(), "Cleanup week".into(), None)
    );
    // Once it is live, they no longer can.
    a.ok(
        "POST",
        &format!("/api/v1/content/{id}/transitions"),
        Some(json!({"action": "publish"})),
    )
    .await;
    let r = a
        .api(
            EDITOR,
            "PATCH",
            &format!("/api/v1/content/{id}/settings"),
            Some(json!({"search_title": "Changed after it went live"})),
        )
        .await;
    refused(&r, "title for search");
}

#[tokio::test]
async fn sending_what_is_stored_is_not_refused() {
    let a = app().await;
    let id = a.published("Winter parking", "/winter").await;
    let pic = a.image("harbour.jpg").await;
    a.ok(
        "PATCH",
        &format!("/api/v1/content/{id}/settings"),
        Some(json!({"search_title": "Winter parking rules", "share_image": pic})),
    )
    .await;
    let before = a.visit("/winter").await.body;

    // The API: the same values, the title with stray spaces, each alone and together.
    for body in [
        json!({"search_title": "Winter parking rules"}),
        json!({"search_title": "  Winter  parking rules "}),
        json!({"share_image": pic}),
        json!({"search_title": "Winter parking rules", "share_image": pic}),
        json!({}),
    ] {
        let r = a
            .api(
                EDITOR,
                "PATCH",
                &format!("/api/v1/content/{id}/settings"),
                Some(body.clone()),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{body}: {}", r.body);
    }
    for path in ["/winter", "winter/", "/Winter"] {
        let r = a
            .api(
                EDITOR,
                "PUT",
                &format!("/api/v1/content/{id}/path"),
                Some(json!({"path": path})),
            )
            .await;
        // An address that is not well formed is its own problem (422), never a refusal.
        assert_ne!(r.status, StatusCode::FORBIDDEN, "{path}: {}", r.body);
    }
    let r = a
        .api(
            EDITOR,
            "PUT",
            &format!("/api/v1/content/{id}/path"),
            Some(json!({"path": "/winter"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // A move to where it already is.
    let r = a
        .api(
            EDITOR,
            "POST",
            "/api/v1/content/move",
            Some(json!({"ids": [id], "parent": "/"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["items"][0]["error"], "", "{}", r.body);

    // The form, with every field as the screen of someone who may publish would send it.
    let page = a
        .get(EDITOR, &format!("/admin/content/{id}/settings"))
        .await;
    let base = base_of(&page.body);
    let r = a
        .form(
            EDITOR,
            &format!("/admin/content/{id}/settings"),
            &format!(
                "base={base}&path=%2Fwinter&status=&publish_on=&publish_time=&unpublish_on=\
                 &unpublish_time=&search_title=Winter+parking+rules&share_image={pic}"
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(r.location, format!("/admin/content/{id}/settings?done=1"));
    // And what they may change is saved alongside: the description, as a new draft revision.
    let r = a
        .form(
            EDITOR,
            &format!("/admin/content/{id}/settings"),
            &format!(
                "base={base}&path=%2Fwinter&search_title=Winter+parking+rules&share_image={pic}\
                 &summary=Where+to+park+when+it+snows."
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let item = a.ok("GET", &format!("/api/v1/content/{id}"), None).await;
    assert_eq!(item["latest_revision"]["number"], 2, "{item}");
    assert_eq!(item["published_revision"]["number"], 1);

    assert_eq!(
        a.stored(&id).await,
        ("/winter".into(), "Winter parking rules".into(), Some(pic))
    );
    assert_eq!(a.visit("/winter").await.body, before);
    assert_eq!(a.count("SELECT count(*) FROM redirect").await, 0);
}

#[tokio::test]
async fn the_settings_form_shows_a_live_pages_fields_read_only() {
    let a = app().await;
    let id = a.published("Winter parking", "/winter").await;
    let pic = a.image("harbour.jpg").await;
    let other = a.image("other.jpg").await;
    a.ok(
        "PATCH",
        &format!("/api/v1/content/{id}/settings"),
        Some(json!({"search_title": "Winter parking rules", "share_image": pic})),
    )
    .await;
    let before = a.visit("/winter").await.body;
    let uri = format!("/admin/content/{id}/settings");
    const HINT: &str = "Only people who can publish can change this on a live page.";

    // Someone who may publish gets the fields as before.
    let page = a.get(PUBLISHER, &uri).await;
    assert_eq!(page.status, StatusCode::OK);
    for field in ["path", "search_title", "share_image"] {
        assert!(
            page.body.contains(&format!("name=\"{field}\"")),
            "{field}: {}",
            page.body
        );
    }
    assert!(!page.body.contains(HINT) && !page.body.contains(" readonly"));
    assert!(page.body.contains("Change image") && page.body.contains("Remove"));

    // An editor sees the values, cannot change them, and is told why, once per field.
    let page = a.get(EDITOR, &uri).await;
    assert_eq!(page.status, StatusCode::OK);
    for field in ["path", "search_title", "share_image"] {
        assert!(
            !page.body.contains(&format!("name=\"{field}\"")),
            "{field} is not part of the form: {}",
            page.body
        );
    }
    // As text, not in a box: a long one is read whole.
    const PATH: &str = "<p class=\"mono rail-path\" id=\"st-path\" tabindex=\"-1\">/winter</p>";
    const TITLE: &str = "<p id=\"st-search-title\" tabindex=\"-1\">Winter parking rules</p>";
    for has in [PATH, TITLE] {
        assert!(page.body.contains(has), "{has}: {}", page.body);
    }
    assert!(!page.body.contains(" readonly"), "{}", page.body);
    assert!(
        page.body.contains("harbour.jpg"),
        "the image is still shown"
    );
    assert!(!page.body.contains("Change image") && !page.body.contains("Choose image"));
    assert!(!page.body.contains("media=none"), "no Remove link");
    assert_eq!(page.body.matches(HINT).count(), 3, "{}", page.body);
    // Each hint is with its label.
    for hint in [
        format!(
            "This page's address</span><span class=\"help\">Visitors type this after portalder.gov. {HINT}</span>"
        ),
        format!(
            "Title for search</span><span class=\"help\">Shown as the link in search results. {HINT}</span>"
        ),
    ] {
        assert!(page.body.contains(&hint), "{hint}: {}", page.body);
    }
    // What they may change is still theirs: the description, the status they may ask for.
    assert!(page.body.contains("name=\"summary\"") && page.body.contains("name=\"status\""));

    // The form as that screen sends it saves.
    let base = base_of(&page.body);
    let r = a
        .form(
            EDITOR,
            &uri,
            &format!("base={base}&status=&publish_on=&publish_time=&unpublish_on=&unpublish_time=&summary="),
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);

    // Picking an image by address shows nothing new to them.
    let picked = a
        .get(EDITOR, &format!("{uri}?pick=share_image&media={other}"))
        .await;
    assert!(picked.body.contains("harbour.jpg") && !picked.body.contains("other.jpg"));
    assert!(!picked.body.contains("Save settings to use it"));

    // A form made by hand is refused field by field, in words, and the page is drawn again
    // with what is stored.
    let r = a
        .form(
            EDITOR,
            &uri,
            &format!(
                "base={base}&path=%2Felsewhere&search_title=Anything&share_image={other}&summary="
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert!(
        r.body.contains("Some settings were not saved."),
        "{}",
        r.body
    );
    for (label, what) in [
        ("Address", "address"),
        ("Title for search", "title for search and sharing image"),
        ("Sharing image", "title for search and sharing image"),
    ] {
        assert!(
            r.body.contains(&format!(
                "{label}: You do not have permission to do this. This page is live, so changing its {what} needs the content.publish permission."
            )),
            "{label}: {}",
            r.body
        );
    }
    assert!(r.body.contains(PATH) && !r.body.contains("/elsewhere"));
    assert!(r.body.contains(TITLE) && !r.body.contains("Anything"));
    assert_eq!(
        a.stored(&id).await,
        ("/winter".into(), "Winter parking rules".into(), Some(pic))
    );
    assert_eq!(a.visit("/winter").await.body, before);
    assert_eq!(a.visit("/elsewhere").await.status, StatusCode::NOT_FOUND);

    // Someone who may publish saves the same form.
    let r = a
        .form(
            PUBLISHER,
            &uri,
            &format!(
                "base={base}&path=%2Felsewhere&search_title=Anything&share_image={other}&summary="
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(
        a.stored(&id).await,
        ("/elsewhere".into(), "Anything".into(), Some(other))
    );
    assert!(
        a.visit("/elsewhere")
            .await
            .body
            .contains("<title>Anything</title>")
    );
}

#[tokio::test]
async fn a_bulk_move_leaves_live_pages_where_they_are_and_says_so() {
    let a = app().await;
    let live = a.published("Permit fees", "/news/permit-fees").await;
    let draft = a.draft("Hours", "/news/hours").await;
    let before = a.visit("/news/permit-fees").await.body;

    // The dialog says which will stay before anything is moved.
    let dialog = a
        .get(
            EDITOR,
            &format!("/admin/content?confirm=move&ids={live}&ids={draft}&parent=%2Fservices"),
        )
        .await;
    assert_eq!(dialog.status, StatusCode::OK);
    assert!(
        dialog.body.contains(
            "Permit fees is live and stays where it is: moving it needs someone who can publish."
        ),
        "{}",
        dialog.body
    );
    // The title and the button count the one that moves.
    for has in [
        "/services/hours",
        "Move \u{201c}Hours\u{201d}?",
        "Move it under",
        "<span class=\"btn-label\">Move page</span>",
    ] {
        assert!(dialog.body.contains(has), "{has}: {}", dialog.body);
    }
    assert!(!dialog.body.contains("/services/permit-fees"));
    let publisher = a
        .get(
            PUBLISHER,
            &format!("/admin/content?confirm=move&ids={live}&ids={draft}&parent=%2Fservices"),
        )
        .await;
    assert!(!publisher.body.contains("where it is:"));
    assert!(
        publisher.body.contains("Move 2 pages?") && publisher.body.contains("Move them under"),
        "{}",
        publisher.body
    );
    assert!(publisher.body.contains("/services/permit-fees"));
    // Only live pages chosen: nothing to confirm.
    let only = a
        .get(
            EDITOR,
            &format!("/admin/content?confirm=move&ids={live}&parent=%2Fservices"),
        )
        .await;
    assert!(
        only.body
            .contains("Permit fees is live and stays where it is"),
        "{}",
        only.body
    );
    assert!(!only.body.contains(">Move page<"), "{}", only.body);

    // The API moves what it may and reports the rest, as it does a taken address.
    let r = a
        .api(
            EDITOR,
            "POST",
            "/api/v1/content/move",
            Some(json!({"ids": [live, draft], "parent": "/services"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let items = r.json()["items"].clone();
    assert_eq!(items[0]["id"], live.as_str());
    let why = items[0]["error"].as_str().unwrap();
    assert!(
        why.contains("This page is live") && why.contains("content.publish"),
        "{why}"
    );
    assert_eq!(items[1]["error"], "", "{items}");
    assert_eq!(a.stored(&live).await.0, "/news/permit-fees");
    assert_eq!(a.stored(&draft).await.0, "/services/hours");
    assert_eq!(a.visit("/news/permit-fees").await.body, before);
    assert_eq!(a.count("SELECT count(*) FROM redirect").await, 0);

    // The list's bulk action: the same, and the notice counts the live ones apart.
    let r = a
        .form(
            EDITOR,
            "/admin/content/bulk",
            &format!("op=move&parent=%2Fboard&ids={live}&ids={draft}&back="),
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(
        r.location,
        format!("/admin/content?done=move&ok=1&failed=0&live=1&stayed={live}")
    );
    let list = a.get(EDITOR, &r.location).await;
    assert!(
        list.body.contains(
            "Moved 1 item. Permit fees stayed where it is: moving it needs someone who can publish."
        ),
        "{}",
        list.body
    );
    assert_eq!(a.stored(&live).await.0, "/news/permit-fees");
    assert_eq!(a.stored(&draft).await.0, "/board/hours");

    // Several that stay are named, each with how it is live.
    let due = a.draft("Budget hearing", "/news/budget").await;
    let at = (chrono::Utc::now() + chrono::Duration::days(2)).to_rfc3339();
    a.ok(
        "POST",
        &format!("/api/v1/content/{due}/transitions"),
        Some(json!({"action": "schedule", "publish_at": at})),
    )
    .await;
    let dialog = a
        .get(
            EDITOR,
            &format!(
                "/admin/content?confirm=move&ids={live}&ids={due}&ids={draft}&parent=%2Fservices"
            ),
        )
        .await;
    for has in [
        "These 2 stay where they are, because moving them needs someone who can publish:",
        "<li>Budget hearing (scheduled)</li>",
        "<li>Permit fees (live)</li>",
    ] {
        assert!(dialog.body.contains(has), "{has}: {}", dialog.body);
    }

    // Someone who may publish moves both, and the old address sends visitors on.
    let r = a
        .form(
            PUBLISHER,
            "/admin/content/bulk",
            &format!("op=move&parent=%2Fservices&ids={live}&ids={draft}&back="),
        )
        .await;
    assert_eq!(r.location, "/admin/content?done=move&ok=2&failed=0");
    assert_eq!(a.stored(&live).await.0, "/services/permit-fees");
    assert_eq!(
        a.visit("/news/permit-fees").await.status,
        StatusCode::MOVED_PERMANENTLY
    );
}

/// A page nobody has published but that is scheduled would take the change live with it; a
/// live page in the trash comes back as it is. Both count as live.
#[tokio::test]
async fn scheduled_pages_and_trashed_live_pages_count_as_live() {
    let a = app().await;
    let id = a.draft("Budget hearing", "/budget").await;
    let at = (chrono::Utc::now() + chrono::Duration::days(2)).to_rfc3339();
    a.ok(
        "POST",
        &format!("/api/v1/content/{id}/transitions"),
        Some(json!({"action": "schedule", "publish_at": at})),
    )
    .await;
    let settings = format!("/api/v1/content/{id}/settings");
    let r = a
        .api(
            EDITOR,
            "PATCH",
            &settings,
            Some(json!({"search_title": "Anything"})),
        )
        .await;
    refused(&r, "title for search");
    assert!(
        r.json()["detail"]
            .as_str()
            .unwrap()
            .contains("is scheduled to go live"),
        "{}",
        r.body
    );
    let r = a
        .api(
            EDITOR,
            "PUT",
            &format!("/api/v1/content/{id}/path"),
            Some(json!({"path": "/elsewhere"})),
        )
        .await;
    refused(&r, "address");
    let page = a
        .get(EDITOR, &format!("/admin/content/{id}/settings"))
        .await;
    assert_eq!(
        page.body
            .matches("Only people who can publish can change this on a page that is scheduled to go live.")
            .count(),
        3,
        "{}",
        page.body
    );
    assert_eq!(a.stored(&id).await, ("/budget".into(), String::new(), None));
    // Off the schedule, it is an editor's again.
    a.ok(
        "POST",
        &format!("/api/v1/content/{id}/transitions"),
        Some(json!({"action": "unschedule"})),
    )
    .await;
    let r = a
        .api(
            EDITOR,
            "PATCH",
            &settings,
            Some(json!({"search_title": "Budget hearing 2027"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // A live page in the trash still counts as live.
    let live = a.published("Leaf pickup", "/leaves").await;
    let r = a
        .api(
            PUBLISHER,
            "POST",
            &format!("/api/v1/content/{live}/trash"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = a
        .api(
            EDITOR,
            "PUT",
            &format!("/api/v1/content/{live}/path"),
            Some(json!({"path": "/elsewhere"})),
        )
        .await;
    refused(&r, "address");
    let r = a
        .api(
            EDITOR,
            "PATCH",
            &format!("/api/v1/content/{live}/settings"),
            Some(json!({"search_title": "Anything"})),
        )
        .await;
    refused(&r, "title for search");
    assert_eq!(
        a.stored(&live).await,
        ("/leaves".into(), String::new(), None)
    );
}

/// The settings call answers with the whole item, so it asks for a permission even when it
/// is asked to change nothing; "Unpublish on" stays `content.publish`'s on any page.
#[tokio::test]
async fn the_settings_call_always_needs_a_permission() {
    let a = app().await;
    let id = a.draft("Spring cleanup", "/spring").await;
    let settings = format!("/api/v1/content/{id}/settings");
    for perms in ["media.view", "content.view"] {
        let r = a.api(perms, "PATCH", &settings, Some(json!({}))).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{perms}: {}", r.body);
        assert!(!r.body.contains("Spring cleanup"), "{}", r.body);
    }
    let r = a.api(EDITOR, "PATCH", &settings, Some(json!({}))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let soon = (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339();
    let r = a
        .api(
            EDITOR,
            "PATCH",
            &settings,
            Some(json!({"unpublish_at": soon})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    // Someone who may only publish sets it without content.edit, as before.
    let r = a
        .api(
            "content.view,content.publish",
            "PATCH",
            &settings,
            Some(json!({"unpublish_at": soon})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // On the form, a refused "Unpublish on" no longer holds back the title for search.
    let page = a
        .get(EDITOR, &format!("/admin/content/{id}/settings"))
        .await;
    let r = a
        .form(
            EDITOR,
            &format!("/admin/content/{id}/settings"),
            &format!(
                "base={}&path=%2Fspring&unpublish_on=&unpublish_time=&search_title=Cleanup+week&share_image=",
                base_of(&page.body)
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert!(
        r.body
            .contains("Unpublish on: You do not have permission to do this."),
        "{}",
        r.body
    );
    assert!(
        !r.body.contains("Title for search: You do not"),
        "{}",
        r.body
    );
    assert_eq!(a.stored(&id).await.1, "Cleanup week");
}
