//! C14 the review queue, end to end against a real Postgres (`db::test_database`), through the
//! router: who sees what under each list, who may open the page, every move made from it, and
//! what it says when nothing waits.

use crate::AppState;
use crate::content::items::{self, CreateInput, SaveInput, TransitionInput};
use crate::content::validate::SectionInput;
use crate::content::workflow::{Action, Status};
use crate::content::workflows;
use crate::content::{Actor, review, seed};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const QUEUE: &str = "/admin/content/review-queue";
/// The built-in workflow's moves out of In review (migration 0840).
const APPROVE: &str = "01938a00-0000-7000-8000-0000000f0202";
const REQUEST_CHANGES: &str = "01938a00-0000-7000-8000-0000000f0203";
const SCHEDULE: &str = "01938a00-0000-7000-8000-0000000f0206";
const ARCHIVE: &str = "01938a00-0000-7000-8000-0000000f020c";

const REVIEWER: &[&str] = &[
    "content.view",
    "content.edit",
    "content.review",
    "content.publish",
];
const AUTHOR: &[&str] = &["content.view", "content.edit"];

struct App {
    router: Router,
    db: PgPool,
}

async fn app() -> App {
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
    }
}

/// Someone using the admin: their id, and what their roles let them do.
#[derive(Clone, Copy)]
struct Who {
    id: Uuid,
    can: &'static [&'static str],
}

impl Who {
    fn actor(self) -> Actor {
        Actor::new(self.id, self.can.iter().map(|p| (*p).to_owned()).collect())
    }
}

impl App {
    async fn person(&self, name: &str, can: &'static [&'static str]) -> Who {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'person')")
            .bind(id)
            .execute(&self.db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO person (id, name, email, status) VALUES ($1, $2, $3, 'active')")
            .bind(id)
            .bind(name)
            .bind(format!("{}@example.org", id.simple()))
            .execute(&self.db)
            .await
            .unwrap();
        Who { id, can }
    }

    async fn agent(&self, name: &str, can: &'static [&'static str]) -> Who {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'agent')")
            .bind(id)
            .execute(&self.db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO agent (id, name, policy) VALUES ($1, $2, 'draft')")
            .bind(id)
            .bind(name)
            .execute(&self.db)
            .await
            .unwrap();
        Who { id, can }
    }

    /// (status, Location, body), as `who`.
    async fn send(&self, who: Who, method: &str, uri: &str) -> (StatusCode, String, String) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(crate::content::actor::PRINCIPAL_HEADER, who.id.to_string())
            .header(crate::content::actor::PERMISSIONS_HEADER, who.can.join(","))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::empty())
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

    async fn get(&self, who: Who, uri: &str) -> String {
        let (s, _, body) = self.send(who, "GET", uri).await;
        assert_eq!(s, StatusCode::OK, "GET {uri}: {body}");
        body
    }

    /// A page with one text section, as a draft.
    async fn draft(&self, by: Who, title: &str, body: &str) -> Uuid {
        let mut values = Map::new();
        values.insert("title".into(), json!(title));
        let text: Map<String, Value> = [("body".to_owned(), json!(body))].into_iter().collect();
        items::create(
            &self.db,
            &by.actor(),
            CreateInput {
                type_name: "page".into(),
                values,
                sections: Some(vec![
                    SectionInput {
                        id: None,
                        section_type: "page_head".into(),
                        values: Map::new(),
                    },
                    SectionInput {
                        id: None,
                        section_type: "text".into(),
                        values: text,
                    },
                ]),
                path: None,
                message: String::new(),
            },
        )
        .await
        .unwrap()
        .id
    }

    async fn act(&self, by: Who, id: Uuid, action: Action) {
        items::transition(&self.db, &by.actor(), id, TransitionInput::action(action))
            .await
            .unwrap()
            .1
            .send();
    }

    /// Saves the page with its text section's words changed.
    async fn rewrite(&self, by: Who, id: Uuid, body: &str) {
        let mut c = self.db.acquire().await.unwrap();
        let v = items::view(&mut c, id).await.unwrap();
        drop(c);
        let mut sections: Vec<SectionInput> =
            serde_json::from_value(v.latest_revision.sections).unwrap();
        for s in &mut sections {
            if s.section_type == "text" {
                s.values.insert("body".into(), json!(body));
            }
        }
        items::save_draft(
            &self.db,
            &by.actor(),
            id,
            SaveInput {
                values: serde_json::from_value(v.latest_revision.values).unwrap(),
                sections,
                message: String::new(),
                base_revision_id: None,
            },
        )
        .await
        .unwrap();
    }

    /// A page that is live, with a change waiting for review, asked for by `by`.
    async fn changed_in_review(&self, by: Who, title: &str, was: &str, now: &str) -> Uuid {
        let id = self.draft(by, title, was).await;
        self.act(
            Who {
                can: REVIEWER,
                ..by
            },
            id,
            Action::Publish,
        )
        .await;
        self.rewrite(by, id, now).await;
        self.act(by, id, Action::Submit).await;
        id
    }

    async fn status(&self, id: Uuid) -> String {
        sqlx::query_scalar("SELECT status FROM content_item WHERE id = $1")
            .bind(id)
            .fetch_one(&self.db)
            .await
            .unwrap()
    }
}

/// The rows of the page's table: each `<tr>` of its body.
fn rows(html: &str) -> Vec<&str> {
    let Some(body) = html.split("<tbody>").nth(1) else {
        return Vec::new();
    };
    let body = body.split("</tbody>").next().unwrap();
    body.split("<tr>").skip(1).collect()
}

/// The count on a chip.
fn chip(html: &str, label: &str) -> String {
    let at = html
        .find(&format!("<span class=\"chip-label\">{label}</span>"))
        .unwrap_or_else(|| panic!("no chip {label}: {html}"));
    let rest = &html[at..at + html[at..].find("</a>").unwrap()];
    rest.split("<span class=\"chip-count\">")
        .nth(1)
        .map(|c| c.split('<').next().unwrap().to_owned())
        .unwrap_or_default()
}

fn move_address(id: Uuid, mv: &str) -> String {
    format!("{QUEUE}/{id}/moves/{mv}?show=you&#38;page=1")
}

#[tokio::test]
async fn splits_what_waits_on_you_from_what_waits_on_others() {
    let a = app().await;
    let dana = a.person("Dana Okafor", REVIEWER).await;
    let luis = a.person("Luis Ferreira", AUTHOR).await;
    let desk = a.agent("Permit Desk agent", AUTHOR).await;

    let permit = a
        .changed_in_review(
            desk,
            "Apply for a building permit",
            "<p>Most permits are reviewed within 10 business days.</p>",
            "<p>Most permits are reviewed within 5 business days. Large projects can take longer.</p>",
        )
        .await;
    let hours = a
        .changed_in_review(
            luis,
            "Transfer station hours",
            "<p>Open Saturdays.</p>",
            "<p>Open Saturdays. Closed Sundays.</p>",
        )
        .await;
    // Dana's own request waits on others: she is the one who asked.
    let meeting = a
        .draft(dana, "Board of Health meeting", "<p>Room 2.</p>")
        .await;
    a.act(dana, meeting, Action::Submit).await;
    // Not in the queue: a draft, and an item in review that is in the trash.
    a.draft(luis, "A draft", "<p>Not sent.</p>").await;
    let binned = a.draft(luis, "Binned", "<p>Gone.</p>").await;
    a.act(luis, binned, Action::Submit).await;
    items::trash(&a.db, &luis.actor(), binned)
        .await
        .unwrap()
        .1
        .send();

    // Dana can decide: the two she did not ask for wait on her, the newest request first.
    let html = a.get(dana, QUEUE).await;
    assert!(html.contains("<h1>Review queue</h1>"), "{html}");
    assert!(html.contains("<span aria-current=\"page\">Review queue</span>"));
    assert_eq!(chip(&html, "Waiting on you"), "2");
    assert_eq!(chip(&html, "Waiting on others"), "1");
    assert_eq!(chip(&html, "Recently decided"), "");
    assert!(html.contains("href=\"/admin/content/review-queue?show=you\" aria-current=\"true\""));
    let r = rows(&html);
    assert_eq!(r.len(), 2, "{html}");
    assert!(
        r[0].contains("Transfer station hours") && r[1].contains("Apply for a building permit")
    );
    // Who asked, a person or an agent, and what changed.
    assert!(r[0].contains("Luis Ferreira") && r[0].contains("2 words changed in 1 section"));
    assert!(r[1].contains("Permit Desk agent"), "{}", r[1]);
    assert!(r[1].contains("6 words changed in 1 section"), "{}", r[1]);
    assert!(r[0].contains(">Page<") && r[0].contains("Waiting since just now"));
    // One Actions menu a row: See changes, then the workflow's own moves in its order. The
    // move that needs a date stays in the editor.
    assert_eq!(r[1].matches("<details class=\"actions dd\"").count(), 1);
    let see = r[1].find("See changes").unwrap();
    let approve = r[1].find("Approve and publish").unwrap();
    let back = r[1].find("Request changes").unwrap();
    let archive = r[1].find("Archive").unwrap();
    assert!(
        see < approve && approve < back && back < archive,
        "{}",
        r[1]
    );
    assert!(r[1].contains(&format!("href=\"/admin/content/{permit}/revisions\"")));
    assert!(r[1].contains(&format!(
        "<form method=\"post\" action=\"{}\">",
        move_address(permit, APPROVE)
    )));
    assert!(r[1].contains(&move_address(permit, REQUEST_CHANGES)));
    assert!(!html.contains(SCHEDULE) && !html.contains(">Schedule<"));
    // Archive takes a page off the site: it asks first, and is not a form in the row.
    assert!(!r[1].contains(&move_address(permit, ARCHIVE)));
    assert!(r[1].contains(&format!("confirm={permit}&#38;move={ARCHIVE}")));

    let html = a.get(dana, &format!("{QUEUE}?show=others")).await;
    let r = rows(&html);
    assert_eq!(r.len(), 1);
    assert!(r[0].contains("Board of Health meeting") && r[0].contains("Dana Okafor"));
    assert!(r[0].contains("New page"), "{}", r[0]);
    assert!(
        html.contains("href=\"/admin/content/review-queue?show=others\" aria-current=\"true\"")
    );

    // Luis can open the page but decide nothing: everything waits on others, and his menus
    // offer only See changes.
    let html = a.get(luis, QUEUE).await;
    assert_eq!(chip(&html, "Waiting on you"), "0");
    assert_eq!(chip(&html, "Waiting on others"), "3");
    assert!(html.contains("Nothing is waiting on you."));
    assert!(html.contains("3 items are waiting on others."));
    let html = a.get(luis, &format!("{QUEUE}?show=others")).await;
    assert_eq!(rows(&html).len(), 3);
    assert!(
        html.contains("See changes") && !html.contains("/moves/"),
        "{html}"
    );
    assert!(!html.contains("Approve and publish") && !html.contains("Request changes"));
    assert!(html.contains(&format!("href=\"/admin/content/{hours}/revisions\"")));

    // Without content.view the page does not open, as the menu does not list it.
    let nobody = a.person("Nora Brennan", &["media.view"]).await;
    let (s, _, _) = a.send(nobody, "GET", QUEUE).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = a
        .send(nobody, "POST", &format!("{QUEUE}/{permit}/moves/{APPROVE}"))
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(a.status(permit).await, "in_review");
}

#[tokio::test]
async fn a_workflow_that_names_roles_decides_who_it_waits_on() {
    let a = app().await;
    let dana = a.person("Dana Okafor", REVIEWER).await;
    let ruth = a.person("Ruth Marsh", REVIEWER).await;
    let luis = a.person("Luis Ferreira", AUTHOR).await;
    // Only people holding this role may make any move out of In review.
    let legal = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO role (id, slug, name, description, permissions)
         VALUES ($1, 'legal', 'Legal', '', '{content.view}')",
    )
    .bind(legal)
    .execute(&a.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO principal_role (principal_id, role_id, site_id) VALUES ($1, $2, site_only())",
    )
    .bind(ruth.id)
    .bind(legal)
    .execute(&a.db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE workflow_transition t SET roles = ARRAY[$1::uuid]
           FROM workflow_state s WHERE s.id = t.from_state AND s.shape = 'in_review'",
    )
    .bind(legal)
    .execute(&a.db)
    .await
    .unwrap();
    let id = a.draft(luis, "Harbor fees", "<p>Fees.</p>").await;
    a.act(luis, id, Action::Submit).await;

    // Dana has the permissions but not the role: the same check a move goes through says no.
    let html = a.get(dana, QUEUE).await;
    assert_eq!(chip(&html, "Waiting on you"), "0");
    assert_eq!(chip(&html, "Waiting on others"), "1");
    let (s, _, _) = a
        .send(dana, "POST", &format!("{QUEUE}/{id}/moves/{APPROVE}"))
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(a.status(id).await, "in_review");

    let html = a.get(ruth, QUEUE).await;
    assert_eq!(chip(&html, "Waiting on you"), "1");
    assert!(rows(&html)[0].contains("Approve and publish"));
}

#[tokio::test]
async fn every_move_from_the_queue_goes_the_way_the_editor_sends_it() {
    let a = app().await;
    let dana = a.person("Dana Okafor", REVIEWER).await;
    let luis = a.person("Luis Ferreira", AUTHOR).await;
    // Start the notifications' cursor.
    crate::notifications::sweep(&a.db).await.unwrap();

    let permit = a
        .changed_in_review(
            luis,
            "Apply for a building permit",
            "<p>Apply at the counter.</p>",
            "<p>Apply online.</p>",
        )
        .await;
    let hours = a
        .draft(luis, "Transfer station hours", "<p>Open Saturdays.</p>")
        .await;
    a.act(luis, hours, Action::Submit).await;
    let old = a
        .changed_in_review(luis, "Old ferry timetable", "<p>2025.</p>", "<p>2026.</p>")
        .await;

    // Luis cannot decide, whatever he posts.
    let (s, _, _) = a
        .send(luis, "POST", &format!("{QUEUE}/{permit}/moves/{APPROVE}"))
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(a.status(permit).await, "in_review");

    // Approve and publish.
    let (s, loc, _) = a
        .send(
            dana,
            "POST",
            &format!("{QUEUE}/{permit}/moves/{APPROVE}?show=you&page=1"),
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert_eq!(
        loc,
        format!("{QUEUE}?show=you&done=published&item={permit}")
    );
    assert_eq!(a.status(permit).await, "published");
    let html = a.get(dana, &loc).await;
    assert!(
        html.contains(
            "Published \u{201c}Apply for a building permit\u{201d}. Visitors see it now."
        ),
        "{html}"
    );
    assert_eq!(chip(&html, "Waiting on you"), "2");
    // The same audit entry the editor's Publish writes, with the move's own name.
    let (actor, after): (Uuid, Value) = sqlx::query_as(
        "SELECT actor_id, after FROM audit_event
          WHERE target_id = $1 AND action = 'content.publish' ORDER BY id DESC LIMIT 1",
    )
    .bind(permit.to_string())
    .fetch_one(&a.db)
    .await
    .unwrap();
    assert_eq!(actor, dana.id);
    assert_eq!(after["move"], "Approve and publish");
    assert_eq!(after["status"], "published");

    // Request changes.
    let (s, loc, _) = a
        .send(
            dana,
            "POST",
            &format!("{QUEUE}/{hours}/moves/{REQUEST_CHANGES}?show=you&page=1"),
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(loc.ends_with(&format!("done=draft&item={hours}")), "{loc}");
    assert_eq!(a.status(hours).await, "draft");
    let html = a.get(dana, &loc).await;
    assert!(
        html.contains("Sent \u{201c}Transfer station hours\u{201d} back. It is a draft again.")
    );

    // The author hears of both, from the audit trail, as for a move made in the editor.
    crate::notifications::sweep(&a.db).await.unwrap();
    let heard: Vec<String> = sqlx::query_scalar(
        "SELECT title FROM notification WHERE principal_id = $1 AND kind = 'review' ORDER BY id",
    )
    .bind(luis.id)
    .fetch_all(&a.db)
    .await
    .unwrap();
    assert_eq!(
        heard,
        [
            "Dana Okafor published Apply for a building permit",
            "Dana Okafor sent back Transfer station hours"
        ]
    );

    // Decided already: a second click (or a page left open) changes nothing, and says so. Here
    // the page is a draft again, and Publish from Draft is a move Dana could make.
    let (s, loc, _) = a
        .send(
            dana,
            "POST",
            &format!("{QUEUE}/{hours}/moves/{APPROVE}?show=you&page=1"),
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(loc.ends_with(&format!("failed=gone&item={hours}")), "{loc}");
    assert_eq!(a.status(hours).await, "draft");
    let html = a.get(dana, &loc).await;
    assert!(html.contains("is not waiting where it was, so nothing was changed"));

    // Archive asks first: the X04 dialog over the queue, then the post.
    let html = a
        .get(
            dana,
            &format!("{QUEUE}?show=you&confirm={old}&move={ARCHIVE}"),
        )
        .await;
    assert!(html.contains("role=\"dialog\""), "{html}");
    assert!(html.contains("Archive \u{201c}Old ferry timetable\u{201d}?"));
    assert!(html.contains("It leaves portalder.gov now and moves to Archived."));
    assert!(html.contains(&format!(
        "<form method=\"post\" action=\"{}\">",
        move_address(old, ARCHIVE)
    )));
    let (s, loc, _) = a
        .send(
            dana,
            "POST",
            &format!("{QUEUE}/{old}/moves/{ARCHIVE}?show=you&page=1"),
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(loc.ends_with(&format!("done=archived&item={old}")), "{loc}");
    assert_eq!(a.status(old).await, "archived");

    // A move that needs a date is not one the queue makes; nor is one that is not a move.
    let late = a.draft(luis, "Late", "<p>Late.</p>").await;
    a.act(luis, late, Action::Submit).await;
    for mv in [SCHEDULE, "schedule", "nonsense"] {
        let (s, loc, _) = a
            .send(dana, "POST", &format!("{QUEUE}/{late}/moves/{mv}"))
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER, "{mv}");
        assert!(loc.contains("failed=gone"), "{mv}: {loc}");
    }
    assert_eq!(a.status(late).await, "in_review");
    // Another site's item, or none: the 404 page.
    let (s, _, _) = a
        .send(
            dana,
            "POST",
            &format!("{QUEUE}/{}/moves/{APPROVE}", Uuid::now_v7()),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Recently decided: what was decided, by whom, newest first, with a link to the item and
    // nothing to decide.
    let html = a.get(dana, &format!("{QUEUE}?show=decided")).await;
    let r = rows(&html);
    assert_eq!(r.len(), 3, "{html}");
    assert!(r[0].contains("Old ferry timetable") && r[0].contains(">Archive<"));
    assert!(r[1].contains("Transfer station hours") && r[1].contains(">Request changes<"));
    assert!(r[2].contains("Apply for a building permit") && r[2].contains(">Approve and publish<"));
    assert!(r[2].contains("Dana Okafor") && r[2].contains("Decided just now"));
    assert!(r[2].contains(&format!("href=\"/admin/content/{permit}/edit\"")));
    assert!(!html.contains("class=\"actions dd\"") && !html.contains("/moves/"));
}

#[tokio::test]
async fn nothing_with_accessibility_problems_or_empty_required_fields_is_published() {
    let a = app().await;
    let dana = a.person("Dana Okafor", REVIEWER).await;
    let luis = a.person("Luis Ferreira", AUTHOR).await;
    // Sent for review through the service, which does not run the editor's check.
    let id = a
        .draft(
            luis,
            "Permit fees",
            "<p>Most work needs a permit.</p><h4>Fees</h4><p><a href=\"/fees\">Click here</a>.</p>",
        )
        .await;
    a.act(luis, id, Action::Submit).await;
    let (s, loc, _) = a
        .send(
            dana,
            "POST",
            &format!("{QUEUE}/{id}/moves/{APPROVE}?show=you&page=1"),
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(
        loc.ends_with(&format!("failed=problems&n=2&item={id}")),
        "{loc}"
    );
    assert_eq!(a.status(id).await, "in_review");
    let html = a.get(dana, &loc).await;
    assert!(
        html.contains("was not published. It has 2 accessibility problems: fix them first."),
        "{html}"
    );
    assert!(html.contains(&format!("href=\"/admin/content/{id}#checks\"")));
    // Sending it back needs no check.
    let (_, loc, _) = a
        .send(
            dana,
            "POST",
            &format!("{QUEUE}/{id}/moves/{REQUEST_CHANGES}"),
        )
        .await;
    assert!(loc.contains("done=draft"), "{loc}");
}

#[tokio::test]
async fn each_list_says_so_when_it_is_empty() {
    let a = app().await;
    let dana = a.person("Dana Okafor", REVIEWER).await;
    let html = a.get(dana, QUEUE).await;
    assert_eq!(chip(&html, "Waiting on you"), "0");
    assert_eq!(chip(&html, "Waiting on others"), "0");
    assert!(
        html.contains("<h2 class=\"h2\">Nothing is waiting on you.</h2>"),
        "{html}"
    );
    assert!(html.contains("Items sent for review that you can approve or send back show here."));
    assert!(html.contains("class=\"empty-tile\""));
    assert!(!html.contains("<table"));
    let html = a.get(dana, &format!("{QUEUE}?show=others")).await;
    assert!(html.contains("<h2 class=\"h2\">Nothing is waiting on others.</h2>"));
    let html = a.get(dana, &format!("{QUEUE}?show=decided")).await;
    assert!(html.contains("<h2 class=\"h2\">Nothing was decided in the last 30 days.</h2>"));
    // An unknown list is the first one.
    let html = a.get(dana, &format!("{QUEUE}?show=everything")).await;
    assert!(html.contains("Nothing is waiting on you."));
    // Signed out: to sign-in, and back here.
    let res = a
        .router
        .clone()
        .oneshot(Request::get(QUEUE).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        res.headers()[header::LOCATION],
        "/sign-in?next=%2Fadmin%2Fcontent%2Freview-queue"
    );
}

#[tokio::test]
async fn decisions_leave_the_list_after_30_days_and_long_lists_are_paged() {
    let a = app().await;
    let dana = a.person("Dana Okafor", REVIEWER).await;
    let luis = a.person("Luis Ferreira", AUTHOR).await;
    // A decision from before the 30 days, and one made before moves were named in the trail:
    // it is named from the workflow.
    let old = a.draft(luis, "Decided long ago", "<p>Old.</p>").await;
    let unnamed = a.draft(luis, "Decided last week", "<p>Then.</p>").await;
    for (id, days) in [(old, 31), (unnamed, 6)] {
        sqlx::query(
            "INSERT INTO audit_event (id, at, actor_id, action, target_type, target_id, before, after)
             VALUES ($1, now() - make_interval(days => $2), $3, 'content.return', 'content_item', $4,
                     '{\"status\": \"in_review\"}',
                     '{\"status\": \"draft\", \"state_id\": \"01938a00-0000-7000-8000-0000000f0101\"}')",
        )
        .bind(Uuid::now_v7())
        .bind(days)
        .bind(dana.id)
        .bind(id.to_string())
        .execute(&a.db)
        .await
        .unwrap();
    }
    let html = a.get(dana, &format!("{QUEUE}?show=decided")).await;
    let r = rows(&html);
    assert_eq!(r.len(), 1, "{html}");
    assert!(r[0].contains("Decided last week") && r[0].contains(">Request changes<"));
    assert!(!html.contains("aria-label=\"Review queue pages\""));

    // Thirty waiting: 25 on the first page, the newest request first, and five on the second.
    for i in 0..30 {
        let id = a
            .draft(luis, &format!("Notice {i:02}"), "<p>Words.</p>")
            .await;
        a.act(luis, id, Action::Submit).await;
    }
    let html = a.get(dana, QUEUE).await;
    assert_eq!(chip(&html, "Waiting on you"), "30");
    let r = rows(&html);
    assert_eq!(r.len(), 25);
    assert!(r[0].contains("Notice 29") && r[24].contains("Notice 05"));
    assert!(html.contains("1–25 of 30"), "{html}");
    assert!(html.contains("href=\"/admin/content/review-queue?show=you&#38;page=2\""));
    let html = a.get(dana, &format!("{QUEUE}?show=you&page=2")).await;
    let r = rows(&html);
    assert_eq!(r.len(), 5);
    assert!(r[4].contains("Notice 00") && html.contains("26–30 of 30"));
    // A move made from page 2 comes back to it; a page past the end is the last one.
    assert!(r[0].contains("?show=you&#38;page=2\">"), "{}", r[0]);
    let html = a.get(dana, &format!("{QUEUE}?show=you&page=9")).await;
    assert!(html.contains("26–30 of 30"));
}

#[tokio::test]
async fn a_move_to_a_second_review_state_asks_again_and_is_a_decision() {
    let a = app().await;
    let dana = a.person("Dana Okafor", REVIEWER).await;
    let ruth = a.person("Ruth Marsh", REVIEWER).await;
    let luis = a.person("Luis Ferreira", AUTHOR).await;
    // The built-in workflow with a second review state after the first.
    let (wf, first, live) = (
        "01938a00-0000-7000-8000-0000000f0001",
        "01938a00-0000-7000-8000-0000000f0102",
        "01938a00-0000-7000-8000-0000000f0104",
    );
    let last = Uuid::now_v7();
    let pass_on = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO workflow_state (id, workflow_id, name, shape, position)
         VALUES ($1, $2::uuid, 'Final review', 'in_review', 2)",
    )
    .bind(last)
    .bind(wf)
    .execute(&a.db)
    .await
    .unwrap();
    for (id, name, from, to) in [
        (
            pass_on,
            "Send to final review",
            first.to_owned(),
            last.to_string(),
        ),
        (
            Uuid::now_v7(),
            "Sign off and publish",
            last.to_string(),
            live.to_owned(),
        ),
    ] {
        sqlx::query(
            "INSERT INTO workflow_transition (id, workflow_id, name, from_state, to_state, position)
             VALUES ($1, $2::uuid, $3, $4::uuid, $5::uuid, 20)",
        )
        .bind(id)
        .bind(wf)
        .bind(name)
        .bind(from)
        .bind(to)
        .execute(&a.db)
        .await
        .unwrap();
    }
    let id = a.draft(luis, "Harbor fees", "<p>Fees.</p>").await;
    a.act(luis, id, Action::Submit).await;

    // The first review: its menu has the move on to the second, and Dana makes it.
    let html = a.get(dana, QUEUE).await;
    assert!(rows(&html)[0].contains("Send to final review"), "{html}");
    let (s, loc, _) = a
        .send(
            dana,
            "POST",
            &format!("{QUEUE}/{id}/moves/{pass_on}?show=you&page=1"),
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(loc.ends_with(&format!("done=in_review&item={id}")), "{loc}");
    assert_eq!(a.status(id).await, "in_review");
    let html = a.get(dana, &loc).await;
    assert!(html.contains("Moved \u{201c}Harbor fees\u{201d} on. It is still in review."));
    // It is Dana who asks now: it waits on others for her, and on Ruth, with the moves out of
    // the second state.
    assert_eq!(chip(&html, "Waiting on you"), "0");
    assert_eq!(chip(&html, "Waiting on others"), "1");
    let html = a.get(ruth, QUEUE).await;
    let r = rows(&html);
    assert_eq!(r.len(), 1);
    assert!(r[0].contains("Dana Okafor") && r[0].contains("Sign off and publish"));
    assert!(!r[0].contains("Send to final review") && !r[0].contains("Request changes"));
    // And it was a decision.
    let html = a.get(ruth, &format!("{QUEUE}?show=decided")).await;
    let r = rows(&html);
    assert_eq!(r.len(), 1, "{html}");
    assert!(r[0].contains(">Send to final review<") && r[0].contains("Dana Okafor"));
}

#[tokio::test]
async fn the_line_about_what_changed_follows_the_item() {
    let a = app().await;
    let dana = a.person("Dana Okafor", REVIEWER).await;
    let luis = a.person("Luis Ferreira", AUTHOR).await;
    let line = |id: Uuid| {
        let db = a.db.clone();
        async move {
            let q = review::queue(&db, &dana.actor(), review::Show::You, 1)
                .await
                .unwrap();
            q.waiting
                .into_iter()
                .find(|w| w.id == id)
                .map(|w| w.changed)
        }
    };
    let id = a
        .changed_in_review(
            luis,
            "Winter parking",
            "<p>The ban starts December 1.</p>",
            "<p>The ban starts December 15.</p>",
        )
        .await;
    assert_eq!(
        line(id).await.as_deref(),
        Some("1 word changed in 1 section")
    );
    // Saved again while it waits: the line is worked out again.
    a.rewrite(
        luis,
        id,
        "<p>The ban starts December 15 and ends March 31.</p>",
    )
    .await;
    assert_eq!(a.status(id).await, "in_review");
    assert_eq!(
        line(id).await.as_deref(),
        Some("5 words changed in 1 section")
    );
    // Saved back to what is live.
    a.rewrite(luis, id, "<p>The ban starts December 1.</p>")
        .await;
    assert_eq!(
        line(id).await.as_deref(),
        Some("Same as the published page")
    );
    // A line that is not about these two revisions is never shown.
    sqlx::query("UPDATE content_review_summary SET revision_id = published_revision_id")
        .execute(&a.db)
        .await
        .unwrap();
    assert_eq!(
        line(id).await.as_deref(),
        Some("Changed since it was published")
    );
    // Taken off the site, then sent for review again: live once, not now.
    let was = a.draft(luis, "Summer hours", "<p>June.</p>").await;
    a.act(dana, was, Action::Publish).await;
    a.act(dana, was, Action::Unpublish).await;
    a.act(luis, was, Action::Submit).await;
    assert_eq!(
        line(was).await.as_deref(),
        Some("Published before, not on the site now")
    );
    let new = a.draft(luis, "Spring hours", "<p>April.</p>").await;
    a.act(luis, new, Action::Submit).await;
    assert_eq!(line(new).await.as_deref(), Some("New page"));
}

#[tokio::test]
async fn positions_for_many_are_each_ones_position() {
    let a = app().await;
    let mut c = a.db.acquire().await.unwrap();
    let at = vec![
        ("page".to_owned(), None),
        ("news".to_owned(), None),
        ("page".to_owned(), Some(Uuid::now_v7())),
    ];
    let many = workflows::positions(&mut c, Status::InReview, &at)
        .await
        .unwrap();
    assert_eq!(many.len(), 3);
    for ((type_name, state), got) in at.iter().zip(&many) {
        let one = workflows::position(&mut c, type_name, Status::InReview, *state)
            .await
            .unwrap();
        assert_eq!(got.state, one.state);
        assert_eq!(got.moves, one.moves);
        assert_eq!(got.state.as_ref().unwrap().name, "In review");
        assert_eq!(got.moves.len(), 4);
    }
    assert!(
        workflows::positions(&mut c, Status::InReview, &[])
            .await
            .unwrap()
            .is_empty()
    );
    // A type whose workflow has no review state: the v1 ways out, as for one item.
    sqlx::query("DELETE FROM workflow_state WHERE shape = 'in_review'")
        .execute(&mut *c)
        .await
        .unwrap();
    let many = workflows::positions(&mut c, Status::InReview, &at[..1])
        .await
        .unwrap();
    let one = workflows::position(&mut c, "page", Status::InReview, None)
        .await
        .unwrap();
    assert!(many[0].state.is_none());
    assert_eq!(many[0].moves, one.moves);
    assert!(!one.moves.is_empty());
}
