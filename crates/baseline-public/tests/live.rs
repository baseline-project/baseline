//! The live proof: the built `baseline-public` against a seeded database, on a SELECT-only role.
//!
//! - Every write method (POST, PUT, PATCH, DELETE) on every route the manage build has answers
//!   404 or 405. The one exception is `POST /mcp`, which is the public edition's read-only MCP:
//!   there the manage build's tools are unknown.
//! - No response sets a cookie (those writes, and a GET of every manage route).
//! - A direct INSERT on its role fails, and the binary's own pool refuses writes
//!   (`baseline-public check`).
//!
//! Needs a database the reference seed has filled (`baseline-loadtest seed`) and the manage
//! build's route manifest (`baseline routes`):
//!
//! ```text
//! DATABASE_URL=postgres://owner@…/db BASELINE_ROUTES_JSON=target/routes.json \
//!   cargo test -p baseline-public --test live -- --ignored
//! ```
//!
//! Ignored by default: `cargo test --workspace` builds this package with the manage feature on
//! (the binary is then the stub that refuses to run), and has no seeded database.
use serde_json::Value;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const ROLE: &str = "baseline_public";
const PASSWORD: &str = "live-test-only";

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn role_url(owner: &str) -> String {
    // postgres://user:pass@host:port/db → postgres://baseline_public:…@host:port/db
    let (scheme, rest) = owner.split_once("://").expect("DATABASE_URL is a URL");
    let at = rest.rfind('@').map_or(0, |i| i + 1);
    format!("{scheme}://{ROLE}:{PASSWORD}@{}", &rest[at..])
}

fn owner_name(url: &str) -> String {
    let rest = url.split_once("://").expect("DATABASE_URL is a URL").1;
    let user = rest.rsplit_once('@').map_or("postgres", |(u, _)| u);
    user.split(':').next().unwrap().to_owned()
}

fn db_name(url: &str) -> String {
    url.rsplit('/')
        .next()
        .unwrap()
        .split('?')
        .next()
        .unwrap()
        .to_owned()
}

async fn make_role(owner: &str) {
    let db = sqlx::PgPool::connect(owner)
        .await
        .expect("connect as owner");
    // Found at run time, from wherever the test runs in the repository.
    let mut dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap());
    let path = loop {
        let cand = dir.join("deploy/public-readonly-role.sql");
        if cand.is_file() {
            break cand;
        }
        assert!(dir.pop(), "can't find deploy/public-readonly-role.sql");
    };
    let sql = std::fs::read_to_string(path)
        .unwrap()
        .replace(":password", &format!("'{PASSWORD}'"))
        .replace(":'import_role'", &format!("'{}'", owner_name(owner)))
        .replace(":\"DBNAME\"", &format!("\"{}\"", db_name(owner)));
    sqlx::raw_sql(&sql)
        .execute(&db)
        .await
        .expect("deploy/public-readonly-role.sql");
}

/// The two tests below share one Postgres server, and each makes it look like the box the docs
/// describe: one at a time.
static SERVER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A public box's Postgres serves only its own databases (docs/public-edition.md). This server
/// also holds the test run's other databases, made after the role file ran, which PUBLIC may
/// connect to again, and other runs' grants: take CONNECT on every one but `served` from the
/// role and from PUBLIC, as an operator does after adding a database (`check` refuses until
/// then).
async fn dedicate(owner: &str, served: &[String]) {
    let db = sqlx::PgPool::connect(owner)
        .await
        .expect("connect as owner");
    let others: Vec<String> = sqlx::query_scalar(
        "SELECT datname::text FROM pg_database
          WHERE datallowconn AND NOT (datname = ANY ($2))
            AND has_database_privilege($1, oid, 'CONNECT')",
    )
    .bind(ROLE)
    .bind(served)
    .fetch_all(&db)
    .await
    .unwrap();
    for d in others {
        let revoked = sqlx::raw_sql(&format!(
            "REVOKE CONNECT ON DATABASE \"{d}\" FROM PUBLIC, {ROLE}"
        ))
        .execute(&db)
        .await;
        if let Err(e) = revoked {
            // Dropped meanwhile is fine.
            let gone: bool = sqlx::query_scalar(
                "SELECT NOT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)",
            )
            .bind(&d)
            .fetch_one(&db)
            .await
            .unwrap();
            assert!(gone, "revoke CONNECT on {d}: {e}");
        }
    }
    db.close().await;
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_baseline-public")
}

async fn start(url: &str, port: u16) -> Server {
    let child = Command::new(bin())
        .arg("serve")
        .env("DATABASE_URL", url)
        .env("BASELINE_BIND", format!("127.0.0.1:{port}"))
        .env("BASELINE_ORIGIN", format!("http://127.0.0.1:{port}"))
        // The writes below come from one address; the limits have their own tests.
        .env("BASELINE_PUBLIC_RATE_SEARCH", "0")
        .env("BASELINE_PUBLIC_RATE_API", "0")
        .env("BASELINE_PUBLIC_RATE_MCP", "0")
        .env("BASELINE_PUBLIC_RATE_PAGES", "0")
        .env("RUST_LOG", "warn")
        .stdout(Stdio::null())
        .spawn()
        .expect("start baseline-public");
    let server = Server(child);
    let client = reqwest::Client::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(r) = client
            .get(format!("http://127.0.0.1:{port}/healthz.json"))
            .send()
            .await
            && r.status() == 200
        {
            return server;
        }
        assert!(
            Instant::now() < deadline,
            "baseline-public did not answer /healthz.json"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test]
#[ignore = "needs a seeded database and BASELINE_ROUTES_JSON; see the module docs"]
async fn the_running_public_edition_changes_nothing() {
    let owner = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    let routes_path = std::env::var("BASELINE_ROUTES_JSON").expect("BASELINE_ROUTES_JSON");
    let routes: Vec<Value> =
        serde_json::from_str(&std::fs::read_to_string(routes_path).unwrap()).unwrap();
    assert!(routes.len() > 100, "the manage build's manifest");
    let _server = SERVER.lock().await;
    make_role(&owner).await;
    dedicate(&owner, &[db_name(&owner)]).await;
    let url = role_url(&owner);

    // Its own check: the schema version, and that its pool refuses writes.
    let check = Command::new(bin())
        .arg("check")
        .env("DATABASE_URL", &url)
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "baseline-public check: {}",
        String::from_utf8_lossy(&check.stderr)
    );

    // The role itself cannot write, read-only connection or not.
    let as_role = sqlx::PgPool::connect(&url).await.unwrap();
    for sql in [
        "INSERT INTO redirect (id, site_id, from_path, to_path, status_code, created_by)
         SELECT gen_random_uuid(), id, '/live-test', '/', 301, gen_random_uuid() FROM site LIMIT 1",
        "UPDATE content_item SET title = 'x'",
        "DELETE FROM rendered_page",
    ] {
        let err = sqlx::query(sql)
            .execute(&as_role)
            .await
            .expect_err("a write as the public role");
        let msg = err.to_string();
        assert!(
            msg.contains("permission denied") || msg.contains("read-only"),
            "{sql}: {msg}"
        );
    }

    // A page missing from the store, and a redirect, for the server to answer on that role.
    let owner_db = sqlx::PgPool::connect(&owner).await.unwrap();
    sqlx::query("DELETE FROM rendered_page WHERE path = '/about'")
        .execute(&owner_db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM redirect WHERE from_path = '/live-old-address'")
        .execute(&owner_db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO redirect (id, site_id, from_path, to_path, status_code, created_by)
         SELECT gen_random_uuid(), id, '/live-old-address', '/about', 301, gen_random_uuid()
           FROM site ORDER BY created_at LIMIT 1",
    )
    .execute(&owner_db)
    .await
    .unwrap();

    let port = free_port();
    let _server = start(&url, port).await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let mut writes = 0;
    for r in &routes {
        let path = r["sample_path"].as_str().unwrap();
        let url = format!("{base}{path}");
        // A GET of everything the manage build answers: no cookie, whatever it says.
        let res = client.get(&url).send().await.unwrap();
        assert!(
            res.headers().get("set-cookie").is_none(),
            "GET {path} set a cookie"
        );
        for method in ["POST", "PUT", "PATCH", "DELETE"] {
            let mut req = client.request(method.parse().unwrap(), &url);
            if let Some(b) = r["body"].as_object() {
                req = req
                    .header("content-type", b["content_type"].as_str().unwrap())
                    .body(b["data"].as_str().unwrap().to_owned());
            }
            let res = req.send().await.unwrap();
            assert!(
                res.headers().get("set-cookie").is_none(),
                "{method} {path} set a cookie"
            );
            let status = res.status().as_u16();
            writes += 1;
            if method == "POST" && r["path"] == "/mcp" {
                // The read-only MCP: it answers, and the manage build's tools are not there.
                assert_eq!(status, 200, "POST /mcp");
                let body: Value = res.json().await.unwrap();
                assert!(
                    body["error"]["code"] == -32602 || body["result"]["tools"].is_array(),
                    "POST /mcp: {body}"
                );
                continue;
            }
            assert!(
                status == 404 || status == 405,
                "{method} {path} answered {status}"
            );
        }
    }
    assert!(writes > 400, "{writes} writes sent");

    // And the public pages work on that role: the home page, a search, the API and MCP.
    for path in [
        "/",
        "/search?q=permit",
        "/api/public/v1/pages",
        "/api/public/v1/search?q=permit",
    ] {
        let res = client.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(res.status(), 200, "{path}");
        assert!(res.headers().get("set-cookie").is_none(), "{path}");
        assert!(
            res.headers().get("content-security-policy").is_some(),
            "{path}"
        );
    }
    // The cache miss: drawn on request, not kept.
    let res = client.get(format!("{base}/about")).send().await.unwrap();
    assert_eq!(res.status(), 200, "/about, not in the store");
    assert!(res.text().await.unwrap().contains("</html>"));
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM rendered_page WHERE path = '/about'")
        .fetch_one(&owner_db)
        .await
        .unwrap();
    assert_eq!(kept, 0, "the public server stored a page");
    // The redirect: followed, not counted.
    let res = client
        .get(format!("{base}/live-old-address"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 301);
    assert_eq!(res.headers()["location"], "/about");
    let hits: i64 =
        sqlx::query_scalar("SELECT hits FROM redirect WHERE from_path = '/live-old-address'")
            .fetch_one(&owner_db)
            .await
            .unwrap();
    assert_eq!(hits, 0, "the public server counted a hit");
    // The feeds.
    for (path, kind) in [("/sitemap.xml", "<urlset"), ("/rss.xml", "<rss")] {
        let res = client.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(res.status(), 200, "{path}");
        assert!(res.text().await.unwrap().contains(kind), "{path}");
    }
    let list: Value = client
        .get(format!("{base}/api/public/v1/pages?limit=500"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(list["items"].as_array().unwrap().len() <= 50);
    let res = client
        .post(format!("{base}/mcp"))
        .header("content-type", "application/json")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
        .send()
        .await
        .unwrap();
    assert!(res.headers().get("mcp-session-id").is_none());
    let tools: Value = res.json().await.unwrap();
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["search", "get_page", "list_sections", "list_media"]);

    // Every route of its own (`baseline-public routes`) answers on that role as its manifest
    // says, and so does each MCP tool: each within a second, the quickest of three tries.
    let out = Command::new(bin()).arg("routes").output().unwrap();
    assert!(out.status.success(), "baseline-public routes");
    let own: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert!(own.len() >= 15, "its own manifest has {} routes", own.len());
    let mut calls: Vec<(String, reqwest::Method, String, Option<String>, u16)> = own
        .iter()
        .map(|r| {
            let method = r["method"].as_str().unwrap();
            let path = r["sample_path"].as_str().unwrap();
            (
                format!("{method} {path}"),
                method.parse().unwrap(),
                path.to_owned(),
                r["body"]["data"].as_str().map(str::to_owned),
                r["expect_status"].as_u64().unwrap_or(200) as u16,
            )
        })
        .collect();
    for (tool, args) in [
        ("search", serde_json::json!({"query": "permit"})),
        ("get_page", serde_json::json!({"path": "/about"})),
        ("list_sections", serde_json::json!({"path": "/about"})),
        ("list_media", serde_json::json!({"limit": 50})),
    ] {
        calls.push((
            format!("MCP {tool}"),
            reqwest::Method::POST,
            "/mcp".to_owned(),
            Some(
                serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                                   "params": {"name": tool, "arguments": args}})
                .to_string(),
            ),
            200,
        ));
    }
    for (what, method, path, body, expect) in &calls {
        let mut quickest = Duration::MAX;
        for _ in 0..3 {
            let mut req = client.request(method.clone(), format!("{base}{path}"));
            if let Some(b) = body {
                req = req
                    .header("content-type", "application/json")
                    .body(b.clone());
            }
            let asked = Instant::now();
            let res = req.send().await.unwrap();
            let status = res.status().as_u16();
            let text = res.text().await.unwrap();
            quickest = quickest.min(asked.elapsed());
            assert_eq!(status, *expect, "{what}: {text}");
            if what.starts_with("MCP ") {
                let v: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(v["result"]["isError"], false, "{what}: {text}");
            }
        }
        assert!(
            quickest < Duration::from_secs(1),
            "{what} took {quickest:?}"
        );
    }
}

/// RT-PUB-1, live: a full snapshot import, then SIGHUP, and the running server answers from the
/// new database: a page taken off the site answers 404, the process lives on, and the next
/// full import can replace the database the server let go of.
///
/// ```text
/// DATABASE_URL=postgres://owner@…/any cargo test -p baseline-public --test live -- --ignored
/// ```
#[tokio::test]
#[ignore = "needs DATABASE_URL (a role that may create databases and roles); see the module docs"]
async fn a_full_import_and_sighup_take_a_removed_page_down() {
    use baseline::snapshot::{export, format, import, live};
    let owner = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    let server = owner.rsplit_once('/').unwrap().0.to_owned();
    let stamp = format!(
        "bl_test_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
        std::process::id()
    );
    let dir = std::env::temp_dir().join(&stamp);
    std::fs::create_dir_all(&dir).unwrap();
    let _server = SERVER.lock().await;

    // The management side: a migrated database with published pages, one of them the home page.
    let manage = baseline::db::test_database().await;
    baseline::content::seed::seed_items(&manage, 40, &[sqlx::types::Uuid::nil()], "hup")
        .await
        .unwrap();
    sqlx::query(
        "UPDATE content_item SET path = '/' WHERE id = (SELECT id FROM content_item
          WHERE published_revision_id IS NOT NULL ORDER BY id LIMIT 1)",
    )
    .execute(&manage)
    .await
    .unwrap();
    let (gone_id, gone_path): (String, String) = sqlx::query_as(
        "SELECT id::text, path FROM content_item WHERE published_revision_id IS NOT NULL
            AND path <> '/' ORDER BY id LIMIT 1",
    )
    .fetch_one(&manage)
    .await
    .unwrap();
    let site: sqlx::types::Uuid = sqlx::query_scalar("SELECT id FROM site LIMIT 1")
        .fetch_one(&manage)
        .await
        .unwrap();
    let (secret, _, public) = format::keygen(&dir.join("keys")).unwrap();
    let key = format::read_secret(&secret).unwrap();
    let manage_store = baseline::media::store::LocalStore::new(dir.join("manage-media"));
    let public_store = baseline::media::store::LocalStore::new(dir.join("public-media"));
    let snapshot = |n: u32| dir.join(format!("{n}.bls"));

    // The public side: two databases, the role file run as the owner in each.
    let admin = sqlx::PgPool::connect(&owner).await.unwrap();
    let names = [format!("{stamp}_a"), format!("{stamp}_b")];
    for n in &names {
        sqlx::query(&format!("CREATE DATABASE \"{n}\""))
            .execute(&admin)
            .await
            .unwrap();
        make_role(&format!("{server}/{n}")).await;
    }
    let target = live::Target {
        url: owner.clone(),
        databases: names.clone(),
        state_dir: dir.join("state"),
        read_role: Some(ROLE.into()),
    };
    let opts = import::Options {
        warm: true,
        ..Default::default()
    };
    export::export(&manage, site, None, &snapshot(1), &key, &manage_store)
        .await
        .unwrap();
    let first = import::import(&snapshot(1), &public, &target, &public_store, &opts)
        .await
        .unwrap();

    // The server, with no database in its URL: it follows live.json.
    let port = free_port();
    let role_server = role_url(&server);
    let child = Command::new(bin())
        .arg("serve")
        .env("DATABASE_URL", &role_server)
        .env("BASELINE_PUBLIC_STATE_DIR", &target.state_dir)
        .env("BASELINE_MEDIA_DIR", dir.join("public-media"))
        .env("BASELINE_BIND", format!("127.0.0.1:{port}"))
        .env("BASELINE_ORIGIN", format!("http://127.0.0.1:{port}"))
        .env("BASELINE_PUBLIC_RATE_SEARCH", "0")
        .env("BASELINE_PUBLIC_RATE_API", "0")
        .env("BASELINE_PUBLIC_RATE_MCP", "0")
        .env("RUST_LOG", "warn")
        .stdout(Stdio::null())
        .spawn()
        .expect("start baseline-public");
    let pid = child.id();
    let mut server_proc = Server(child);
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let status = |path: String| {
        let client = client.clone();
        let url = format!("{base}{path}");
        async move { client.get(url).send().await.map(|r| r.status().as_u16()) }
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    while status("/healthz.json".into()).await.ok() != Some(200) {
        assert!(Instant::now() < deadline, "baseline-public did not start");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(status(gone_path.clone()).await.unwrap(), 200);

    // The page comes off the site; a full snapshot goes to the other database.
    sqlx::query(
        "UPDATE content_item SET published_revision_id = NULL, status = 'draft' WHERE id = $1::uuid",
    )
    .bind(&gone_id)
    .execute(&manage)
    .await
    .unwrap();
    export::export(&manage, site, None, &snapshot(2), &key, &manage_store)
        .await
        .unwrap();
    let second = import::import(&snapshot(2), &public, &target, &public_store, &opts)
        .await
        .unwrap();
    assert_ne!(second.database, first.database);
    // Not moved yet: still the old database.
    assert_eq!(status(gone_path.clone()).await.unwrap(), 200);

    let hup = Command::new("kill")
        .args(["-HUP", &pid.to_string()])
        .status()
        .unwrap();
    assert!(hup.success());
    let deadline = Instant::now() + Duration::from_secs(15);
    while status(gone_path.clone()).await.ok() != Some(404) {
        assert!(
            server_proc.0.try_wait().unwrap().is_none(),
            "SIGHUP ended the server"
        );
        assert!(
            Instant::now() < deadline,
            "the server did not move to the new database"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        server_proc.0.try_wait().unwrap().is_none(),
        "the server is running"
    );
    assert_eq!(status("/".into()).await.unwrap(), 200);

    // The old database is let go of, so the next full import may replace it, while the server
    // keeps answering.
    export::export(&manage, site, None, &snapshot(3), &key, &manage_store)
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(70);
    let third = loop {
        match import::import(&snapshot(3), &public, &target, &public_store, &opts).await {
            Ok(i) => break i,
            Err(e) if e.to_string().contains("still in use") && Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(500)).await
            }
            Err(e) => panic!("{e}"),
        }
    };
    assert_eq!(third.database, first.database);
    assert_eq!(status(gone_path.clone()).await.unwrap(), 404);
    assert_eq!(status("/".into()).await.unwrap(), 200);
    // And its own check passes on the live database, on its role, once the server holds only
    // blue and green for it.
    dedicate(&owner, &names).await;
    let check = Command::new(bin())
        .arg("check")
        .env("DATABASE_URL", &role_server)
        .env("BASELINE_PUBLIC_STATE_DIR", &target.state_dir)
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "baseline-public check: {}",
        String::from_utf8_lossy(&check.stderr)
    );
}
