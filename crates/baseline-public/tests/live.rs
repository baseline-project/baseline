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
        .replace(":\"DBNAME\"", &format!("\"{}\"", db_name(owner)));
    sqlx::raw_sql(&sql)
        .execute(&db)
        .await
        .expect("deploy/public-readonly-role.sql");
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
    make_role(&owner).await;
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
}
