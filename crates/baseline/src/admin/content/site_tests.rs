//! Several sites: the Content screens show and change only this site's items; another site's
//! item looks exactly like a missing one (404, the same page).

use crate::content::Actor;
use crate::content::items::{self, CreateInput, TransitionInput};
use crate::content::workflow::Action;
use crate::sites::tests::{Two, two};
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::json;
use tower::ServiceExt;
use uuid::Uuid;

pub(crate) const A: &str = "portalder.gov";
pub(crate) const B: &str = "parks.portalder.gov";

/// The load-test administrator, as the content services see them.
pub(crate) fn admin() -> Actor {
    Actor::system(crate::auth::dev::LOADTEST_ADMIN_ID)
}

/// A page on `site` (a draft, or published), made by the load-test administrator.
pub(crate) async fn item(t: &Two, site: Uuid, title: &str, path: &str, publish: bool) -> Uuid {
    crate::sites::scope(site, async {
        let mut values = serde_json::Map::new();
        values.insert("title".into(), json!(title));
        let it = items::create(
            &t.db,
            &admin(),
            CreateInput {
                type_name: "page".into(),
                values,
                sections: Some(Vec::new()),
                path: Some(path.into()),
                message: String::new(),
            },
        )
        .await
        .unwrap();
        if publish {
            items::transition(
                &t.db,
                &admin(),
                it.id,
                TransitionInput::action(Action::Publish),
            )
            .await
            .unwrap()
            .1
            .send();
        }
        it.id
    })
    .await
}

/// A form post (`application/x-www-form-urlencoded`) as the load-test administrator.
pub(crate) async fn form(t: &Two, host: &str, uri: &str, body: &str) -> (StatusCode, String) {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::HOST, host)
        .header(header::COOKIE, &t.cookie)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let res = t.router.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 24)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn status_of(t: &Two, id: Uuid) -> (String, bool) {
    sqlx::query_as("SELECT status, trashed_at IS NOT NULL FROM content_item WHERE id = $1")
        .bind(id)
        .fetch_one(&t.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_list_shows_this_sites_items() {
    let t = two().await;
    t.admin_of(t.b).await;
    item(&t, t.a, "Alder harbour", "/alder-harbour", false).await;
    item(&t, t.b, "Parks trail", "/parks-trail", false).await;
    let (s, body) = t.get(A, "/admin/content").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("Alder harbour"));
    assert!(!body.contains("Parks trail"), "B's item listed on A");
    let (s, body) = t.get(B, "/admin/content").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("Parks trail"));
    assert!(!body.contains("Alder harbour"), "A's item listed on B");
    // The Move dialog's place picker searches this site only.
    let a1 = item(&t, t.a, "Alder ferry", "/alder-ferry", false).await;
    let (s, body) = t
        .get(
            A,
            &format!("/admin/content?confirm=move&ids={a1}&under_q=trail"),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(!body.contains("Parks trail"), "B's page offered as a place");
}

#[tokio::test]
async fn another_sites_item_is_not_found() {
    let t = two().await;
    t.admin_of(t.b).await;
    let a1 = item(&t, t.a, "Alder harbour", "/alder-harbour", true).await;
    let b1 = item(&t, t.b, "Parks trail", "/parks-trail", true).await;
    let missing = Uuid::now_v7();
    for (host, other) in [(A, b1), (B, a1)] {
        for page in ["", "/settings", "/revisions"] {
            let (s, body) = t.get(host, &format!("/admin/content/{other}{page}")).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{host} {page}: {body}");
            let (s2, gone) = t
                .get(host, &format!("/admin/content/{missing}{page}"))
                .await;
            assert_eq!(s2, StatusCode::NOT_FOUND);
            assert_eq!(body, gone.replace(&missing.to_string(), &other.to_string()));
        }
    }
    // Its own item opens.
    let (s, body) = t.get(A, &format!("/admin/content/{a1}")).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let (s, _) = t.get(B, &format!("/admin/content/{b1}/settings")).await;
    assert_eq!(s, StatusCode::OK);

    // Changes by id from the other site: 404, and nothing changes.
    let before = status_of(&t, b1).await;
    let (s, _) = form(&t, A, &format!("/admin/content/{b1}"), "op=unpublish").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = form(
        &t,
        A,
        &format!("/admin/content/{b1}/settings"),
        "status=draft",
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = form(
        &t,
        A,
        &format!("/admin/content/{b1}/revisions/1/restore"),
        "",
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(status_of(&t, b1).await, before);

    // Bulk: another site's ids are skipped.
    let (s, _) = form(&t, A, "/admin/content/bulk", &format!("op=trash&ids={b1}")).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(!status_of(&t, b1).await.1, "A trashed B's item");

    // The trash: restore and delete for good by id.
    crate::sites::scope(t.b, items::trash(&t.db, &admin(), b1))
        .await
        .unwrap()
        .1
        .send();
    for op in ["restore", "delete"] {
        let (s, _) = t
            .send("POST", A, &format!("/admin/content/trash/{b1}/{op}"), None)
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{op}");
        assert!(status_of(&t, b1).await.1, "{op} changed B's trashed item");
    }
    let (s, _) = t
        .send(
            "POST",
            B,
            &format!("/admin/content/trash/{b1}/restore"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(!status_of(&t, b1).await.1);
}

#[tokio::test]
async fn home_shows_this_sites_work() {
    let t = two().await;
    t.admin_of(t.b).await;
    item(&t, t.a, "Alder draft", "/alder-draft", false).await;
    item(&t, t.b, "Parks draft", "/parks-draft", false).await;
    let (s, body) = t.get(A, "/admin").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("Alder draft"));
    assert!(!body.contains("Parks draft"), "B's draft on A's Home");
    let (s, body) = t.get(B, "/admin").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("Parks draft"));
    assert!(!body.contains("Alder draft"));
}

#[tokio::test]
async fn the_review_queue_is_this_sites() {
    let t = two().await;
    t.admin_of(t.b).await;
    // Someone else sends a page for review on each site.
    let author = Actor::system(Uuid::now_v7());
    let a1 = item(&t, t.a, "Alder harbour", "/alder-harbour", false).await;
    let b1 = item(&t, t.b, "Parks trail", "/parks-trail", false).await;
    for (site, id) in [(t.a, a1), (t.b, b1)] {
        crate::sites::scope(
            site,
            items::transition(&t.db, &author, id, TransitionInput::action(Action::Submit)),
        )
        .await
        .unwrap()
        .1
        .send();
    }
    let queue = "/admin/content/review-queue";
    let (s, body) = t.get(A, queue).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("Alder harbour"));
    assert!(!body.contains("Parks trail"), "B's item in A's queue");
    let (s, body) = t.get(B, queue).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("Parks trail"));
    assert!(!body.contains("Alder harbour"), "A's item in B's queue");

    // Each site has its own copy of the workflow: B's queue offers B's moves.
    let moves: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT w.site_id, t.id FROM workflow_transition t JOIN workflow w ON w.id = t.workflow_id
          WHERE w.built_in AND t.name = 'Request changes'",
    )
    .fetch_all(&t.db)
    .await
    .unwrap();
    let send_back = |site: Uuid| moves.iter().find(|m| m.0 == site).unwrap().1;
    assert!(body.contains(&send_back(t.b).to_string()));
    assert!(!body.contains(&send_back(t.a).to_string()));

    // A move by id from the other site: 404, and nothing changes.
    let (s, _) = t
        .send(
            "POST",
            A,
            &format!("{queue}/{b1}/moves/{}", send_back(t.b)),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(status_of(&t, b1).await.0, "in_review");
    // On its own site it is made, and the decision is listed there only.
    let (s, _) = t
        .send(
            "POST",
            B,
            &format!("{queue}/{b1}/moves/{}", send_back(t.b)),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert_eq!(status_of(&t, b1).await.0, "draft");
    let (_, body) = t.get(B, &format!("{queue}?show=decided")).await;
    assert!(body.contains("Parks trail") && body.contains("Request changes"));
    let (_, body) = t.get(A, &format!("{queue}?show=decided")).await;
    assert!(
        body.contains("Nothing was decided in the last 30 days."),
        "{body}"
    );
}
