//! The scheduler (`items::run_due`): every due item is on its own. One that cannot be published
//! is reported once, to the person who scheduled it and on the item, and the ones due after it
//! go live, on every site; the trash empties as well. An item in the trash waits there, and one
//! restored after its time comes back as a draft.

use super::items;
use super::live_settings_tests::{App, EDITOR, PUBLISHER, app};
use crate::sites::tests::two;
use axum::http::StatusCode;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

/// Makes item `id` due this many minutes ago, scheduled by `by`.
async fn due(db: &PgPool, id: &str, minutes: i32, by: Uuid) {
    sqlx::query(
        "UPDATE content_item SET status = 'scheduled', scheduled_revision_id = latest_revision_id,
                publish_at = now() - make_interval(mins => $2), scheduled_by = $3
          WHERE id = $1::uuid",
    )
    .bind(id)
    .bind(minutes)
    .bind(by)
    .execute(db)
    .await
    .unwrap();
}

/// (status, has a schedule, is live)
async fn state(db: &PgPool, id: &str) -> (String, bool, bool) {
    sqlx::query_as(
        "SELECT status, publish_at IS NOT NULL, published_revision_id IS NOT NULL
           FROM content_item WHERE id = $1::uuid",
    )
    .bind(id)
    .fetch_one(db)
    .await
    .unwrap()
}

/// What the audit log says about scheduled publishes of `id` that did not happen.
async fn reported(db: &PgPool, id: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT after->>'message' FROM audit_event
          WHERE action = 'content.schedule_failed' AND target_id = $1 ORDER BY id",
    )
    .bind(id)
    .fetch_all(db)
    .await
    .unwrap()
}

/// An active person holding the role `slug` on the only site.
async fn person(db: &PgPool, name: &str, slug: &str) -> Uuid {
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
        "INSERT INTO principal_role (principal_id, role_id, site_id)
         SELECT $1, id, site_only() FROM role WHERE slug = $2",
    )
    .bind(id)
    .bind(slug)
    .execute(db)
    .await
    .unwrap();
    id
}

async fn told(db: &PgPool, who: Uuid) -> Vec<(String, String, String)> {
    sqlx::query_as(
        "SELECT kind, title, body FROM notification WHERE principal_id = $1 ORDER BY created_at, id",
    )
    .bind(who)
    .fetch_all(db)
    .await
    .unwrap()
}

/// Makes the content type `page` ask for a contact, so its items without one are incomplete.
async fn pages_need_a_contact(a: &App) {
    let mut page = a.ok("GET", "/api/v1/content-types/page", None).await;
    page["fields"].as_array_mut().unwrap().push(json!(
        {"name": "contact", "label": "Contact", "kind": "text", "required": true}
    ));
    a.ok("PUT", "/api/v1/content-types/page", Some(page)).await;
}

async fn news(a: &App, title: &str, path: &str) -> String {
    let v = a
        .ok(
            "POST",
            "/api/v1/content",
            Some(json!({"type": "news", "path": path, "sections": [],
                        "values": {"title": title, "summary": "<p>In short.</p>"}})),
        )
        .await;
    v["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn an_item_that_cannot_be_published_is_reported_once_and_the_rest_go_live() {
    let a = app().await;
    let rosa = person(&a.db, "Rosa", "publisher").await;
    crate::notifications::sweep(&a.db).await.unwrap(); // starts the cursor
    let bad = a.draft("Budget hearing", "/budget").await;
    let good = news(&a, "Leaf pickup", "/leaves").await;
    let old = a.draft("Old notice", "/old").await;
    a.ok("POST", &format!("/api/v1/content/{old}/trash"), None)
        .await;
    sqlx::query("UPDATE content_item SET trashed_at = now() - interval '31 days' WHERE trashed_at IS NOT NULL")
        .execute(&a.db)
        .await
        .unwrap();
    due(&a.db, &bad, 3, rosa).await;
    due(&a.db, &good, 1, rosa).await;
    // The type changes after it was scheduled.
    pages_need_a_contact(&a).await;

    assert_eq!(items::run_due(&a.db).await.unwrap(), (1, 1));
    assert_eq!(a.visit("/leaves").await.status, StatusCode::OK);
    assert_eq!(a.visit("/budget").await.status, StatusCode::NOT_FOUND);
    // Off its schedule, so the next runs leave it alone.
    assert_eq!(state(&a.db, &bad).await, ("draft".into(), false, false));
    for _ in 0..3 {
        assert_eq!(items::run_due(&a.db).await.unwrap(), (0, 0));
        crate::notifications::sweep(&a.db).await.unwrap();
    }
    assert_eq!(reported(&a.db, &bad).await, ["Contact is required."]);
    let day = crate::fmt::day(
        chrono::Utc::now() - chrono::Duration::minutes(3),
        chrono::Utc::now(),
    );
    let said = format!("Budget hearing didn't go live on {day}: its Contact field is empty.");
    assert_eq!(
        told(&a.db, rosa).await,
        [(
            "check".to_owned(),
            said.clone(),
            "It's back in drafts.".to_owned()
        )]
    );

    // On the item, in both editors, until it is scheduled or published.
    let note = format!("{said} Fill in Contact and schedule it again. Not published yet.")
        .replace('\'', "&#39;");
    let note = note.as_str();
    let screens = [
        format!("/admin/content/{bad}"),
        format!("/admin/content/{bad}/edit"),
    ];
    for uri in &screens {
        let page = a.get("*", uri).await;
        assert!(page.body.contains(note), "{uri}: {}", page.body);
    }
    a.ok(
        "PUT",
        &format!("/api/v1/content/{bad}/draft"),
        Some(
            json!({"values": {"title": "Budget hearing", "contact": "The clerk"}, "sections": []}),
        ),
    )
    .await;
    assert!(a.get("*", &screens[0]).await.body.contains(note));
    a.ok(
        "POST",
        &format!("/api/v1/content/{bad}/transitions"),
        Some(json!({"action": "publish"})),
    )
    .await;
    for uri in &screens {
        assert!(!a.get("*", uri).await.body.contains("go live on"), "{uri}");
    }
    assert_eq!(a.visit("/budget").await.status, StatusCode::OK);
}

/// A page that is live keeps its live version when the scheduled update cannot go out.
#[tokio::test]
async fn a_missed_update_leaves_the_live_version_up() {
    let a = app().await;
    let rosa = person(&a.db, "Rosa", "publisher").await;
    crate::notifications::sweep(&a.db).await.unwrap(); // starts the cursor
    let id = a.published("Ferry timetable", "/ferry").await;
    a.ok(
        "PUT",
        &format!("/api/v1/content/{id}/draft"),
        Some(json!({"values": {"title": "Harbor boats"}, "sections": []})),
    )
    .await;
    due(&a.db, &id, 1, rosa).await;
    pages_need_a_contact(&a).await;
    assert_eq!(items::run_due(&a.db).await.unwrap().0, 0);
    assert_eq!(state(&a.db, &id).await, ("draft".into(), false, true));
    assert!(a.visit("/ferry").await.body.contains("Ferry timetable"));
    // And whoever scheduled it is told so.
    crate::notifications::sweep(&a.db).await.unwrap();
    let said = told(&a.db, rosa).await;
    assert!(
        said[0].1.starts_with("Harbor boats didn't go live on "),
        "{said:?}"
    );
    assert_eq!(
        said[0].2,
        "The live version is still up, and this one is back in drafts."
    );
}

#[tokio::test]
async fn an_item_in_the_trash_waits_and_comes_back_as_a_draft() {
    let a = app().await;
    let in_trash = a.draft("Budget hearing", "/budget").await;
    let good = a.draft("Leaf pickup", "/leaves").await;
    due(&a.db, &in_trash, 3, a.who).await;
    due(&a.db, &good, 1, a.who).await;
    a.ok("POST", &format!("/api/v1/content/{in_trash}/trash"), None)
        .await;
    assert_eq!(items::run_due(&a.db).await.unwrap(), (1, 0));
    assert_eq!(a.visit("/leaves").await.status, StatusCode::OK);
    // Its schedule is kept while it is there, and nobody is bothered about it.
    assert_eq!(
        state(&a.db, &in_trash).await,
        ("scheduled".into(), true, false)
    );
    assert!(reported(&a.db, &in_trash).await.is_empty());

    // Restored after its time: a draft, and the screen says so.
    let r = a
        .form(
            PUBLISHER,
            &format!("/admin/content/trash/{in_trash}/restore"),
            "",
        )
        .await;
    assert_eq!(
        r.location, "/admin/content/trash?done=restore-late",
        "{}",
        r.body
    );
    let page = a.get(PUBLISHER, &r.location).await;
    assert!(
        page.body.contains(
            "Restored as a draft. Its time to go live passed while it was in the trash, so its schedule was cleared. Set a new time in page settings."
        ),
        "{}",
        page.body
    );
    assert_eq!(
        state(&a.db, &in_trash).await,
        ("draft".into(), false, false)
    );
    assert_eq!(reported(&a.db, &in_trash).await, ["It was in the trash."]);
    assert_eq!(items::run_due(&a.db).await.unwrap(), (0, 0));
    assert_eq!(a.visit("/budget").await.status, StatusCode::NOT_FOUND);

    // Before its time, it comes back on its schedule.
    let early = a.draft("Road works", "/roads").await;
    due(&a.db, &early, -60, a.who).await;
    a.ok("POST", &format!("/api/v1/content/{early}/trash"), None)
        .await;
    let r = a
        .form(
            PUBLISHER,
            &format!("/admin/content/trash/{early}/restore"),
            "",
        )
        .await;
    assert_eq!(r.location, "/admin/content/trash?done=restore");
    assert_eq!(
        state(&a.db, &early).await,
        ("scheduled".into(), true, false)
    );
    // As a draft it is an editor's again.
    let r = a
        .api(
            EDITOR,
            "POST",
            &format!("/api/v1/content/{in_trash}/trash"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

/// Two pages are scheduled for the same day and the first goes to the trash: the second goes
/// live on time.
#[tokio::test]
async fn the_next_page_goes_live_when_the_first_is_in_the_trash() {
    let a = app().await;
    let first = a.draft("Budget hearing", "/budget").await;
    let second = a.draft("Leaf pickup", "/leaves").await;
    for (id, hours) in [(&first, 1), (&second, 2)] {
        let at = (chrono::Utc::now() + chrono::Duration::hours(hours)).to_rfc3339();
        let r = a
            .api(
                PUBLISHER,
                "POST",
                &format!("/api/v1/content/{id}/transitions"),
                Some(json!({"action": "schedule", "publish_at": at})),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }
    let r = a
        .api(
            PUBLISHER,
            "POST",
            &format!("/api/v1/content/{first}/trash"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(items::run_due(&a.db).await.unwrap(), (0, 0), "not yet");
    // Three hours pass.
    sqlx::query("UPDATE content_item SET publish_at = publish_at - interval '3 hours'")
        .execute(&a.db)
        .await
        .unwrap();
    assert_eq!(items::run_due(&a.db).await.unwrap(), (1, 0));
    assert_eq!(a.visit("/leaves").await.status, StatusCode::OK);
    assert_eq!(a.visit("/budget").await.status, StatusCode::NOT_FOUND);
}

/// The same for an item an extension held while it was off the site.
#[tokio::test]
async fn an_item_held_with_its_extension_comes_back_as_a_draft() {
    let a = app().await;
    let id = a.draft("Budget hearing", "/budget").await;
    due(&a.db, &id, 3, a.who).await;
    sqlx::query("UPDATE content_item SET trashed_at = now(), held_by_extension = 'hello'")
        .execute(&a.db)
        .await
        .unwrap();
    assert_eq!(items::run_due(&a.db).await.unwrap(), (0, 0));
    let mut c = a.db.acquire().await.unwrap();
    let site: Uuid = sqlx::query_scalar("SELECT id FROM site")
        .fetch_one(&mut *c)
        .await
        .unwrap();
    let _ = crate::extensions::unhold(&mut c, site, "hello")
        .await
        .unwrap();
    assert_eq!(state(&a.db, &id).await, ("draft".into(), false, false));
    assert_eq!(items::run_due(&a.db).await.unwrap(), (0, 0));
    assert_eq!(a.visit("/budget").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn one_sites_item_does_not_hold_up_anothers() {
    let t = two().await;
    use crate::admin::content::site_tests::item;
    // On B, an item whose type is asked for more since; on A and B, healthy ones due after it.
    let bad = item(&t, t.b, "Parks trail", "/parks-trail", false).await;
    let a1 = item(&t, t.a, "Alder harbour", "/alder-harbour", false).await;
    let by = Uuid::now_v7();
    due(&t.db, &bad.to_string(), 3, by).await;
    due(&t.db, &a1.to_string(), 2, by).await;
    let n = sqlx::query(
        "UPDATE content_type SET fields = fields || $2::jsonb WHERE site_id = $1
            AND machine_name = (SELECT type FROM content_item WHERE id = $3)",
    )
    .bind(t.b)
    .bind(json!([{"name": "contact", "label": "Contact", "kind": "text", "required": true}]))
    .bind(bad)
    .execute(&t.db)
    .await
    .unwrap()
    .rows_affected();
    assert_eq!(n, 1);
    assert_eq!(items::run_due(&t.db).await.unwrap().0, 1);
    assert_eq!(
        state(&t.db, &a1.to_string()).await,
        ("published".into(), false, true)
    );
    assert_eq!(
        state(&t.db, &bad.to_string()).await,
        ("draft".into(), false, false)
    );
    // The entry is B's.
    let site: Uuid = sqlx::query_scalar(
        "SELECT site_id FROM audit_event WHERE action = 'content.schedule_failed'",
    )
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(site, t.b);
}

/// When the server is what fails, the item stays due and is tried again, for a while; then it
/// is reported like any other.
#[tokio::test]
async fn a_server_failure_is_tried_again_before_it_is_reported() {
    let a = app().await;
    let bad = a.draft("Budget hearing", "/budget").await;
    let good = a.draft("Leaf pickup", "/leaves").await;
    due(&a.db, &bad, 3, a.who).await;
    due(&a.db, &good, 1, a.who).await;
    refuse(&a.db, "content_publication", "INSERT", "item_id", &bad).await;
    assert_eq!(items::run_due(&a.db).await.unwrap().0, 1);
    assert_eq!(a.visit("/leaves").await.status, StatusCode::OK);
    assert_eq!(state(&a.db, &bad).await, ("scheduled".into(), true, false));
    assert!(reported(&a.db, &bad).await.is_empty());

    due(&a.db, &bad, 11, a.who).await;
    for _ in 0..2 {
        assert_eq!(items::run_due(&a.db).await.unwrap().0, 0);
    }
    assert_eq!(state(&a.db, &bad).await, ("draft".into(), false, false));
    assert_eq!(
        reported(&a.db, &bad).await,
        ["Something went wrong on the server."]
    );
}

/// The database refuses `op` on the row of `table` whose `key` is `id`.
async fn refuse(db: &PgPool, table: &str, op: &str, key: &str, id: &str) {
    let row = if op == "DELETE" { "OLD" } else { "NEW" };
    sqlx::raw_sql(&format!(
        "CREATE FUNCTION test_refuse() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF {row}.{key} = '{id}' THEN RAISE EXCEPTION 'no'; END IF;
             RETURN {row};
         END $$;
         CREATE TRIGGER test_refuse BEFORE {op} ON {table}
             FOR EACH ROW EXECUTE FUNCTION test_refuse();"
    ))
    .execute(db)
    .await
    .unwrap();
}

#[tokio::test]
async fn an_item_that_cannot_be_deleted_does_not_keep_the_trash_full() {
    let a = app().await;
    let mut ids = Vec::new();
    for n in 1..=3 {
        let id = a
            .draft(&format!("Old notice {n}"), &format!("/old-{n}"))
            .await;
        a.ok("POST", &format!("/api/v1/content/{id}/trash"), None)
            .await;
        ids.push(id);
    }
    sqlx::query("UPDATE content_item SET trashed_at = now() - interval '31 days'")
        .execute(&a.db)
        .await
        .unwrap();
    refuse(&a.db, "content_item", "DELETE", "id", &ids[0]).await;
    assert_eq!(items::run_due(&a.db).await.unwrap(), (0, 2));
    assert_eq!(items::run_due(&a.db).await.unwrap(), (0, 0));
    // In the activity log, once a day however often it is tried.
    let said: Vec<(String, String)> =
        sqlx::query_as("SELECT level, message FROM activity_log WHERE source = 'Retention'")
            .fetch_all(&a.db)
            .await
            .unwrap();
    assert_eq!(
        said,
        [(
            "failed".to_owned(),
            "\u{201c}Old notice 1\u{201d} could not be deleted from the trash. Something went wrong on the server.".to_owned()
        )]
    );
}

/// When whoever scheduled it does not work here any more, everyone who can publish is told; and
/// an event nobody can be told about holds up no other.
#[tokio::test]
async fn someone_who_can_publish_is_told_when_the_scheduler_has_left() {
    let a = app().await;
    let gone = person(&a.db, "Rosa", "publisher").await;
    let pat = person(&a.db, "Pat", "publisher").await;
    let ed = person(&a.db, "Ed", "editor").await;
    crate::notifications::sweep(&a.db).await.unwrap();
    sqlx::query("UPDATE person SET status = 'suspended' WHERE id = $1")
        .bind(gone)
        .execute(&a.db)
        .await
        .unwrap();
    // Published by Pat, written by someone the database has no record of.
    let theirs = a.draft("Dog licenses", "/dogs").await;
    let mut c = a.db.acquire().await.unwrap();
    super::audit::record(
        &mut c,
        pat,
        "content.publish",
        "content_item",
        &theirs,
        None,
        Some(Value::Null),
    )
    .await
    .unwrap();
    drop(c);
    let bad = a.draft("Budget hearing", "/budget").await;
    due(&a.db, &bad, 3, gone).await;
    pages_need_a_contact(&a).await;
    assert_eq!(items::run_due(&a.db).await.unwrap(), (0, 0));
    crate::notifications::sweep(&a.db).await.unwrap();
    assert_eq!(told(&a.db, pat).await.len(), 1);
    assert!(told(&a.db, gone).await.is_empty() && told(&a.db, ed).await.is_empty());
}
