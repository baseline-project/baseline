//! Forms against a real Postgres: the builder without script, the JSON API, a form on a public
//! page served from the store, sending it (errors, robots, a stale token), the answers screens,
//! the CSV, the email job and retention.

use crate::AppState;
use crate::content::seed;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

struct App {
    router: Router,
    db: PgPool,
    editor: Uuid,
}

struct Res {
    status: StatusCode,
    location: String,
    body: String,
    headers: axum::http::HeaderMap,
}

async fn app(db: PgPool) -> App {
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
        editor: Uuid::now_v7(),
    }
}

impl App {
    async fn send(&self, req: Request<Body>) -> Res {
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let location = headers
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        Res {
            status,
            location,
            headers,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    fn req(&self, method: &str, uri: &str) -> axum::http::request::Builder {
        Request::builder().method(method).uri(uri).header(
            crate::content::actor::PRINCIPAL_HEADER,
            self.editor.to_string(),
        )
    }

    async fn ok(&self, method: &str, uri: &str, body: Option<Value>) -> Value {
        let mut r = self.req(method, uri);
        let body = match body {
            Some(b) => {
                r = r.header("content-type", "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let r = self.send(r.body(body).unwrap()).await;
        assert!(
            r.status.is_success(),
            "{method} {uri}: {} {}",
            r.status,
            r.body
        );
        serde_json::from_str(&r.body).unwrap_or(Value::Null)
    }

    async fn get(&self, uri: &str) -> Res {
        self.send(self.req("GET", uri).body(Body::empty()).unwrap())
            .await
    }

    async fn post(&self, uri: &str, form: &str) -> Res {
        self.send(
            self.req("POST", uri)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(form.to_owned()))
                .unwrap(),
        )
        .await
    }

    /// As a visitor: no principal header.
    async fn visit(&self, uri: &str) -> Res {
        self.send(Request::get(uri).body(Body::empty()).unwrap())
            .await
    }

    async fn send_form(&self, id: &str, form: &str) -> Res {
        self.send(
            Request::post(format!("/forms/{id}"))
                .header("content-type", "application/x-www-form-urlencoded")
                .header("sec-fetch-site", "same-origin")
                .body(Body::from(form.to_owned()))
                .unwrap(),
        )
        .await
    }

    async fn count(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM form_submission")
            .fetch_one(&self.db)
            .await
            .unwrap()
    }
}

fn pothole() -> Value {
    json!({
        "label": "Report a pothole",
        "status": "published",
        "questions": [
            {"id": "where", "kind": "short_text", "label": "Where is it?", "required": true,
             "help": "A street address or the nearest corner."},
            {"id": "blocking", "kind": "single", "label": "Is it blocking traffic?",
             "options": ["Yes", "No"], "required": true},
            {"id": "lane", "kind": "short_text", "label": "Which lane?", "required": true,
             "show_if": {"question": "blocking", "equals": "Yes"}},
            {"id": "email", "kind": "email", "label": "Your email"}
        ],
        "confirmation": "Thanks. We have your report.\n\nA crew checks every weekday.",
        "email_to": ["inspections@example.org"],
        "store": true
    })
}

/// A published page with the form on it; returns the form's id.
async fn page_with_form(a: &App) -> String {
    let f = a.ok("POST", "/api/v1/forms", Some(pothole())).await;
    let item = a
        .ok(
            "POST",
            "/api/v1/content",
            Some(
                json!({"type": "page", "path": "/report", "values": {"title": "Report a problem"},
                         "sections": [{"type": "form", "values": {"form": "report_a_pothole"}}]}),
            ),
        )
        .await;
    let id = item["id"].as_str().unwrap().to_owned();
    a.ok(
        "POST",
        &format!("/api/v1/content/{id}/transitions"),
        Some(json!({"action": "publish"})),
    )
    .await;
    f["id"].as_str().unwrap().to_owned()
}

fn enc(s: &str) -> String {
    crate::admin::gate::enc(s)
}

#[sqlx::test]
async fn a_form_on_a_page_is_sent_and_read(db: PgPool) {
    let a = app(db).await;
    let id = page_with_form(&a).await;
    let fid = Uuid::parse_str(&id).unwrap();

    // The page comes from the store, form and token included, with its own path filled in.
    let page = a.visit("/report").await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body
            .contains(&format!("action=\"/forms/{}", fid.simple()))
    );
    assert!(page.body.contains("name=\"_page\" value=\"/report\""));
    assert!(page.body.contains("name=\"_t\""));
    assert!(page.body.contains("<legend>Is it blocking traffic?"));
    assert!(page.body.contains("data-if=\"blocking\""));
    let stored: String =
        sqlx::query_scalar("SELECT html FROM rendered_page WHERE path = '/report'")
            .fetch_one(&a.db)
            .await
            .unwrap();
    let token_attr = stored
        .split("name=\"_t\" value=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    assert!(page.body.contains(token_attr), "served from the store");

    let token = crate::forms::public::fresh_token(&a.db, fid, 30)
        .await
        .unwrap();
    let base = format!("_page=%2Freport&_t={}&website=", enc(&token));

    // Something to fix: 422, the summary links to the field, the entry is kept as typed.
    let r = a
        .send_form(
            &id,
            &format!("{base}&where=&blocking=Yes&lane=&email=not+an+email"),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("<title>Error: Report a problem"));
    assert!(r.body.contains("href=\"#f-where\""));
    assert!(r.body.contains("href=\"#f-lane\""));
    assert!(r.body.contains("value=\"not an email\""));
    assert!(r.body.contains("aria-invalid=\"true\""));
    assert!(r.body.contains("value=\"Yes\" checked"));
    assert_eq!(a.count().await, 0);

    // A hidden question isn't required.
    let r = a
        .send_form(
            &id,
            &format!("{base}&where=Main+St&blocking=No&lane=&email="),
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let sid: Uuid = sqlx::query_scalar("SELECT id FROM form_submission")
        .fetch_one(&a.db)
        .await
        .unwrap();
    let reference = crate::forms::reference(sid);
    assert_eq!(
        r.location,
        format!("/report?sent={fid}&ref={reference}#form-{}", fid.simple())
    );
    assert_eq!(a.count().await, 1);
    let answers: Value = sqlx::query_scalar("SELECT answers FROM form_submission")
        .fetch_one(&a.db)
        .await
        .unwrap();
    assert_eq!(answers, json!({"where": "Main St", "blocking": "No"}));

    // The confirmation, in the form's place.
    let r = a
        .visit(&format!("/report?sent={fid}&ref={reference}"))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("A crew checks every weekday."));
    assert!(r.body.contains(&format!("<strong>{reference}</strong>")));
    assert!(!r.body.contains("name=\"_t\""));
    assert!(r.body.contains("noindex"));
    assert_eq!(r.headers.get(header::CACHE_CONTROL).unwrap(), "no-store");

    // The email goes by a job, with a link to the answer.
    let mailer = std::sync::Arc::new(crate::auth::ConsoleMailer::default());
    let handlers = crate::forms::work::handlers(
        crate::jobs::Handlers::new(),
        mailer.clone(),
        "http://localhost".into(),
    );
    crate::jobs::drain(&a.db, &handlers).await.unwrap();
    let sent = mailer.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].to, "inspections@example.org");
    assert!(sent[0].text.contains("Where is it?\nMain St"));
    assert!(
        sent[0]
            .text
            .contains("/admin/structure/forms/report_a_pothole/answers/")
    );

    // S15 counts it as new; opening it marks it read.
    let list = a.get("/admin/structure/forms").await;
    assert_eq!(list.status, StatusCode::OK);
    assert!(list.body.contains("Report a pothole"));
    assert!(list.body.contains("<b>1</b> new / 1"));
    let answers = a
        .get("/admin/structure/forms/report_a_pothole/answers")
        .await;
    assert_eq!(answers.status, StatusCode::OK);
    assert!(answers.body.contains("Main St"));
    // Found by search: a word, and the reference.
    for q in ["main", reference.as_str()] {
        let found = a
            .get(&format!(
                "/admin/structure/forms/report_a_pothole/answers?q={}",
                enc(q)
            ))
            .await;
        assert!(found.body.contains(&format!("Ref. {reference}")), "{q}");
    }
    let none = a
        .get("/admin/structure/forms/report_a_pothole/answers?q=nobody&show=read")
        .await;
    assert!(none.body.contains("No answers match"));
    let one = a
        .get(&format!(
            "/admin/structure/forms/report_a_pothole/answers/{sid}"
        ))
        .await;
    assert_eq!(one.status, StatusCode::OK);
    assert!(one.body.contains("Main St"));
    let unread: i64 = sqlx::query_scalar("SELECT sum(unread)::bigint FROM form_tally")
        .fetch_one(&a.db)
        .await
        .unwrap();
    assert_eq!(unread, 0);

    // The CSV.
    let csv = a
        .get("/admin/structure/forms/report_a_pothole/answers.csv")
        .await;
    assert_eq!(csv.status, StatusCode::OK);
    assert!(csv.body.contains("\"Where is it?\""));
    assert!(csv.body.contains("\"Main St\""));

    // Deleting: the confirm first, then the post.
    let confirm = a
        .get(&format!(
            "/admin/structure/forms/report_a_pothole/answers/{sid}?delete=1"
        ))
        .await;
    assert!(confirm.body.contains("Delete this answer?"));
    assert_eq!(a.count().await, 1);
    let r = a
        .post(
            &format!("/admin/structure/forms/report_a_pothole/answers/{sid}/delete"),
            "",
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(a.count().await, 0);

    // Several at once.
    for _ in 0..3 {
        a.send_form(&id, &format!("{base}&where=Elm+St&blocking=No&email="))
            .await;
    }
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM form_submission ORDER BY id")
        .fetch_all(&a.db)
        .await
        .unwrap();
    assert_eq!(ids.len(), 3);
    let picked = format!("id={}&id={}", ids[0], ids[1]);
    let confirm = a
        .get(&format!(
            "/admin/structure/forms/report_a_pothole/answers?confirm=bulk&{picked}"
        ))
        .await;
    assert!(confirm.body.contains("2 answers"));
    let r = a
        .post(
            "/admin/structure/forms/report_a_pothole/answers/delete",
            &picked,
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(r.location.contains("deleted=2"));
    assert_eq!(a.count().await, 1);
}

#[sqlx::test]
async fn robots_and_strangers_are_turned_away(db: PgPool) {
    let a = app(db).await;
    let id = page_with_form(&a).await;
    let fid = Uuid::parse_str(&id).unwrap();
    let answers = "where=Main+St&blocking=No";

    // A made-up token: back to the page, nothing kept.
    let r = a
        .send_form(&id, &format!("_page=%2Freport&_t=1.abc&{answers}"))
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(r.location.starts_with("/report#form-"));
    // A token for another form.
    let other = crate::forms::public::fresh_token(&a.db, Uuid::now_v7(), 30)
        .await
        .unwrap();
    a.send_form(
        &id,
        &format!("_page=%2Freport&_t={}&{answers}", enc(&other)),
    )
    .await;
    // The honeypot, and a post a second after the page was made: thanked, not kept.
    let t = crate::forms::public::fresh_token(&a.db, fid, 30)
        .await
        .unwrap();
    let r = a
        .send_form(
            &id,
            &format!("_page=%2Freport&_t={}&website=spam&{answers}", enc(&t)),
        )
        .await;
    assert!(r.location.contains("?sent="));
    let quick = crate::forms::public::fresh_token(&a.db, fid, 0)
        .await
        .unwrap();
    let r = a
        .send_form(
            &id,
            &format!("_page=%2Freport&_t={}&{answers}", enc(&quick)),
        )
        .await;
    assert!(r.location.contains("?sent="));
    assert_eq!(a.count().await, 0);

    // Too old: asked to send again, answers kept.
    let old = crate::forms::public::fresh_token(&a.db, fid, 40 * 24 * 3600)
        .await
        .unwrap();
    let r = a
        .send_form(&id, &format!("_page=%2Freport&_t={}&{answers}", enc(&old)))
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("open a long time"));
    assert!(r.body.contains("value=\"Main St\""));

    // Another site's page can't post it.
    let r = a
        .send(
            Request::post(format!("/forms/{id}"))
                .header("content-type", "application/x-www-form-urlencoded")
                .header("sec-fetch-site", "cross-site")
                .body(Body::from(format!(
                    "_page=%2Freport&_t={}&{answers}",
                    enc(&t)
                )))
                .unwrap(),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // An unknown form: back where it came from.
    let r = a
        .send_form(&Uuid::now_v7().to_string(), "_page=%2Freport")
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(a.count().await, 0);
}

#[sqlx::test]
async fn the_builder_works_without_script(db: PgPool) {
    let a = app(db).await;
    // A new form, with a question added and filled in through draft round trips.
    let r = a.get("/admin/structure/forms/new").await;
    assert_eq!(r.status, StatusCode::OK);
    let r = a
        .post(
            "/admin/structure/forms",
            "label=Volunteer+sign-up&status=draft&store=on&spam_check=on&confirmation=Thanks&submit_label=Send&new_kind=single&then=add",
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Not saved yet"));
    let qid = r
        .body
        .split("name=\"qid\" value=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .to_owned();
    // Saving with the question empty: 422, the summary links to the open question's field.
    let base = format!(
        "label=Volunteer+sign-up&status=draft&store=on&spam_check=on&confirmation=Thanks&submit_label=Send&open={qid}&qid={qid}&q.{qid}.kind=single"
    );
    let r = a
        .post(
            "/admin/structure/forms",
            &format!("{base}&q-{qid}-label=&q-{qid}-options=Yes&then=save"),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains(&format!("href=\"#q-{qid}-label\"")));
    assert!(r.body.contains(&format!("href=\"#q-{qid}-options\"")));
    assert!(r.body.contains("value=\"Volunteer sign-up\""));
    let r = a
        .post(
            "/admin/structure/forms",
            &format!(
                "{base}&q-{qid}-label=Which+days%3F&q-{qid}-options=Saturday%0ASunday&q.{qid}.required=on&then=save"
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(
        r.location,
        "/admin/structure/forms/volunteer_sign_up?saved=1"
    );
    let f = a.ok("GET", "/api/v1/forms/volunteer_sign_up", None).await;
    assert_eq!(f["questions"][0]["options"], json!(["Saturday", "Sunday"]));
    assert_eq!(f["questions"][0]["required"], json!(true));
    // Edit opens a question; the builder page shows it.
    let r = a
        .get(&format!("/admin/structure/forms/volunteer_sign_up?q={qid}"))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains(&format!("id=\"q-{qid}-label\"")));
    // Nowhere for answers to go is refused.
    let r = a
        .post(
            "/admin/structure/forms/volunteer_sign_up",
            "label=Volunteer+sign-up&status=draft&confirmation=Thanks&submit_label=Send&then=save",
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("href=\"#store\""));
    // Delete.
    assert_eq!(
        a.get("/admin/structure/forms/volunteer_sign_up/delete")
            .await
            .status,
        StatusCode::OK
    );
    let r = a
        .post("/admin/structure/forms/volunteer_sign_up/delete", "")
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(
        a.get("/admin/structure/forms/volunteer_sign_up")
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test]
async fn saving_a_form_rebuilds_its_pages_and_retention_deletes(db: PgPool) {
    let a = app(db).await;
    let id = page_with_form(&a).await;
    a.visit("/report").await;
    let stored = || async {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM rendered_page WHERE path = '/report')",
        )
        .fetch_one(&a.db)
        .await
        .unwrap()
    };
    assert!(stored().await);
    let mut f = pothole();
    f["status"] = json!("draft");
    a.ok("PUT", "/api/v1/forms/report_a_pothole", Some(f)).await;
    assert!(!stored().await);
    let page = a.visit("/report").await;
    assert!(!page.body.contains("<form method=\"post\""));

    // Retention: the form keeps answers 30 days.
    let mut f = pothole();
    f["keep_days"] = json!(30);
    a.ok("PUT", "/api/v1/forms/report_a_pothole", Some(f)).await;
    let fid = Uuid::parse_str(&id).unwrap();
    for days in [1, 31, 400] {
        sqlx::query(
            "INSERT INTO form_submission (id, form_id, created_at, answers)
             VALUES ($1, $2, now() - make_interval(days => $3), '{}')",
        )
        .bind(Uuid::now_v7())
        .bind(fid)
        .bind(days)
        .execute(&a.db)
        .await
        .unwrap();
    }
    assert_eq!(crate::forms::work::retention(&a.db).await.unwrap(), 2);
    assert_eq!(a.count().await, 1);
    let total: i64 = sqlx::query_scalar("SELECT sum(total)::bigint FROM form_tally")
        .fetch_one(&a.db)
        .await
        .unwrap();
    assert_eq!(total, 1);

    // The nightly refresh drops pages whose token is old.
    a.visit("/report").await;
    sqlx::query("UPDATE rendered_page SET rendered_at = now() - interval '8 days'")
        .execute(&a.db)
        .await
        .unwrap();
    assert_eq!(crate::forms::work::refresh(&a.db, 7).await.unwrap(), 1);
}
