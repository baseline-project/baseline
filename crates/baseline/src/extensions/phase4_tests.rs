//! Extensions API 1.2 end to end, with the sample (examples/ext-hello): its nightly job asks a
//! host for public holidays (`http`), keeps them (`kv`), and its section shows them. The host is
//! a local server behind a resolver the tests control, so the SSRF guard is exercised through
//! the guest too. Two sites throughout.
use super::net::{self, BoxFuture, Net, Resolve};
use super::tests::fixture;
use crate::sites::scope;
use crate::sites::tests::{Two, two};
use axum::{Router, routing::get};
use base64::Engine;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";

/// Answers every name with the next address in `answers` (the last repeats).
struct Dns {
    answers: Vec<SocketAddr>,
    asked: Mutex<usize>,
}

impl Resolve for Dns {
    fn resolve<'a>(
        &'a self,
        _host: &'a str,
        _port: u16,
    ) -> BoxFuture<'a, std::io::Result<Vec<SocketAddr>>> {
        Box::pin(async move {
            let mut n = self.asked.lock().unwrap();
            let a = self.answers[(*n).min(self.answers.len() - 1)];
            *n += 1;
            Ok(vec![a])
        })
    }
}

async fn holidays_server() -> SocketAddr {
    let app = Router::new().route( // manifest: exempt (the test's own stand-in host)
        "/api/v3/NextPublicHolidays/US",
        get(|| async {
            axum::Json(json!([
                {"date": "2027-01-01", "localName": "New Year's Day", "name": "New Year's Day"},
                {"date": "2027-01-18", "localName": "Martin Luther King, Jr. Day", "name": "Martin Luther King, Jr. Day"}
            ]))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

fn net_to(server: SocketAddr, answers: Vec<SocketAddr>) -> Net {
    Net {
        resolver: Arc::new(Dns {
            answers,
            asked: Mutex::new(0),
        }),
        allow: vec![server],
        https_only: false,
        ..Net::default()
    }
}

async fn install(t: &Two, host: &str, name: &str) {
    let pkg = base64::engine::general_purpose::STANDARD.encode(fixture(name));
    let (s, body) = t
        .send(
            "POST",
            host,
            "/api/v1/extensions",
            Some(json!({"package": pkg})),
        )
        .await;
    assert!(s.is_success(), "{body}");
}

async fn holidays_page(t: &Two, host: &str) -> String {
    let (_, body) = t
        .send(
            "POST",
            host,
            "/api/v1/content",
            Some(json!({"type": "page", "path": "/holidays", "values": {"title": "Holidays"},
                        "sections": [{"type": "hello.holidays", "values": {"heading": "Days off"}}]})),
        )
        .await;
    let id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    t.send(
        "POST",
        host,
        &format!("/api/v1/content/{id}/transitions"),
        Some(json!({"action": "publish"})),
    )
    .await;
    id
}

async fn redraw(t: &Two, site: uuid::Uuid, id: &str) {
    let item: uuid::Uuid = id.parse().unwrap();
    scope(site, async {
        let mut tx = t.db.begin().await.unwrap();
        crate::content::render::render_item(&mut tx, item)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn a_job_fetches_keeps_and_the_page_shows_it() {
    let server = holidays_server().await;
    let t = two().await;
    t.admin_of(t.b).await;
    install(&t, A, "hello.bext").await;
    install(&t, B, "hello.bext").await;
    let (s, _) = t
        .send(
            "PUT",
            A,
            "/api/v1/extensions/hello/settings",
            Some(json!({"values": {"source": format!("http://date.nager.at:{}", server.port())}})),
        )
        .await;
    assert!(s.is_success());
    let id = holidays_page(&t, A).await;
    let (_, html) = t.get(A, "/holidays").await;
    assert!(html.contains("No holidays fetched yet."), "{html}");
    let deps: Vec<String> =
        sqlx::query_scalar("SELECT dependencies FROM rendered_page WHERE path = '/holidays'")
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert!(
        deps.contains(&"ext-data:hello:holidays".to_owned()),
        "{deps:?}"
    );

    // The nightly job, run now, through the guard to the "host".
    net::with(
        net_to(server, vec![server]),
        scope(t.a, super::cron::run(&t.db, "hello", "holidays")),
    )
    .await
    .unwrap();
    let (_, e02) = t.get(A, "/admin/extend/hello").await;
    assert!(
        e02.contains("Kept the next 2 public holidays for US."),
        "{e02}"
    );
    // Writing the key dropped the page and queued it; drawn again, it shows them.
    let gone: i64 =
        sqlx::query_scalar("SELECT count(*) FROM rendered_page WHERE path = '/holidays'")
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert_eq!(gone, 0);
    redraw(&t, t.a, &id).await;
    let (_, html) = t.get(A, "/holidays").await;
    assert!(
        html.contains("New Year&#39;s Day") || html.contains("New Year's Day"),
        "{html}"
    );

    // B's store and job are B's own.
    let b_id = holidays_page(&t, B).await;
    redraw(&t, t.b, &b_id).await;
    let (_, b_html) = t.get(B, "/holidays").await;
    assert!(b_html.contains("No holidays fetched yet."), "{b_html}");
    let (_, b02) = t.get(B, "/admin/extend/hello").await;
    assert!(b02.contains("Not run yet"));
}

#[tokio::test]
async fn the_guard_holds_through_an_extension() {
    let server = holidays_server().await;
    let t = two().await;
    install(&t, A, "hello.bext").await;
    t.send(
        "PUT",
        A,
        "/api/v1/extensions/hello/settings",
        Some(json!({"values": {"source": format!("http://date.nager.at:{}", server.port())}})),
    )
    .await;
    let port = server.port();
    // The declared host resolves to the cloud metadata service.
    let meta: SocketAddr = format!("169.254.169.254:{port}").parse().unwrap();
    net::with(
        net_to(server, vec![meta]),
        scope(t.a, super::cron::run(&t.db, "hello", "holidays")),
    )
    .await
    .unwrap();
    let (_, e02) = t.get(A, "/admin/extend/hello").await;
    assert!(
        e02.contains("169.254.169.254, a private or reserved address"),
        "{e02}"
    );
    // It resolves to loopback (another port: not the allowed test server).
    let lo: SocketAddr = format!("127.0.0.1:{}", port + 1).parse().unwrap();
    net::with(
        net_to(server, vec![lo]),
        scope(t.a, super::cron::run(&t.db, "hello", "holidays")),
    )
    .await
    .unwrap();
    let (_, e02) = t.get(A, "/admin/extend/hello").await;
    assert!(
        e02.contains("127.0.0.1, a private or reserved address"),
        "{e02}"
    );
    assert!(e02.contains("2 times in a row"), "{e02}");
    // A source on a host Hello doesn't name.
    t.send(
        "PUT",
        A,
        "/api/v1/extensions/hello/settings",
        Some(json!({"values": {"source": "http://169.254.169.254"}})),
    )
    .await;
    net::with(
        net_to(server, vec![server]),
        scope(t.a, super::cron::run(&t.db, "hello", "holidays")),
    )
    .await
    .unwrap();
    let (_, e02) = t.get(A, "/admin/extend/hello").await;
    assert!(
        e02.contains("is an address, not one of this extension"),
        "{e02}"
    );
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM extension_kv")
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(kept, 0, "nothing was fetched, so nothing was kept");
}

#[tokio::test]
async fn drawing_a_section_never_reaches_the_network() {
    let t = two().await;
    install(&t, A, "lab.bext").await;
    let asked = Arc::new(Dns {
        answers: vec!["93.184.216.34:443".parse().unwrap()],
        asked: Mutex::new(0),
    });
    let n = Net {
        resolver: asked.clone(),
        ..Net::default()
    };
    let (_, created) = t
        .send(
            "POST",
            A,
            "/api/v1/content",
            Some(
                json!({"type": "page", "path": "/fetch", "values": {"title": "Fetch"},
                        "sections": [{"type": "lab.fetch", "values": {}}]}),
            ),
        )
        .await;
    let id = serde_json::from_str::<Value>(&created).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    net::with(n, async {
        t.send(
            "POST",
            A,
            &format!("/api/v1/content/{id}/transitions"),
            Some(json!({"action": "publish"})),
        )
        .await
    })
    .await;
    let (_, html) = t.get(A, "/fetch").await;
    assert!(
        html.contains("The network can&#39;t be reached here")
            || html.contains("The network can't be reached here"),
        "{html}"
    );
    assert_eq!(
        *asked.asked.lock().unwrap(),
        0,
        "no name was even looked up"
    );
}

#[tokio::test]
async fn e01_and_e02_say_where_data_goes() {
    let t = two().await;
    install(&t, A, "hello.bext").await;
    let line = "Sends the country code in its settings to date.nager.at.";
    let (_, e01) = t.get(A, "/admin/extend").await;
    assert!(e01.contains(line), "{e01}");
    let (_, e02) = t.get(A, "/admin/extend/hello").await;
    assert!(e02.contains(line));
    assert!(!e02.contains("Sends no data off the site"));
    let (_, forms) = t.get(A, "/admin/extend/forms").await;
    assert!(!forms.contains("date.nager.at"));
    let (_, api) = t.get(A, "/api/v1/extensions/hello").await;
    let v: Value = serde_json::from_str(&api).unwrap();
    assert_eq!(v["hosts"], json!(["date.nager.at"]));
    assert_eq!(v["jobs"][0]["name"], "holidays");
}

#[tokio::test]
async fn jobs_read_in_words_and_run_now_queues_once() {
    let t = two().await;
    t.admin_of(t.b).await;
    install(&t, A, "hello.bext").await;
    let (_, e02) = t.get(A, "/admin/extend/hello").await;
    assert!(e02.contains("Every day at 3:00 am"), "{e02}");
    assert!(!e02.contains("0 3 * * *"));
    assert!(e02.contains("Times are "), "the zone, once");
    // Run now, without JavaScript: queued once.
    let (s, _) = t
        .send_form(A, "/admin/extend/hello/jobs/holidays/run", "")
        .await;
    assert_eq!(s, axum::http::StatusCode::SEE_OTHER);
    let (_, e02) = t.get(A, "/admin/extend/hello?done=queued").await;
    assert!(e02.contains("The job will run in a moment."), "done");
    assert!(
        e02.contains("Waiting to run"),
        "{}",
        &e02[e02.find("Scheduled jobs").unwrap_or(0)..]
    );
    // Again, through the API (and so MCP): already waiting.
    let (s, body) = t
        .send(
            "POST",
            A,
            "/api/v1/extensions/hello/jobs/holidays/run",
            Some(json!({})),
        )
        .await;
    assert!(s.is_success(), "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["already_waiting"],
        true
    );
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM job WHERE kind = 'extensions.job'")
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(queued, 1);
    // Not on another site, and not for a job that isn't there.
    let (s, _) = t
        .send(
            "POST",
            B,
            "/api/v1/extensions/hello/jobs/holidays/run",
            Some(json!({})),
        )
        .await;
    assert_eq!(s, axum::http::StatusCode::NOT_FOUND);
    let (s, _) = t
        .send(
            "POST",
            A,
            "/api/v1/extensions/hello/jobs/nothing/run",
            Some(json!({})),
        )
        .await;
    assert_eq!(s, axum::http::StatusCode::NOT_FOUND);
    // Off: it can't be run.
    t.send(
        "POST",
        A,
        "/api/v1/extensions/hello/disable",
        Some(json!({})),
    )
    .await;
    sqlx::query("DELETE FROM job").execute(&t.db).await.unwrap();
    let (s, _) = t
        .send(
            "POST",
            A,
            "/api/v1/extensions/hello/jobs/holidays/run",
            Some(json!({})),
        )
        .await;
    assert_eq!(s, axum::http::StatusCode::CONFLICT);
}
