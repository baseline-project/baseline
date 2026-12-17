//! Phase 5 end to end: pages an extension adds (E05), with the sample (examples/ext-hello: Event
//! reminders, a Send a reminder form, Event places) and the lab (examples/ext-lab: pages that
//! spin, refuse or draw a colour, and a form whose tool spins). Two sites throughout.
use super::tests::fixture;
use crate::sites::tests::{ORIGIN, Two, two};
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine;
use baseline_ext::Package;
use baseline_ext::package::tar;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";

fn v(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

async fn install(t: &Two, host: &str, pkg: &[u8]) {
    let (s, body) = t
        .send(
            "POST",
            host,
            "/api/v1/extensions",
            Some(json!({"package": base64::engine::general_purpose::STANDARD.encode(pkg)})),
        )
        .await;
    assert!(s.is_success(), "{body}");
}

/// The sample with its manifest changed by `f`.
fn variant(f: impl Fn(&str) -> String) -> Vec<u8> {
    let p = Package::read(&fixture("hello.bext")).unwrap();
    let text = f(&p.manifest_text);
    baseline_ext::Manifest::parse(&text).unwrap();
    let samples = serde_json::to_vec(&p.samples).unwrap();
    tar(&[
        ("extension.toml", text.as_bytes()),
        ("component.wasm", &p.wasm),
        ("sample.json", &samples),
        ("CHANGELOG.md", p.changelog.as_bytes()),
    ])
}

/// A published event; returns its id.
async fn event(t: &Two, title: &str, starts: &str, place: &str) -> String {
    let mut values = json!({"title": title, "starts": starts});
    if !place.is_empty() {
        values["place__address"] = json!(place);
    }
    let (s, body) = t
        .send(
            "POST",
            A,
            "/api/v1/content",
            Some(json!({"type": "hello.event", "values": values})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let id = v(&body)["id"].as_str().unwrap().to_owned();
    let (s, body) = t
        .send(
            "POST",
            A,
            &format!("/api/v1/content/{id}/transitions"),
            Some(json!({"action": "publish"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    id
}

/// A person on site A with one role holding `perms`; returns (cookie, role id).
async fn person(t: &Two, name: &str, perms: &[&str]) -> (String, Uuid) {
    let id = Uuid::now_v7();
    let role = Uuid::now_v7();
    sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'person')")
        .bind(id)
        .execute(&t.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO person (id, name, email, status) VALUES ($1, $2, $3, 'active')")
        .bind(id)
        .bind(name)
        .bind(format!("{}@example.org", id.simple()))
        .execute(&t.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO role (id, slug, name, description, permissions) VALUES ($1, $2, $3, '', $4)",
    )
    .bind(role)
    .bind(format!("r{}", role.simple()))
    .bind(format!("{name}'s role"))
    .bind(perms.iter().map(|p| p.to_string()).collect::<Vec<_>>())
    .execute(&t.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO principal_role (principal_id, role_id, site_id) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(role)
        .bind(t.a)
        .execute(&t.db)
        .await
        .unwrap();
    let auth = crate::auth::AuthState::for_tests(ORIGIN);
    let cookie = crate::auth::dev::mint_session_cookie(&t.db, &auth.config, id)
        .await
        .unwrap();
    (cookie, role)
}

/// Roles are shared by every site: only an install administrator changes them.
async fn install_admin(t: &Two) {
    sqlx::query("UPDATE person SET install_admin = true WHERE id = $1")
        .bind(crate::auth::dev::LOADTEST_ADMIN_ID)
        .execute(&t.db)
        .await
        .unwrap();
}

/// A GET as someone else.
async fn get_as(t: &Two, cookie: &str, uri: &str) -> (StatusCode, String) {
    let req = Request::builder()
        .uri(uri)
        .header(header::HOST, A)
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap();
    let res = t.router.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 24)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn perms_of(t: &Two, role: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT permissions FROM role WHERE id = $1")
        .bind(role)
        .fetch_one(&t.db)
        .await
        .unwrap()
}

/// The Content dropdown's markup.
fn content_menu(html: &str) -> &str {
    let at = html
        .find("<span class=\"menu-label\">Content</span>")
        .unwrap();
    let end = html[at..].find("</details>").unwrap() + at;
    &html[at..end]
}

#[tokio::test]
async fn pages_sit_last_in_their_section_one_group_per_extension_a_to_z() {
    let t = two().await;
    install(&t, A, &fixture("lab.bext")).await;
    install(&t, A, &fixture("hello.bext")).await;
    let (s, html) = t.get(A, "/admin/content").await;
    assert_eq!(s, StatusCode::OK);
    let menu = content_menu(&html);
    // After Content's own pages, under a rule and each extension's name: Hello, then Lab.
    let import = menu.find(">Import</a>").unwrap();
    let hello = menu.find("<span>Hello</span>").unwrap();
    let lab = menu.find("<span>Lab</span>").unwrap();
    assert!(import < hello && hello < lab, "{menu}");
    assert!(menu.contains("class=\"dd-ext\""), "{menu}");
    let reminders = menu.find(">Event reminders</a>").unwrap();
    let places = menu.find(">Event places</a>").unwrap();
    assert!(
        hello < reminders && reminders < places && places < lab,
        "{menu}"
    );
    // A sub-page is not in the menu; its page names it in a button.
    assert!(!menu.contains("Send a reminder"), "{menu}");
    // Lab's Reports page is under Reports, not Content.
    assert!(!menu.contains("Draws a colour"));
    assert!(html.contains("href=\"/admin/x/lab/bad\">Draws a colour</a>"));
    // The other site has neither.
    t.admin_of(t.b).await;
    let (_, other) = t.get(B, "/admin/content").await;
    assert!(!other.contains("dd-ext"), "{other}");

    // The page: Section / Page, its icon and title, and "From the Hello extension", always.
    let (s, page) = t.get(A, "/admin/x/hello/reminders").await;
    assert_eq!(s, StatusCode::OK, "{page}");
    assert!(page.contains("<h1>Event reminders</h1>"), "{page}");
    assert!(
        page.contains("From the <a href=\"/admin/extend/hello\">Hello extension</a>"),
        "{page}"
    );
    assert!(page.contains("<li><a href=\"/admin/content\">Content</a></li>"));
    assert!(page.contains("<span aria-current=\"page\">Event reminders</span>"));
    // Marked current in the menu.
    assert!(
        content_menu(&page)
            .contains("href=\"/admin/x/hello/reminders\" aria-current=\"page\">Event reminders"),
        "{page}"
    );
    assert!(page.contains("href=\"/admin/x/hello/remind\""), "{page}");
    // A sub-page: Section / Page / Sub-page.
    let (s, form) = t.get(A, "/admin/x/hello/remind").await;
    assert_eq!(s, StatusCode::OK, "{form}");
    assert!(
        form.contains("<li><a href=\"/admin/x/hello/reminders\">Event reminders</a></li>"),
        "{form}"
    );
    assert!(form.contains("From the <a href=\"/admin/extend/hello\">Hello extension</a>"));
    // E02 says what it adds, linked.
    let (_, e02) = t.get(A, "/admin/extend/hello").await;
    assert!(
        e02.contains("Two pages under Content: <a class=\"ex-add-link\" href=\"/admin/x/hello/reminders\">Event reminders</a> and <a class=\"ex-add-link\" href=\"/admin/x/hello/places\">Event places</a>"),
        "{e02}"
    );
    // Not one of its pages, or not installed here: Not found.
    assert_eq!(
        t.get(A, "/admin/x/hello/nosuch").await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        t.get(B, "/admin/x/hello/reminders").await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_list_gets_host_drawn_filters_and_a_pager() {
    let t = two().await;
    install(&t, A, &fixture("hello.bext")).await;
    let (_, empty) = t.get(A, "/admin/x/hello/reminders").await;
    assert!(
        empty.contains("No events yet. Events you publish show here."),
        "{empty}"
    );
    let mut ids = Vec::new();
    for i in 0..12 {
        let place = if i == 0 { "" } else { "Town hall" };
        ids.push(
            event(
                &t,
                &format!("Meeting {i:02}"),
                &format!("2027-03-{:02}", i + 1),
                place,
            )
            .await,
        );
    }
    let (s, html) = t.get(A, "/admin/x/hello/reminders").await;
    assert_eq!(s, StatusCode::OK, "{html}");
    // Chips (and the phone's Show), with the extension's counts.
    assert!(
        html.contains("<ul class=\"chips\" aria-label=\"Reminder\">"),
        "{html}"
    );
    assert!(
        html.contains("<span class=\"chip-label\">All</span><span class=\"chip-count\">12</span>"),
        "{html}"
    );
    assert!(html.contains("href=\"/admin/x/hello/reminders?reminder=sent\""));
    assert!(html.contains("<details class=\"show-m\""));
    // Ten rows, the pager and the range; times on the site's clock with the zone line.
    assert_eq!(
        html.matches("<td class=\"cell-main\">").count(),
        10,
        "{html}"
    );
    assert!(html.contains("1–10 of 12"), "{html}");
    assert!(
        html.contains("href=\"/admin/x/hello/reminders?page=2\""),
        "{html}"
    );
    assert!(
        html.contains(">Mar 1, 2027<") || html.contains(">Mar 1<"),
        "{html}"
    );
    // Status: shape, colour and words.
    assert!(html.contains("mark-triangle mark-black"), "{html}");
    assert!(html.contains("No place yet"));
    // One Actions menu per row; the red one last, and it asks first.
    assert!(
        html.contains("<span class=\"sr-only\"> for Meeting 00</span>"),
        "{html}"
    );
    let (_, page2) = t.get(A, "/admin/x/hello/reminders?page=2").await;
    assert_eq!(page2.matches("<td class=\"cell-main\">").count(), 2);
    assert!(page2.contains("11–12 of 12"), "{page2}");

    // A row action runs the tool, then the list says so.
    let first = &ids[1];
    let (s, _) = t
        .send_form(
            A,
            &format!("/admin/x/hello/reminders/act?action=mark_sent&id={first}"),
            "",
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let (_, done) = t.get(A, "/admin/x/hello/reminders?did=mark_sent").await;
    assert!(done.contains("Mark as sent: done."), "{done}");
    let (_, sent) = t.get(A, "/admin/x/hello/reminders?reminder=sent").await;
    assert_eq!(
        sent.matches("<td class=\"cell-main\">").count(),
        1,
        "{sent}"
    );
    assert!(sent.contains("Meeting 01"));
    assert!(
        sent.contains("<span class=\"chip-label\">Sent</span><span class=\"chip-count\">1</span>"),
        "{sent}"
    );
    assert!(sent.contains("Showing 1–1 of 1."), "{sent}");
    // The red action asks first: without confirm=1 it goes to the dialog.
    let (s, _) = t
        .send_form(
            A,
            &format!("/admin/x/hello/reminders/act?action=forget&id={first}"),
            "",
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let (s, dlg) = t
        .get(
            A,
            &format!("/admin/x/hello/reminders/confirm?action=forget&id={first}"),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{dlg}");
    assert!(dlg.contains("Forget the reminder?"), "{dlg}");
    assert!(dlg.contains("For Meeting 01."), "{dlg}");
    assert!(dlg.contains("btn-danger"));
    let (s, _) = t
        .send_form(
            A,
            &format!("/admin/x/hello/reminders/act?action=forget&id={first}&confirm=1"),
            "",
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let (_, none) = t.get(A, "/admin/x/hello/reminders?reminder=sent").await;
    assert!(none.contains("Nothing matches these filters."), "{none}");
    // An option the page doesn't declare is ignored, not passed on.
    let (_, odd) = t.get(A, "/admin/x/hello/reminders?reminder=lost").await;
    assert!(odd.contains("1–10 of 12"));
}

#[tokio::test]
async fn a_form_is_checked_here_then_sent_to_its_tool() {
    let t = two().await;
    install(&t, A, &fixture("hello.bext")).await;
    let id = event(&t, "Picnic", "2027-06-01", "").await;
    let (s, form) = t.get(A, "/admin/x/hello/remind").await;
    assert_eq!(s, StatusCode::OK, "{form}");
    // The declared fields, with the extension's choices and notice.
    assert!(
        form.contains("<label class=\"lbl\" for=\"f-event\">"),
        "{form}"
    );
    assert!(
        form.contains(&format!(
            "<option value=\"{id}\" selected>Picnic, Jun 1, 2027</option>"
        )),
        "{form}"
    );
    assert!(form.contains("Picnic has no place yet."), "{form}");
    assert!(form.contains("<legend class=\"lbl\"><span class=\"lbl-text\">Who gets it</span>"));
    assert!(form.contains("Only for events open to the public."));
    assert!(form.contains("<textarea class=\"area\" id=\"f-note\""));
    assert!(form.contains("Send the reminder"));
    // Nothing chosen: the error summary, the field's error, what was typed kept.
    let (s, bad) = t
        .send_form(
            A,
            "/admin/x/hello/remind",
            "f-event=&f-who=staff&f-note=Bring+chairs",
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    assert!(bad.contains("id=\"error-summary\""), "{bad}");
    assert!(
        bad.contains("<a href=\"#f-event\">Event: choose one.</a>"),
        "{bad}"
    );
    assert!(bad.contains(">Bring chairs</textarea>"), "{bad}");
    assert!(bad.contains("value=\"staff\" checked"), "{bad}");
    assert!(!bad.contains("value=\"signed_up\" checked"), "{bad}");
    // Sent: the tool runs (logged), and the list says what happened.
    let (s, _) = t
        .send_form(
            A,
            "/admin/x/hello/remind",
            &format!("f-event={id}&f-who=staff&f-who=press&f-note=Bring+chairs"),
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let logged: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_event WHERE action = 'extension.tool' AND after ->> 'tool' = 'send_reminder'",
    )
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(logged, 1);
    let (_, list) = t.get(A, "/admin/x/hello/reminders?done=remind").await;
    assert!(list.contains("The reminder is marked as sent."), "{list}");
    assert!(list.contains("mark-circle mark-green"), "{list}");
    // The tool's own refusal shows in the summary, with what was typed.
    let (s, no) = t
        .send_form(
            A,
            "/admin/x/hello/remind",
            "f-event=00000000-0000-0000-0000-000000000000",
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{no}");
    assert!(no.contains("Choose one of the published events."), "{no}");
}

#[tokio::test]
async fn when_the_extension_fails_the_page_says_so_and_keeps_what_was_typed() {
    let t = two().await;
    install(&t, A, &fixture("lab.bext")).await;
    // It spins: stopped, "did not answer in time", Try again.
    let (s, html) = t.get(A, "/admin/x/lab/spin").await;
    assert_eq!(s, StatusCode::BAD_GATEWAY, "{html}");
    assert!(html.contains("This page could not be shown"), "{html}");
    assert!(html.contains("The Lab extension did not answer in time. Nothing was changed."));
    assert!(html.contains("href=\"/admin/x/lab/spin\""));
    assert!(html.contains("Try again"));
    assert!(html.contains("From the <a href=\"/admin/extend/lab\">Lab extension</a>"));
    // It refuses, with a reason; it draws a status the kit doesn't have.
    let (_, html) = t.get(A, "/admin/x/lab/refuse").await;
    assert!(
        html.contains("The Lab extension said: the lab is closed."),
        "{html}"
    );
    let (s, html) = t.get(A, "/admin/x/lab/bad").await;
    assert_eq!(s, StatusCode::BAD_GATEWAY);
    assert!(html.contains("sent something this page can"), "{html}");
    assert!(!html.contains("rainbow"));
    // A form whose tool spins: drawn again from its declaration with what was typed.
    let (s, form) = t.get(A, "/admin/x/lab/form").await;
    assert_eq!(s, StatusCode::OK, "{form}");
    let (s, html) = t
        .send_form(
            A,
            "/admin/x/lab/form",
            "f-name=Ada+%3CL%3E&f-note=Line+one%0ALine+two&f-kinds=b&f-loud=on",
        )
        .await;
    assert_eq!(s, StatusCode::BAD_GATEWAY, "{html}");
    assert!(html.contains("This page could not be shown"), "{html}");
    assert!(html.contains("What you typed is below."), "{html}");
    assert!(
        html.contains("value=\"Ada &#60;L&#62;\"") || html.contains("value=\"Ada &lt;L&gt;\""),
        "{html}"
    );
    assert!(
        html.contains(">Line one\nLine two</textarea>")
            || html.contains(">Line one\r\nLine two</textarea>"),
        "{html}"
    );
    assert!(html.contains("value=\"b\" checked"), "{html}");
    assert!(!html.contains("value=\"a\" checked"), "{html}");
    assert!(
        html.contains("role=\"switch\" id=\"f-loud\" name=\"f-loud\" checked"),
        "{html}"
    );
    // A tool that refuses: its words in the error summary.
    let (s, html) = t.send_form(A, "/admin/x/lab/no", "f-name=x").await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{html}");
    assert!(html.contains("The lab says no to that name."), "{html}");
}

#[tokio::test]
async fn a_page_needs_its_permission_and_goes_when_its_extension_does() {
    let t = two().await;
    install(&t, A, &fixture("hello.bext")).await;
    // An editor with no reminder permission: not in the menu, and 403 at the address.
    let (cookie, role) = person(&t, "Edie", &["content.view", "content.edit"]).await;
    let (_, html) = get_as(&t, &cookie, "/admin/content").await;
    assert!(!html.contains("Event reminders"), "{html}");
    assert!(html.contains(">Event places</a>"), "{html}");
    // Event places needs content.view: it opens, with no link to Extend, which she can't open.
    let (s, html) = get_as(&t, &cookie, "/admin/x/hello/places").await;
    assert_eq!(s, StatusCode::OK, "{html}");
    assert!(!html.contains("href=\"/admin/extend"), "{html}");
    assert!(html.contains("From the Hello extension"), "{html}");
    let (s, _) = get_as(&t, &cookie, "/admin/x/hello/reminders").await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // Given "See event reminders": in the menu and shown, but without the sub-page's button
    // or actions that need "Send event reminders".
    sqlx::query(
        "UPDATE role SET permissions = permissions || '{ext.hello.see_reminders}' WHERE id = $1",
    )
    .bind(role)
    .execute(&t.db)
    .await
    .unwrap();
    event(&t, "Picnic", "2027-06-01", "Park").await;
    let (s, html) = get_as(&t, &cookie, "/admin/x/hello/reminders").await;
    assert_eq!(s, StatusCode::OK, "{html}");
    assert!(content_menu(&html).contains(">Event reminders</a>"));
    assert!(!html.contains("href=\"/admin/x/hello/remind\""), "{html}");
    assert!(!html.contains("Mark as sent"), "{html}");
    assert_eq!(
        get_as(&t, &cookie, "/admin/x/hello/remind").await.0,
        StatusCode::FORBIDDEN
    );

    // Turned off: its pages leave the menu; the address says so. Only those who manage
    // extensions get Turn on.
    t.send_form(A, "/admin/extend/hello/toggle", "on=0&confirm=1")
        .await;
    let (s, html) = get_as(&t, &cookie, "/admin/x/hello/reminders").await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains("The Hello extension is turned off"), "{html}");
    assert!(html.contains("Ask a site administrator to turn it on."));
    assert!(!html.contains("Turn on Hello"));
    assert!(!html.contains("class=\"dd-ext\""), "{html}");
    let (_, admin) = t.get(A, "/admin/x/hello/reminders").await;
    assert!(admin.contains("Turn on Hello"), "{admin}");
    assert!(admin.contains("name=\"back\" value=\"/admin/x/hello/reminders\""));
    let (s, _) = t.send_form(A, "/admin/x/hello/remind", "f-event=x").await;
    assert_eq!(s, StatusCode::OK);
    // Turning it on from there comes back to the page.
    let (s, html) = t
        .send_form(
            A,
            "/admin/extend/hello/toggle",
            "on=1&back=%2Fadmin%2Fx%2Fhello%2Freminders",
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER, "{html}");
    let (_, html) = t.get(A, "/admin/x/hello/reminders").await;
    assert!(
        html.contains("<h1>Event reminders</h1>") && html.contains("Picnic"),
        "{html}"
    );

    // Removed: the standard Not found.
    let (s, _) = t.send_form(A, "/admin/extend/hello/remove", "").await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let (s, html) = t.get(A, "/admin/x/hello/reminders").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert!(html.contains("We cannot find that page"));
}

#[tokio::test]
async fn roles_get_one_group_per_extension_kept_while_off_and_held() {
    let t = two().await;
    install_admin(&t).await;
    let (_, role) = person(&t, "Edie", &["content.view"]).await;
    let page = format!("/admin/people/roles/{role}");
    let (_, before) = t.get(A, &page).await;
    assert!(!before.contains("From extensions"), "{before}");

    // A fresh install: its own group after Baseline's, every box empty but the administrator's.
    install(&t, A, &fixture("hello.bext")).await;
    install(&t, A, &fixture("lab.bext")).await;
    let (_, html) = t.get(A, &page).await;
    let settings = html.find(">Settings</legend>").unwrap();
    let hello = html
        .find("<span>Hello</span><span class=\"pp-group-tag\">Extension</span>")
        .unwrap();
    let lab = html
        .find("<span>Lab</span><span class=\"pp-group-tag\">Extension</span>")
        .unwrap();
    assert!(settings < hello && hello < lab, "{html}");
    assert!(
        html.contains("name=\"perm\" value=\"ext.hello.see_reminders\">"),
        "{html}"
    );
    assert!(html.contains("Marks events as reminded, with a note."));
    assert!(html.contains("From extensions"));
    let (_, admin) = t
        .get(
            A,
            "/admin/people/roles/01938a00-0000-7000-8000-000000000001",
        )
        .await;
    assert!(
        admin.contains("value=\"ext.hello.see_reminders\" checked disabled"),
        "{admin}"
    );

    // Ticked and saved.
    let (s, _) = t
        .send_form(
            A,
            &page,
            "name=Edie%27s+role&perm=content.view&perm=ext.hello.see_reminders&perm=ext.lab.poke",
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let mut has = perms_of(&t, role).await;
    has.sort();
    assert_eq!(
        has,
        ["content.view", "ext.hello.see_reminders", "ext.lab.poke"]
    );
    // "Who can do what?" lists them.
    let (_, who) = t
        .get(
            A,
            "/admin/people/roles/who-can?action=ext.hello.see_reminders",
        )
        .await;
    assert!(
        who.contains("See event reminders (Hello extension)"),
        "{who}"
    );
    assert!(who.contains("Edie"), "{who}");

    // Off: the group stays, locked, with the note; saving leaves its ticks alone.
    t.send_form(A, "/admin/extend/lab/toggle", "on=0&confirm=1")
        .await;
    let (_, html) = t.get(A, &page).await;
    assert!(
        html.contains("value=\"ext.lab.poke\" checked disabled"),
        "{html}"
    );
    assert!(
        html.contains("Turned off. These come back as they are when the extension is turned on.")
    );
    let (s, _) = t
        .send_form(A, &page, "name=Edie%27s+role&perm=content.view")
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let has = perms_of(&t, role).await;
    assert!(has.contains(&"ext.lab.poke".to_owned()), "{has:?}");
    assert!(
        !has.contains(&"ext.hello.see_reminders".to_owned()),
        "{has:?}"
    );

    // Removed: the group goes, the ticks stay; installed again within 30 days, they're back.
    t.send_form(A, "/admin/extend/lab/remove", "").await;
    let (_, html) = t.get(A, &page).await;
    assert!(!html.contains("<span>Lab</span>"), "{html}");
    assert!(
        perms_of(&t, role)
            .await
            .contains(&"ext.lab.poke".to_owned())
    );
    install(&t, A, &fixture("lab.bext")).await;
    let (_, html) = t.get(A, &page).await;
    assert!(html.contains("value=\"ext.lab.poke\" checked"), "{html}");

    // After 30 days, it is gone for good, and so are its ticks.
    t.send_form(A, "/admin/extend/lab/remove", "").await;
    sqlx::query("UPDATE extension SET removed_at = now() - interval '31 days' WHERE name = 'lab'")
        .execute(&t.db)
        .await
        .unwrap();
    super::sweep(&t.db).await.unwrap();
    assert!(
        !perms_of(&t, role)
            .await
            .contains(&"ext.lab.poke".to_owned())
    );
}

#[tokio::test]
async fn an_update_that_drops_a_permission_takes_its_ticks_and_one_it_adds_starts_empty() {
    let t = two().await;
    install_admin(&t).await;
    install(&t, A, &fixture("hello.bext")).await;
    let (_, role) = person(
        &t,
        "Edie",
        &[
            "content.view",
            "ext.hello.see_reminders",
            "ext.hello.send_reminders",
        ],
    )
    .await;
    // 1.4.0 drops Send event reminders (its form and actions go with it) and adds another.
    let bytes = variant(|m| {
        let m = m.replace("version = \"1.3.0\"", "version = \"1.4.0\"");
        let m = m.replace(
            "name = \"send_reminders\"\nlabel = \"Send event reminders\"\nhelp = \"Marks events as reminded, with a note.\"",
            "name = \"plan_reminders\"\nlabel = \"Plan event reminders\"",
        );
        m.replace(
            "permission = \"send_reminders\"",
            "permission = \"plan_reminders\"",
        )
    });
    let old = Package::read(&fixture("hello.bext")).unwrap().manifest;
    let pkg = Package::read(&bytes).unwrap();
    // E04's words.
    let d = baseline_ext::diff::Diff::of(&old, &pkg.manifest);
    assert_eq!(d.permissions_added, ["plan_reminders"]);
    assert_eq!(d.permissions_removed, ["send_reminders"]);
    let words = super::updates::change_words(&old, &pkg.manifest, &d, &[]);
    assert!(
        words.contains(&"Adds a permission: Plan event reminders. No role has it yet, except site administrators.".to_owned()),
        "{words:?}"
    );
    assert!(
        words.contains(
            &"Removes a permission: Send event reminders. Roles that have it lose it.".to_owned()
        ),
        "{words:?}"
    );
    crate::sites::scope(t.a, async {
        let prepared = super::prepare(&pkg.manifest).unwrap();
        super::updates::apply(
            &t.db,
            t.a,
            crate::auth::dev::LOADTEST_ADMIN_ID,
            &pkg,
            &bytes,
            None,
            &prepared,
            false,
        )
        .await
        .unwrap();
    })
    .await;
    let mut has = perms_of(&t, role).await;
    has.sort();
    assert_eq!(has, ["content.view", "ext.hello.see_reminders"]);
    let (_, html) = t.get(A, &format!("/admin/people/roles/{role}")).await;
    assert!(
        html.contains("name=\"perm\" value=\"ext.hello.plan_reminders\">"),
        "{html}"
    );
    assert!(!html.contains("ext.hello.send_reminders"));
    // Its tools now need the new permission.
    let p: Option<String> = sqlx::query_scalar(
        "SELECT permission FROM extension_tool WHERE name = 'send_reminder' AND site_id = $1",
    )
    .bind(t.a)
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(p.as_deref(), Some("ext.hello.plan_reminders"));
    let _ = B;
}
